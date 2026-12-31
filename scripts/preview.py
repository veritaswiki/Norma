"""Entry point of the Norma preview zipapp. Uses only the standard library."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import zipfile

PREVIEW_NAME = 'norma-preview-v2'


def demo(binary, store, step):
    def send(method, params, request_id=None):
        message = dict(jsonrpc='2.0', method=method, params=params)
        if request_id is not None:
            message['id'] = request_id
        print(json.dumps(message), file=server.stdin, flush=True)
        if request_id is None:
            return
        reply = json.loads(server.stdout.readline())
        if reply.get('id') != request_id or 'error' in reply or reply['result'].get('isError'):
            raise SystemExit(f'{method} failed: {reply}')
        return reply['result']

    def call(i, name, **args):
        result = send('tools/call', dict(name=name, arguments=dict(space='default', **args)), i)
        return json.loads(result['content'][0]['text'])

    def write(i, value, **args):
        print('mem_claim', value, *[f'{k}={v}' for k, v in args.items()])
        return call(i, 'mem_claim', kind='fact', slot='svc:api.port',
                    trust='verified', source_role='observation', evidence='demo:' + value, value=value, **args)

    def project_port(i):
        text = call(i, 'mem_project', query='svc:api port', max_tokens=256)['full_text']
        print('mem_project  |  svc:api port')
        for line in text.splitlines():
            if 'svc:api.port' in line:
                print(line)
        return text

    command = [binary, '--data-dir', store, 'mcp']
    for restart in (False, True):
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as server:
            send('initialize', dict(protocolVersion='2025-03-26', capabilities={},
                                    clientInfo=dict(name='norma-preview', version='2')), 1)
            send('notifications/initialized', {})
            tools = [t['name'] for t in send('tools/list', {}, 2)['tools']]
            if sorted(tools) != ['mem_claim', 'mem_deref', 'mem_inspect', 'mem_project']:
                raise SystemExit('Unexpected v2 MCP tool inventory')
            if restart:
                print('Restart  |  MCP tools/list:', ', '.join(tools))
            else:
                old = write(3, '8080')['claim']['id']
                print('claim_id:', old)
                if step:
                    input('Enter to replace > ')
                if old not in write(4, '9090', causes=[old])['superseded_ids']:
                    raise SystemExit('Replacement failed')
                text = project_port(5)
                if 'svc:api.port = "9090"' not in text or '"8080"' in text:
                    raise SystemExit('Unexpected replacement context')
                if step:
                    input('Enter for an independent report > ')
                if write(6, '7070')['conflict_id'] is None:
                    raise SystemExit('Missing conflict_id')
            text = project_port(7)
            if ('!CONFLICT' not in text or 'ARBITRATION_REQUIRED' not in text
                    or any(f'"{v}"' in text for v in ('8080', '9090', '7070'))):
                raise SystemExit('Missing conflict markers')
            if restart:
                status = call(8, 'mem_inspect', list_contested=True)
                tips = status['contested'][0]['tip_ids']
                merged = write(9, '9443', causes=tips)
                if len(tips) != 2 or sorted(merged['superseded_ids']) != sorted(tips):
                    raise SystemExit('Incomplete arbitration')
                history = call(10, 'mem_deref', ids=[merged['claim']['id']], include_provenance=True)
                if not set(tips).issubset(c['id'] for c in history['provenance']):
                    raise SystemExit('Missing causal parents')
                active = project_port(11)
                if 'svc:api.port = "9443"' not in active or '!CONFLICT' in active:
                    raise SystemExit('Unexpected context after arbitration')
        if server.returncode:
            raise SystemExit('MCP server exited abnormally')
        if not restart:
            raw = subprocess.check_output([binary, '--data-dir', store, 'project', '--space',
                                           'default', '--query', 'svc:api port', '--max-tokens',
                                           '256', '--reveal-contested', '--json'])
            line = next((s for s in json.loads(raw)['full_text'].splitlines() if '!CONFLICT' in s), '')
            if '!CONFLICT' not in line:
                raise SystemExit('Missing CLI conflict details')
            print('CLI  |  norma project')
            print(line)
            if step:
                input('Enter to restart > ')


def main():
    parser = argparse.ArgumentParser(description='Temporary Norma stdio MCP demo by default')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--step', action='store_true', help='pause between demo writes')
    mode.add_argument('--install', action='store_true', help='test, then install for this user')
    mode.add_argument('--uninstall', action='store_true', help='remove preview binaries only')
    mode.add_argument('--codex-add', action='store_true', help='register installed Norma in Codex')
    args = parser.parse_args()
    expected_system, expected_machine, expected_label = 'Linux', 'x86_64', 'Linux x86-64'
    with zipfile.ZipFile(sys.argv[0]) as archive:
        if 'target.json' in archive.namelist():
            meta = json.loads(archive.read('target.json').decode('utf-8'))
            expected_system = meta['system']
            expected_machine = meta['machine']
            expected_label = meta.get('label', f'{expected_system} {expected_machine}')
    if (platform.system(), platform.machine()) != (expected_system, expected_machine):
        raise SystemExit(f'Requires {expected_label}')
    os.umask(0o077)
    # A registered 0.4.x client still points to its original executable and NMG1 store.
    root = Path.home()/'.local/opt'/PREVIEW_NAME
    current = root/'norma'
    if args.install or args.codex_add or args.uninstall:
        if root.is_symlink() or (current.exists() and not current.is_symlink()):
            raise SystemExit('Refusing to overwrite an unmanaged path')
        if current.is_symlink() and not re.fullmatch(r'norma-[0-9a-f]{64}', os.readlink(current)):
            raise SystemExit('Unknown symlink; leaving it unchanged')
    if args.uninstall:
        current.unlink(missing_ok=True)
        for path in root.glob('norma-*'):
            if not path.is_symlink() and path.is_file() and re.fullmatch(r'norma-[0-9a-f]{64}', path.name):
                if path.name == 'norma-'+hashlib.sha256(path.read_bytes()).hexdigest():
                    path.unlink()
        print('Removed preview links and verified binaries; kept stores and client settings')
        return
    if args.codex_add:
        servers = json.loads(subprocess.check_output(['codex', 'mcp', 'list', '--json']))
        if any(s['name'] == PREVIEW_NAME for s in servers):
            raise SystemExit(f'Codex already has {PREVIEW_NAME}, leaving it unchanged')
        if not current.is_symlink() or not current.is_file():
            raise SystemExit('Run --install first')
        parent = Path.home()/'.local/share'
        parent.mkdir(parents=True, exist_ok=True)
        store = tempfile.mkdtemp(prefix=PREVIEW_NAME + '-', dir=parent)
        print('New private store:', store, flush=True)
        subprocess.run(['codex', 'mcp', 'add', PREVIEW_NAME, '--', current,
                        '--data-dir', store, 'mcp'], check=True)
        return
    if args.install:
        root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=root if args.install else None) as tmp:
        binary = Path(tmp)/'norma'
        with zipfile.ZipFile(sys.argv[0]) as archive:
            data = archive.read('norma')
        binary.write_bytes(data)
        binary.chmod(0o700)
        demo(binary, Path(tmp)/'store', args.step)
        if args.install:
            dest = root/('norma-'+hashlib.sha256(data).hexdigest())
            if dest.is_symlink() or (dest.exists() and dest.read_bytes() != data):
                raise SystemExit('Unexpected file at install destination')
            if not dest.exists():
                os.link(binary, dest)
            link = Path(tmp)/'current'
            link.symlink_to(dest.name)
            link.replace(current)
            print('Installed:', current)


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        raise SystemExit(f'Preview failed: {error}') from None
