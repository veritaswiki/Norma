import argparse
import collections
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
import time

from scoring import digest, require

S_HASH = 'd6f21ea9d60a0d56f34a05b609c79c88a451d2ae03597821ea3d5a9678c3a442'
BUDGETS = (256, 512, 1200)


def visible_at(stamp, cut):
    return stamp[:10] + stamp[-5:] <= cut[:10] + cut[-5:]


def blinded(row, supplied_history=False):
    records = []
    for i, (stamp, turns) in enumerate(zip(row['haystack_dates'], row['haystack_sessions'], strict=True)):
        if not supplied_history and not visible_at(stamp, row['question_date']):
            continue
        sid = 's' + digest(['session', i])[:10]
        messages = [(t['role'], t['content']) for t in turns if t['content'].strip()]
        require(messages and all(role in ('user', 'assistant') for role, _ in messages), 'invalid turns')
        records.append((sid, stamp, messages))
    return (row['question'], records)


def prepare(source, root, supplied_history=False):
    with source.open('rb') as f:
        require(hashlib.file_digest(f, 'sha256').hexdigest() == S_HASH, 'unregistered data')
    items = json.loads(source.read_bytes())
    require(len(items) == len({q['question_id'] for q in items}) == 500, 'invalid instance count')
    questions = root / 'inputs'
    questions.mkdir(mode=0o700, parents=True)
    labels = []
    for i, item in enumerate(items):
        q, records = blinded(item, supplied_history)
        swapped = {k: item[k] for k in ('question', 'question_date', 'haystack_dates', 'haystack_sessions')}
        swapped['haystack_sessions'] = [[dict(t, has_answer=not t.get('has_answer', False)) for t in h]
                                         for h in swapped['haystack_sessions']]
        require((q, records) == blinded(swapped, supplied_history), 'label dependence')
        ids = item['haystack_session_ids']
        counts = collections.Counter(ids)
        require(all(counts[x] == 1 for x in item['answer_session_ids']), 'ambiguous positive')
        require(set(item['answer_session_ids']) == {x for x in ids if 'answer' in x}, 'reference mismatch')
        cut = item['question_date']
        visible = [k for k, d in enumerate(item['haystack_dates']) if supplied_history or visible_at(d, cut)]
        require(len(visible) == len(records) == len(set(x[0] for x in records)), 'id collision')
        absent = item['question_id'].endswith('_abs')
        gold = [k for k, sid in enumerate(ids) if sid in item['answer_session_ids']]
        require(gold, 'empty original reference')
        labels.append({'i': i, 'group': 'abs' if absent else item['question_type'], 'gold': [] if absent else gold,
                       'n': len(ids), 'visible': visible, 'duplicated': len(ids) != len(counts),
                       'input_hash': digest([q, records])})
        (questions / str(i)).write_text(json.dumps([q, records], ensure_ascii=False))
    require(sum(x['group'] == 'abs' for x in labels) == 30, 'wrong abstention count')
    require(sum(x['duplicated'] for x in labels) == 13, 'wrong duplicate count')
    (root / 'labels.json').write_text(json.dumps(labels))
    print(json.dumps({'ready': len(labels), 'blind_inputs_verified': len(labels), 'manifest': digest(labels)}))


def bm25(db, query, table='docs', limit=10):
    terms = list(dict.fromkeys(t.casefold() for t in re.findall(r'[^\W_]+', query)))
    if not terms:
        return []
    match = ' OR '.join('"' + term + '"' for term in terms)
    rows = db.execute(f'SELECT rowid FROM {table} WHERE {table} MATCH ? ORDER BY rank, rowid LIMIT ?',
                      (match, limit))
    return [r[0] - 1 for r in rows]


def references(query, records):
    db = sqlite3.connect(':memory:')
    try:
        db.execute('CREATE VIRTUAL TABLE docs USING fts5(body)')
        db.execute('CREATE VIRTUAL TABLE turns USING fts5(body)')
        turn_ids = []
        for i, (_, stamp, messages) in enumerate(records):
            texts = [f'{stamp} {role} {content}' for role, content in messages]
            db.execute('INSERT INTO docs VALUES (?)', ('\n'.join(texts),))
            db.executemany('INSERT INTO turns VALUES (?)', [(t,) for t in texts])
            turn_ids.extend([i] * len(texts))
        turn_rank = bm25(db, query, 'turns', 256)
        return {'recent': sorted(range(len(records)), key=lambda i: (records[i][1], i), reverse=True)[:10],
                'session_fts': bm25(db, query),
                'turn_fts': list(dict.fromkeys(turn_ids[i] for i in turn_rank))[:10]}
    finally:
        db.close()


def invoke(binary, home, *args):
    env = {'PATH': '/usr/bin:/bin', 'HOME': home, 'TMPDIR': home, 'LANG': 'C.UTF-8',
           'NORMA_LEXICON_PATH': home + '/disabled', 'RUST_BACKTRACE': '0'}
    proc = subprocess.run([binary, '--data-dir', home + '/db', *args], env=env, cwd=home,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          timeout=90)
    if proc.returncode:
        raise RuntimeError('cli_' + args[0])
    return json.loads(proc.stdout)


def index(binary, home, records):
    src = Path(home) / 'messages.jsonl'
    n = 0
    with src.open('w') as file:
        for sid, stamp, messages in records:
            for role, text in messages:
                data = {'session_id': sid, 'role': role, 'content': text}
                if stamp:
                    data['timestamp'] = stamp
                print(json.dumps(data, ensure_ascii=False), file=file)
                n += 1
    result = invoke(binary, home, 'ingest-sessions', '--input', str(src), '--space', 'bench', '--json')
    require(n == result['turns_ingested'], 'turn_loss')
    return n


def retrieve(binary, query, records):
    ids = {sid: i for i, (sid, _, _) in enumerate(records)}
    with tempfile.TemporaryDirectory() as home:
        n = index(binary, home, records)
        hits = invoke(binary, home, 'recall', '--query', query, '--space', 'bench', '--limit', '256', '--json')['hits']
        ranks = []
        unmapped = 0
        for hit in hits:
            state = hit['atom']['kind'].get('state', {})
            subject = state.get('subject', '').split(':')
            if len(subject) == 3 and subject[0] == 'session' and subject[1] in ids and state['slot'].startswith('turn_'):
                ranks.append(ids[subject[1]])
            else:
                unmapped += 1
        compiled = {}
        for budget in BUDGETS:
            response = invoke(binary, home, 'compile', '--query', query, '--space', 'bench',
                              '--max-tokens', str(budget), '--format', 'json')
            block = response['delta_block']
            matched = re.findall(r'^\[[0-9a-f]+ E\d\] session:(s[0-9a-f]{10}):(user|assistant)\.turn_(\d+) [^\n]+', block, re.M)
            origins = set()
            for sid, role, pos in matched:
                if sid in ids and 0 < int(pos) <= len(records[ids[sid]][2]) and records[ids[sid]][2][int(pos) - 1][0] == role:
                    origins.add(ids[sid])
            compiled[budget] = {'origins': sorted(origins), 'estimate': response['tokens_used'],
                                'bytes': len(response['full_text'].encode())}
        return {'rank': list(dict.fromkeys(ranks))[:10], 'unmapped': unmapped,
                'hits': len(hits), 'turns': n, 'compiled': compiled}


def predict(job):
    binary, root, i = job
    query, records = json.loads((root / str(i)).read_bytes())
    row = {'i': i, 'input_hash': digest([query, records]), 'errors': []}
    if not records:
        row['errors'].append('no_visible_history')
        return row
    try:
        row.update(references(query, records))
    except Exception as err:
        row['errors'].append('fts:' + type(err).__name__)
    try:
        row.update(retrieve(binary, query, records))
    except Exception as err:
        row['errors'].append('candidate:' + (str(err) if isinstance(err, RuntimeError) else type(err).__name__))
    return row


def run(binary, inputs, output, indices, workers):
    start = time.monotonic()
    with output.open('x') as file, concurrent.futures.ProcessPoolExecutor(max_workers=workers) as pool:
        jobs = [(str(binary.resolve()), inputs, i) for i in indices]
        errors = 0
        for n, row in enumerate(pool.map(predict, jobs), 1):
            print(json.dumps(row), file=file, flush=True)
            errors += bool(row['errors'])
            if n % 25 == 0 or n == len(jobs):
                print(n, 'processed', errors, 'errors', round(time.monotonic() - start, 1), flush=True)


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest='mode', required=True)
    prep = sub.add_parser('prepare')
    prep.add_argument('source', type=Path)
    prep.add_argument('root', type=Path)
    prep.add_argument('--supplied-history', action='store_true')
    test = sub.add_parser('predict')
    test.add_argument('binary', type=Path)
    test.add_argument('inputs', type=Path)
    test.add_argument('output', type=Path)
    test.add_argument('--workers', default=4, type=int)
    test.add_argument('--limit', default=500, type=int)
    test.add_argument('--reverse', action='store_true')
    options = ap.parse_args()
    if options.mode == 'prepare':
        prepare(options.source, options.root, options.supplied_history)
    else:
        order = list(range(options.limit))
        run(options.binary, options.inputs, options.output, order[::-1] if options.reverse else order, options.workers)
