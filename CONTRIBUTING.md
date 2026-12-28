# Contributing to Norma

Start with the [CLI walkthrough](README.md#try-the-cli) on a disposable store. A small example that shows a stale fact, a missing conflict or an unexpected search result is particularly useful. The [roadmap](ROADMAP.md) lists other areas to investigate.

## Report a problem

Search [existing issues](https://github.com/veritaswiki/Norma/issues) first. For a new report, include the commit, OS, Rust version, minimal synthetic inputs, exact commands, expected result and the smallest relevant excerpt of actual output. For a state update, include the order of reads and writes and whether the client restarted.

Never post a real store, personal data, private prompts, credentials or raw logs. Follow [Security and privacy](SECURITY.md) for private reports.

## Propose a change

1. Fork the repository and branch from `main`. Discuss storage formats, public interfaces, new dependencies or data sources in an issue before writing a large patch.
2. Keep each pull request focused. For a bug, add a regression case that fails before the fix and passes afterwards. For documentation, run the examples you touch. Keep the [English](README.md) and [Chinese](README.zh-CN.md) walkthroughs in sync.
3. Run the relevant checks below. In the pull request, explain the user-visible change, list the checks you ran and identify any you skipped. Include source and license information for new data.

Keep deterministic compilation in `norma-core`, local persistence in `norma-engine` and `norma-store`, and transport handling in `norma-server`. Keep the evaluation harness separate from the shipped CLI. Use synthetic fixtures and leave redaction enabled.

## Run the checks

From the repository root, use stable Rust with rustfmt and Clippy, a C toolchain, Python 3.11+ (for `tomllib`, with SQLite FTS5 for memory-value checks) and Bash. Use the default system temporary directory with short paths for Unix sockets.

Use `scripts/verify-norma.py` as the single verification entrypoint and choose the lowest tier that covers your change:

```bash
# l0: formatting, architecture & Rust L1 invariants, release parity
python3 -B scripts/verify-norma.py --tier l0 --json

# l1: l0 + Clippy (-D warnings) + production crate tests
python3 -B scripts/verify-norma.py --tier l1 --json

# l2: l1 + release build (norma + norma-eval), truth-decay, G01-G10, memory-value & offline MCP tests
python3 -B scripts/verify-norma.py --tier l2 --json

# l3: l2 + norma-eval release tests (skipping hardware-sensitive full suite) + G11-G17
python3 -B scripts/verify-norma.py --tier l3 --json
```

`verify-norma.py` runs `norma-eval` in **release mode only** and sets `CARGO_BUILD_JOBS` (override with `--jobs <N>`). To include the hardware-sensitive full `--ultra-strict` suite and full `norma-eval` release tests on an idle host, pass `--include-perf`:

```bash
python3 -B scripts/verify-norma.py --tier l3 --include-perf --json
```

Timing depends on the host. Some lexicon tests return early without an optional pack. State which data and tools you used when reporting results.

Linux tests expect native `io_uring` by default. If a sandbox denies
`io_uring_setup`, prefix the command with `NORMA_DISABLE_URING=1` for a
separate `pread` run. Report which path ran. Verify native I/O on a Linux
host that permits the syscall. The release evaluation runs tests one at a
time so other corpus tests do not compete with G08. Concurrency within a
gate and all timing and memory limits stay unchanged.
