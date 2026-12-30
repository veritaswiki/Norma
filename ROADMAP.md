# Norma Roadmap

Norma v2 (pure Blood `0.0.26`) collapses the engine into a 5-package **Causal Merkle-DAG** (`State = fold(Log)`) with zero `unsafe`, zero FFI, compiler-enforced capabilities, 4 flat-schema native MCP tools, 5 orthogonal CLI verbs, hybrid EN/ZH concept + trigram + graph retrieval, CRDT multi-agent log sync, and exhaustive `SimFs` `sim_fs_cut_sweep()` power-loss crash verification.

## Post-2.0.0 Priorities

[中文开发计划与验收标准](docs/development-plan.zh-CN.md)

1. **Multi-platform v2 binary previews & MCPB release.** Cut signed Linux x86-64 and macOS Apple Silicon `.pyz` archives and a 4-tool `.mcpb` native bundle for `v2.0.0`, verifying deterministic clean rebuilds and updating `packaging/mcp-registry/server.json`, `packaging/mcpb/manifest.json`, `site/public/index.html`, and release guides together.
2. **Public QA & long-context re-benchmarking.** Re-run Phase 1 (`PrecisionMemBench`, `recall-eval`, `LegalBench-RAG`) and Phase 2 (`LongMemEval-S`, `PersonaMem 32k`) using the Norma v2 batch-MCP `packaging/amb-adapter` and `scripts/memory_eval` suites while preserving the frozen `v0.4.3` scores as historical baseline.
3. **Encrypted peer CRDT transport (opt-in tooling outside core).** Keep `norma_core` (`caps: []`) and `norma_store` (`[.Fs, .Clock]`) strictly network-free while enabling optional offline/file-sync workflows over `norma admin export` / `norma admin sync` across multi-agent sessions.
4. **Expanded domain concept synsets & corpus stress testing.** Measure paraphrase and cross-lingual recall across additional engineering domains (observability, networking, frontend, data engineering) with zero external model dependencies and zero distractor false positives.

## Completed in v2.0.0

- **Causal Merkle-DAG kernel & split-secret firewall (`norma_core`, `caps: []`):** Content-addressed `Claim` nodes, pure `fold_space`, algebraic `Contested` forks, Git-merge arbitration, `Anc_E0` disjoint-session anti-laundering, stale-resurrection blocking, unbiased CRDT `merge_claim_logs`, 28-class lazy redactor with cross-field `redact_claim_payload`, and 184 EN/ZH concept synsets.
- **Self-healing reality anchors, O(1) incremental index & minimal storage (`norma_store`, `[.Fs, .Clock]`):** 3 on-disk files (`norma.log`, chunked zstd v3 `norma.snap`, `norma.blobs`) with `ReadOnlyFs` zero-mutation enforcement, incremental posting removal (`unindex_single_doc`) + `O(K log K + N)` sorted truth-table merge, space-scoped idempotency, live `FileDigest` / `RegionDigest` / `LeaseUntilMs` drift checks, and `SimFs` exhaustive crash-edge verification.
- **Lean 4-tool MCP, 5-verb CLI & 25-gate eval suite (`norma_mcp`, `norma_cli`, `norma_eval`):** `claim`/`project`/`deref`/`inspect`/`admin` + `mcp`, 4 flat Draft 2020-12 JSON Schema MCP tools with 32-item JSON-RPC 2.0 batching, and deterministic `G01`–`G25` verification gates.

If you can reproduce an issue outside the current suites, open a minimal synthetic repro following [CONTRIBUTING.md](CONTRIBUTING.md#report-a-problem).
