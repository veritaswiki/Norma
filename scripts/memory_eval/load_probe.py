import argparse
from concurrent.futures import ThreadPoolExecutor
import http.client
import json
import math
import os
from pathlib import Path
import random
import runpy
import socket
import subprocess
import tempfile
import time

from scoring import require


HOST = '127.0.0.1'
RATES = (50, 200, 500)
WRITES = {'A': 50, 'B': 5, 'C': 0}


def rpc(port, n, write, due):
    remaining = due - time.monotonic()
    if remaining > 0:
        time.sleep(remaining)
    start = time.monotonic()
    lag = start - due
    if lag > 1:
        return 'drop', write, lag, 0, lag
    conn = http.client.HTTPConnection(HOST, port, timeout=2)
    name = 'mem_assert' if write else 'mem_compile'
    params = {'space_id': 'probe'}
    if write:
        params.update(kind='state', subject='stream', slot='entry' + str(n), value='ready',
                      witness_kind='tool_receipt', evidence_ref='run:local')
    else:
        params.update(query='service' + str(n % 100) + ' location', max_tokens=512)
    body = {'jsonrpc': '2.0', 'id': n, 'method': 'tools/call', 'params': {'name': name, 'arguments': params}}
    verdict = 'ok'
    try:
        conn.request('POST', '/mcp', json.dumps(body), {'Content-Type': 'application/json'})
        reply = conn.getresponse()
        require(reply.status == 200, 'http_status')
        data = json.loads(reply.read())
        require(data.get('id') == n and not data.get('error') and not data['result'].get('isError'), 'rpc')
        result = json.loads(data['result']['content'][0]['text'])
        require(('atom' if write else 'full_text') in result, 'payload')
    except Exception as error:
        verdict = type(error).__name__
    finally:
        conn.close()
    end = time.monotonic()
    return verdict, write, lag, end - start, end - due


def distributions(rows):
    data = {'n': len(rows), 'ok': sum(r[0] == 'ok' for r in rows), 'drops': sum(r[0] == 'drop' for r in rows),
            'timeouts': sum(r[0] == 'TimeoutError' for r in rows)}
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


def one(binary, env, home, mode, rate, repeat, seconds):
    with socket.socket() as local:
        local.bind((HOST, 0))
        port = local.getsockname()[1]
    proc = subprocess.Popen([binary, '--data-dir', home + '/store', 'serve', '--bind', f'{HOST}:{port}'],
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                            env=env, cwd=home)
    try:
        for _ in range(100):
            require(proc.poll() is None, 'startup failed')
            if rpc(port, 1, False, time.monotonic())[0] == 'ok':
                break
            time.sleep(0.02)
        else:
            raise RuntimeError('not ready')
        for i in range(100):
            require(rpc(port, i, False, time.monotonic())[0] == 'ok', 'warmup failed')
        n = rate * seconds
        count = round(n * WRITES[mode] / 100)
        order = [True] * count + [False] * (n - count)
        random.Random(10813 + repeat).shuffle(order)
        with ThreadPoolExecutor(max_workers=16) as pool:
            pending = []
            cpu, _ = snapshot(proc.pid)
            begin = time.monotonic() + 0.1
            for i, write in enumerate(order):
                due = begin + i / rate
                pending.append(pool.submit(rpc, port, 1000 + i, write, due))
            rows = [x.result() for x in pending]
            elapsed = max(seconds, time.monotonic() - begin)
            post, rss = snapshot(proc.pid)
        result = distributions(rows)
        result.update(mode=mode, rate=rate, repeat=repeat, achieved=result['ok'] / elapsed,
                      cpu_cores=(post - cpu) / elapsed, process_peak_kib=rss,
                      writes=distributions([r for r in rows if r[1]]), reads=distributions([r for r in rows if not r[1]]))
        return result
    finally:
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=10)


def main(binary, output, rounds, seconds):
    api = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'verify-memory-value.py'))
    binary = str(binary.resolve())
    with output.open('x') as file:
        for r in range(rounds):
            pairs = [(m, rate) for m in WRITES for rate in RATES]
            random.Random(77 + r).shuffle(pairs)
            for mode, rate in pairs:
                with tempfile.TemporaryDirectory() as home:
                    env = api['sanitized_env'](home)
                    with api['McpSession'](binary, home + '/store', env, home, 30) as session:
                        for i in range(100):
                            api['mem_assert'](session, 'probe', f'service{i}', 'location', f'zone{i}')
                    row = one(binary, env, home, mode, rate, r, seconds)
                    print(json.dumps(row), file=file, flush=True)
                    print(mode, rate, r, row['ok'], row['n'], row['scheduled'].get('99'), flush=True)


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    ap.add_argument('binary', type=Path)
    ap.add_argument('output', type=Path)
    ap.add_argument('--rounds', type=int, choices=range(1, 6), default=5)
    ap.add_argument('--seconds', type=int, choices=range(1, 31), default=4)
    main(**vars(ap.parse_args()))
