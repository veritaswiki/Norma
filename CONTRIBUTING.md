# Contributing to Norma

Start with the [CLI walkthrough](README.md#try-the-cli) on a disposable store (`mktemp -d`). A small synthetic reproduction showing a stale fact, missing conflict, redaction edge case, or unexpected recall hit is especially helpful. See [ROADMAP.md](ROADMAP.md) for current priorities.

## Report a problem

Search [existing issues](https://github.com/veritaswiki/Norma/issues) first. For a new report, include the commit, OS, Blood toolchain version (`blood --version`), minimal synthetic inputs, exact commands, expected result, and the smallest relevant excerpt of actual output. For state transitions, include the causal order of writes/reads and whether the process restarted.

Never post a real store, personal data, private prompts, credentials, or raw logs. Follow [Security and privacy](SECURITY.md) for private reports.

## Propose a change

1. Fork the repository and branch from `main`. Discuss storage formats, public interfaces, capability changes, or new dependencies in an issue before writing a large patch.
2. Keep each pull request focused. For a bug, add a regression test that fails before the fix and passes afterwards. For documentation, run the examples you touch and keep [README.md](README.md) and [README.zh-CN.md](README.zh-CN.md) in sync.
3. Run the relevant checks below and report exact exit codes and any skipped checks.

Keep pure Causal Merkle-DAG, redaction, concept/trigram, and `NORM/2` projection in `packages/norma_core` (`caps: []`); local 3-file persistence, `ReadOnlyFs`/`FaultFs`/`MutationCountFs`, and hybrid recall in `packages/norma_store` (`[.Fs, .Clock]`); 4-tool stdio MCP in `packages/norma_mcp` (`[.Fs, .Clock, .Stdio]`); 5-verb CLI in `packages/norma_cli` (`[.Fs, .Clock, .Env, .Stdio]`, independent of `norma_eval`); and benchmarks/gates (`G01`–`G25`) in `packages/norma_eval`.

## Run the checks

From the repository root, install Blood `0.0.26` (`blood --version`, or run `bash .agents/setup`), Clang 16+, Python 3.11+ (with SQLite FTS5 for `verify-memory-value.py`), `jq`, and Bash.

Use `scripts/verify-norma.py` as the single deterministic verification entrypoint and choose the highest applicable tier:

```bash
# l0: arch-check, blood check --frozen, blood lint (0 findings), Python hygiene, release/MCP parity, MCP docs/codex subset
python3 -B scripts/verify-norma.py --tier l0 --json

# l1: l0 + production package tests + seeded std.Tape property tests (0:8)
python3 -B scripts/verify-norma.py --tier l1 --json

# l2: l1 + release builds (norma, norma-eval), Truth-Decay, G01-G10, memory-value, MCP tool-calling, AMB & memory_eval tests
python3 -B scripts/verify-norma.py --tier l2 --json

# l3: l2 + release property tests (--seeds 0:32), G11-G25, and SimFs sim_fs_cut_sweep() crash proof
python3 -B scripts/verify-norma.py --tier l3 --json
```

Pass `--include-perf` with `--tier l3` on an idle host to also run the combined `--ultra-strict` (`G01`–`G25`) gate pass:

```bash
python3 -B scripts/verify-norma.py --tier l3 --include-perf --json
```

When running multiple `blood` invocations in parallel, pass `--db /tmp/blood-db-<worker>` (or `--blood-db` to `verify-norma.py`) so compiler databases do not contend. Never relax gates in `arch-check.sh`, `verify-norma.py`, `check-release-parity.py`, `check-mcp-registry.py`, or `norma_eval`; fix the root cause instead.
