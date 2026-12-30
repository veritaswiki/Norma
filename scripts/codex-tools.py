"""Check the preview registration in a disposable Codex profile (see test-preview.sh)."""
import json
import subprocess
import sys

EXPECTED_V2_TOOLS = {'mem_claim', 'mem_project', 'mem_deref', 'mem_inspect'}


def call(server, request_id, method, **params):
    message = dict(id=request_id, method=method, params=params)
    print(json.dumps(message), file=server.stdin, flush=True)
    for line in server.stdout:
        reply = json.loads(line)
        if reply.get('id') == request_id:
            if 'error' in reply:
                raise SystemExit(f'{method} failed: {reply["error"]}')
            return reply['result']
    raise SystemExit(f'Codex stopped during {method}')


def invoke(server, thread_id, i, name, **args):
    args.setdefault('space', 'default')
    result = call(server, i, 'mcpServer/tool/call', threadId=thread_id, server='norma-preview',
                  tool=name, arguments=args)
    if result.get('isError'):
        raise SystemExit(f'{name} failed: {result}')
    return json.loads(result['content'][0]['text'])


def exercise_registered_tools(server, thread_id):
    """Run only in the fresh, disposable profile created by test-preview.sh."""
    blob_resp = invoke(server, thread_id, 4, 'mem_claim', slot='doc:codex.build', kind='blob',
                       blob_kind='log', hint='build', blob_data='synthetic check passed')
    blob_id = blob_resp['claim']['blobs'][0]
    claim_resp = invoke(server, thread_id, 5, 'mem_claim', slot='svc:codex.port', value='8222',
                        trust='verified', evidence='test_pass')
    claim_id = claim_resp['claim']['id']
    frame = invoke(server, thread_id, 6, 'mem_project', query='svc:codex port', max_tokens=256)
    if 'svc:codex.port = "8222"' not in frame['full_text']:
        raise SystemExit('Missing test value in Codex context')
    read = invoke(server, thread_id, 7, 'mem_deref', ids=[claim_id, blob_id], include_provenance=True)
    if read['claims'][0]['id'] != claim_id or read['blobs'][0]['text_utf8'] != 'synthetic check passed':
        raise SystemExit('Unexpected dereference result')
    insp = invoke(server, thread_id, 8, 'mem_inspect', slot='svc:codex.port', include_doctor=True)
    if insp['total_claims'] < 2 or not insp['doctor']['healthy']:
        raise SystemExit('Unexpected inspect or doctor report')
    print('All four registered Norma v2 tools passed')


def main():
    with subprocess.Popen(['codex', 'app-server'], text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as server:
        call(server, 1, 'initialize', clientInfo=dict(name='demo', version='1'),
             capabilities=dict(experimentalApi=True))
        print('{"method":"initialized"}', file=server.stdin, flush=True)
        entries = call(server, 2, 'mcpServerStatus/list')['data']
        tools = next(s['tools'] for s in entries if s['name'] == 'norma-preview')
        if not EXPECTED_V2_TOOLS <= set(tools):
            raise SystemExit(f'Missing Norma v2 tools in Codex: {sorted(tools)}')
        print('Codex  |  norma-preview  |', len(tools), 'tools  |', ', '.join(sorted(tools)))
        if sys.argv[1:] == ['--all-tools-test']:
            thread_id = call(server, 3, 'thread/start', ephemeral=True)['thread']['id']
            exercise_registered_tools(server, thread_id)
        elif sys.argv[1:] in (['--write-test'], ['--read-test']):
            thread_id = call(server, 3, 'thread/start', ephemeral=True)['thread']['id']
            if sys.argv[1] == '--write-test':
                invoke(server, thread_id, 4, 'mem_claim', slot='svc:codex.port', value='8222',
                       trust='verified', evidence='demo:8222')
            text = invoke(server, thread_id, 5, 'mem_project', query='svc:codex port',
                          max_tokens=256)['full_text']
            if 'svc:codex.port = "8222"' not in text:
                raise SystemExit('Missing test value in Codex context')


if __name__ == '__main__':
    main()
