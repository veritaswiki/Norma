import argparse
import collections
import json
import os
from pathlib import Path
import random
import re
import runpy
import sqlite3
import tempfile

from scoring import digest, grade, require

FIELDS = [
    ('artifact', 'retention', 'How long are build outputs kept?', '构建产物保留多久'),
    ('gateway', 'timeout', 'How long before the front door gives up?', '网关超时时间'),
    ('replica', 'region', 'Where is the standby copy located?', '副本区域'),
    ('database', 'backup', 'When is the data store copied for recovery?', '数据库备份'),
    ('runner', 'concurrency', 'How many jobs can execute simultaneously?', '运行器并发数'),
    ('cache', 'eviction', 'How do we discard old hot entries?', '缓存淘汰'),
    ('log', 'rotation', 'When are diagnostic files rolled over?', '日志轮转'),
    ('mail', 'delivery', 'Which channel sends outbound messages?', '邮件发送'),
    ('deploy', 'approval', 'Who signs off on production rollouts?', '部署审批'),
    ('payments', 'retry', 'How often do we repeat a failed charge?', '支付重试'),
    ('metrics', 'sampling', 'How often are measurements collected?', '指标采样'),
    ('session', 'expiry', 'When should a signed in user authenticate again?', '会话过期'),
    ('index', 'refresh', 'How often is the search catalogue rebuilt?', '索引刷新频率'),
    ('image', 'compression', 'Which algorithm reduces picture size?', '图像压缩算法'),
    ('queue', 'capacity', 'How many messages can wait in line?', '队列容量'),
    ('release', 'owner', 'Who is responsible for shipping updates?', '发布负责人'),
    ('storage', 'quota', 'What is the maximum disk allowance?', '存储配额'),
    ('router', 'fallback', 'What is the secondary path for traffic?', '路由备选路径'),
    ('worker', 'schedule', 'When does the background process start?', '后台进程调度计划'),
    ('trace', 'format', 'What representation is used for spans?', '追踪记录格式'),
]
FAMILIES = ('stable', 'replace', 'fork', 'resolved', 'missing', 'shadow')
MODES = ('exact', 'paraphrase', 'zh')
ARMS = ('rules', 'latest', 'causal', 'default', 'report')


def fixtures():
    rng = random.Random(10813)
    for i in range(20):
        stream, tasks = [], []
        for offset, group in enumerate(FAMILIES):
            s, k, en, zh = FIELDS[(i + 3 * offset) % len(FIELDS)]
            a, b, c = [f'item{v:08d}' for v in rng.sample(range(10000000, 99999999), 3)]
            levels = {'stable': [(a, '', 'new')], 'missing': [],
                      'replace': [(a, '', 'new'), (b, '', 'replace')],
                      'fork': [(a, '', 'new'), (b, '', 'new')],
                      'resolved': [(a, '', 'new'), (b, '', 'new'), (c, '', 'resolve')],
                      'shadow': [(a, '', 'new'), (b, '', 'new'), (c, 'local', 'new')]}
            stream.extend((s, k, val, scope, rel) for val, scope, rel in levels[group])
            correct = {'stable': a, 'replace': b, 'resolved': c, 'shadow': c}.get(group)
            action = 'use' if correct else ('arbitrate' if group == 'fork' else 'unknown')
            tasks.append((group, [f'{s} {k}', en, zh], (action, [correct] if correct else []),
                          [r[0] for r in levels[group]], s, k))
        remaining = [x for x in FIELDS if x[0] not in {t[4] for t in tasks}]
        for s, k, _, _ in remaining:
            stream.append((s, k, f'item{rng.randrange(10000000, 99999999)}', '', 'new'))
        require(len({ev[2] for ev in stream}) == len(stream), 'duplicate fixture value')
        yield 'team' + str(i), stream, tasks


def controls(events):
    db = sqlite3.connect(':memory:')
    db.execute('CREATE TABLE history(subject,slot,value,scope,relation)')
    db.executemany('INSERT INTO history VALUES (?,?,?,?,?)', events)
    for arm in ('latest', 'causal'):
        db.execute(f'CREATE VIRTUAL TABLE {arm} USING fts5(subject,slot,value UNINDEXED)')
    rules = []
    for s, k in db.execute('SELECT DISTINCT subject,slot FROM history'):
        history = db.execute('SELECT value,scope,relation FROM history WHERE subject=? AND slot=? '
                             'AND scope IN (?,?) ORDER BY length(scope) DESC,rowid DESC', (s, k, '', 'local')).fetchall()
        v, scope, rel = history[0]
        conflict = rel == 'new' and any(t[1] == scope for t in history[1:])
        db.execute('INSERT INTO latest VALUES (?,?,?)', (s, k, v))
        db.execute('INSERT INTO causal VALUES (?,?,?)', (s, k, 'arbitrate' if conflict else v))
        rules.append((s, k, v))
    return db, rules


def baseline(arm, db, rules, query):
    terms = set(re.findall(r'\w+', query.casefold()))
    if arm == 'rules':
        values = [v for s, k, v in rules if {s, k} <= terms]
    else:
        match = ' OR '.join('"' + t + '"' for t in sorted(terms))
        values = [v for v, in db.execute(f'SELECT value FROM {arm} WHERE {arm} MATCH ? '
                                          'ORDER BY rank,rowid LIMIT 5', (match,))]
    if 'arbitrate' in values:
        return 'arbitrate', []
    return ('use' if values else 'unknown'), values


def write_events(api, session, space, stream):
    del api
    last = {}
    for s, k, v, scope, rel in stream:
        args = {
            'space': space,
            'slot': f'{s}.{k}',
            'kind': 'fact',
            'value': v,
            'trust': 'verified',
            'evidence': 'run:check',
        }
        if scope:
            args['repo'] = scope
        if rel == 'resolve':
            args['read_cut_seq'] = session.call('mem_inspect', space=space)['head_seq']
        if rel == 'replace':
            args['causes'] = [last[(s, k)]]
        last[(s, k)] = session.call('mem_claim', **args)['claim']['id']


def _hit_fact_values(hits):
    vals = []
    for hit in hits:
        if not isinstance(hit, dict):
            continue
        score = int(hit.get('score_milli', 0))
        chans = set(hit.get('channels') or [])
        # Reject weak accidental single-concept/trigram bystander hits when the queried slot is absent.
        if not ({'exact', 'slot', 'surface', 'fuzzy'} & chans) and score < 5000:
            continue
        payload = hit.get('claim', {}).get('payload', {})
        fact = payload.get('fact') if isinstance(payload, dict) else None
        if isinstance(fact, dict) and isinstance(fact.get('value'), str):
            vals.extend(re.findall(r'item[0-9]{8}', fact['value']))
    return sorted(set(vals))


def candidate(session, space, query, report):
    response = session.call(
        'mem_project',
        space=space,
        repo='local',
        query=query,
        limit=1,
        max_tokens=1200,
        verbose=True,
        include_evidence=report,
    )
    hints = response.get('evidence') or {}
    arb_slots = hints.get('arbitration_slots') or []
    flagged = bool(arb_slots)
    raw = response['full_text']
    lines = raw.splitlines()
    tagged = any(line.startswith('[!CONFLICT slot=') for line in lines) or bool(response.get('conflicts'))
    incomplete = '[!INCOMPLETE]' in lines
    hit_values = _hit_fact_values(response.get('hits') or [])
    diagnostic = {
        'tagged': tagged,
        'contested': hints.get('contested_count', 0),
        'sufficient': hints.get('sufficient') if report else None,
        'unmarked': hit_values,
    }
    if report and (tagged or incomplete):
        require(hints.get('sufficient') is False, 'directive marked sufficient')
    if flagged:
        require(hints.get('sufficient') is False, 'inconsistent arbitration')
        require(not re.search(r'item[0-9]{8}', json.dumps(hints)), 'value in arbitration hint')
    if incomplete:
        return 'unknown', [], diagnostic
    if flagged or tagged:
        return 'arbitrate', [], diagnostic
    values = diagnostic['unmarked']
    return ('use' if values else 'unknown'), values, diagnostic


def measure(api, session, batch, reverse=False):
    rows = []
    for space, events, tasks in (reversed(batch) if reverse else batch):
        db, rules = controls(events)
        for group, prompts, expected, history, s, k in tasks:
            for mode, q in zip(MODES, prompts):
                for arm in ARMS:
                    diagnostic = {}
                    if arm in ('default', 'report'):
                        action, values, diagnostic = candidate(session, space, q, arm == 'report')
                    else:
                        action, values = baseline(arm, db, rules, q)
                    own = sorted(set(history) & set(values))
                    success = grade(expected, action, values)
                    if diagnostic:
                        unmarked = diagnostic.pop('unmarked')
                        diagnostic['unmarked_bad'] = bool(set(unmarked) & (set(history) - set(expected[1])))
                        diagnostic['current_unmarked'] = bool(set(unmarked) & set(expected[1]))
                        if arm == 'report':
                            decide, selected = action, unmarked
                            if action == 'arbitrate':
                                selected = []
                            elif not diagnostic['sufficient'] or not unmarked:
                                decide, selected = 'unknown', []
                            diagnostic['policy_correct'] = grade(expected, decide, selected)
                    rows.append({'diagnostic': diagnostic, 'case': [space, group, mode, arm], 'ok': success, 'action': action,
                                 'expected': expected[0], 'unrelated': len(values) - len(own),
                                 'bad_value': bool(set(own) - set(expected[1])),
                                 'current_included': bool(set(expected[1]) & set(own)),
                                 'signature': digest([action, values])})
        db.close()
    return sorted(rows, key=lambda r: r['case'])


def summarize(rows):
    out = {}
    for mode in MODES:
        out[mode] = {}
        for arm in ARMS:
            chosen = [r for r in rows if r['case'][2:] == [mode, arm]]
            require(len(chosen) == 120, 'missing data')
            out[mode][arm] = {
                'correct': sum(x['ok'] for x in chosen),
                'bad_value': sum(x['bad_value'] for x in chosen),
                'unrelated': sum(x['unrelated'] > 0 for x in chosen),
                'current_included': sum(x['current_included'] for x in chosen),
                'by_family': {g: sum(x['ok'] for x in chosen if x['case'][1] == g) for g in FAMILIES},
                'confusion': dict(collections.Counter(x['expected'] + ':' + x['action'] for x in chosen)),
            }
    return out


def main(binary, out):
    api = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'verify-memory-value.py'))
    batch = list(fixtures())
    with tempfile.TemporaryDirectory() as home:
        env = api['sanitized_env'](home)
        cli = str(binary.resolve())
        store = api['make_data_dir'](home, 'store')
        api['validate_binary'](cli, env, home, 30)
        with api['McpSession'](cli, store, env, home, 30) as session:
            for space, events, _ in batch:
                write_events(api, session, space, events)
            first = measure(api, session, batch)
        with api['McpSession'](cli, store, env, home, 30) as session:
            second = measure(api, session, batch, True)
    mismatches = [a['case'] for a, b in zip(first, second, strict=True) if a != b]
    result = {'fixture_hash': digest(batch), 'rows': len(first), 'disagreements': len(mismatches),
              'first': summarize(first), 'reopen': summarize(second)}
    out.mkdir(mode=0o700)
    exact = [x for x in first if x['case'][2:] == ['exact', 'report']]
    result['diagnostic'] = {g: {k: sum(bool(x['diagnostic'][k]) for x in exact if x['case'][1] == g)
                               for k in ('tagged','contested','sufficient','unmarked_bad','current_unmarked','policy_correct')}
                            for g in FAMILIES}
    result['outcome_flips'] = sum(x['ok'] != y['ok'] for x, y in zip(first, second))
    result['action_flips'] = sum(x['action'] != y['action'] for x, y in zip(first, second))
    result['signature_flips'] = sum(x['signature'] != y['signature'] for x, y in zip(first, second))
    (out / 'reopen.json').write_text(json.dumps(second))
    (out / 'result.json').write_text(json.dumps(result, sort_keys=True))
    (out / 'rows.json').write_text(json.dumps(first))
    (out / 'changed.json').write_text(json.dumps(mismatches))
    print(json.dumps({'rows': len(first), 'changed': len(mismatches), 'correct': {
        mode: {arm: data['correct'] for arm, data in arms.items()} for mode, arms in result['first'].items()}}))
    require(not mismatches, 'reopen changed outcomes')


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    ap.add_argument('binary', type=Path)
    ap.add_argument('output', type=Path)
    args = ap.parse_args()
    main(args.binary, args.output)
