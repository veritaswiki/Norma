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

if __package__:
    from .eval_mcp_tool_calling import McpStdioClient, sanitized_env, validate_binary
    from .scoring import digest, require
else:
    from eval_mcp_tool_calling import McpStdioClient, sanitized_env, validate_binary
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


def _clean_env(home):
    return {
        'PATH': '/usr/bin:/bin',
        'HOME': str(home),
        'TMPDIR': str(home),
        'LANG': 'C.UTF-8',
        'LC_ALL': 'C.UTF-8',
        'NO_COLOR': '1',
        'NORMA_LEXICON_PATH': str(Path(home) / 'disabled'),
        'RUST_BACKTRACE': '0',
    }


def invoke(binary, home, *args):
    env = _clean_env(home)
    proc = subprocess.run(
        [str(binary), '--data-dir', os.path.join(str(home), 'db'), *args],
        env=env,
        cwd=str(home),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        timeout=90,
        encoding='utf-8',
    )
    if proc.returncode:
        raise RuntimeError('cli_' + args[0])
    return json.loads(proc.stdout)


def use_v2(binary, home):
    version = validate_binary(binary, sanitized_env(home), 10)
    require(version.startswith(('norma 0.4.', 'norma 2.')), 'unsupported benchmark protocol')
    return version.startswith('norma 2.')


def text_parts(text, limit):
    """Keep the rendered fact within v2's 320-byte limit, without splitting UTF-8."""
    require(limit >= 4, 'timestamp too long')
    raw = text.encode()
    start = 0
    while start < len(raw):
        end = min(start + limit, len(raw))
        if end < len(raw):
            while raw[end] & 0xc0 == 0x80:
                end -= 1
            boundary = raw.rfind(b' ', start + limit // 2, end)
            if boundary >= 0:
                end = boundary + 1
        yield raw[start:end].decode()
        start = end


class V2Index:
    """Index only blinded transcript turns. Keep labels outside the store."""

    def __init__(self, binary, home, records):
        self.binary, self.home = binary, home
        self.turns, self.cut = 0, 0
        self.origins = {}
        require(len({r[0] for r in records}) == len(records), 'duplicate session handle')
        with McpStdioClient(binary, home + '/db', sanitized_env(home), 90) as client:
            for source, (sid, stamp, messages) in enumerate(records):
                require(re.fullmatch(r's[0-9a-f]{10}', sid), 'expected a blinded session handle')
                for turn, (role, text) in enumerate(messages):
                    require(role in ('user', 'assistant') and text.strip(), 'empty or invalid turn')
                    prefix = f'{stamp} {role} '.lstrip()
                    for part, body in enumerate(text_parts(text, 320 - len(prefix.encode()))):
                        slot = f'{sid}.t{turn}.p{part}'
                        ok, result, _ = client.call_tool('mem_claim', {
                            'space': 'bench', 'session': sid, 'slot': slot, 'value': prefix + body,
                            'trust': 'verified', 'source_role': 'observation', 'evidence': 'transcript',
                        })
                        require(ok, 'transcript write failed')
                        claim = result['claim']
                        require(claim['id'] not in self.origins and claim['slot'] == slot, 'duplicate or altered slot')
                        require('fact' in claim['payload'], 'unexpected blob offload')
                        self.origins[claim['id']] = (source, slot)
                        self.cut = max(self.cut, claim['created_ms'])
                    self.turns += 1

    def project(self, query, budget, limit):
        # Input preparation already removed future sessions. Use the end of the
        # local replay so that an ISO date in the question cannot hide the log.
        # CLI JSON retains the entire ranking independently of MCP reply caps.
        frame = invoke(self.binary, self.home, 'project', '--space', 'bench', '--query', query,
                       '--as-of-ms', str(self.cut), '--limit', str(limit), '--max-tokens', str(budget), '--json')
        require(frame['tokens_used'] <= budget and len(frame['hits']) <= limit, 'project budget exceeded')
        ranks, delta, visible = [], set(), set()
        delta_lines = set(frame['delta_block'].split('\n'))
        lines = set(frame['full_text'].split('\n'))
        for hit in frame['hits']:
            claim = hit['claim']
            source, slot = self.origins[claim['id']]
            require(claim['slot'] == slot, 'mismatched hit')
            ranks.append(source)
            if hit['line'] in lines:
                visible.add(source)
                if hit['line'] in delta_lines:
                    delta.add(source)
        sample = {'origins': sorted(delta), 'ranked_visible': sorted(visible),
                  'estimate': frame['tokens_used'], 'bytes': len(frame['full_text'].encode())}
        return list(dict.fromkeys(ranks))[:10], len(ranks), sample

    def retrieve(self, query):
        compiled = {}
        for budget in BUDGETS:
            rank, count, compiled[budget] = self.project(query, budget, 256)
            if budget == BUDGETS[0]:
                ranking, hits = rank, count
            else:
                require((ranking, hits) == (rank, count), 'ranking depends on render budget')
        return {'rank': ranking, 'unmapped': 0, 'hits': hits, 'turns': self.turns,
                'parts': len(self.origins), 'compiled': compiled, 'protocol': 'v2-transcript'}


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
        if use_v2(binary, home):
            return V2Index(binary, home, records).retrieve(query)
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
            errors += any(e != 'no_visible_history' for e in row['errors'])
            if n % 25 == 0 or n == len(jobs):
                print(n, 'processed', errors, 'errors', round(time.monotonic() - start, 1), flush=True)
        require(errors == 0, 'retrieval errors in predictions')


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
