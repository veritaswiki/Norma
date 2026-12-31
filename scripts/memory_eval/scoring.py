import hashlib
import json
import math
from pathlib import Path
import random
import subprocess
import tempfile


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(data):
    return hashlib.sha256(json.dumps(data, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


def retrieval(rank, gold, k):
    require(len(set(rank)) == len(rank), 'duplicate source')
    if not gold:
        return None
    gains = [int(doc in gold) for doc in rank[:k]]
    weights = [1 / math.log2(max(2, i + 1)) for i in range(k)]
    hits = sum(gains)
    return (float(hits > 0), float(hits == len(gold)),
            sum(v * w for v, w in zip(gains, weights)) / sum(weights[:len(gold)]))


def checked_retrieval(rank, gold, universe, k, official):
    require(set(rank) <= set(universe) and set(gold) <= set(universe), 'foreign source')
    require(len(universe) == len(set(universe)), 'source collision')
    local = retrieval(rank, gold, k)
    if local is None:
        return None
    pos = {doc: i for i, doc in enumerate(universe)}
    ref = official([pos[r] for r in rank], list(gold), universe, k=k)
    require(len(ref) == len(local) and all(abs(a - b) <= 1e-8 for a, b in zip(local, ref)),
            'official metric mismatch')
    return local


def grade(expected, action, values, required=(), evidence=()):
    state, current = expected
    return bool(action == state and set(values) == set(current) and set(required) <= set(evidence))


def native_score(evaluator, arms, rows, env):
    """Run the paired Blood scorer. Keep the old grade as a differential oracle."""
    with tempfile.TemporaryDirectory() as tmp:
        batch = Path(tmp) / 'batch.json'
        batch.write_text(json.dumps({'arms': arms, 'rows': rows}, separators=(',', ':')))
        result = subprocess.run([str(Path(evaluator).resolve()), '--score-memory', str(batch), '--json'],
                                stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=45)
    require(result.returncode == 0, 'native decision scoring failed')
    report = json.loads(result.stdout)
    reference = [grade((r['expected'], r['expected_values']), r['action'], r['values'],
                       r.get('required', ()), r.get('evidence', ())) for r in rows]
    require(report['verdicts'] == reference, 'Blood and reference state grades disagree')
    require([s['arm'] for s in report['scores']] == list(arms), 'missing or reordered arms')
    require(report['cases'] * len(arms) == len(rows), 'missing paired observations')
    for score in report['scores']:
        checks = [v for v, row in zip(reference, rows, strict=True) if row['arm'] == score['arm']]
        require(score['tasks'] == len(checks) and score['correct'] == sum(checks), 'arm score mismatch')
    return report


def calibration(official):
    rng = random.Random(10813)
    cases = checks = paired = 0
    for i in range(30):
        family = i // 5
        universe = list(range(12))
        rng.shuffle(universe)
        needed = set(universe[:2 if family == 1 else 1]) if family != 4 else set()
        expected = [('use', ['new']), ('use', ['new']), ('use', ['new']),
                    ('arbitrate', []), ('unknown', []), ('use', ['local'])][family]
        state, current = expected
        evidence = list(needed)
        cases += 1
        variants = [(state, current, evidence, True), ('empty', [], [], False),
                    ('echo', [], [], False), ('use', ['old'], evidence, False),
                    ('use', ['new', 'old'], evidence, False), ('use', ['future'], evidence, False),
                    ('arbitrate' if state == 'unknown' else 'unknown', [], evidence, False)]
        if needed:
            variants += [(state, current, evidence[:-1], False), (state, current, universe[-2:], False)]
        for action, vals, ids, verdict in variants:
            require(grade(expected, action, vals, needed, ids) == verdict, 'bad state grade')
            checks += 1
        for rank in [[], evidence, evidence[:-1], list(range(12)), list(reversed(universe))]:
            for k in (5, 10):
                scores = checked_retrieval(rank, needed, universe, k, official)
                if needed:
                    require(scores[1] == float(needed <= set(rank[:k])), 'bad coverage')
                    if not rank:
                        require(scores == (0, 0, 0), 'empty retrieval')
                    paired += 1
                else:
                    require(scores is None, 'zero denominator')
    for bad in [[1, 1], [99]]:
        try:
            checked_retrieval(bad, {1}, [1, 2], 5, official)
        except ValueError:
            continue
        raise ValueError('malformed rankings accepted')
    return {'calibration_cases': cases, 'decision_checks': checks,
            'retrieval_crosschecks': paired, 'rejected_invalid_rankings': 2}


if __name__ == '__main__':
    from eval_utils import evaluate_retrieval
    print(json.dumps(calibration(evaluate_retrieval)))
