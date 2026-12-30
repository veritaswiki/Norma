import argparse
import collections
import hashlib
import importlib.util
import json
import os
from pathlib import Path

if __package__:
    from .scoring import calibration, checked_retrieval, require
else:
    from scoring import calibration, checked_retrieval, require

ARMS = ('rank', 'session_fts', 'turn_fts', 'recent')


def read(path):
    predictions = [json.loads(line) for line in path.read_bytes().splitlines()]
    rows = {r['i']: r for r in predictions}
    require(len(predictions) == 500 and set(rows) == set(range(500)), 'incomplete prediction list')
    return rows


def source_ids(visible, positions):
    # A negative offset would otherwise label the last session as evidence.
    require(all(type(i) is int and 0 <= i < len(visible) for i in positions), 'invalid source position')
    require(len(positions) == len(set(positions)), 'duplicate source position')
    return [visible[i] for i in positions]


def context_metrics(row, visible, gold):
    result = {}
    for b in ('256', '512', '1200'):
        sample = row.get('compiled', {}).get(b, {})
        ids = set(source_ids(visible, sample.get('origins', [])))
        result['delta_nonempty_' + b] = bool(ids)
        result['delta_over_' + b] = sample.get('estimate', 0) > int(b)
        if gold:
            result['delta_coverage_' + b] = gold <= ids
        if row.get('protocol') == 'v2-transcript':
            ranked = set(source_ids(visible, sample['ranked_visible']))
            require(ids <= ranked, 'unranked delta item')
            result['visible_nonempty_' + b] = bool(ranked)
            if gold:
                result['visible_coverage_' + b] = gold <= ranked
    return result


def score(row, item, evaluate_retrieval):
    require(row['input_hash'] == item['input_hash'], 'wrong input')
    universe = list(range(item['n']))
    visible = item['visible']
    gold = set(item['gold'])
    result = {'i': item['i'], 'group': item['group'], 'errors': row['errors'],
              'cut': len(visible) != len(universe), 'unavailable': not gold <= set(visible),
              'duplicate': item['duplicated'], 'gold_size': len(gold), 'session_count': len(visible),
              'unmapped': row.get('unmapped', 0), 'hits': row.get('hits', 0)}
    for arm in ARMS:
        ranking = source_ids(visible, row.get(arm, []))
        result[arm + '_nonempty'] = bool(ranking)
        if not gold:
            continue
        for k in (5, 10):
            triple = checked_retrieval(ranking, gold, universe, k, evaluate_retrieval)
            for key, value in zip(('any', 'all', 'ndcg'), triple):
                result[f'{arm}_{key}_{k}'] = value
    result.update(context_metrics(row, visible, gold))
    return result


def summary(rows):
    import numpy as np
    positives = [r for r in rows if r['group'] != 'abs']
    missing = [r for r in rows if r['group'] == 'abs']
    require(len(positives) == 470 and len(missing) == 30, 'invalid split')
    eligibility = [r for r in positives if not r['unavailable']]
    clean = [r for r in positives if not r['cut']]
    output = {'n': len(rows), 'answerable': len(positives), 'abstention': len(missing),
              'with_cutoff_removals': sum(r['cut'] for r in rows),
              'unavailable_positive': len(positives) - len(eligibility), 'uncut': len(clean),
              'repeated_source_ids': sum(r['duplicate'] for r in rows),
              'errors': dict(collections.Counter(e for r in rows for e in r['errors'])),
              'ranked_hits': sum(r['hits'] for r in rows),
              'no_direct_session_id': sum(r['unmapped'] for r in rows),
              'verified_metric_triples': len(positives) * len(ARMS) * 2}
    for arm in ARMS:
        output[arm] = {f'{m}_{k}': sum(r[f'{arm}_{m}_{k}'] for r in positives) / (470 if m == 'ndcg' else 1)
                       for m in ('all', 'any', 'ndcg') for k in (5, 10)}
        output[arm]['reachable_all_5'] = sum(r[f'{arm}_all_5'] for r in eligibility)
        output[arm]['uncut_all_5'] = sum(r[f'{arm}_all_5'] for r in clean)
        output[arm]['nonempty_abs'] = sum(r[arm + '_nonempty'] for r in missing)
    output['groups'] = {}
    for group in sorted(set(r['group'] for r in positives)):
        part = [r for r in positives if r['group'] == group]
        output['groups'][group] = {'n': len(part), 'unavailable': sum(r['unavailable'] for r in part),
                                   **{a: sum(r[a + '_all_5'] for r in part) for a in ARMS}}
    output['delta_source_proxy'] = {b: {'complete': sum(r['delta_coverage_' + b] for r in positives),
        'nonempty_abs': sum(r['delta_nonempty_' + b] for r in missing),
        'over_budget_estimate': sum(r['delta_over_' + b] for r in rows)} for b in ('256', '512', '1200')}
    if any('visible_nonempty_256' in r for r in rows):
        require(all('visible_nonempty_256' in r or r['errors'] == ['no_visible_history'] for r in rows),
                'mixed or missing transcript protocols')
        output['ranked_visible_source_proxy'] = {
            b: {'complete': sum(r.get('visible_coverage_' + b, False) for r in positives),
                'nonempty_abs': sum(r.get('visible_nonempty_' + b, False) for r in missing)}
            for b in ('256', '512', '1200')}
    output['paired'] = {}
    for a in ARMS[1:]:
        diffs = np.array([r['rank_all_5'] - r[a + '_all_5'] for r in positives])
        rng = np.random.default_rng(10813)
        draws = rng.choice(diffs, size=(10000, len(diffs))).mean(axis=1)
        output['paired'][a] = {'wins': int((diffs > 0).sum()), 'losses': int((diffs < 0).sum()),
            'difference': float(diffs.mean()), 'question_bootstrap_95': np.quantile(draws, [.025, .975]).tolist()}
    return output


def main(labels, forward, reverse, out):
    source = importlib.util.find_spec('eval_utils')
    require(source is not None and source.origin, 'missing official eval_utils')
    reference = hashlib.sha256(Path(source.origin).read_bytes()).hexdigest()
    require(reference == 'c98b8d1096877a15aa755c9de44fe33c195298466a2eb6f3c0f9f6bde8c72349', 'wrong official code')
    from eval_utils import evaluate_retrieval
    data = json.loads(labels.read_bytes())
    a, b = read(forward), read(reverse)
    rows = [score(a[i], x, evaluate_retrieval) for i, x in enumerate(data)]
    second = [score(b[i], x, evaluate_retrieval) for i, x in enumerate(data)]
    diff = {key: sum(a[i].get(key) != b[i].get(key) for i in a) for key in (*ARMS, 'compiled', 'errors', 'hits', 'unmapped', 'turns', 'parts', 'protocol')}
    diff['rank_5'] = sum(a[i].get('rank', [])[:5] != b[i].get('rank', [])[:5] for i in a)
    diff['all_5'] = sum(x.get('rank_all_5') != y.get('rank_all_5') for x, y in zip(rows, second))
    output = {'calibration': calibration(evaluate_retrieval), 'reference_sha256': reference,
              'first': summary(rows), 'reverse': summary(second), 'changed': diff}
    out.mkdir(mode=0o700)
    (out / 'result.json').write_text(json.dumps(output, sort_keys=True))
    (out / 'rows.jsonl').write_text(''.join(json.dumps(r) + '\n' for r in rows))
    print('official metric crosschecks', output['first']['verified_metric_triples'] * 2, 'changed', diff)
    print('complete evidence @5', {arm: output['first'][arm]['all_5'] for arm in ARMS})
    require(not any(diff.values()), 'prediction drift: inspect before drawing conclusions')


if __name__ == '__main__':
    os.umask(0o077)
    args = argparse.ArgumentParser()
    for name in ('labels', 'forward', 'reverse', 'out'):
        args.add_argument(name, type=Path)
    main(**vars(args.parse_args()))
