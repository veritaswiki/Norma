---
name: verify-norma
description: Verify changes in the Norma repository using layered deterministic gates (l0-l3) and user-facing feature checks.
---

# Verify Norma

Use `scripts/verify-norma.py` as the single verification entrypoint. Pick the lowest tier that covers the blast radius of your change.

## Tier Selection

| Tier | Command | What it runs | When to use |
| --- | --- | --- | --- |
| `l0` | `python3 scripts/verify-norma.py --tier l0 --json` | `cargo fmt --check`, `arch-check.sh`, `check-rust-l1.sh crates`, `check-rust-l1.sh --self-test`, `check-release-parity.py`, `test_release_parity.py`, registry manifest and tests, MCP docs | Docs, site, scripts, CI, or quick static check |
| `l1` | `python3 scripts/verify-norma.py --tier l1 --json` | `l0` + `cargo clippy --locked --workspace --all-targets -- -D warnings` + `cargo test --locked --workspace --exclude norma-eval` | Any Rust code change in production crates |
| `l2` | `python3 scripts/verify-norma.py --tier l2 --json` | `l1` + release build (`norma-cli`, `norma-eval`) + `--truth-decay-bench --json` + `--all-gates --json` + `test_memory_value.py` + `verify-memory-value.py` + `test_eval_mcp_tool_calling.py` | Changes to retrieval, compiler, storage, CLI, or MCP |
| `l3` | `python3 scripts/verify-norma.py --tier l3 --json` | `l2` + `norma-eval` release tests (skipping hardware-sensitive full suite) + `G11–G17` | Pre-release, scoring/lexicon/hygiene changes, or full gate audit |

Pass `--include-perf` with `--tier l3` only on an idle host when you specifically need the hardware-sensitive full `--ultra-strict` suite.

## User-Facing Flow Checks

When changing a user-visible workflow (CLI state/conflict, MCP stdio tools, `.pyz` Linux preview, or static site), also run the matching scenario from [references/feature-map.md](references/feature-map.md).

## Rules

- If the Linux host denies `io_uring_setup`, use `NORMA_DISABLE_URING=1` for explicit portable read coverage and report this limitation. Verify the default native backend separately.
- Always run `norma-eval` in release mode (`--release`); never debug mode.
- Always use disposable temporary stores (`mktemp -d`) and synthetic data. Never run against real user stores or secrets.
- Never relax `arch-check.sh`, `check-rust-l1.sh`, or `check-release-parity.py` to make a failing check pass; fix the root cause.
- For core state, compiler, or storage regression bug fixes, prefer adding zero-dependency `SplitMix64` multi-seed property tests following `crates/norma-core/tests/bug_regression_proptest.rs`; never break the 5-crate external dependency allowlist.
- Report exact command exit codes, JSON summaries, and any skipped or unverified checks.
