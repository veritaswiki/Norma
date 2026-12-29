# Norma Roadmap

Norma v2 (pure Blood `0.0.26`) collapses the engine into a 5-package **Causal Merkle-DAG** (`State = fold(Log)`) with zero `unsafe`, zero FFI, compiler-enforced capabilities, 4 flat-schema native MCP tools, 5 orthogonal CLI verbs, hybrid EN/ZH concept + trigram + graph retrieval, CRDT multi-agent log sync, and exhaustive `SimFs` `sim_fs_cut_sweep()` power-loss crash verification.

## Post-2.0.0 Priorities

[中文开发计划与验收标准](docs/development-plan.zh-CN.md)

1. **Multi-platform v2 binary previews & MCPB release.** Cut signed Linux x86-64 and macOS Apple Silicon `.pyz` archives and a 4-tool `.mcpb` native bundle for `v2.0.0`, verifying deterministic clean rebuilds and updating `packaging/mcp-registry/server.json`, `packaging/mcpb/manifest.json`, `site/public/index.html`, and release guides together.
2. **Public QA & long-context re-benchmarking.** Re-run Phase 1 (`PrecisionMemBench`, `recall-eval`, `LegalBench-RAG`) and Phase 2 (`LongMemEval-S`, `PersonaMem 32k`) against Norma v2's `NORM/2` active truth table and concept/trigram/graph matcher while preserving the frozen `v0.4.3` scores as historical baseline.
3. **Encrypted peer CRDT transport (opt-in tooling outside core).** Keep `norma_core` (`caps: []`) and `norma_store` (`[.Fs, .Clock]`) strictly network-free while enabling optional offline/file-sync workflows over `norma admin export` / `norma admin sync` across multi-agent sessions.
4. **Expanded domain concept synsets & corpus stress testing.** Measure paraphrase and cross-lingual recall across additional engineering domains (observability, networking, frontend, data engineering) with zero external model dependencies and zero distractor false positives.

## Completed in v2.0.0

- **Causal Merkle-DAG kernel (`norma_core`, `caps: []`):** Replaced 0.4.4's mutable multi-tier state machine with content-addressed `Claim` nodes, pure `fold_space`, algebraic `Contested` forks, Git-merge arbitration, `Anc_E0` disjoint-session anti-laundering, stale-resurrection blocking, and CRDT `merge_claim_logs`.
- **Self-healing reality anchors & minimal storage (`norma_store`, `[.Fs, .Clock]`):** Collapsed `norma-engine` + `norma-store` into 3 on-disk files (`norma.log`, zstd `norma.snap`, `norma.blobs`) with `ReadOnlyFs` zero-mutation enforcement, O(1) provenance deref, live `FileDigest` / `LeaseUntilMs` drift checks, and `SimFs` exhaustive crash-edge verification.
- **Lean 4-tool MCP & 5-verb CLI (`norma_mcp`, `norma_cli`):** Replaced 17 CLI subcommands and 7–9 overlapping MCP tools with `claim`/`project`/`deref`/`inspect`/`admin` + `mcp` and 4 flat Draft 2020-12 JSON Schema MCP tools.

If you can reproduce an issue outside the current suites, open a minimal synthetic repro following [CONTRIBUTING.md](CONTRIBUTING.md#report-a-problem).
