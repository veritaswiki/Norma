# Norma Product Contract

Norma v2 is a local pure-Blood memory engine for AI agents that must know when a fact has changed. It models memory as an immutable content-addressed **Causal Merkle-DAG** (`State = fold(Log)`) and compiles scoped facts, rules, procedures, and provenance into deterministic, token-budgeted `NORM/2` context (`[ACTIVE_TRUTHS]`, `[LAZY_HANDLES]`, `[SCOPED_DELTA]`) with zero model, embedding service, or API key on the default read path.

## Target Users

- Agent developers and CLI/MCP power users running AI agents locally on a trusted, single-user machine.
- Evaluators running reproducible, model-independent retrieval, truth-decay, CRDT convergence, and `SimFs` crash-safety benchmarks (`norma-eval`).

## Core Task Flows

1. **Causal claims & conflict detection (CLI / MCP):** Append immutable claims (`norma claim` / `mem_claim`) with `Fact`, `Rule`, `Procedure`, `Blob`, or `Retract` payloads. Replace stale values explicitly via `causes` or `read_cut_seq`. Uncoordinated competing writes on a `Single` slot automatically fork into `Contested` (`|F(slot)| > 1`) and emit value-free `!CONFLICT ... => ARBITRATION_REQUIRED` notices until merged by a claim whose `causes` cover all contested tips.
2. **Deterministic KV-cached & delta projection, time travel & bounded deref:** Project scoped `NORM/2` context within a hard token ceiling (`norma project` / `mem_project`, `64..=16384` tokens, MCP JSON payload up to 32 KiB) with byte-identical `[ACTIVE_TRUTHS]` KV prefix caching (`prefix_hash` short-circuit), causal `[DELTA_SINCE]` updates (`since_seq` + `frontier_hash`), point-in-time replay (`as_of_ms`), scope-lattice shadowing, and incrementally maintained BM25F/fuzzy/concept/weighted-graph/MMR retrieval. Fetch `@claim` / `@blob` payloads and bounded causal provenance on demand (`norma deref` / `mem_deref`, bounded `<= 16 KiB`).
3. **Live self-healing anchors, CRDT sync & local stdio MCP:** Evaluate `FileDigest`, `RegionDigest` (marker-bounded section digest), and `LeaseUntilMs` purely at read time inside `ReadOnlyFs` with stat-cached active-tip verification and zero store writes. Attach local MCP clients over stdio (`norma --data-dir <dir> mcp`, 4 flat-schema tools in `packages/norma_mcp/v2_server.blood`) with `lazy_lock` multi-client coexistence, `chmod 0500/0400` read-only store support, and `--workspace-dir` anchor confinement. Inspect store health (`norma inspect --doctor` / `mem_inspect`) and converge multi-agent logs and blobs (`norma admin sync <dir-or-jsonl>`).

## Client and transfer guarantees

- A default MCP lookup projects only qualifying matches. A miss returns empty text and zero context tokens. Full snapshots and queryless cursor synchronization are explicit choices. The response lists the claim and conflict IDs actually emitted. Truncated wire text makes its audit incomplete.
- New MCP writes default to hypotheses. Elevated trust requires an eligible declared source and visible evidence. Keep an opinion and counterpoint together. Temporary instructions need an explicit task or session scope and a bounded lease. Unanchored preferences expire for review. See the [source policy](mcp.md#writing-evidence-and-keeping-context).
- Check region and file anchors by default. An MCP client without a workspace root gets no unverifiable file facts. Opting out of file checks for diagnostics leaves leases in force.
- Match the caller's workspace, repo, user, branch, directory subtree, task and session. Acknowledging a conflict suppresses that exact notice while preserving its arbitration state and evidence gap.
- Within a space, use a cause in the same scoped slot for replacement and a cause in a different slot for derivation. A withdrawal or a trusted change of value invalidates the dependent chain at read time. A confirmation of the same value preserves the dependency. Keep history, independent forks and later same-slot corrections. Validate that derived claims stay within the scope of their sources.
- Use observed claim IDs or an observed head sequence to update a single slot. An independent observation can fork the slot. Stale replacements and future read points must fail without committing an inline blob. A partial merge cannot silently retire other tips.
- Cached replies must respect the requested space, scope, entities, head sequence, anchor state and lease window. Keep retired documents out of ranking statistics. If a compact MCP response clips the ranked list or context, signal truncation.
- JSONL includes selected claims and reachable blobs. File and stdout exports agree. Validate selected blob references before applying a bundle. A backup covers the full store and requires a new destination. Space selection is a filter. Separate trust boundaries require separate stores and filesystem permissions.
- Check an inline attachment in the context of its slot before deriving a preview or content ID. If an existing blob cannot be safely reused under a new slot, reject the reference. A strict transfer verifies the selected claims and blobs before the first append.

## Frozen Product Boundaries

- **Fail-closed storage format:** On-disk stores use 3 files (`norma.log`, chunked zstd v3 `norma.snap`, `norma.blobs`) plus `norma.lock` in `0700`/`0600` private directories. Corrupt, tampered, empty 0-byte, or incompatible snapshots (including legacy formats) must fail closed with an explicit `"rebuild required"` error.
- **Local stdio MCP only (per `SECURITY.md`):** Single-user local **stdio MCP** is the first-class integration surface. Remote HTTP/SSE listeners and multi-tenant network servers are explicit Non-Goals.
- **Compiler-enforced capability lattice:** Blood enforces package capabilities at compile time: `norma_core` (`caps: []`), `norma_store` (`[.Fs, .Clock]`), `norma_mcp` (`[.Fs, .Clock, .Stdio]`), `norma_cli` (`[.Fs, .Clock, .Env, .Stdio]`), `norma_eval` (`[.Fs, .Clock, .Env, .Stdio, .Process]`). Zero `unsafe`, zero FFI, zero `.Net`/`.Db`.

## Non-Goals

- **Zero neural / embedding runtime:** No ML models, embedding services, or mandatory LLM/API calls on the default read path.
- **Zero SQLite / FFI / `unsafe`:** Pure Blood `0.0.26` storage and kernel with 6 locked pure external packages (`bitmap`, `graph`, `jsonrpc`, `regex`, `trie`, `verify`).
- **No remote multi-tenant server or at-rest crypto:** No public HTTP/SSE MCP exposure, multi-tenant auth, or application-level disk encryption (see `SECURITY.md`).

## Verification Baseline

- Single layered gate entrypoint: `python3 -B scripts/verify-norma.py --tier l0|l1|l2|l3 --json` (see [verification tiers](../CONTRIBUTING.md#run-the-checks)).
- Always run `norma-eval` built with `--release` against disposable temporary stores and synthetic fixtures only.
