"""Check the preview registration in a disposable Codex profile (see test-preview.sh)."""
import json
import os
import subprocess
import sys

NAME = os.environ.get('NORMA_PREVIEW_NAME', 'norma-preview-v2')
V2 = NAME == 'norma-preview-v2'
V2_TOOLS = {'mem_claim', 'mem_project', 'mem_deref', 'mem_inspect'}


def call(proc, request_id, method, **params):
    message = dict(id=request_id, method=method, params=params)
    print(json.dumps(message), file=proc.stdin, flush=True)
    for line in proc.stdout:
        reply = json.loads(line)
        if reply.get('id') == request_id:
            if 'error' in reply:
                raise SystemExit(f'{method} failed')
            return reply['result']
    raise SystemExit(f'Codex stopped during {method}')


def exercise_v2_tools(invoke):
    first = invoke(4, 'mem_claim', slot='svc:codex.port', trust='verified', source_role='observation', value='8111', evidence='demo:8111')['claim']
    update = invoke(5, 'mem_claim', slot='svc:codex.port', trust='verified', source_role='observation', value='8222', evidence='demo:8222',
                    causes=[first['id']])
    if update['superseded_ids'] != [first['id']]:
        raise SystemExit('Missing explicit replacement')
    text = invoke(6, 'mem_project', query='svc:codex port', max_tokens=256)['full_text']
    if 'svc:codex.port = "8222"' not in text or '"8111"' in text:
        raise SystemExit('Unexpected projected port')
    read = invoke(7, 'mem_deref', ids=[update['claim']['id']], include_provenance=True)
    if [c['id'] for c in read['provenance']] != [first['id']]:
        raise SystemExit('Missing previous port in provenance')
    blob = invoke(8, 'mem_claim', slot='doc:codex.build', kind='blob', blob_kind='log',
                  trust='verified', source_role='observation', evidence='demo:log', hint='build', blob_data='synthetic check passed')['claim']
    blob_id, = blob['blobs']
    read = invoke(9, 'mem_deref', ids=[blob['id'], blob_id])
    if read['claims'][0]['id'] != blob['id'] or read['blobs'][0]['text_utf8'] != 'synthetic check passed':
        raise SystemExit('Unexpected blob dereference result')
    status = invoke(10, 'mem_inspect', include_doctor=True)
    if status['counts']['active'] != 2 or not status['doctor']['healthy']:
        raise SystemExit('Unexpected active count or unhealthy test store')
    print('All four registered Norma v2 tools passed')


def main():
    if NAME not in ('norma-preview', 'norma-preview-v2'):
        raise SystemExit('Unsupported preview registration')
    if not V2:
        import codex_legacy
    with subprocess.Popen(['codex', 'app-server'], text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as proc:
        call(proc, 1, 'initialize', clientInfo=dict(name='demo', version='1'),
             capabilities=dict(experimentalApi=True))
        print('{"method":"initialized"}', file=proc.stdin, flush=True)
        entries = call(proc, 2, 'mcpServerStatus/list')['data']
        tools = next((s['tools'] for s in entries if s['name'] == NAME), {})
        if set(tools) != (V2_TOOLS if V2 else codex_legacy.LEGACY_TOOLS):
            raise SystemExit(f'Unexpected tools for {NAME} in Codex')
        print('Codex  | ', NAME, ' |', len(tools), 'tools  |', ', '.join(sorted(tools)))
        if not sys.argv[1:]:
            return
        if len(sys.argv) != 2 or sys.argv[1] not in ('--all-tools-test', '--write-test', '--read-test'):
            raise SystemExit('Unsupported preview check')
        thread_id = call(proc, 3, 'thread/start', ephemeral=True)['thread']['id']

        def invoke(i, name, **args):
            if V2:
                args.setdefault('space', 'default')
            else:
                args = codex_legacy.legacy_args(name, args)
            result = call(proc, i, 'mcpServer/tool/call', threadId=thread_id, server=NAME,
                          tool=name, arguments=args)
            if result.get('isError'):
                raise SystemExit(f'{name} failed')
            return json.loads(result['content'][0]['text'])

        if sys.argv[1] == '--all-tools-test':
            if V2:
                exercise_v2_tools(invoke)
            else:
                codex_legacy.exercise_legacy_tools(invoke)
            return
        write = sys.argv[1] == '--write-test'
        if V2:
            if write:
                invoke(4, 'mem_claim', slot='svc:codex.port', trust='verified', source_role='observation', value='8222', evidence='demo:8222')
            text = invoke(5, 'mem_project', query='svc:codex port', max_tokens=256)['full_text']
        else:
            text = codex_legacy.check_legacy_port(invoke, write)
        if 'svc:codex.port = "8222"' not in text:
            raise SystemExit('Missing test value in Codex context')


if __name__ == '__main__':
    main()
