# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![License](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [简体中文](README.zh-CN.md)

**Local memory for AI agents that need to know when a fact has changed.** Norma v2 is a pure **Blood** (`0.0.26`) Causal Merkle-DAG memory engine (`State = fold(Log)`) with **zero `unsafe`**, **zero FFI**, and compiler-enforced capabilities. It turns facts, rules, procedures, and evidence into deterministic, KV-cached `NORM/2` context within a hard token budget — with zero model, embedding service, or API key on the default read path.

Your API moves from port `8080` to `9090`. Later, another tool reports `7070`. Which port should the agent use?

- Link `9090` to the claim it replaces (`--causes`). The next projection returns `svc:api.port = "9090"` and excludes `8080`.
- Write `7070` without naming the state you observed. Norma's DAG fold automatically flags `Contested` (`|F(slot)| > 1`) and emits a value-free `!CONFLICT ... => ARBITRATION_REQUIRED` marker until resolved by a merge claim covering both tips.

[Try the CLI](#try-the-cli) · [Connect over MCP](#connect-over-mcp) · [Architecture](#architecture) · [Reproduce the results](#reproduce-the-results) · [Roadmap](ROADMAP.md)

**[Source preview](docs/source-preview.md).** Use synthetic data in a disposable store on a trusted, single-user machine. Read [Security and privacy](SECURITY.md) before importing anything.

## Latest development update · December 29, 2026

The [v2.1 engineering update](https://github.com/veritaswiki/Norma/commit/693dbd9c0e5ddc4beaf8e870fcb9aecb74f297b5) advances the Blood-based v2 source preview (workspace version `2.0.0`); it is not a new published release.

- **Incremental indexing and projection:** incrementally maintained index, delta context, point-in-time replay and cached active anchors.
- **Storage and concurrency:** chunked v3 snapshots, read-only concurrent access, blob-aware CRDT synchronization and fail-closed recovery.
- **Native MCP:** four flat-schema tools for claims, projection, provenance and inspection; the default read path remains local and model-free.

**Release status:** source preview only. The project reports 21/21 local gates and 720 simulated crash-recovery checks in the results below. The [clean GitHub Actions run](https://github.com/veritaswiki/Norma/actions/runs/52507852019) stopped at frozen dependency verification before downstream tests; these local results have not yet been independently reproduced in that run. Historical Rust benchmark scores and the downloadable v0.4.4 preview are not v2 results. Use a fresh store; legacy stores are not migration-compatible.

### Published Binary Preview (v0.4.4)

**[Linux x86-64 Preview 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [Interactive demo and video](https://norma.wiki/) · [Install, connect Codex or uninstall](docs/linux-preview.md) · [MCP client checks](docs/clients.md)

Run in Bash with Python 3.9+, glibc 2.39+, libgcc_s, curl, and sha256sum to verify and run the published `0.4.4` preview in a temporary directory:

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS on Apple Silicon](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`.

**[Native Linux MCP bundle](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · Choose the `.mcpb` file for clients with native bundle support.

## Try the CLI (Norma v2.0.0 from source)

You need Git, Blood `0.0.26`, Clang 16+, Bash, and `jq`.

```bash
git clone https://github.com/veritaswiki/Norma.git
cd Norma
blood build --release norma_cli.main -o target/release/norma
```

Record the first claim, supersede it causally, then simulate an uncoordinated conflicting write:

```bash
DATA_DIR=$(mktemp -d)
norma() { ./target/release/norma --data-dir "$DATA_DIR" "$@"; }

old=$(norma claim --space default --slot svc:api.port --value 8080 --trust verified --evidence demo:8080 --json | jq -er .claim.id)
norma claim --space default --slot svc:api.port --value 9090 --trust verified --evidence demo:9090 --causes "$old" --json | jq .superseded_ids
norma project --space default --query 'svc:api port' --max-tokens 256 --json | jq -r .full_text

# Independent writer with no causal parent -> Contested fork
norma claim --space default --slot svc:api.port --value 7070 --trust verified --evidence demo:7070 --json | jq .conflict_id
norma project --space default --query 'svc:api port' --max-tokens 256 --json | jq -r .full_text
```

Other native v2 verbs: `norma deref <id> --provenance --json`, `norma inspect --doctor --json`, `norma project --since-seq <seq>` (causal delta projection), `norma project --as-of-ms <ms|ISO>` (point-in-time replay), `norma admin sync <other-dir-or.jsonl>` (blob-aware CRDT multi-agent convergence), `norma admin compact`, `norma admin export --format jsonl|backup|markdown --out <path>`, and `./scripts/package-linux.sh` (deterministic Linux `.pyz` + `.mcpb` packaging).

## Connect over MCP

Configure any local stdio MCP client to run `target/release/norma` with `["--data-dir", "/abs/path/to/store", "mcp"]` (supports `lazy_lock` multi-client coexistence, `--read-only` / `chmod 0500` stores, and `--workspace-dir` anchor confinement). Norma v2 exposes **4 flat-schema native tools** with property descriptions and enums: `mem_claim`, `mem_project`, `mem_deref`, and `mem_inspect`. See the [runnable Python MCP walkthrough](docs/mcp.md).

## Architecture

Norma v2 collapses the engine into **5 Blood packages** with compiler-enforced capabilities (`0` `unsafe`, `0` FFI):

| Package | `caps` | Role |
| --- | --- | --- |
| `packages/norma_core` | `[]` | Pure Causal Merkle-DAG (`fold_space`, `as_of_ms` time travel, `Anc_E0` anti-laundering, CRDT `merge_claim_logs`), lazy table-driven 28-class redactor, EN/ZH concept synsets & SymSpell/trigrams, `RegionDigest` anchors, scope-lattice shadowing, and KV-cached/delta `NORM/2` projector. |
| `packages/norma_store` | `[.Fs, .Clock]` | Linear `Store`, `ReadOnlyFs` / `FaultFs`, 3-file persistence (`norma.log`, chunked zstd v3 `norma.snap`, `norma.blobs`), `lazy_lock` + seqlock RO concurrency, O(1) incremental index, stat-cached active anchors, and BM25F + weighted-graph + fuzzy + MMR recall. |
| `packages/norma_mcp` | `[.Fs, .Clock, .Stdio]` | Bounded 256 KiB NDJSON stdio loop (`SIGPIPE`-safe), secret firewall, compact structured wire encoder (valid JSON up to 16K tokens), and 4 flat-schema MCP tools (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`). |
| `packages/norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 orthogonal verbs (`claim`, `project`, `deref`, `inspect`, `admin`) + `mcp`, wrapping all reads in `ReadOnlyFs` with per-subcommand `--help`. |
| `packages/norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | Truth-Decay + CRDT benchmark, G01–G21 gates, `std.Tape` property tests, and `SimFs` `sim_fs_cut_sweep()` crash matrix. |

## Reproduce the results

### Project-reported local Norma v2 verification (`l0`–`l3`)

```bash
python3 -B scripts/verify-norma.py --tier l3 --include-perf --json
```

Or run `norma-eval` directly after building in `--release` mode:

```bash
blood build --release norma_eval.main -o target/release/norma-eval
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --ultra-strict --json
./target/release/norma-eval --crash-sweep --json
```

| Norma v2.0.0 (Blood `0.0.26`) verified gate | Measured result (`--release`) |
| --- | --- |
| Workspace production SLOC (zero `unsafe`, zero FFI) | **8,214 SLOC** across 5 packages (`6,489` excl. `norma_eval`, `0` lint findings) |
| Release binary (`norma`, `libc.so.6` only) | **3.23 MiB** (`3,389,856 B`), deterministic `.pyz` & `.mcpb` via `scripts/package-linux.sh` |
| `verify-memory-value.py` (`exact` / `anchor` / `paraphrase` / `translated` ZH→EN) | **12/12** · **12/12** · **12/12** · **12/12** (`6/6` hard checks) |
| Truth-Decay + CRDT benchmark (`500` updates, `20` forks, `25` echo, `10+10` drift) | **PASS** (`0` stale hits, `20/20` forks+merges, `0` drift mutations) |
| Adversarial, OOD, Perf & Security gates (`G01`–`G21`) | **21/21 PASS** (`G08` 10k `proj p99=345us`, `22 MiB RSS`; `G18` 10k mixed R/W `proj p99=510us`, `inspect p99=4us`, `50` stat-cached anchors `p99=1.42ms`, `RegionDigest` 0% false drift; `G19` OOD/3-hop/`as_of_ms`/scope-lattice/CRDT blobs; `G20` `since_seq` delta + 100% KV prefix + 16K MCP JSON; `G21` chunked v3 snap + fail-closed 0-byte + orphan sweep + `lazy_lock` RO + oracle rejection) |
| `SimFs` `sim_fs_cut_sweep()` power-loss crash matrix + `FaultFs` | **PASS** (`22` I/O edges, `720` crash-recovery checks, `0` failures) |
| MCP native 4-tool eval (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`) | **12/12** replay steps + mock OpenAI live pass, `0` schema union/ref nodes |

### Historical v0.4.3 Strict Fair Benchmarks (Rust baseline vs BM25)

Kept intact for historical reference (fixed public datasets, zero LLM / zero embedding on Phase 1; DeepSeek V4.1 Flash with `<= 4,400` token context on Phase 2):

| Benchmark | Questions | Metric | Norma v0.4.3 | BM25 | Delta |
| --- | ---: | --- | ---: | ---: | ---: |
| `PrecisionMemBench` | 77 | Accuracy | **92.21%** | 10.39% | **+81.82 pp** |
| `recall-eval` (6 slices) | 676 | micro `found@8` | **61.98%** (419/676) | 44.97% | **+17.01 pp** |
| `LegalBench-RAG` | 776 | `recall@5` | **32.93%** | 17.15% | **+15.78 pp** |
| `LongMemEval-S` | 500 | Open QA | **72.00%** (360/500) | 59.40% | **+12.60 pp** |
| `PersonaMem 32k` | 589 | MCQ | **64.86%** (382/589) | 68.93% | **-4.07 pp** |

## Program membership

<a href="https://www.nvidia.com/en-us/startups/"><img src="site/public/assets/nvidia-inception-program-badge.png" alt="NVIDIA Inception Program member badge" width="160" /></a>

Norma is a member of the [NVIDIA Inception program](https://www.nvidia.com/en-us/startups/). Membership does not imply product certification, endorsement, sponsorship, or investment.

<sub>© 2025 NVIDIA, the NVIDIA logo, and NVIDIA Inception are trademarks and/or registered trademarks of NVIDIA Corporation in the U.S. and other countries. The badge is a third-party brand asset, not covered by Norma’s Apache-2.0 license. See [NVIDIA badge guidelines](https://design.nvidia.com/partners/inception/nvidia-inception-program/member-badge).</sub>

## Contributing and license

See [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md), and [ROADMAP.md](ROADMAP.md). Licensed under [Apache-2.0](LICENSE); see [THIRD_PARTY.md](THIRD_PARTY.md).
