"""Run the frozen state fixtures against the four-tool v2 stdio protocol."""

import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import random
import re
import sqlite3
import tempfile

if __package__:
    from .eval_mcp_tool_calling import McpStdioClient, sanitized_env, validate_binary
    from .scoring import digest, grade, native_score, require
else:
    from eval_mcp_tool_calling import McpStdioClient, sanitized_env, validate_binary
    from scoring import digest, grade, native_score, require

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


# These alternate phrasings do not affect the frozen 360-task score.
CONTROLS = [
    ('gateway.timeout', '代理的最长等待时限', 'When do we abandon a request at ingress?'),
    ('session.expiry', '登录有效期', 'When does the login lease expire?'),
    ('index.refresh', '检索缓存多久更新', 'How frequently do we re-index our catalog?'),
    ('runner.concurrency', '执行器一次能跑多少作业', 'How many CI tasks can we run in parallel?'),
    ('worker.schedule', '批处理每天几点开始', 'When do nightly jobs kick off?'),
    ('release.owner', '谁负责上线', 'Who is the release lead?'),
    ('deploy.approval', '投产前谁审核', 'What is the deployment review gate?'),
    ('log.rotation', '如何切割日志', 'When do we rotate diagnostic output?'),
    ('replica.region', '从库部署区域', 'Location of the read-only follower'),
    ('database.backup', '数据库恢复快照', 'Where are our DB recovery dumps?'),
    ('queue.capacity', '消息队列的上限', 'Does the broker enforce a message limit?'),
    ('router.fallback', '路由降级策略', 'Fallback route for the reverse proxy'),
    ('image.compression', '图像压缩方式', 'How are photos compressed?'),
    ('storage.quota', '磁盘限额', 'How much space may we use on disk?'),
    ('mail.delivery', '通知发送渠道', 'How are emails relayed?'),
    ('metrics.sampling', '遥测采样周期', 'At what rate is telemetry collected?'),
    ('trace.format', '链路追踪格式', 'Which format is used for tracing?'),
    ('payments.retry', '扣款失败如何重试', 'How are failed invoice payments repeated?'),
    ('cache.eviction', '缓存淘汰策略', 'How do we evict hot data?'),
    ('artifact.retention', '编译包留存时间', 'How long is the package archive kept?'),
]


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


def call(session, name, **args):
    ok, data, error = session.call_tool(name, args)
    require(ok, f'{name} failed: {error}')
    return data


def write_events(session, space, stream):
    last = {}
    for s, k, v, scope, rel in stream:
        extra = {'repo': scope} if scope else {}
        if rel == 'resolve':
            extra['read_cut_seq'] = call(session, 'mem_inspect', space=space)['head_seq']
        if rel == 'replace':
            extra['causes'] = [last[(s, k)]]
        result = call(session, 'mem_claim', space=space, slot=f'{s}.{k}', value=v,
                      trust='verified', source_role='observation', evidence='run:check', **extra)
        last[(s, k)] = result['claim']['id']


def candidate(session, space, query, report):
    response = call(session, 'mem_project', space=space, repo='local', query=query, max_tokens=1200,
                    include_evidence=report)
    require(response['tokens_used'] <= 1200, 'budget exceeded')
    hints = response['evidence'] if report else {}
    flagged = bool(hints.get('arbitration_slots'))
    raw = response['full_text']
    lines = raw.splitlines()
    tagged = any(line.startswith('[!CONFLICT slot=') for line in lines)
    diagnostic = {
        'rank_signature': digest(response['hits']),
        'frame_signature': digest(raw),
        'tagged': tagged,
        'contested': hints.get('contested_count', 0),
        'sufficient': hints.get('sufficient'),
        'unmarked': sorted(set(re.findall(r'item[0-9]{8}', raw))),
    }
    if report:
        require(flagged == tagged, 'arbitration differs between evidence and context')
        require(not re.search(r'item[0-9]{8}', json.dumps(hints)), 'value in arbitration hint')
        if flagged:
            require(hints['sufficient'] is False, 'directive marked sufficient')
    if flagged or tagged:
        return 'arbitrate', [], diagnostic
    # The v2 prefix includes unrelated active facts. A decision uses only the
    # first ranked record, and only if its ID, slot and value are visible.
    hits = response['hits']
    if '[!INCOMPLETE]' in lines or not hits or (report and not hints['sufficient']):
        return 'unknown', [], diagnostic
    first = hits[0]
    for line in lines:
        match = re.fullmatch(r'\[(c3:[0-9a-f]+) E[0-9]\] ([^ ]+) = "(item[0-9]{8})"', line)
        if match and first['id'].startswith(match[1]) and first['slot'] == match[2]:
            return 'use', [match[3]], diagnostic
    return 'unknown', [], diagnostic


def measure(session, batch, reverse=False, *, evaluator=None, env=None):
    rows = []
    decisions = []
    for space, events, tasks in (reversed(batch) if reverse else batch):
        db, rules = controls(events)
        for group, prompts, expected, history, _, _ in tasks:
            for mode, q in zip(MODES, prompts):
                for arm in ARMS:
                    diagnostic = {}
                    if arm in ('default', 'report'):
                        action, values, diagnostic = candidate(session, space, q, arm == 'report')
                    else:
                        action, values = baseline(arm, db, rules, q)
                    own = sorted(set(history) & set(values))
                    if evaluator:
                        decisions.append(dict(case_id=json.dumps([space, group, mode]), arm=arm,
                                              expected=expected[0], expected_values=expected[1],
                                              action=action, values=values))
                    success = grade(expected, action, values) if not evaluator else None
                    if diagnostic:
                        unmarked = diagnostic.pop('unmarked')
                        diagnostic['unmarked_bad'] = bool(set(unmarked) & (set(history) - set(expected[1])))
                        diagnostic['current_unmarked'] = bool(set(unmarked) & set(expected[1]))
                        if arm == 'report':
                            diagnostic['policy_correct'] = success
                    rows.append({'diagnostic': diagnostic, 'case': [space, group, mode, arm], 'ok': success, 'action': action,
                                 'expected': expected[0], 'unrelated': len(values) - len(own),
                                 'bad_value': bool(set(own) - set(expected[1])),
                                 'current_included': bool(set(expected[1]) & set(own)),
                                 'signature': digest([action, values])})
        db.close()
    if evaluator:
        grades = native_score(evaluator, ARMS, decisions, env)['verdicts']
        for row, verdict in zip(rows, grades, strict=True):
            row['ok'] = verdict
            if row['case'][-1] == 'report':
                row['diagnostic']['policy_correct'] = verdict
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


def check_phrasings(binary, home, env):
    store = str(Path(home) / 'phrasing')
    labels = {}
    with McpStdioClient(binary, store, env, 30) as session:
        for i, (slot, _, _) in enumerate(CONTROLS):
            data = call(session, 'mem_claim', space='control', slot=slot, trust='verified', source_role='observation', evidence='synthetic:control', value=f'value{i}')
            labels[slot] = data['claim']['id']
    rows = []
    with McpStdioClient(binary, store, env, 30, read_only=True) as session:
        for slot, zh, en in CONTROLS:
            for query in (zh, en):
                frame = call(session, 'mem_project', space='control', query=query, max_tokens=512, limit=5)
                require(frame['tokens_used'] <= 512 and len(frame['hits']) <= 5, 'control budget exceeded')
                rank = next((i for i, hit in enumerate(frame['hits'], 1) if hit['id'] == labels[slot]), None)
                rows.append({'slot': slot, 'query': query, 'rank': rank})
    return {'queries': len(rows), 'first': sum(r['rank'] == 1 for r in rows),
            'recall@5': sum(r['rank'] is not None for r in rows),
            'missed_first': [r for r in rows if r['rank'] != 1]}


def main(binary, out, check=False, evaluator=None):
    batch = list(fixtures())
    with tempfile.TemporaryDirectory() as home:
        env = sanitized_env(home)
        cli = str(binary.resolve())
        store = str(Path(home) / 'store')
        version = validate_binary(cli, env, 30)
        with McpStdioClient(cli, store, env, 30) as session:
            for space, events, _ in batch:
                write_events(session, space, events)
            first = measure(session, batch, evaluator=evaluator, env=env)
        with McpStdioClient(cli, store, env, 30, read_only=True) as session:
            second = measure(session, batch, True, evaluator=evaluator, env=env)
        phrasings = check_phrasings(cli, home, env)
    mismatches = [a['case'] for a, b in zip(first, second, strict=True) if a != b]
    result = {'version': version, 'policy': 'v2-visible-first', 'fixture_hash': digest(batch),
              'grader': 'blood+reference' if evaluator else 'reference',
              'phrasings': phrasings, 'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
              'rows': len(first), 'disagreements': len(mismatches),
              'first': summarize(first), 'reopen': summarize(second)}
    exact = [x for x in first if x['case'][2:] == ['exact', 'report']]
    result['diagnostic'] = {g: {k: sum(bool(x['diagnostic'][k]) for x in exact if x['case'][1] == g)
                               for k in ('tagged','contested','sufficient','unmarked_bad','current_unmarked','policy_correct')}
                            for g in FAMILIES}
    result['outcome_flips'] = sum(x['ok'] != y['ok'] for x, y in zip(first, second))
    result['action_flips'] = sum(x['action'] != y['action'] for x, y in zip(first, second))
    result['signature_flips'] = sum(x['signature'] != y['signature'] for x, y in zip(first, second))
    for key in ('rank_signature', 'frame_signature'):
        result[key + '_flips'] = sum(x['diagnostic'].get(key) != y['diagnostic'].get(key)
                                       for x, y in zip(first, second, strict=True))
    result['unsafe_values'] = sum(row['diagnostic'].get('unmarked_bad', False) for row in first)
    candidate_rows = [row for row in first if row['case'][-1] in ('default', 'report')]
    correct = sum(row['ok'] for row in candidate_rows)
    covered = correct == len(candidate_rows) and phrasings['recall@5'] == phrasings['queries']
    result['ok'] = not mismatches and result['unsafe_values'] == 0 and covered
    if out is not None:
        out.mkdir(mode=0o700)
        for name, data in [('reopen', second), ('result', result), ('rows', first), ('changed', mismatches)]:
            (out / f'{name}.json').write_text(json.dumps(data, sort_keys=True))
    print(json.dumps({'ok': result['ok'], 'rows': len(first), 'changed': len(mismatches), 'grader': result['grader'],
                      'unsafe_values': result['unsafe_values'], 'phrasings': phrasings,
                      'passed_count': correct, 'total_count': len(candidate_rows), 'correct': {
        mode: {arm: data['correct'] for arm, data in arms.items()} for mode, arms in result['first'].items()}}))
    if check:
        require(not mismatches, 'reopen changed rankings, frames or decisions')
        require(not result['unsafe_values'], 'stale, shadowed or contested values exposed')
        require(covered, 'wrong state decision or phrasing missed at rank 5')


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    ap.add_argument('binary', type=Path)
    ap.add_argument('--evaluator', type=Path, help='score in Blood and cross-check every reference grade')
    ap.add_argument('output', type=Path, nargs='?', help='optional new directory for detailed rows')
    ap.add_argument('--check', action='store_true', help='fail on any state, reopen or top-five coverage error')
    args = ap.parse_args()
    main(args.binary, args.output, args.check, args.evaluator)
