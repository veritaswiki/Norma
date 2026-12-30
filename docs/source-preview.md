# Norma source preview

This preview lets you build Norma v2 (`2.0.0`, pure Blood `0.0.26`) from source, try the [CLI](../README.md#try-the-cli) or [4-tool MCP server](mcp.md), and run deterministic evaluations (`norma-eval`) on a trusted single-user machine. Start with a fresh disposable store (`mktemp -d`). Do not use production data.

The source workspace is pinned at `2.0.0` (`workspace.blood`, `package.lock`). The latest published binary preview archive is [v0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4) (see the [Linux and macOS preview guide](linux-preview.md) and [local verification instructions](../CONTRIBUTING.md#run-the-checks)).

Historical initial Rust source-preview snapshot: [commit `e8264d9c`](https://github.com/veritaswiki/Norma/tree/e8264d9c5681d9637ed8cd410b0c7cf56a633bb5) · [Benchmark results](../README.md#reproduce-the-results)

## What you can try

- Record a claim, supersede it causally via `--causes`, then submit an uncaused competing claim and inspect the value-free `!CONFLICT ... => ARBITRATION_REQUIRED` marker in `NORM/2` output.
- Project bounded KV-cached context (`64..=16384` tokens) with `known_prefix_hash` short-circuiting, incremental `since_seq` frontier deltas, `as_of_ms` time-travel replay, and O(1) `@blob` / `@claim` provenance via `deref`.
- Synchronize independent stores with blob-aware CRDT `admin sync` and verify live read-only `FileDigest` / `RegionDigest` / `LeaseUntilMs` anchor drift without mutating the store.
- Run the full [verification suite](../CONTRIBUTING.md#run-the-checks) (`l0`–`l3`, `G01`–`G25`), including `SimFs` `sim_fs_cut_sweep()` power-loss crash verification, independently of any LLM or network service.

The source tree uses `workspace.blood` and `package.lock` (6 locked pure Blood packages: `bitmap`, `graph`, `jsonrpc`, `regex`, `trie`, `verify`), built-in EN↔ZH concept synsets, and a separate `norma_eval` package. It ships without prebuilt binaries, external benchmark datasets, or deployment automation.

## Compatibility limits

On-disk v2 stores use 3 files (`norma.log`, chunked zstd v3 `norma.snap`, `norma.blobs`) plus `norma.lock`. Legacy `0.4.x` (`NMG1`) snapshots and tampered or 0-byte files fail closed with `"rebuild required"`. Always test upgrades on disposable directories and keep backups private. File permissions (`0700`/`0600`) do not encrypt data, and redaction can miss novel secrets. See [Security and privacy](../SECURITY.md).

The [Apache-2.0 license](../LICENSE) covers Norma's source. Check [THIRD_PARTY.md](../THIRD_PARTY.md) before redistributing binaries or data.
