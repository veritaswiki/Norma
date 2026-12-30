import argparse
import collections
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import tempfile

if __package__:
    from .retrieval import V2Index, bm25, index, invoke, use_v2
    from .scoring import digest, require
else:
    from retrieval import V2Index, bm25, index, invoke, use_v2
    from scoring import digest, require

CR_HASH = '24d5c3f09ce0ce15625cb9f8a98f44f0d864ca6c94d7b4ad04eb697ca3a5ff45'


def extract(source, out):
    import duckdb
    with source.open('rb') as fh:
        require(hashlib.file_digest(fh, 'sha256').hexdigest() == CR_HASH, 'unregistered conflict data')
    conn = duckdb.connect(config={'threads': 1, 'autoinstall_known_extensions': False})
    items = conn.execute('select context, questions, answers, metadata.source from read_parquet(?)',
                         [str(source)]).fetchall()
    conn.close()
    require(len(items) == 8, 'incomplete conflict data')
    out.mkdir(mode=0o700)
    labels = []
    for n, (text, questions, answers, name) in enumerate(items):
        require(len(questions) == len(answers) == 100, 'incomplete question set')
        lines = [line.strip() for line in text.splitlines() if line.strip()]
        targets = []
        for values in answers:
            require(len(values) == 1 and values[0], 'ambiguous answer')
            phrase = re.compile(r'(?<!\w)' + re.escape(values[0]) + r'(?!\w)', re.I)
            targets.append([j for j, line in enumerate(lines) if phrase.search(line)])
        labels.append({'name': name, 'targets': targets, 'questions': digest(questions),
                       'n': len(lines), 'context': digest(lines)})
        (out / f'input{n}').write_text(json.dumps([lines, questions]))
    (out / 'labels').write_text(json.dumps(labels))


def predict(job):
    binary, source, n = job
    lines, questions = json.loads((source / f'input{n}').read_bytes())
    records = [('s' + digest(['row', i])[:10], '', [('user', line)]) for i, line in enumerate(lines)]
    ids = {sid: i for i, (sid, _, _) in enumerate(records)}
    require(len(ids) == len(lines), 'duplicate entity')
    db = sqlite3.connect(':memory:')
    db.execute('CREATE VIRTUAL TABLE docs USING fts5(body)')
    db.executemany('INSERT INTO docs VALUES (?)', [(line,) for line in lines])
    rows = []
    with tempfile.TemporaryDirectory() as home:
        v2 = V2Index(binary, home, records) if use_v2(binary, home) else None
        if v2 is None:
            for start in range(0, len(records), 512):
                index(binary, home, records[start:start + 512])
        for query in questions:
            if v2 is not None:
                sources, _, _ = v2.project(query, 512, 10)
            else:
                hits = invoke(binary, home, 'recall', '--query', query, '--space', 'bench', '--limit', '10', '--json')['hits']
                sources = []
                for hit in hits:
                    subject = hit['atom']['kind'].get('state', {}).get('subject', '').split(':')
                    if len(subject) == 3 and subject[0] == 'session' and subject[1] in ids:
                        sources.append(ids[subject[1]])
            rows.append({'candidate': sources, 'fts': bm25(db, query), 'recent': list(range(len(lines)))[-10:][::-1]})
    db.close()
    return n, digest(lines), digest(questions), rows


def run(binary, source, out, workers):
    out.mkdir(mode=0o700)
    with concurrent.futures.ProcessPoolExecutor(max_workers=workers) as pool:
        jobs = [(str(binary.resolve()), source, n) for n in range(8)]
        for n, ch, qh, rows in pool.map(predict, jobs):
            (out / f'pred{n}').write_text(json.dumps([ch, qh, rows]))
            print('processed context', n + 1, flush=True)
    labels = json.loads((source / 'labels').read_bytes())
    totals = {}
    for i, label in enumerate(labels):
        ch, qh, rows = json.loads((out / f'pred{i}').read_bytes())
        require(label['context'] == ch and label['questions'] == qh, 'input mismatch')
        result = collections.Counter()
        result['lines'] = label['n']
        result['questions'] = len(rows)
        result['target_absent'] = sum(not x for x in label['targets'])
        result['multiple_occurrences'] = sum(len(x) > 1 for x in label['targets'])
        for pred, gold in zip(rows, label['targets'], strict=True):
            for arm in ('candidate', 'fts', 'recent'):
                for k in (5, 10):
                    result[f'{arm}_{k}'] += int(bool(set(pred[arm][:k]) & set(gold)))
        totals[label['name']] = dict(result)
    (out / 'result.json').write_text(json.dumps(totals))
    print('answer-bearing line retrieval only', sum(r['questions'] for r in totals.values()))


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    ap.add_argument('binary', type=Path)
    ap.add_argument('parquet', type=Path)
    ap.add_argument('output', type=Path)
    ap.add_argument('--workers', type=int, default=3)
    options = ap.parse_args()
    inputs = options.output / 'inputs'
    options.output.mkdir(mode=0o700)
    extract(options.parquet, inputs)
    run(options.binary, inputs, options.output / 'predictions', options.workers)
