# AGENTS.md

Repository guidance for coding agents working in `veritaswiki/Norma` (Apache-2.0).

## Verification Entrypoint

Run layered checks through `scripts/verify-norma.py` (see `.agents/skills/verify-norma/SKILL.md` and `.agents/skills/verify-norma/references/feature-map.md`):

- `l0` (static & release parity): `python3 scripts/verify-norma.py --tier l0 --json`
- `l1` (+ Clippy & prod crate tests): `python3 scripts/verify-norma.py --tier l1 --json`
- `l2` (+ release build, truth-decay, G01–G10, memory value): `python3 scripts/verify-norma.py --tier l2 --json`
- `l3` (+ G11–G17 & `norma-eval` release tests): `python3 scripts/verify-norma.py --tier l3 --json`

Always run `norma-eval` in `--release` mode. Pass `--include-perf` to `l3` only on an idle host when hardware-sensitive perf gates are explicitly requested.

## Crate Boundaries

- `norma-core`: pure Rust deterministic compiler, redaction, tokenization, canonical wire format. No `std::fs`, `std::net`, async runtime, or SQLite.
- `norma-engine`: pure Rust local NMG1 storage, WAL, postings, BM25F, graph. Zero SQLite, zero FFI, zero network.
- `norma-store`: synchronous NMG1 store orchestration, recall, and compilation pipeline. No `tokio` or `axum`.
- `norma-sys`: sole crate permitted to contain `unsafe` code; must enforce `#![deny(unsafe_op_in_unsafe_fn)]`, document every `unsafe` block/impl with `// SAFETY:`, stay <= 900 prod SLOC, and hold zero business/network logic.
- `norma-server`: MCP stdio and local transport handling; keep schema constants in SSOT (`crates/norma-server/src/schemas.rs`).
- `norma-cli`: shipped binary; must never depend on `norma-eval`.
- `norma-eval`: evaluation harness, kept separate from shipped CLI.

## Hard Red Lines

- **Dependency allowlist:** external Cargo dependencies are strictly limited to `{blake3, regex, arc-swap, fst, aho-corasick}` (`fst` with `default-features = false`, `aho-corasick` with `["std", "perf-literal"]`). Do not add new external crates without explicit approval.
- **Safety & hygiene:** zero `unsafe` outside `norma-sys`, zero production `.unwrap()` (escape hatch `// INVARIANT:` only when proven), zero production `#[allow(dead_code)]`, zero Clippy warnings (`-D warnings`).
- **Release parity:** keep `Cargo.toml`, `README.md`, `README.zh-CN.md`, `docs/linux-preview.md`, and `site/public/index.html` aligned on version, `.pyz` links, SHA-256 digest, and key commands.
- **Data & privacy:** use disposable stores (`mktemp -d`) and synthetic fixtures only. Never commit real stores, credentials, personal data, or private environment details.
- **No gate weakening:** fix root causes rather than relaxing `arch-check.sh`, `check-rust-l1.sh`, or `check-release-parity.py`.
