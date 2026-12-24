# Norma Product Contract

Norma is a local pure-Rust memory engine for AI agents that must know when a fact has changed. It turns typed facts (`state`, `operator`, `guard`), rules, and provenance into deterministic, token-budgeted `NORM/1` context (`FROZEN_PREFIX`, `LAZY_HANDLES`, `SCOPED_DELTA`) with zero model, embedding service, or API key on the default read path.

## Target Users

- Agent developers and CLI/MCP power users running AI agents locally on a trusted, single-user machine.
- Evaluators running reproducible, model-independent retrieval and truth-decay benchmarks (`norma-eval`).

## Core Task Flows

1. **Fact lifecycle & conflict detection (CLI / MCP):** Assert atoms with witness provenance (`norma assert` / `mem_assert`), replace stale values explicitly via `supersedes_id`, `frame_id`, or `read_cut_seq`, and surface uncoordinated concurrent writes as `!CONFLICT` / `PROBE_REQUIRED`.
2. **Deterministic context compilation & lazy deref:** Compile scoped `NORM/1` context within a hard token ceiling (`mem_compile`, 64..=8192 tokens) with byte-identical `FROZEN_PREFIX` KV-cache reuse (`prefix_hash`), and fetch oversized `@blob` / `@atom` handles on demand (`mem_deref`, bounded `<= 16 KiB`).
3. **Local stdio MCP & standalone evaluation:** Attach local MCP clients over stdio (`norma --data-dir <dir> mcp`, tools exported in `crates/norma-server/src/schemas.rs`), inspect store health (`norma doctor` / `mem_status`), and run synthetic truth-decay and adversarial gates via `norma-eval` in `--release` mode.

## Frozen Product Boundaries

- **Incompatible storage fails explicitly (per `ROADMAP.md`):** On-disk NMG1 format changes do not promise silent migration. When a store snapshot is incompatible or tampered, Norma must return an explicit error instructing the user to rebuild a fresh store (verified by compatibility suites such as `crates/norma-store/tests/storage_compat_v042.rs`).
- **Local stdio MCP only (per `SECURITY.md`):** Single-user local **stdio MCP** is the first-class integration surface. Remote **HTTP/SSE MCP** listeners and network-shared multi-client stores are explicit Non-Goals.

## Non-Goals

- **Zero neural / embedding runtime:** No local ML/embedding crates (`ort`, `candle`, `fastembed`, etc.) and no mandatory LLM or API calls on the default read path.
- **Zero SQLite / FFI in engine:** Local pure-Rust NMG1 files and WAL only; zero `rusqlite`/`libsqlite3` and zero FFI in `norma-engine`.
- **Strict 5-crate dependency allowlist:** External Cargo dependencies remain strictly limited to `{blake3, regex, arc-swap, fst, aho-corasick}`; no `tokio`/`axum` in `norma-core`/`norma-engine`/`norma-store` and no `unsafe` outside `norma-sys`.
- **No remote multi-tenant server or at-rest crypto:** No public HTTP/SSE MCP exposure, multi-tenant auth, or application-level disk encryption (see `SECURITY.md`).

## Verification Baseline

- Single layered gate entrypoint: `python3 scripts/verify-norma.py --tier l0|l1|l2|l3 --json` (see `AGENTS.md` and `.agents/skills/verify-norma/SKILL.md`).
- Always run `norma-eval` in `--release` mode against disposable temporary stores (`mktemp -d`) and synthetic fixtures only.
