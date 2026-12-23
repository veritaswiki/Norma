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

From the repository root, use stable Rust with rustfmt and Clippy, a C toolchain, Python 3 and Bash. Use the default system temporary directory with short paths for Unix sockets. You can run layered checks through `python3 scripts/verify-norma.py --tier l0|l1|l2|l3 --json`, or run each command directly:

```bash
export CARGO_BUILD_JOBS=4
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
bash scripts/arch-check.sh
bash scripts/check-rust-l1.sh crates
bash scripts/check-rust-l1.sh --self-test
python3 -B -m unittest scripts/test_release_parity.py
python3 -B scripts/check-release-parity.py --repo .
cargo test --locked --workspace --exclude norma-eval
```

For changes to retrieval, storage or evaluation, continue in the same shell. Run `norma-eval` **only in release mode**. The Python comparison requires Python 3 and SQLite with FTS5.

```bash
cargo build --release --locked -p norma-cli -p norma-eval
export NORMA_BIN="$PWD/target/release/norma"
cargo test --locked --release -p norma-eval -- \
  --skip tests::g11_to_g20_ultra_strict_full_suite_isolated
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --all-gates --json
python3 -B -m unittest scripts/test_memory_value.py
python3 -B scripts/verify-memory-value.py --bin "$NORMA_BIN" --json
```

The test command above skips the hardware-sensitive full suite. To include it, run `cargo test --locked --release -p norma-eval` on an idle host. Run `./target/release/norma-eval --ultra-strict --json` separately for the full gate report. Timing depends on the host. Some lexicon tests return early without an optional pack. State which data and tools you used when reporting results.
