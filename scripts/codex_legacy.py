"""Smoke checks for the published 0.4.x Codex registration only."""

LEGACY_TOOLS = {
    'mem_assert', 'mem_blob_put', 'mem_compile', 'mem_deref',
    'mem_feedback', 'mem_status', 'mem_transition',
}


def legacy_args(name, args):
    if name != 'mem_feedback':
        args.setdefault('space_id', 'default')
    return args


def check_legacy_port(invoke, write):
    if write:
        invoke(4, 'mem_assert', kind='state', subject='svc:codex', slot='port', value='8222',
               witness_kind='tool_receipt', evidence_ref='demo:8222')
    return invoke(5, 'mem_compile', query='svc:codex port', max_tokens=256)['full_text']


def exercise_legacy_tools(invoke):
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
