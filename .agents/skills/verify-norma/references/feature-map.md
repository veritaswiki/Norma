# Norma User-Facing Feature Map

Map each user journey to the code that owns it and the deterministic check that proves it works.

## 1. CLI Fact Lifecycle & Conflict Detection

- **Owning crates:** `crates/norma-cli`, `crates/norma-store`, `crates/norma-engine`, `crates/norma-core`
- **User commands:** `assert` (with `--supersedes-id`), `compile`, `recall`, `explain`, `diagnose`, `deref`, `inspect`, `doctor`, `feedback-note`, `export`, `import`, `ingest-sessions`, `compact`
- **Verification:**
  - `python3 scripts/verify-norma.py --tier l1 --json`
  - Disposable smoke test from `README.md#try-the-cli`: write `8080`, supersede with `9090`, write competing `7070`, verify `compile` emits `!CONFLICT` / `PROBE_REQUIRED` and `doctor --json` passes.

## 2. MCP Stdio Server

- **Owning crates:** `crates/norma-server`, `crates/norma-cli` (`norma --data-dir <dir> mcp`)
- **Public MCP tools (`TOOL_SPECS`, 7):** `mem_compile`, `mem_deref`, `mem_assert`, `mem_blob_put`, `mem_transition`, `mem_feedback`, `mem_status`
- **Extra dispatched tools (`EXTRA_TOOL_SPECS`, 2):** `mem_assert_batch`, `mem_wiki_export`
- **Verification:**
  - `cargo test --locked -p norma-server` (included in `l1`)
  - `python3 -B -m unittest -v scripts/memory_eval/test_eval_mcp_tool_calling.py` (included in `l2`, uses `NORMA_BIN`)
  - Runnable stdio walkthrough in `docs/mcp.md` against `./target/release/norma` and a fresh `mktemp -d` store.

## 3. Linux x86-64 `.pyz` Preview & Codex Opt-In

- **Owning files:** `scripts/package-linux.sh`, `scripts/preview.py`, `scripts/codex-tools.py`, `scripts/test-preview.sh`, `docs/linux-preview.md`
- **User flows:** one-shot demo (`python3 norma-<ver>-linux-x86_64.pyz [--step]`), `--install`, `--codex-add`, `--uninstall`
- **Verification:**
  - `bash scripts/package-linux.sh`
  - `bash scripts/test-preview.sh target/norma-<ver>-linux-x86_64.pyz`
  - With Codex in PATH the script uses an isolated profile, calls the seven public tools, restarts and reads back the synthetic fact. Without Codex, report the client checks as skipped.
  - Verify the actual release files with `python3 -B scripts/check-release-parity.py --artifacts-dir target --json` and `python3 -B scripts/check-mcp-registry.py --bundle target/norma-<ver>-linux-x64.mcpb --json`. Include both platform archives and all checksum files.
  - Inspect archive contents with `python3 -m zipfile -l target/norma-<ver>-linux-x86_64.pyz`

## 4. Release Parity & Static Site

- **Owning files:** `Cargo.toml`, `README.md`, `README.zh-CN.md`, `docs/linux-preview.md`, `docs/preview-release.md`, `site/public/index.html`
- **Invariants:** workspace version, `.pyz` filenames, GitHub Release URLs, SHA-256 digests, key CLI commands, and HTML/anchor integrity stay in lockstep.
- **Verification:**
  - `python3 -B scripts/check-release-parity.py --repo . --json`
  - `python3 -B -m unittest -v scripts/test_release_parity.py` (both included in `l0`)

## 5. Architecture & Rust L1 Security Invariants

- **Owning files:** `scripts/arch-check.sh`, `scripts/check-rust-l1.sh`, `Cargo.toml`
- **Invariants:** dependency allowlist `{blake3, regex, arc-swap, fst, aho-corasick}`, `unsafe` confined to `norma-sys` with `// SAFETY:`, zero production `.unwrap()`, zero `allow(dead_code)`, strict crate boundaries.
- **Verification:**
  - `bash scripts/arch-check.sh`
  - `bash scripts/check-rust-l1.sh crates && bash scripts/check-rust-l1.sh --self-test` (all included in `l0`)

## 6. Evaluation & Memory-Value Benchmarks

- **Owning files:** `crates/norma-eval`, `scripts/test_memory_value.py`, `scripts/verify-memory-value.py`
- **Invariants:** truth-decay updates/forks/drift (`--truth-decay-bench`), core adversarial gates (`G01–G10`), ultra-strict effectiveness & hygiene gates (`G11–G17`), SQLite FTS5 retrieval comparison.
- **Verification:**
  - Core suite: `python3 scripts/verify-norma.py --tier l2 --json`
  - Extended suite: `python3 scripts/verify-norma.py --tier l3 --json`
  - Full hardware-sensitive suite (idle host only): `python3 scripts/verify-norma.py --tier l3 --include-perf --json`
