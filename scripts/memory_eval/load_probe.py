import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import os
from pathlib import Path
import queue
import random
import runpy
import subprocess
import tempfile
import threading
import time

from scoring import require


RATES = (50, 200, 500)
WRITES = {'A': 50, 'B': 5, 'C': 0}
WORKER_COUNT = 4


class StdioMcpWorker:
    def __init__(self, binary, store_dir, env, cwd):
        self._proc = subprocess.Popen(
            [binary, '--data-dir', store_dir, 'mcp'],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=env,
            cwd=cwd,
            text=True,
            encoding='utf-8',
            bufsize=1,
        )
        self.pid = self._proc.pid
        self._lock = threading.Lock()
        self._lines = queue.Queue()
        self._next_id = 0
        try:
            threading.Thread(target=self._reader, daemon=True).start()
            res = self._call_raw(
                'initialize',
                {
                    'protocolVersion': '2025-03-26',
                    'capabilities': {},
                    'clientInfo': {'name': 'norma-load-probe', 'version': '2.0.0'},
                },
                timeout=10.0,
            )
            require('protocolVersion' in res, 'mcp_init')
        except Exception:
            self.close()
            raise

    def _reader(self):
        assert self._proc.stdout is not None
        try:
            for line in self._proc.stdout:
                self._lines.put(line)
        except Exception:
            pass
        finally:
            self._lines.put(None)

    def _call_raw(self, method, params, timeout=2.0):
        with self._lock:
            require(self._proc.poll() is None and self._proc.stdin is not None, 'worker_dead')
            self._next_id += 1
            req_id = self._next_id
            body = {'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}
            self._proc.stdin.write(json.dumps(body, ensure_ascii=False) + '\n')
            self._proc.stdin.flush()
            try:
                line = self._lines.get(timeout=timeout)
            except queue.Empty as exc:
                raise TimeoutError('mcp_timeout') from exc
            require(line is not None, 'mcp_eof')
            data = json.loads(line)
            require(data.get('id') == req_id and not data.get('error'), 'rpc')
            return data['result']

    def call_tool(self, name, arguments, timeout=2.0):
        res = self._call_raw('tools/call', {'name': name, 'arguments': arguments}, timeout=timeout)
        require(not res.get('isError'), 'tool_error')
        return json.loads(res['content'][0]['text'])

    def close(self):
        if self._proc.stdin is not None:
            try:
                self._proc.stdin.close()
            except OSError:
                pass
        try:
            self._proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self._proc.terminate()
            try:
                self._proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self._proc.kill()
                self._proc.wait(timeout=2)
        if self._proc.stdout is not None:
            try:
                self._proc.stdout.close()
            except OSError:
                pass


def rpc(workers, n, write, due):
    remaining = due - time.monotonic()
    if remaining > 0:
        time.sleep(remaining)
    start = time.monotonic()
    lag = start - due
    if lag > 1:
        return 'drop', write, lag, 0, lag
    worker = workers[n % len(workers)]
    name = 'mem_claim' if write else 'mem_project'
    if write:
        params = {
            'space': 'probe',
            'slot': f'stream.entry{n}',
            'kind': 'fact',
            'value': 'ready',
            'trust': 'verified',
            'evidence': 'run:local',
        }
    else:
        params = {
            'space': 'probe',
            'query': f'service{n % 100} location',
            'max_tokens': 512,
        }
    verdict = 'ok'
    try:
        result = worker.call_tool(name, params, timeout=2.0)
        require(('claim' if write else 'full_text') in result, 'payload')
    except Exception as error:
        verdict = type(error).__name__
    end = time.monotonic()
    return verdict, write, lag, end - start, end - due


def distributions(rows):
    data = {
        'n': len(rows),
        'ok': sum(r[0] == 'ok' for r in rows),
        'drops': sum(r[0] == 'drop' for r in rows),
        'timeouts': sum(r[0] == 'TimeoutError' for r in rows),
    }
    for col, key in [(2, 'queue'), (3, 'roundtrip'), (4, 'scheduled')]:
        samples = sorted(1000 * r[col] for r in rows if r[0] == 'ok')
        data[key] = {
            str(p): round(samples[math.ceil(len(samples) * p / 100) - 1], 4)
            for p, minimum in [(50, 1), (95, 100), (99, 200), (99.9, 10000)]
            if len(samples) >= minimum
        }
    return data


def snapshot(pids):
    total_cpu = 0.0
    total_hwm = 0
    ticks = os.sysconf('SC_CLK_TCK')
    for pid in pids:
        stat = Path(f'/proc/{pid}/stat').read_text().split()
        total_cpu += (int(stat[13]) + int(stat[14])) / ticks
        hwm = next(
            int(line.split()[1])
            for line in Path(f'/proc/{pid}/status').read_text().splitlines()
            if line.startswith('VmHWM:')
        )
        total_hwm += hwm
    return total_cpu, total_hwm


def one(binary, env, home, mode, rate, repeat, seconds, worker_count=WORKER_COUNT):
    store_dir = os.path.join(str(home), 'store')
    workers = []
    try:
        for _ in range(worker_count):
            workers.append(StdioMcpWorker(binary, store_dir, env, str(home)))
        pids = [w.pid for w in workers]
        for i in range(min(100, max(8, rate))):
            require(rpc(workers, i, False, time.monotonic())[0] == 'ok', 'warmup failed')
        n = rate * seconds
        count = round(n * WRITES[mode] / 100)
        order = [True] * count + [False] * (n - count)
        random.Random(10813 + repeat).shuffle(order)
        with ThreadPoolExecutor(max_workers=max(4, worker_count * 2)) as pool:
            pending = []
            cpu, _ = snapshot(pids)
            begin = time.monotonic() + 0.05
            for i, write in enumerate(order):
                due = begin + i / rate
                pending.append(pool.submit(rpc, workers, 1000 + i, write, due))
            rows = [x.result() for x in pending]
            elapsed = max(seconds, time.monotonic() - begin)
            post, rss = snapshot(pids)
        result = distributions(rows)
        result.update(
            mode=mode,
            rate=rate,
            repeat=repeat,
            achieved=result['ok'] / elapsed,
            cpu_cores=(post - cpu) / elapsed,
            process_peak_kib=rss,
            writes=distributions([r for r in rows if r[1]]),
            reads=distributions([r for r in rows if not r[1]]),
        )
        return result
    finally:
        for w in workers:
            w.close()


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
                    store_dir = api['make_data_dir'](home, 'store')
                    with api['McpSession'](binary, store_dir, env, home, 30) as session:
                        for i in range(100):
                            api['mem_claim'](session, 'probe', f'service{i}', 'location', f'zone{i}')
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
