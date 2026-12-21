"""Check the preview registration in a disposable Codex profile (see test-preview.sh)."""
import json
import subprocess
import sys


def call(request_id, method, **params):
    message = dict(id=request_id, method=method, params=params)
    print(json.dumps(message), file=server.stdin, flush=True)
    for line in server.stdout:
        reply = json.loads(line)
        if reply.get('id') == request_id:
            if 'error' in reply:
                raise SystemExit(f'{method} failed')
            return reply['result']
    raise SystemExit(f'Codex stopped during {method}')


def invoke(i, name, **args):
    result = call(i, 'mcpServer/tool/call', threadId=thread_id, server='norma-preview',
                  tool=name, arguments=dict(space_id='default', **args))
    if result.get('isError'):
        raise SystemExit(f'{name} failed')
    return json.loads(result['content'][0]['text'])


with subprocess.Popen(['codex', 'app-server'], text=True, stdin=subprocess.PIPE,
                      stdout=subprocess.PIPE) as server:
    call(1, 'initialize', clientInfo=dict(name='demo', version='1'),
         capabilities=dict(experimentalApi=True))
    print('{"method":"initialized"}', file=server.stdin, flush=True)
    entries = call(2, 'mcpServerStatus/list')['data']
    tools = next(s['tools'] for s in entries if s['name'] == 'norma-preview')
    if not {'mem_assert', 'mem_compile'} <= set(tools):
        raise SystemExit('Missing Norma tools in Codex')
    print('Codex  |  norma-preview  |', len(tools), 'tools  |', ', '.join(sorted(tools)[:3]))
    if sys.argv[1:] in (['--write-test'], ['--read-test']):
        thread_id = call(3, 'thread/start', ephemeral=True)['thread']['id']
        if sys.argv[1] == '--write-test':
            invoke(4, 'mem_assert', kind='state', subject='svc:codex', slot='port', value='8222',
                   witness_kind='tool_receipt', evidence_ref='demo:8222')
        text = invoke(5, 'mem_compile', query='svc:codex port', max_tokens=256)['full_text']
        if 'svc:codex.port = "8222"' not in text:
            raise SystemExit('Missing test value in Codex context')
