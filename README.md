# Norma

Norma builds a bounded context for an AI agent from facts, rules and their evidence. It runs locally. The default read path needs no model, embedding service or API key.

For example, if a service moves to a new port, a client can identify the old fact with `--supersedes-id`. Norma keeps the evidence and retires the earlier value. Without a replacement link or an applicable read cut, competing writes can remain contested. The caller is responsible for supplying reliable evidence.

This is a **source preview**. Start with a disposable store on a trusted, single-user Linux host. Do not use production data. The on-disk format, CLI and integrations may change. See [security and privacy](SECURITY.md).

## Try a local round trip

Use stable Rust with Cargo (edition 2024), a C toolchain and a clean environment. Cargo needs access to the locked dependencies or a populated cache. The commands below use Bash. The last three commands read the store; they do not start a server.

```bash
CARGO_BUILD_JOBS=4 cargo build --release --locked -p norma-cli -p norma-eval
DATA_DIR=$(mktemp -d)
./target/release/norma --data-dir "$DATA_DIR" assert \
  --space default --kind state --subject svc:norma --slot bind_addr \
  --value 127.0.0.1:19420 --witness tool_receipt --evidence-ref preview:local --json
./target/release/norma --data-dir "$DATA_DIR" compile \
  --space default --query "bind_addr" --max-tokens 256 --format json
./target/release/norma --data-dir "$DATA_DIR" recall "bind_addr" \
  --space default --limit 5 --json
./target/release/norma --data-dir "$DATA_DIR" doctor --json
```

Look for `127.0.0.1:19420` in both the compiled text and the recall hits, then `"healthy": true` in the doctor report. Keep `DATA_DIR` for more queries or remove that disposable directory when finished.

## Integrate with an agent

Run `./target/release/norma --help` for commands. For a local MCP client, launch the absolute path to `target/release/norma` with `--data-dir`, the absolute path to a dedicated store, and `mcp` as arguments. Start with `mem_assert` and `mem_compile`. Pass the same `space_id` to both.

To update a fact, pass its `supersedes_id`, or use the `frame_id` from a compile in the same scope and live process. A new process may not recognize a cached frame. After restarting, compile again or use the `snapshot_seq` you actually read as `read_cut_seq`. Check `superseded_ids` and `contested_conflict_group` before assuming the update replaced the previous value.

`norma-core` plans retrieval and compiles a `NORM/1` response. Its frozen prefix holds pinned context, lazy handles point to larger material, and the scoped delta contains query-specific evidence. `norma-store` persists the state in local NMG1 files. `norma-eval` is a separate verification binary.

## Verify the preview

Run from the source root after building the release binaries. Use the default system temporary directory with short paths for Unix sockets. Only run the evaluation harness in release mode. Run timed checks separately on an idle host.

```bash
export CARGO_BUILD_JOBS=4
export NORMA_BIN="$PWD/target/release/norma"
cargo test --locked --workspace --exclude norma-eval
cargo test --locked --release -p norma-eval
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --all-gates --json
./target/release/norma-eval --ultra-strict --json
python3 -B -m unittest scripts/test_memory_value.py
python3 -B scripts/verify-memory-value.py --bin "$NORMA_BIN" --json
```

The Python comparison requires SQLite FTS5. Timing gates depend on the host. These checks use synthetic workloads by default. They do not measure real-world model answer accuracy. Tests that require an optional full lexicon can return early if no pack is installed.

## Lookup compatibility

This preview uses [versioned public data and project search rules](THIRD_PARTY.md#sources-of-the-built-in-tables). Place answers, abbreviations and query expansions can differ from earlier builds. For example, `Georgia` now names the country; use `Georgia state` for the US state. `Suzhou` resolves to China without choosing a province, while `苏州` and `宿州` resolve to different provinces. The fallback does not resolve every ambiguity.

The optional lexicon recognizes `cmd` as `command` and `猫` as `cat`, but no longer expands `repo` to `repository`. Topic links such as allergy and asthma indicate related terms, not subtypes. Pin the same NLX1 file for indexing and retrieval. Evaluate a rebuilt pack on a separate store before switching.

## License

Norma source is licensed under [Apache-2.0](LICENSE). The workspace disables publication to the Cargo registry. See [third-party notices](THIRD_PARTY.md) for dependency licenses, built-in data terms and optional data sources. This distribution includes no benchmark datasets, NLX1 pack, prebuilt binaries or deployment automation.
