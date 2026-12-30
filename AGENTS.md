# Working on Norma

Norma v2 is a local pure-Blood memory engine for a trusted single user (`workspace.blood`, toolchain `0.0.26`). Start at the workspace root. Check `git status --short` and preserve unrelated edits. Use synthetic fixtures and disposable stores (`mktemp -d`). Never commit stores, credentials, private paths, personal data, or raw client logs.

## Choose checks by impact

Run the highest applicable tier. Each tier includes the preceding checks.

| Change | Automated checks | Review |
| --- | --- | --- |
| Docs, site, or configuration only | `l0` `arch-check.sh`, `blood check --frozen`, `blood lint` (0 findings), Python `stderr=PIPE` hygiene, release/MCP registry parity, and MCP docs and Codex tool parity | L0 self-check |
| Local logic, scripts, or unit tests | `l1` `blood test` across all production packages + seeded `std.Tape` property tests (`0:8`) | L1 targeted review |
| Storage, DAG fold, recall, redaction, CLI, or MCP boundary | `l2` release builds (`norma`, `norma-eval`), Truth-Decay + CRDT benchmark, G01–G10 gates, `verify-memory-value.py`, MCP tool-calling, AMB adapter, and `memory_eval` script tests | L2 independent review |
| Cross-package contracts, crash safety, retrieval/security gates, or releases | `l3` `blood test --release --seeds 0:32`, G11–G25 gates, and `SimFs` `sim_fs_cut_sweep()` power-loss crash sweep | L3 full independent audit |

Follow the [verification guide](CONTRIBUTING.md#run-the-checks) and [security review triggers](SECURITY.md#security-change-review-triggers). Use `bash scripts/fetch-blood-deps.sh` before the first frozen check. Run L3 with `--include-perf` for security, persistence and release audits.

```bash
python3 -B scripts/verify-norma.py --tier l1 --json
```

- Replace `l1` with `l0`, `l2`, or `l3`. Check exit code, `ok`, `passed`, `failed`, and `planned`.
- Always pass `--db /tmp/blood-db-<worker>` when running parallel `blood` invocations so compiler DBs never contend.
- Never relax a gate in `arch-check.sh`, `verify-norma.py`, `check-release-parity.py`, `check-mcp-registry.py`, or `norma_eval`. Fix the underlying root cause of failures.
- Keep `blood lint` strictly at `0 lint findings` across the entire workspace.

## Keep the boundaries intact

Read [the product contract](docs/PRODUCT.md) and [security policy](SECURITY.md) before changing format, product, or trust boundaries. Blood enforces package capabilities at compile time:

| Package | Compiler-enforced `caps` | Responsibility and constraints |
| --- | --- | --- |
| `norma_core` | `[]` | Pure Causal Merkle-DAG (`fold_space`, `as_of_ms`, `Anc_E0`, CRDT `merge_claim_logs`), lazy 28-class redactor (`redact_claim_payload`), EN/ZH concept synsets & SymSpell/trigrams, `RegionDigest`, scope-lattice shadowing, and KV-cached/delta `NORM/2` projector. Zero Fs/Clock/Net/Env/Stdio. |
| `norma_store` | `[.Fs, .Clock]` *(test: `.Env`)* | Linear `Store`, `ReadOnlyFs`/`FaultFs`/`MutationCountFs` layers, 3-file persistence (`norma.log`, chunked zstd v3 `norma.snap`, `norma.blobs`), `lazy_lock` and shared reader locks, incremental index (`index.blood`, `recall.blood`), modular `write.blood`/`query.blood`/`sync_admin.blood`, and stat-cached active anchors. |
| `norma_mcp` | `[.Fs, .Clock, .Stdio]` *(test: `.Env`)* | Bounded 256 KiB NDJSON stdio loop (`SIGPIPE`-safe), secret firewall (`firewall.blood`), flat schema sanitizer (`schema.blood`), compact structured wire encoder, and 4 native MCP tools (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`) in `packages/norma_mcp/v2_server.blood`. |
| `norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 orthogonal verbs (`claim`, `project`, `deref`, `inspect`, `admin`) + `mcp` (`cli.blood`, `admin.blood`, `format.blood`), wrapping all read paths in `ReadOnlyFs`. Independent of `norma_eval`. |
| `norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | Truth-Decay + CRDT benchmark, G01–G25 adversarial/OOD/perf/security gates (`gates_core.blood`, `gates_strict.blood`, `scorecard.blood`), `std.Tape` property suites, and `SimFs` `sim_fs_cut_sweep()` power-loss proof. |

Hard invariants:
- **Zero `unsafe`**, **zero FFI (`allow_ffi`/`extern service`/`@ptr`/`std.os.Libc`)**, **zero `.Net`/`.Db`**.
- External locked packages in `package.lock` are limited to the 6 pure Blood packages: `bitmap`, `graph`, `jsonrpc`, `regex`, `trie`, `verify`.
- Keep manual redacted `impl std.Show` on `Claim`, `CoreError`, `StoreError`, and `CliError` free of raw values, secrets, credentials, and private paths.

## Prepare a release

Follow [the release checklist](docs/preview-release.md). Keep versions consistent across all five packages and use the locked dependencies. The current source builds 2.0.0. Keep public URLs, registry metadata and digests pinned to the published 0.4.4 artifacts until an authorized release is verified. Never fabricate checksums or replace a released tag.
