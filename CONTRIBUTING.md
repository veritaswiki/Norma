# Contributing to Norma

Start with the [CLI walkthrough](README.md#try-the-cli) on a disposable store (`mktemp -d`). A small synthetic reproduction showing a stale fact, missing conflict, redaction edge case, or unexpected recall hit is especially helpful. See [ROADMAP.md](ROADMAP.md) for current priorities.

## Report a problem

Search [existing issues](https://github.com/veritaswiki/Norma/issues) first. For a new report, include the commit, OS, Blood toolchain version (`blood --version`), minimal synthetic inputs, exact commands, expected result, and the smallest relevant excerpt of actual output. For state transitions, include the causal order of writes/reads and whether the process restarted.

Never post a real store, personal data, private prompts, credentials, or raw logs. Follow [Security and privacy](SECURITY.md) for private reports.

## Propose a change

Use synthetic data in disposable stores. Keep private values and paths out of diagnostics. Package capabilities and locked dependencies define the trust boundary. If either changes, review the [product contract](docs/PRODUCT.md) and [security requirements](SECURITY.md).

1. Fork the repository and branch from `main`. Discuss storage formats, public interfaces, capability changes, or new dependencies in an issue before writing a large patch.
2. Keep each pull request focused. For a bug, add a regression test that fails before the fix and passes afterwards. For documentation, run the examples you touch and keep [README.md](README.md) and [README.zh-CN.md](README.zh-CN.md) in sync.
3. [Choose checks by impact](#run-the-checks) and report exit codes and any skipped checks. For publication, follow the [release checklist](docs/preview-release.md).

Keep pure Causal Merkle-DAG, redaction, concept/trigram, and `NORM/2` projection in `packages/norma_core` (`caps: []`); local 3-file persistence, `ReadOnlyFs`/`FaultFs`/`MutationCountFs`, and hybrid recall in `packages/norma_store` (`[.Fs, .Clock]`); 4-tool stdio MCP in `packages/norma_mcp` (`[.Fs, .Clock, .Stdio]`); 5-verb CLI in `packages/norma_cli` (`[.Fs, .Clock, .Env, .Stdio]`, independent of `norma_eval`); and benchmarks/gates (`G01`–`G25`) in `packages/norma_eval`.

## Run the checks

From the repository root, install Blood `0.0.26` (`blood --version`, or run `bash .agents/setup`), Clang 16+, Python 3.11+ (with SQLite FTS5 for `verify-memory-value.py`), `jq`, and Bash.

The optional `bash .agents/setup` checks prerequisites, fetches the locked dependencies and runs a frozen check. It uses an existing Blood installation or installs the verified toolchain under `target/` and prints a command for the current shell. It leaves the login profile unchanged.

For a manual setup after cloning, run `bash scripts/fetch-blood-deps.sh` once to populate the dependency cache and workspace receipt. Keep the cache outside the repository. The script checks that the fetch preserved `package.lock`. Run the same command in each clean checkout.

Choose a tier in [the verifier](scripts/verify-norma.py) that covers the change. Each tier includes all lower tiers.

| Tier | Coverage |
| --- | --- |
| `l0` | Architecture, frozen dependency check, lint, Python hygiene, release and MCP parity, MCP documentation and Codex tool names |
| `l1` | Package tests and seeded property tests |
| `l2` | Frozen release builds, multi-client CLI/MCP tests, Truth-Decay, G01–G10, memory value, [bilingual domain recall](docs/domain-recall.md), state replay, [live projection and offline decision replay](docs/decision-eval.md), [transcript retrieval](docs/session-eval.md), AMB adapter, MCP tool calling, and `test_v2_eval_scripts.py` (including a 2-trial `restart_probe` smoke test) |
| `l3` | Release property and evaluation package tests, G11–G25 and the simulated power-loss sweep |

```bash
python3 -B scripts/verify-norma.py --tier l1 --json
```

For a combined performance run on an idle machine, use `python3 -B scripts/verify-norma.py --tier l3 --include-perf --json` to run all 25 gates together. Pass `--include-offline-sync` with `--tier l2` or `--tier l3 --include-perf` to also run the opt-in `scripts/test-offline-sync.sh` rehearsal when GnuPG (`gpgconf` and `--assert-signer`) is installed. Follow the [independent review requirements](SECURITY.md#security-change-review-triggers) for security and persistence changes.

For end-to-end checks, use the [CLI walkthrough](README.md#try-the-cli) for conflict handling, the [MCP examples](docs/mcp.md) for stdio, or the [v2 candidate instructions](docs/source-preview.md#test-a-local-linux-candidate) for packaging. The preview scripts are [package-linux.sh](scripts/package-linux.sh) and [test-preview.sh](scripts/test-preview.sh). Check release assets and the static site with `python3 -B scripts/check-release-parity.py --repo . --json`.

Use `--keep-going` for independent checks. A failed release build blocks tests that would use a stale binary. For parallel runs, give each worker its own database path with `blood --db` or `verify-norma.py --blood-db`. Investigate failures before changing acceptance criteria.
