# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![License](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [简体中文](README.zh-CN.md)

**Local memory for AI agents that need to know when a fact has changed.** Norma v2 is a pure **Blood** (`0.0.26`) Causal Merkle-DAG memory engine (`State = fold(Log)`) with **zero `unsafe`**, **zero FFI**, and compiler-enforced capabilities. It turns facts, rules, procedures, and evidence into deterministic, KV-cached `NORM/2` context within a hard token budget — with zero model, embedding service, or API key on the default read path.

Your API moves from port `8080` to `9090`. Later, another tool reports `7070`. Which port should the agent use?

- Link `9090` to the claim it replaces (`--causes`). The next projection returns `svc:api.port = "9090"` and excludes `8080`.
- Write `7070` without naming the state you observed. Norma's DAG fold automatically flags `Contested` (`|F(slot)| > 1`) and emits a value-free `!CONFLICT ... => ARBITRATION_REQUIRED` marker until resolved by a merge claim covering both tips.

[Try the CLI](#try-the-cli) · [Connect over MCP](#connect-over-mcp) · [Architecture](#architecture) · [Reproduce the results](#reproduce-the-results) · [Roadmap](ROADMAP.md)

**[Source preview](docs/source-preview.md).** Use synthetic data in a disposable store on a trusted, single-user machine. Read [Security and privacy](SECURITY.md) before importing anything.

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

Other native v2 verbs: `norma deref <id> --provenance --json`, `norma inspect --doctor --json`, `norma admin sync <other.jsonl>` (CRDT multi-agent convergence), `norma admin compact`, and `norma admin export --format jsonl|backup|markdown --out <path>`.

## Connect over MCP

Configure any local stdio MCP client to run `target/release/norma` with `["--data-dir", "/abs/path/to/store", "mcp"]`. Norma v2 exposes **4 flat-schema native tools**: `mem_claim`, `mem_project`, `mem_deref`, and `mem_inspect`. See the [runnable Python MCP walkthrough](docs/mcp.md).

## Architecture

Norma v2 collapses the engine into **5 Blood packages** with compiler-enforced capabilities (`0` `unsafe`, `0` FFI):

| Package | `caps` | Role |
| --- | --- | --- |
| `packages/norma_core` | `[]` | Pure Causal Merkle-DAG (`fold_space`, `Anc_E0` anti-laundering, CRDT `merge_claim_logs`), table-driven 28-class redactor, EN/ZH concept synsets & trigrams, associative `TokenCounter`, and `NORM/2` KV-cached projector. |
| `packages/norma_store` | `[.Fs, .Clock]` | Linear `Store`, `ReadOnlyFs` / `FaultFs`, 3-file persistence (`norma.log`, zstd `norma.snap`, `norma.blobs`), Roaring/Radix/CSR in-memory index, O(1) provenance, and 4-signal hybrid recall. |
| `packages/norma_mcp` | `[.Fs, .Clock, .Stdio]` | Bounded 256 KiB NDJSON stdio loop, secret firewall, and 4 flat-schema MCP tools (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`). |
| `packages/norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 orthogonal verbs (`claim`, `project`, `deref`, `inspect`, `admin`) + `mcp`, wrapping all reads in `ReadOnlyFs`. |
| `packages/norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | Truth-Decay + CRDT benchmark, G01–G17 gates, `std.Tape` property tests, and `SimFs` `sim_fs_cut_sweep()` crash matrix. |

## Reproduce the results

### Local Norma v2 verification (`l0`–`l3`)

```bash
python3 -B scripts/verify-norma.py --tier l3 --json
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
| Workspace production SLOC (zero `unsafe`, zero FFI) | **6,336 SLOC** across 5 packages (`4,991` excl. `norma_eval`) |
| Release binaries (`norma` / `norma-eval`) | **2.79 MiB** / **3.49 MiB** |
| `verify-memory-value.py` (`exact` / `anchor` / `paraphrase` / `translated` ZH→EN) | **12/12** · **12/12** · **12/12** · **12/12** (`6/6` hard checks) |
| Truth-Decay + CRDT benchmark (`500` updates, `20` forks, `25` echo, `10+10` drift) | **PASS** (`0` stale hits, `20/20` forks+merges, `0` drift mutations, `p50=75us`) |
| Adversarial & effectiveness gates (`G01`–`G17`) | **17/17 PASS** (`G08` 10k claims, `Durability.Bulk`: `proj p99=0.34ms`, `deref p99=1us`, `claim p99=34us`, `24 MiB RSS`; `G16` `34/34` secret canaries with exact `rule_id` + blob `.Redact`/`.StrictReject`, `0/1,020` benign FP) |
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

## Contributing and license

See [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md), and [ROADMAP.md](ROADMAP.md). Licensed under [Apache-2.0](LICENSE); see [THIRD_PARTY.md](THIRD_PARTY.md).
