# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![License](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [简体中文](README.zh-CN.md)

**Local memory for AI agents that need to know when a fact has changed.** Norma is a Rust engine that turns facts, rules and their evidence into context that fits a token budget. The default read path needs no model, embedding service or API key.

Your API moves from port `8080` to `9090`. Later, another tool reports `7070`. Which port should the agent use?

- Link `9090` to the fact it replaces. The next query returns `svc:api.port = "9090"` and leaves `8080` out of the context.
- Write `7070` without saying which state you observed. Norma flags `!CONFLICT` and `PROBE_REQUIRED`. Check the service before connecting.

[Try the CLI](#try-the-cli) · [Connect over MCP](#connect-over-mcp) · [Architecture](#architecture) · [Reproduce the results](#reproduce-the-results) · [Roadmap](ROADMAP.md)

**[Source preview](docs/source-preview.md).** Use synthetic data in a disposable store on a trusted, single-user Linux machine. The storage format and interfaces may change. Read [Security and privacy](SECURITY.md) before importing anything.

**[Linux x86-64 Preview 0.4.2](https://github.com/veritaswiki/Norma/releases/tag/v0.4.2)** · [Interactive demo and video](https://norma.wiki/) · [Install, connect Codex or uninstall](docs/linux-preview.md) · [MCP client checks](docs/clients.md)

Run in Bash with Python 3.9+, glibc 2.39+, libgcc_s, curl and sha256sum. This verifies a fixed download, runs the port example in a temporary store and removes it. No root, compiler or client configuration changes. Tested on Debian 13.

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.2-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.2/$f" -o "$f"; echo "94abbc00ccd81f418d01781a56b980bcc0e49561cbe22973bc3a5ed2934b9961  $f" | sha256sum -c -; python3 "$f")
```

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

## Connect over MCP

For a local Model Context Protocol client, configure a stdio server with the absolute path to `target/release/norma` as the command. Pass `--data-dir`, the absolute path to a dedicated store, then `mcp` as three separate arguments. No HTTP listener is needed.

The [runnable Python example](docs/mcp.md) starts a fresh server, calls `mem_assert` and `mem_compile`, and checks that the replacement took effect. Use the same `space_id` for both calls. An evidence reference records what your tool reports; the caller must verify it.

## Architecture

![A CLI or MCP client sends writes and queries to norma-store. It uses norma-engine for local storage and passes selected evidence to norma-core, which compiles NORM/1 context for the client.](docs/architecture.svg)

[The store](crates/norma-store/src/recall/compile.rs) selects evidence in scope. [The engine](crates/norma-engine/src) keeps local NMG1 files and a write-ahead log. [The compiler](crates/norma-core/src/compiler) packs pinned context, references to larger items and query-specific facts into a `NORM/1` response. The evaluation harness runs separately.

## Reproduce the results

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

These checks measure state transitions and retrieval on fixed inputs. They do not measure an agent's answer accuracy, production latency or adoption. See [CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) and [local verification](CONTRIBUTING.md#run-the-checks) for the wider suite.

## Contributing and license

Start with a small, reproducible case in the [contribution guide](CONTRIBUTING.md). See the [roadmap](ROADMAP.md) for open questions and the [preview notes](docs/source-preview.md) for compatibility limits.

Norma source is licensed under [Apache-2.0](LICENSE). [Third-party notices](THIRD_PARTY.md) cover dependencies, built-in data and optional sources.
