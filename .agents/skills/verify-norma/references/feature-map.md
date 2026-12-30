# Norma User-Facing Feature Map

Map each user journey to the Blood v2 packages that own it and the deterministic check that proves it works.

## 1. CLI Fact Lifecycle & Conflict Detection

- **Owning packages:** `packages/norma_cli` (`cli.blood`, `admin.blood`, `format.blood`), `packages/norma_store`, `packages/norma_core`
- **User verbs (5 + `mcp`):** `claim` (with `--causes` / `--read-cut` / `--anchor-file` / `--region-start`), `project`, `deref`, `inspect` (incl. `--doctor`), `admin` (`compact`, `export`, `import`, `sync`, `bench`), `mcp`
- **Verification:**
  - `python3 -B scripts/verify-norma.py --tier l1 --json`
  - Disposable smoke test from `README.md#try-the-cli`: write `8080`, supersede with `9090` via `--causes`, write competing uncaused `7070`, verify `project` emits `!CONFLICT` / `ARBITRATION_REQUIRED` and `inspect --doctor --json` passes.

## 2. MCP Stdio Server & AMB Adapter

- **Owning packages:** `packages/norma_mcp` (`v2_server.blood`, `firewall.blood`, `schema.blood`, `stdio.blood`), `packages/norma_cli` (`norma --data-dir <dir> mcp`), `packaging/amb-adapter/`
- **Native flat-schema MCP tools (`v2_server.blood`, 4):** `mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`
- **Verification:**
  - `blood test packages/norma_mcp packages/norma_cli` (included in `l1`)
  - `python3 -B -m unittest -v scripts/memory_eval/test_eval_mcp_tool_calling.py` and `python3 -B -m unittest discover -s packaging/amb-adapter -p "test_*.py" -v` (included in `l2`, uses `NORMA_BIN`)
  - `python3 -B -m unittest -v scripts/test_client_consistency.py` exercises independent CLI and MCP processes.
  - Runnable stdio walkthrough in `docs/mcp.md` against `./target/release/norma` and a fresh `mktemp -d` store.

## 3. Linux x86-64 `.pyz` Preview & Native MCP Bundle

- **Owning files:** `scripts/package-linux.sh`, `scripts/package-macos.sh`, `scripts/package_preview.py`, `scripts/preview.py`, `scripts/codex-tools.py`, `scripts/test-preview.sh`, `docs/linux-preview.md`
- **User flows:** one-shot demo (`python3 target/norma-2.0.0-linux-x86_64.pyz [--step]`), `--install`, `--codex-add`, `--uninstall`
- **Verification:**
  - `bash scripts/package-linux.sh`
  - `bash scripts/test-preview.sh target/norma-2.0.0-linux-x86_64.pyz`
  - Check the source candidate with `python3 -B scripts/check-mcp-registry.py --candidate-bundle target/norma-2.0.0-linux-x64.mcpb --json`. Use `--artifacts-dir` for the published version. Use `--bundle` only with the matching release source and registry metadata, following `docs/preview-release.md`.
  - Inspect archive contents with `python3 -m zipfile -l target/norma-2.0.0-linux-x86_64.pyz`

## 4. Release Parity & Static Site

- **Owning files:** `workspace.blood`, `packages/*/package.blood`, `package.lock`, `README.md`, `README.zh-CN.md`, `docs/linux-preview.md`, `docs/preview-release.md`, `site/public/index.html`
- **Invariants:** Blood workspace version parity across all 5 packages, published preview `.pyz`/`.mcpb` filenames, GitHub Release URLs, SHA-256 digests, key CLI commands, and HTML/anchor integrity stay in lockstep.
- **Verification:**
  - `python3 -B scripts/check-release-parity.py --repo . --json`
  - `python3 -B -m unittest -v scripts/test_release_parity.py scripts/test_macos_uuid.py` (both included in `l0`)

## 5. Architecture & Blood v2 Capability Invariants

- **Owning files:** `scripts/arch-check.sh`, `scripts/check-python-hygiene.py`, `workspace.blood`, `packages/*/package.blood`, `package.lock`
- **Invariants:** compiler-enforced `caps` lattice (`norma_core` `[]`, `norma_store` `[.Fs, .Clock]`, `norma_mcp` `[.Fs, .Clock, .Stdio]`, `norma_cli` `[.Fs, .Clock, .Env, .Stdio]`, `norma_eval` `[.Fs, .Clock, .Env, .Stdio, .Process]`), zero `unsafe`, zero FFI/`@ptr`/`.Net`/`.Db`, locked 6-package allowlist `{bitmap, graph, jsonrpc, regex, trie, verify}`, `blood lint` = `0 lint findings`, `norma_cli` independent of `norma_eval`, zero undrained `stderr=subprocess.PIPE`.
- **Verification:**
  - `bash scripts/arch-check.sh`, `python3 -B scripts/check-python-hygiene.py`, `blood check --frozen`, and `blood lint` (all included in `l0`)

## 6. Evaluation, Crash Safety & Memory-Value Benchmarks

- **Owning files:** `packages/norma_eval` (`gates_core.blood`, `gates_strict.blood`, `scorecard.blood`, `truth_decay.blood`, `prop_crash.blood`), `scripts/test_memory_value.py`, `scripts/verify-memory-value.py`, `scripts/memory_eval/test_v2_eval_scripts.py`
- **Invariants:** Truth-Decay + CRDT convergence (`--truth-decay-bench`), core adversarial gates (`G01–G10`), ultra-strict effectiveness & security gates (`G11–G25`), exhaustive `SimFs` `sim_fs_cut_sweep()` + `FaultFs` crash matrix (`--crash-sweep`), SQLite FTS5 retrieval comparison (`exact`/`anchor`/`paraphrase`/`translated`).
- **Verification:**
  - Core suite: `python3 -B scripts/verify-norma.py --tier l2 --json`
  - Extended suite: `python3 -B scripts/verify-norma.py --tier l3 --json`
  - Full combined suite (incl. `--ultra-strict` G01–G25): `python3 -B scripts/verify-norma.py --tier l3 --include-perf --json`
