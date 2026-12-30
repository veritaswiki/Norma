# Norma roadmap

[中文进度与验收记录](docs/development-plan.zh-CN.md) · [Source preview](docs/source-preview.md) · [Verification tiers](CONTRIBUTING.md#run-the-checks)

## Where the project stands · 2026-12-30

**The workspace builds 2.0.0. The [published preview](docs/linux-preview.md) is 0.4.4.** They use different stores and MCP contracts. Keep the published checksums, registry and website tied to the downloadable bytes until a release is approved. Use a fresh data directory for v2. There is no automatic NMG1 conversion.

| Workstream | What is working locally | Next acceptance step |
| --- | --- | --- |
| v2.2 & post-audit integration | Candidate `bc47bda` (2026-12-30) incorporates `main` (`a0d02d4`) plus post-review fixes across persistence/compaction-safe reads, logical-history session idempotency, structured MCP bounds, `since_seq` future/drift deltas, AMB Fact/Blob hydration, and expanded `FaultFs`/`SimFs`. Linux `l3 --include-perf --include-offline-sync` passed `31/31` (`G01–G25` all `25/25`, including G22–G25). | Complete the ongoing fresh [independent L3 review](SECURITY.md#security-change-review-triggers) and human approval on `bc47bda` (not yet merged or released). |
| Causal updates and storage | Two clients can reject a stale replacement, preserve an independent fork, restart and arbitrate all tips. On `bc47bda` (2026-12-30), the 39-test [process suite](scripts/test_client_consistency.py), 17-test AMB suite, Linux restart probe (`50` stores, `8,750` pairs, `0` diffs) and 4-client load (`45` cases, `45,000` requests, `0` timeouts/drops) passed. | Complete independent review of persistence, locking, filesystem guards and MCP boundaries under [SECURITY.md](SECURITY.md). |
| Linux candidate | On `bc47bda` (2026-12-30), fresh-compiler/cache clean rebuilds on the same Linux host produced 5 byte-identical files (binary, zipapp, native MCPB and checksums); [installer](docs/source-preview.md#test-a-local-linux-candidate), Codex 4-tool lifecycle, rollback and uninstall checks passed. | Repeat clean rebuilds on a separate second Linux release host and via GitHub Actions; retain build records, signatures, exact archive digests and release approval. |
| macOS Apple Silicon | On `bc47bda` (2026-12-30), two clean native builds on hosted macOS `26.6.2` (`Darwin arm64`, Blood `0.0.26`) produced byte-identical preview archives; checksum, `codesign --verify --strict` and arm64 UUID passed; `41` client+UUID and `17` AMB tests passed (`0` skipped, exit `0`); isolated Codex CLI `0.180.0` install, duplicate-registration guard, 4-tool calls, restart readback, failed-install rollback, unregister and data-preserving uninstall passed (separate from earlier `08575c3`). | Run the [manual release workflow](.github/workflows/release-preview.yml) on a GitHub Actions macOS runner, add macOS L3/crash coverage if required for release, and perform Developer ID signing and Apple notarization separately (`codesign --verify --strict` is not notarization). |
| Retrieval | [Bilingual controls](docs/domain-recall.md) cover observability, networking, frontend and data engineering. The state suite checks rankings, rendered text and decisions after a restart across 20 spaces. | Evaluate independently authored queries, ambiguous and absent facts, and context cost. Keep the tuned synthetic sets separate from public benchmarks. |
| Peer exchange | [Local JSONL and directory workflows](docs/offline-sync.md) preserve reachable blobs and conflicts. An opt-in GnuPG rehearsal (also available via `verify-norma.py --include-offline-sync`) checks sender identity, decryption and replay using disposable keys. | Review the trust model, key lifecycle, reconciliation and recovery before offering a production transport. Keep networking outside the engine. |

## Release sequence

1. **Review and reproduce.** On `bc47bda` (2026-12-30), Linux L3 with performance and offline-sync gates (`31/31`), same-host Linux clean rebuilds, and hosted macOS dual native builds have passed. Complete the independent L3 audit and human review, retain quiet-host G08 samples, run GitHub Actions CI and a second Linux release host rebuild, and perform Developer ID signing and Apple notarization. CI or a local/hosted engineering test alone does not authorize publication.
2. **Stage a reviewed release.** Follow the [release checklist](docs/preview-release.md). Verify downloads from a fresh host. Coordinate the four-tool manifest, [registry entry](packaging/mcp-registry/README.md), website, installation guides and checksums. Keep 0.4.4 recovery instructions available.
3. **Re-benchmark v2.** Preserve [v0.4.3 scores](README.md#reproduce-the-results). Pin permitted data, versions, splits, budgets and baselines for PrecisionMemBench, recall-eval and LegalBench-RAG. Separate evidence retrieval, clipping and generated answers. The [session adapter](docs/session-eval.md) has synthetic coverage. LongMemEval-S and PersonaMem 32k need their own provenance checks. Obtain approval for any external model, data transfer or paid run.

## Architecture to preserve

- Five pure Blood 0.0.26 packages and six locked dependencies. The capability checks prohibit network access, database access, FFI and unsafe code.
- Immutable causal claims, deterministic folding, explicit conflict resolution, scope shadowing and live reality anchors. Protect the current claim ID format.
- Local log, chunked snapshot, blob storage and lock file. Fail closed on incompatible formats and preserve the store on read-only paths.
- Four native stdio MCP tools, five CLI verbs plus the MCP launcher, and a separate evaluation package. See the [product contract](docs/PRODUCT.md).

Please report regressions with a [minimal synthetic reproduction](CONTRIBUTING.md#report-a-problem).
