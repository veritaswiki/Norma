---
name: verify-norma
description: Verify changes in the Norma repository using layered deterministic gates (l0-l3) and user-facing feature checks.
---

# Verify Norma

Use `scripts/verify-norma.py` as the single deterministic verification entrypoint for Norma v2 (Blood `0.0.26`). Pick the highest tier that covers the blast radius of your change.

Follow [the contributor guide](../../../CONTRIBUTING.md#run-the-checks) and [independent review requirements](../../../SECURITY.md#security-change-review-triggers). Run `bash scripts/fetch-blood-deps.sh` before frozen checks on a fresh checkout.

## Tier Selection

| Tier | Command | What it runs | When to use |
| --- | --- | --- | --- |
| `l0` | `python3 -B scripts/verify-norma.py --tier l0 --json` | `arch-check.sh`, `blood check --frozen`, `blood lint` (`0 lint findings`), `check-python-hygiene.py` (`--self-test` + scan), `check-release-parity.py`, `test_release_parity.py`, `test_macos_uuid.py`, `check-mcp-registry.py`, `test_mcp_registry.py`, MCP docs & `codex-tools.py` 4-tool subset | Docs, site, scripts, CI, or quick static check |
| `l1` | `python3 -B scripts/verify-norma.py --tier l1 --json` | `l0` + `blood test` across `norma_core`, `norma_store`, `norma_mcp`, `norma_cli` + seeded `std.Tape` property tests (`--seeds 0:8`) | Local logic, scripts, or unit tests |
| `l2` | `python3 -B scripts/verify-norma.py --tier l2 --json` | `l1` + `--release` builds (`norma`, `norma-eval`), `test_client_consistency.py`, `--truth-decay-bench`, `G01–G10`, `test_memory_value.py`, `verify-memory-value.py`, `test_eval_mcp_tool_calling.py`, `packaging/amb-adapter`, `test_v2_eval_scripts.py` (incl. 2-trial `restart_probe` smoke) | Storage, DAG fold, recall, redaction, CLI, or MCP changes |
| `l3` | `python3 -B scripts/verify-norma.py --tier l3 --json` | `l2` + `blood test --release --seeds 0:32`, `G11–G25`, and `SimFs` `sim_fs_cut_sweep()` + `FaultFs` crash sweep | Cross-package contracts, crash safety, retrieval/security gates, or releases |

Pass `--include-perf` with `--tier l3` on an idle host to also run the combined `--ultra-strict` (`G01`–`G25`) pass. Pass `--include-offline-sync` with `--tier l2` or `--tier l3 --include-perf` to also run `scripts/test-offline-sync.sh` when GnuPG (`gpgconf`, `--assert-signer`) is available.

## User-Facing Flow Checks

When changing a user-visible workflow (CLI verbs `claim`/`project`/`deref`/`inspect`/`admin`, 4-tool stdio MCP, preview packaging, or static site), also run the matching scenario from [references/feature-map.md](references/feature-map.md).

## Rules

- Always pass `--db /tmp/blood-db-<worker>` (or `--blood-db`) when running parallel `blood` invocations so compiler DBs never contend.
- Always run `norma-eval` built with `--release`.
- Always use disposable temporary stores (`mktemp -d`) and synthetic data. Never run against real user stores or secrets.
- Never relax `arch-check.sh`, `verify-norma.py`, `check-release-parity.py`, `check-mcp-registry.py`, or `norma_eval`; fix the underlying root cause.
- Keep `blood lint` strictly at `0 lint findings` and preserve the 6-package allowlist (`bitmap`, `graph`, `jsonrpc`, `regex`, `trie`, `verify`), zero `unsafe`, zero FFI, and compiler-enforced `caps`.
- Report exact command exit codes, JSON summaries, and any skipped or unverified checks.
