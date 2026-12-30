# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![License](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [简体中文](README.zh-CN.md)

**Local memory for AI agents that need to know when a fact has changed.** Norma v2 is a pure **Blood** (`0.0.26`) Causal Merkle-DAG memory engine (`State = fold(Log)`) with **zero `unsafe`**, **zero FFI**, and compiler-enforced capabilities. It turns facts, rules, procedures, and evidence into deterministic, KV-cached `NORM/2` context within a hard token budget — with zero model, embedding service, or API key on the default read path.

Your API moves from port `8080` to `9090`. Later, another tool reports `7070`. Which port should the agent use?

- Link `9090` to the claim it replaces (`--causes`). The next projection returns `svc:api.port = "9090"` and excludes `8080`.
- Write `7070` without naming the state you observed. Norma's DAG fold automatically flags `Contested` (`|F(slot)| > 1`) and emits a value-free `!CONFLICT ... => ARBITRATION_REQUIRED` marker until resolved by a merge claim covering both tips.

[Try the CLI](#try-the-cli) · [Connect over MCP](#connect-over-mcp) · [Architecture](#architecture) · [Reproduce the results](#reproduce-the-results) · [Roadmap](ROADMAP.md) · [Offline sync](docs/offline-sync.md)

**[Source preview](docs/source-preview.md).** Use synthetic data in a disposable store on a trusted, single-user machine. Read [Security and privacy](SECURITY.md) before importing anything.

## Source preview · December 30, 2026

**The v2.2 engineering milestone still builds workspace version `2.0.0`.** It combines [retrieval and multi-client consistency work](https://github.com/veritaswiki/Norma/commit/cb8c213586d66d88e99e65ebdd51c5c372961728) with [v2.2 storage, MCP and evaluation changes](https://github.com/veritaswiki/Norma/commit/0253aad03eb8d4da2f1b048b7bf42b53d0ac0cf2).

- Causal writes replace the claims they name. Clients reject stale updates and preserve independent forks for arbitration.
- The index supports incremental updates and historical replay. Readers can share a private store with a writer. Offline sync checks referenced blobs before appending.
- Four local MCP tools write, project, dereference and inspect claims. Inline blobs pass through redaction before the store generates previews.

An [earlier main CI run](https://github.com/veritaswiki/Norma/actions/runs/52690429267) stopped at a missing dependency receipt. The build now verifies the compiler and fetches locked dependencies before frozen checks. The results below are local synthetic tests. Historical Rust scores are listed separately.

**Choose the matching client.** The download below is the published 0.4.4 preview with seven tools and NMG1 storage. The CLI, four-tool MCP and evaluation examples use the 2.0.0 source tree. Start with a new directory and follow the [compatibility notes](docs/source-preview.md#compatibility-limits) for an existing store.

### Published Binary Preview (v0.4.4)

**[Linux x86-64 Preview 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [Interactive demo and video](https://norma.wiki/) · [Install, connect Codex or uninstall](docs/linux-preview.md) · [MCP client checks](docs/clients.md)

Run in Bash with Python 3.9+, glibc 2.39+, libgcc_s, curl, and sha256sum to verify and run the published `0.4.4` preview in a temporary directory:

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS on Apple Silicon](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`.

**[Native Linux MCP bundle](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · Choose the `.mcpb` file for clients with native bundle support.

## Try the CLI

To build Norma v2.0.0 from source, you need Git, Blood `0.0.26`, Clang 16+, Python 3.11+, Bash and `jq`. The first fetch needs network access to the locked dependencies.

```bash
git clone https://github.com/veritaswiki/Norma.git
cd Norma
bash scripts/fetch-blood-deps.sh
mkdir -p target/release
blood build --frozen --release norma_cli.main -o target/release/norma
```

The following example replaces a port, creates a conflict, then merges both tips using a verified value. Each call starts a new process. The subshell removes the temporary store on exit.

```bash
(
  set -euo pipefail
  store=$(mktemp -d)
  trap 'rm -rf -- "$store"' EXIT
  demo_norma() { ./target/release/norma --data-dir "$store" "$@" --json; }
  demo_port() { demo_norma claim --space default --slot svc:api.port --value "$1" --trust verified --evidence "demo:$1" "${@:2}"; }
  demo_context() { demo_norma project --space default --query 'svc:api port' --max-tokens 256 | jq -r .full_text; }

  old=$(demo_port 8080 | jq -er .claim.id)
  demo_port 9090 --causes "$old" | jq .superseded_ids
  demo_context

  demo_port 7070 | jq -er .conflict_id
  demo_context

  tips=$(demo_norma inspect --space default --contested |
    jq -er '.contested[] | select(.slot == "svc:api.port") | .tip_ids | join(",")')
  merged=$(demo_port 9443 --causes "$tips" | jq -er .claim.id)
  demo_context
  demo_norma deref "$merged" --provenance | jq -r '.provenance[].id'
)
```

The three projections show `9090`, a value-free `!CONFLICT … ARBITRATION_REQUIRED` marker, then `9443`. The example assumes an independent check confirmed `9443`. Verify the actual value before merging all current tips. On `stale resurrection blocked`, project again and review the latest value and `head_seq`. See [two clients and a restart](docs/mcp.md#two-clients-and-a-restart).

Other native v2 verbs: `norma deref <id> --provenance --json`, `norma inspect --doctor --json`, `norma project --since-seq <seq>` (causal delta projection), `norma project --as-of-ms <ms|ISO>` (point-in-time replay), `norma admin sync <other-dir-or.jsonl>` (blob-aware CRDT multi-agent convergence), `norma admin compact`, `norma admin export --format jsonl|markdown --out <path|->`, `norma admin export --format backup --out <directory>`, `norma admin bench` (disposable store by default), and `./scripts/package-linux.sh` (deterministic Linux `.pyz` + `.mcpb` packaging).

## Connect over MCP

Configure any local stdio MCP client to run `target/release/norma` with `["--data-dir", "/abs/path/to/store", "mcp"]` (supports 32-item JSON-RPC 2.0 batching, `lazy_lock` multi-client coexistence, `--read-only` / `chmod 0500` stores, `--durability normal|full|bulk`, and `--workspace-dir` anchor confinement). Norma v2 exposes **4 flat-schema native tools** with property descriptions and enums: `mem_claim`, `mem_project`, `mem_deref`, and `mem_inspect`. See the [runnable Python MCP walkthrough](docs/mcp.md).

## Architecture

![Norma v2 pure-Blood Causal Merkle-DAG pipeline](docs/architecture.svg)

Norma v2 collapses the engine into **5 Blood packages** with compiler-enforced capabilities (`0` `unsafe`, `0` FFI):

| Package | `caps` | Role |
| --- | --- | --- |
| `packages/norma_core` | `[]` | Pure Causal Merkle-DAG (`fold_space`, `as_of_ms` time travel, `Anc_E0` anti-laundering, unbiased CRDT `merge_claim_logs`), lazy 28-class redactor (`redact_claim_payload` split-secret firewall), 199 EN/ZH concept synsets & SymSpell/trigrams, `RegionDigest` anchors, scope-lattice shadowing, and KV-cached/delta `NORM/2` projector. |
| `packages/norma_store` | `[.Fs, .Clock]` | Linear `Store`, `ReadOnlyFs` / `FaultFs` / `MutationCountFs`, 3-file persistence (`norma.log`, chunked zstd v3 `norma.snap`, `norma.blobs`), per-transaction writer locks and shared reader locks, incremental index with posting removal and ordered merging, stat-cached active anchors, and BM25F + weighted-graph + fuzzy + concept-aware MMR recall. |
| `packages/norma_mcp` | `[.Fs, .Clock, .Stdio]` | Bounded 256 KiB NDJSON stdio loop (`SIGPIPE`-safe, 32-item JSON-RPC 2.0 batching), ingress/egress secret firewall, flat Draft 2020-12 schema sanitizer, bounded JSON tool payloads (32 KiB for projection and 16 KiB for other tools), and 4 native MCP tools (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`). |
| `packages/norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 orthogonal verbs (`claim`, `project`, `deref`, `inspect`, `admin`) + `mcp`, wrapping all reads (and `mcp --read-only`) in `ReadOnlyFs` with per-subcommand `--help`. |
| `packages/norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | Truth-Decay + CRDT benchmark, G01–G25 gates (`gates_core.blood`, `gates_strict.blood`), `std.Tape` property tests, and `SimFs` `sim_fs_cut_sweep()` crash matrix. |

## Reproduce the results

### Project-reported local Norma v2 verification (`l0`–`l3`)

```bash
python3 -B scripts/verify-norma.py --tier l3 --include-perf --json
python3 -B -m scripts.memory_eval.domain_recall --check
```

Or run `norma-eval` directly after building in `--release` mode:

```bash
blood build --frozen --release norma_eval.main -o target/release/norma-eval
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --ultra-strict --json
./target/release/norma-eval --crash-sweep --json
```

These local checks use a Linux release build with Blood `0.0.26` and synthetic data. See the [verification record](docs/development-plan.zh-CN.md) for conditions and outstanding work.

| Check | Result |
| --- | --- |
| CLI and stdio MCP processes | 26 tests covering concurrent updates, arbitration, read-only access, restarts, legacy rejection, paged reads and offline sync |
| Client protocol | All four v2 tools exercised through Codex with a restart check. 11 AMB adapter tests passed |
| Memory value | 12/12 each for exact, anchor, paraphrase and translated queries. 6/6 hard checks |
| [Domain retrieval](docs/domain-recall.md) | 48/48 first and visible. 0/16 false matches on negative queries. Fixed 256-token budget |
| [State replay](docs/domain-recall.md) | 360/360 decisions in both projection modes. No ranking or context changes after restart. Separate phrasing controls scored 38/40 first and 40/40 in the top five |
| Truth-Decay and CRDT | Zero stale hits after 500 updates. All 20 forks and merges passed |
| G01–G25 and simulated power loss | 25/25 gates passed. 22 I/O edges and 720 recovery checks |
| [Local Linux candidate](docs/source-preview.md#test-a-local-linux-candidate) | Clean rebuilds on the same toolchain. Binary and dependency inventory checked across `.pyz` and `.mcpb` |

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

See [CONTRIBUTING.md](CONTRIBUTING.md) and [ROADMAP.md](ROADMAP.md). Licensed under [Apache-2.0](LICENSE); see [THIRD_PARTY.md](THIRD_PARTY.md).
