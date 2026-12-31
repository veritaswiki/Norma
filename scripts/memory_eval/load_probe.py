"""Drive a fixed-rate workload across isolated stdio clients sharing a v2 store on Linux."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import math
import os
from pathlib import Path
import queue
import random
import subprocess
import tempfile
import threading
import time

if __package__:
    from .eval_mcp_tool_calling import EvalError, McpStdioClient, sanitized_env, validate_binary
    from .scoring import require
else:
    from eval_mcp_tool_calling import EvalError, McpStdioClient, sanitized_env, validate_binary
    from scoring import require


RATES = (50, 200, 500)
WRITES = {'A': 50, 'B': 5, 'C': 0}
LOCAL = threading.local()


def assign_client(available):
    # One request and response at a time per NDJSON stream.
    LOCAL.client = available.get_nowait()


def call(client, name, **args):
    ok, data, _ = client.call_tool(name, {'space': 'probe', **args})
    require(ok, 'tool error')
    return data


def read_service(client, n):
    slot = f'service{n % 100}.location'
    frame = call(client, 'mem_project', query=slot, max_tokens=512)
    require(frame['hits'] and frame['hits'][0]['slot'] == slot, 'wrong first hit')
    require(f'] {slot} = "zone{n % 100}"' in frame['full_text'], 'value missing')


def rpc(n, write, due):
    remaining = due - time.monotonic()
    if remaining > 0:
        time.sleep(remaining)
    start = time.monotonic()
    lag = start - due
    if lag > 1:
        return 'drop', write, lag, 0, lag
    verdict = 'ok'
    try:
        if write:
            slot = f'stream.entry{n}'
            result = call(LOCAL.client, 'mem_claim', slot=slot, value='ready', trust='verified', source_role='observation', evidence='test:load')
            require(result['claim']['slot'] == slot, 'write mismatch')
        else:
            read_service(LOCAL.client, n)
    except EvalError as error:
        verdict = error.code
    except (KeyError, TypeError, ValueError) as error:
        verdict = type(error).__name__
    end = time.monotonic()
    return verdict, write, lag, end - start, end - due


def distributions(rows):
    data = {'n': len(rows), 'ok': sum(r[0] == 'ok' for r in rows), 'drops': sum(r[0] == 'drop' for r in rows),
            'timeouts': sum(r[0] == 'mcp_timeout' for r in rows)}
    for col, key in [(2, 'queue'), (3, 'roundtrip'), (4, 'scheduled')]:
        samples = sorted(1000 * r[col] for r in rows if r[0] == 'ok')
        data[key] = {str(p): round(samples[math.ceil(len(samples) * p / 100) - 1], 4)
                     for p, minimum in [(50, 1), (95, 100), (99, 200), (99.9, 10000)] if len(samples) >= minimum}
    return data


def snapshot(pid):
    stat = Path(f'/proc/{pid}/stat').read_text().split()
    usage = (int(stat[13]) + int(stat[14])) / os.sysconf('SC_CLK_TCK')
    hwm = next(int(line.split()[1]) for line in Path(f'/proc/{pid}/status').read_text().splitlines()
               if line.startswith('VmHWM:'))
    return usage, hwm


def one(binary, env, home, mode, rate, repeat, seconds, clients):
    store = str(Path(home) / 'store')
    with McpStdioClient(binary, store, env, 10) as seed:
        for i in range(100):
            call(seed, 'mem_claim', slot=f'service{i}.location', value=f'zone{i}', trust='verified', source_role='observation', evidence='test:seed')
    with ExitStack() as stack:
        available = queue.SimpleQueue()
        sessions = []
        for _ in range(clients):
            client = stack.enter_context(McpStdioClient(binary, store, env, 5, read_only=WRITES[mode] == 0))
            for i in range(100):
                read_service(client, i)
            sessions.append(client)
            available.put(client)
        n = rate * seconds
        count = round(n * WRITES[mode] / 100)
        order = [True] * count + [False] * (n - count)
        random.Random(10813 + repeat).shuffle(order)
        with ThreadPoolExecutor(max_workers=clients, initializer=assign_client, initargs=(available,)) as pool:
            cpu = sum(snapshot(c.proc.pid)[0] for c in sessions)
            begin = time.monotonic() + 0.1
            pending = [pool.submit(rpc, i, write, begin + i / rate) for i, write in enumerate(order)]
            rows = [x.result() for x in pending]
            elapsed = max(seconds, time.monotonic() - begin)
            post = [snapshot(c.proc.pid) for c in sessions]
        result = distributions(rows)
        heads = [call(c, 'mem_inspect')['head_seq'] for c in sessions]
        result.update(protocol='v2-stdio', clients=clients, mode=mode, rate=rate, repeat=repeat,
                      achieved=result['ok'] / elapsed, cpu_cores=(sum(x[0] for x in post) - cpu) / elapsed,
                      client_peaks_kib=[x[1] for x in post], heads=heads, expected_head=100 + count,
                      errors=dict(Counter(r[0] for r in rows if r[0] != 'ok')),
                      writes=distributions([r for r in rows if r[1]]), reads=distributions([r for r in rows if not r[1]]))
    # Reopen and verify each written slot. A matching count alone could mask
    # a dropped write offset by a duplicate.
    with McpStdioClient(binary, store, env, 10, read_only=True) as reader:
        status = call(reader, 'mem_inspect')
        result['reopened_head'] = status['head_seq']
    exported = subprocess.check_output([binary, '--data-dir', store, 'admin', 'export',
                                        '--space', 'probe', '--out', '-'], env=env, timeout=30)
    claims = [json.loads(line) for line in exported.splitlines()]
    actual = {c['slot']: c['payload']['fact']['value'] for c in claims}
    expected = {f'service{i}.location': f'zone{i}' for i in range(100)}
    expected.update({f'stream.entry{i}': 'ready' for i, write in enumerate(order) if write})
    result['consistent'] = (status['total_claims'] == status['head_seq'] == len(claims) == len(expected)
                            and all(x == status['head_seq'] for x in heads) and actual == expected)
    return result


def main(binary, output, rounds, seconds, clients):
    binary = str(binary.resolve())
    with tempfile.TemporaryDirectory() as home:
        require(validate_binary(binary, sanitized_env(home), 10).startswith('norma 2.'), 'requires Norma v2')
    failures = 0
    with output.open('x') as file:
        for r in range(rounds):
            pairs = [(m, rate) for m in WRITES for rate in RATES]
            random.Random(77 + r).shuffle(pairs)
            for mode, rate in pairs:
                with tempfile.TemporaryDirectory() as home:
                    row = one(binary, sanitized_env(home), home, mode, rate, r, seconds, clients)
                    print(json.dumps(row), file=file, flush=True)
                    failures += row['n'] != row['ok'] or not row['consistent']
                    print(mode, rate, r, row['ok'], row['n'], row['scheduled'].get('99'), row['consistent'], flush=True)
    require(failures == 0, 'failed or inconsistent workload, inspect the output')


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    ap.add_argument('binary', type=Path)
    ap.add_argument('output', type=Path)
    ap.add_argument('--clients', type=int, choices=range(1, 17), default=4)
    ap.add_argument('--rounds', type=int, choices=range(1, 6), default=5)
    ap.add_argument('--seconds', type=int, choices=range(1, 31), default=4)
    main(**vars(ap.parse_args()))
