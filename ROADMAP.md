# Norma roadmap

[中文进度与验收记录](docs/development-plan.zh-CN.md) · [Source preview](docs/source-preview.md) · [Verification tiers](CONTRIBUTING.md#run-the-checks)

## Where the project stands · 2026-12-30

**The workspace builds 2.0.0. The [published preview](docs/linux-preview.md) is 0.4.4.** They use different stores and MCP contracts. Keep the published checksums, registry and website tied to the downloadable bytes until a release is approved. Use a fresh data directory for v2. There is no automatic NMG1 conversion.

| Workstream | What is working locally | Next acceptance step |
| --- | --- | --- |
| v2.2 & post-audit integration | Incorporates `main` (`a0d02d4`) plus post-review fixes across persistence/compaction-safe reads, logical-history session idempotency, structured MCP bounds, `since_seq` future/drift deltas, AMB Fact/Blob hydration, and expanded `FaultFs`/`SimFs`. G22–G25 exercise index churn, scoped retries, strict sync, bilingual recall, redaction and exports. | Run a fresh [independent L3 review](SECURITY.md#security-change-review-triggers) on the remediated revision. |
| Causal updates and storage | Two clients can reject a stale replacement, preserve an independent fork, restart and arbitrate all tips. The 39-test [process suite](scripts/test_client_consistency.py) also checks concurrent compaction reads, compaction-surviving idempotency vs store replacement, structured MCP caps, anchor/lease deltas, read-only and interrupted stores, pagination, scoped transfer and simultaneous two-way sync. The AMB adapter suite passes 17 tests. | Fresh independent review of persistence, locking, filesystem guards and MCP boundaries under [SECURITY.md](SECURITY.md). |
| Linux candidate | Build a frozen Blood executable, zipapp and four-tool native MCPB. Check the same binary and dependencies in both. [Test the installer](docs/source-preview.md#test-a-local-linux-candidate) in disposable homes alongside the old preview. | Repeat on the remediated revision on a separate release host. Retain the build record, signatures and exact archive digests. |
| macOS Apple Silicon | Pinned compiler bootstrap (including offline-verified Linux and Darwin arm64 `0.0.26` binary checksums), staging, deterministic UUID and ad hoc signing checks are in the [manual workflow](.github/workflows/release-preview.yml). | Run two clean native builds on a real matching macOS runner image. Test install, restart, failed upgrade, rollback and uninstall. Verify signing identity separately. |
| Retrieval | [Bilingual controls](docs/domain-recall.md) cover observability, networking, frontend and data engineering. The state suite checks rankings, rendered text and decisions after a restart across 20 spaces. | Evaluate independently authored queries, ambiguous and absent facts, and context cost. Keep the tuned synthetic sets separate from public benchmarks. |
| Peer exchange | [Local JSONL and directory workflows](docs/offline-sync.md) preserve reachable blobs and conflicts. An opt-in GnuPG rehearsal (also available via `verify-norma.py --include-offline-sync`) checks sender identity, decryption and replay using disposable keys. | Review the trust model, key lifecycle, reconciliation and recovery before offering a production transport. Keep networking outside the engine. |

## Release sequence

1. **Review and reproduce.** Run L3 with performance gates on a quiet host. Retain individual G08 results, verify all crash cuts and address any independent audit findings. Repeat deterministic Linux and macOS builds. CI or a local test alone does not authorize publication.
2. **Stage a reviewed release.** Follow the [release checklist](docs/preview-release.md). Verify downloads from a fresh host. Coordinate the four-tool manifest, [registry entry](packaging/mcp-registry/README.md), website, installation guides and checksums. Keep 0.4.4 recovery instructions available.
3. **Re-benchmark v2.** Preserve [v0.4.3 scores](README.md#reproduce-the-results). Pin permitted data, versions, splits, budgets and baselines for PrecisionMemBench, recall-eval and LegalBench-RAG. Separate evidence retrieval, clipping and generated answers. The [session adapter](docs/session-eval.md) has synthetic coverage. LongMemEval-S and PersonaMem 32k need their own provenance checks. Obtain approval for any external model, data transfer or paid run.

## Architecture to preserve

- Five pure Blood 0.0.26 packages and six locked dependencies. The capability checks prohibit network access, database access, FFI and unsafe code.
- Immutable causal claims, deterministic folding, explicit conflict resolution, scope shadowing and live reality anchors. Protect the current claim ID format.
- Local log, chunked snapshot, blob storage and lock file. Fail closed on incompatible formats and preserve the store on read-only paths.
- Four native stdio MCP tools, five CLI verbs plus the MCP launcher, and a separate evaluation package. See the [product contract](docs/PRODUCT.md).

Please report regressions with a [minimal synthetic reproduction](CONTRIBUTING.md#report-a-problem).
