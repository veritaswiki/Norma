# Working on Norma

Norma is a local Rust memory engine for a trusted single user. Start at the
workspace root. Check `git status --short` and preserve unrelated edits.
Use synthetic fixtures and disposable stores (`mktemp -d`). Never commit
stores, credentials, private paths, personal data or raw client logs.

## Choose checks by impact

Run the highest applicable tier. Each tier includes the preceding checks.
Lowercase tiers run scripts. Uppercase tiers describe the separate Puck review.

| Change | Automated checks | Review |
| --- | --- | --- |
| Docs, site or configuration only | `l0` format, architecture, Rust safety, release parity and MCP docs | L0 self-check |
| Local logic, scripts or tests | `l1` Clippy and production crate tests | L1 targeted review |
| Storage, compiler, recall, redaction or MCP boundary | `l2` release build, truth decay, G01–G10, memory value and offline MCP tests | L2 independent review |
| Unsafe code in `norma-sys`, cross-crate contracts, releases or supply chain | `l3` release evaluation tests and G11–G17 | L3 full independent audit |

Use [CONTRIBUTING.md](CONTRIBUTING.md) for prerequisites. For example, run
the production checks with

```bash
python3 -B scripts/verify-norma.py --tier l1 --json
```

- Replace `l1` with the selected tier. Check the exit code, `ok`, `passed`,
  `failed` and `planned`. Reproduce failures directly and rerun the tier
  after fixes. Report skipped checks, unavailable packs and environment limits.
- Run `norma-eval` only with `--release`. Add `--include-perf` to `l3` only on
  an idle host when hardware-sensitive measurements are explicitly requested.
- On Linux hosts that deny `io_uring_setup`, prefix the command with
  `NORMA_DISABLE_URING=1` to exercise the portable `pread` backend. Label that
  result explicitly. Verify native Linux I/O separately with the variable unset.
- For user-visible changes, run the matching [feature checks](.agents/skills/verify-norma/references/feature-map.md).
  See [verify-norma](.agents/skills/verify-norma/SKILL.md) for the full workflow.
  Preserve the gates in `arch-check.sh`, `check-rust-l1.sh` and
  `check-release-parity.py`. Fix the underlying cause of failures.

## Keep the boundaries intact

Read [the product contract](docs/PRODUCT.md) and [security policy](SECURITY.md)
before changing format, product or trust boundaries.

| Crate | Responsibility and constraints |
| --- | --- |
| `norma-core` | Deterministic compilation, redaction, tokenization and canonical wire format. No filesystem, network, async runtime or SQLite. |
| `norma-engine` | Pure Rust NMG1 storage, WAL, postings, BM25F and graph. No SQLite, FFI or network. |
| `norma-store` | Synchronous store, recall and compilation orchestration. No Tokio or Axum. |
| `norma-sys` | Only crate allowed to use unsafe Rust. Keep `#![deny(unsafe_op_in_unsafe_fn)]`, a `// SAFETY:` explanation for every unsafe block and impl, and at most 900 production SLOC. No business or network logic. |
| `norma-server` | Local transports and stdio MCP. Define tool schemas in `crates/norma-server/src/schemas.rs`. |
| `norma-cli` and `norma-eval` | Keep the shipped CLI independent of the evaluation harness. |

Keep diagnostic summaries free of raw requests, identifiers, credentials and
private paths. Run the Rust safety check and its self-test. The warning limit
in `scripts/verify-norma.py` is zero.

Direct external Cargo dependencies are limited to `blake3`, `regex`, `arc-swap`,
`fst` (default features off) and `aho-corasick` (only `std` and `perf-literal`).
Get explicit approval for additions. Keep Clippy clean with `-D warnings`.
Avoid production `.unwrap()` unless a proven `// INVARIANT:` justifies it.
Never suppress production dead code with `#[allow(dead_code)]`.

## Prepare a preview

Follow [the release checklist](docs/preview-release.md). Match the workspace
version, package URLs, SHA-256 digests and install commands across Cargo.toml,
Cargo.lock, both READMEs, the preview guides and `site/public/index.html`.
Keep historical benchmark versions intact. Verify the native bundle against
[the registry manifest](packaging/mcp-registry/README.md). Confirm the tested
commit and exact bytes before publishing. Never replace a released tag.
