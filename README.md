# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![License](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [简体中文](README.zh-CN.md)

**Local memory for AI agents that need to know when a fact has changed.** Norma is a Rust engine that turns facts, rules and their evidence into context that fits a token budget. The default read path needs no model, embedding service or API key.

Your API moves from port `8080` to `9090`. Later, another tool reports `7070`. Which port should the agent use?

- Link `9090` to the fact it replaces. The next query returns `svc:api.port = "9090"` and leaves `8080` out of the context.
- Write `7070` without saying which state you observed. Norma flags `!CONFLICT` and `PROBE_REQUIRED`. Check the service before connecting.

[Try the CLI](#try-the-cli) · [Connect over MCP](#connect-over-mcp) · [Architecture](#architecture) · [Reproduce the results](#reproduce-the-results) · [Roadmap](ROADMAP.md)

**[Source preview](docs/source-preview.md).** Use synthetic data in a disposable store on a trusted, single-user Linux machine. The storage format and interfaces may change. Read [Security and privacy](SECURITY.md) before importing anything.

**[Linux x86-64 Preview 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [Interactive demo and video](https://norma.wiki/) · [Install, connect Codex or uninstall](docs/linux-preview.md) · [MCP client checks](docs/clients.md)

Run in Bash with Python 3.9+, glibc 2.39+, libgcc_s, curl and sha256sum. This verifies a fixed download, runs the port example in a temporary store and removes it. No root, compiler or client configuration changes. Tested on Debian 13.

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS on Apple Silicon](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`. Download the archive and its checksum from the same release. Use a native arm64 Python 3.9+ on macOS 13 or later.

**[Native Linux MCP bundle](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · Choose the `.mcpb` file for a client with native bundle support. Codex users can follow the zipapp guide above.

## Try the CLI

You'll need Git, stable Rust with Cargo (edition 2024), a C toolchain, Bash and `jq`. Cargo needs the locked dependencies from the registry or a local cache. Run these blocks in one shell.

```bash
git clone https://github.com/veritaswiki/Norma.git
cd Norma
CARGO_BUILD_JOBS=4 cargo build --release --locked -p norma-cli
```

Record the first observation and capture its ID. `demo:` references stand in for actual tool receipts. Norma does not probe your network.

```bash
DATA_DIR=$(mktemp -d)
norma() { ./target/release/norma --data-dir "$DATA_DIR" "$@"; }
port() {
  norma assert --space default --kind state --subject svc:api \
    --slot port --value "$1" --witness tool_receipt \
    --evidence-ref "demo:$1" --json "${@:2}"
}
context() {
  norma compile --space default --query 'svc:api port' \
    --max-tokens 256 --format json | jq -r .full_text
}
old=$(port 8080 | jq -er .atom.atom_id)
port 9090 --supersedes-id "$old" | jq .superseded_ids
context
```

The replacement lists the old ID. Look for `svc:api.port = "9090"` in the compiled text. Now simulate an independent writer that never read the update:

```bash
port 7070 | jq .contested_conflict_group
context
```

The conflict group is now non-null. The CLI prints a line like this, with IDs and sequence numbers omitted here:

```text
[!CONFLICT slot=svc:api.port] … => PROBE_REQUIRED
```

Use `norma recall 'svc:api port' --space default --limit 5 --json` to inspect hits and `norma doctor --json` to check store health. Remove only the disposable directory you created when finished.

[Check a fact against a workspace file](docs/file-anchors.md) to exclude stale evidence when the file changes.

## Connect over MCP

For a local Model Context Protocol client, configure a stdio server with the absolute path to `target/release/norma` as the command. Pass `--data-dir`, the absolute path to a dedicated store, then `mcp` as three separate arguments. No HTTP listener is needed.

The [runnable Python example](docs/mcp.md) starts a fresh server, calls `mem_assert` and `mem_compile`, and checks that the replacement took effect. Use the same `space_id` for both calls. An evidence reference records what your tool reports; the caller must verify it.

## Architecture

![A CLI or MCP client sends writes and queries to norma-store. It uses norma-engine for local storage and passes selected evidence to norma-core, which compiles NORM/1 context for the client.](docs/architecture.svg)

[The store](crates/norma-store/src/recall/compile.rs) selects evidence in scope. [The engine](crates/norma-engine/src) keeps local NMG1 files and a write-ahead log. [The compiler](crates/norma-core/src/compiler) packs pinned context, references to larger items and query-specific facts into a `NORM/1` response. The evaluation harness runs separately.

## Reproduce the results

### v0.4.3 Strict Fair Benchmarks (Norma v0.4.3 vs BM25)

**Phase 1 — Zero-LLM retrieval track (1,529 questions, no LLM, no embedding service):**

| Benchmark | Questions | Metric | Norma v0.4.3 | BM25 | Delta | Key slices & notes |
| --- | ---: | --- | ---: | ---: | ---: | --- |
| `PrecisionMemBench` | 77 | Accuracy | **92.21%** | 10.39% | **+81.82 pp** | Deterministic state update & conflict tracking |
| `recall-eval` (6 slices) | 676 | micro `found@8` | **61.98%** (419/676) | 44.97% | **+17.01 pp** | `sharegpt-en` 100.0%, `sharegpt-zh` 98.0%, `swe-chat-pt` 72.22%, `pi-sessions` 47.00% (p50 248ms), `funes-memory` 46.67% (p50 52.6ms) |
| `LegalBench-RAG` | 776 | `recall@5` | **32.93%** | 17.15% | **+15.78 pp** | `unplaced_chars = 0` |

**Phase 2 — Strict fair agent QA track (DeepSeek V4.1 Flash, `raw_response=None`, retrieval context `<= 4,400` tokens):**

| Benchmark | Questions | Format | Norma v0.4.3 | BM25 | Delta | Context / breakdown & known limits |
| --- | ---: | --- | ---: | ---: | ---: | --- |
| `LongMemEval-S` | 500 | Open QA | **72.00%** (360/500) | 59.40% | **+12.60 pp** | Retrieval context tokens -12.0%, total prompt tokens -6.7%; `single-session-assistant` 100.0%, `single-session-user` 98.57%, `knowledge-update` 87.18%, `temporal-reasoning` 72.18% (`multi-session` 45.11%, `single-session-preference` 36.67%) |
| `PersonaMem 32k` | 589 | MCQ | **64.86%** (382/589) | 68.93% | **-4.07 pp** | Retrieval context tokens -14.9%; **known weakness**: open-ended preference synthesis under the zero-LLM / zero-embedding constraint (`suggest_new_ideas` 36.56%, while `recalling_the_reasons_behind_previous_updates` is 85.86%) |

**Limitations:** Both tracks measure fixed public datasets under deterministic zero-LLM / zero-embedding retrieval, and Phase 2 uses a single reader model (`DeepSeek V4.1 Flash`) with `raw_response=None` and a strict `4,400`-token retrieval budget. Results do not guarantee production answer quality across other models, unstructured creative synthesis, or real-world deployment workloads.

### Local synthetic truth-decay check

Run the [synthetic benchmark](crates/norma-eval/src/truth_decay_bench.rs) from the repository root. Use release mode for `norma-eval`.

```bash
CARGO_BUILD_JOBS=4 cargo run --release --locked -p norma-eval -- \
  --truth-decay-bench --json
```

| Synthetic case | Observed in the [source preview](https://github.com/veritaswiki/Norma/commit/e8264d9c5681d9637ed8cd410b0c7cf56a633bb5) |
| --- | --- |
| 500 writes to one slot | 499 superseded; only the latest value returned on final recall |
| Two competing writes per slot, 20 slots | 20 conflicts captured and 20 marked in compiled context |
| 25 attempts to confirm a claim with its own evidence | All 25 rejected |
| 20 files, 10 changed | 10 changes detected, no false alarms or misses |

These local checks measure state transitions and retrieval on fixed synthetic inputs. See [CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) and [local verification](CONTRIBUTING.md#run-the-checks) for the wider suite.

## Contributing and license

Start with a small, reproducible case in the [contribution guide](CONTRIBUTING.md). See the [roadmap](ROADMAP.md) for open questions and the [preview notes](docs/source-preview.md) for compatibility limits.

Norma source is licensed under [Apache-2.0](LICENSE). [Third-party notices](THIRD_PARTY.md) cover dependencies, built-in data and optional sources.
