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
    if name != 'mem_feedback':
        args.setdefault('space_id', 'default')
    result = call(i, 'mcpServer/tool/call', threadId=thread_id, server='norma-preview',
                  tool=name, arguments=args)
    if result.get('isError'):
        raise SystemExit(f'{name} failed')
    return json.loads(result['content'][0]['text'])


def exercise_registered_tools():
    """Run only in the fresh, disposable profile created by test-preview.sh."""
    blob = invoke(4, 'mem_blob_put', kind='log', hint='build', content='synthetic check passed')
    blob_id = blob['blob_id']
    atom = invoke(5, 'mem_assert', kind='state', subject='svc:codex', slot='port', value='8222',
                  witness_kind='test_pass', blob_ids=[blob_id])['atom']
    atom_id = atom['atom_id']
    frame = invoke(6, 'mem_compile', query='svc:codex port', max_tokens=256)
    if 'svc:codex.port = "8222"' not in frame['full_text']:
        raise SystemExit('Missing test value in Codex context')
    read = invoke(7, 'mem_deref', atom_ids=[atom_id], blob_ids=[blob_id])
    if read['atoms'][0]['atom_id'] != atom_id or read['blobs'][0]['text_utf8'] != 'synthetic check passed':
        raise SystemExit('Unexpected dereference result')
    updated = invoke(8, 'mem_transition', atom_id=atom_id, expected_rev=atom['revision'],
                     action='promote', target_tier='e3_axiom', witness_kind='principal_directive')
    if updated['atom']['tier'] != 'e3_axiom':
        raise SystemExit('Missing tier promotion')
    feedback = invoke(9, 'mem_feedback', frame_id=frame['frame_id'], cited_atoms=[atom_id],
                      verdict='verified_success')
    if not feedback['cited_updated'] or invoke(10, 'mem_status')['total_atoms'] < 1:
        raise SystemExit('Missing feedback or status')
    print('All seven registered Norma tools passed')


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
    if sys.argv[1:] == ['--all-tools-test']:
        thread_id = call(3, 'thread/start', ephemeral=True)['thread']['id']
        exercise_registered_tools()
    elif sys.argv[1:] in (['--write-test'], ['--read-test']):
        thread_id = call(3, 'thread/start', ephemeral=True)['thread']['id']
        if sys.argv[1] == '--write-test':
            invoke(4, 'mem_assert', kind='state', subject='svc:codex', slot='port', value='8222',
                   witness_kind='tool_receipt', evidence_ref='demo:8222')
        text = invoke(5, 'mem_compile', query='svc:codex port', max_tokens=256)['full_text']
        if 'svc:codex.port = "8222"' not in text:
            raise SystemExit('Missing test value in Codex context')
