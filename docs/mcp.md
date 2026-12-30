# Use Norma over MCP

This example runs the same port change as the [CLI walkthrough](../README.md#try-the-cli) through Model Context Protocol over stdio using Norma v2's 4 native flat-schema tools (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`). It uses a fresh temporary store and a local subprocess. No client SDK, HTTP listener, or model is required.

## Run a round trip

Build `norma` with the [frozen source build](../README.md#try-the-cli). From the repository root, run the following Python 3.9+ snippet. It sends one NDJSON JSON-RPC 2.0 message per line and waits for each reply.

```bash
python3 - <<'PY'
import json
import subprocess
import tempfile

with tempfile.TemporaryDirectory() as store, subprocess.Popen(
    ["./target/release/norma", "--data-dir", store, "mcp"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
) as server:
    def send(method, params, request_id=None):
        msg = {"jsonrpc": "2.0", "method": method, "params": params}
        if request_id is not None:
            msg["id"] = request_id
        print(json.dumps(msg), file=server.stdin, flush=True)
        if request_id is None:
            return
        reply = json.loads(server.stdout.readline())
        assert reply["id"] == request_id and "error" not in reply, reply
        return reply["result"]

    def call(request_id, name, **args):
        result = send("tools/call", {
            "name": name, "arguments": {"space": "default", **args},
        }, request_id)
        assert not result.get("isError"), result
        return json.loads(result["content"][0]["text"])

    send("initialize", {
        "protocolVersion": "2025-03-26", "capabilities": {},
        "clientInfo": {"name": "port-demo", "version": "2"},
    }, 1)
    send("notifications/initialized", {})

    first = call(2, "mem_claim", slot="svc:api.port", kind="fact",
                 value="8080", trust="verified", evidence="demo:8080")
    old_id = first["claim"]["id"]
    update = call(3, "mem_claim", slot="svc:api.port", kind="fact",
                  value="9090", trust="verified", evidence="demo:9090",
                  causes=[old_id])
    assert old_id in update["superseded_ids"]

    proj = call(4, "mem_project", query="svc:api port", max_tokens=256)
    text = proj["full_text"]
    assert 'svc:api.port = "9090"' in text and '"8080"' not in text

    prov = call(5, "mem_deref", ids=[update["claim"]["id"]], include_provenance=True)
    assert any(c["id"] == old_id for c in prov["provenance"])

    status = call(6, "mem_inspect", include_doctor=True)
    assert status["counts"]["active"] == 1
    print(text)
PY
```

The `NORM/2` output shows `svc:api.port = "9090"` and omits `"8080"`. Python closes stdin and removes the temporary store on exit.

## Native v2 MCP tools

| Tool | Purpose |
| --- | --- |
| `mem_claim` | Append a causal `fact`, `rule`, `procedure`, `blob`, or `retract` claim; supports `causes`, `read_cut_seq`, space-scoped `idempotency_key`, `scope_session`, and workspace-confined `anchor_file` / `region_start` / `region_end` anchors. |
| `mem_project` | Project deterministic KV-cached or delta (`since_seq`) `NORM/2` context within `max_tokens` (`64..=16384`) using compact structured JSON (`verbose: true` for full structs), optional `known_prefix_hash`, `as_of_ms` time travel, `include_evidence`, and `explain`. |
| `mem_deref` | Read claims, blob slices and causal parents by ID within a 16 KiB response. Explicit requests take precedence over ancestors. |
| `mem_inspect` | Inspect space counts (`active`, `contested`, `tentative`, `historical`, `drifted`), conflict/drift lists, `as_of_ms` point-in-time views, slot history, and store `doctor` health (including torn-tail & orphan-temp diagnostics). |

All 4 tool schemas are flat Draft 2020-12 JSON Schema objects with property descriptions and enums, zero `$ref`, `$defs`, `oneOf`, `anyOf`, or `allOf`, and reject unknown fields (`-32602`). The stdio loop supports JSON-RPC 2.0 batch arrays up to 32 requests per NDJSON line (`<= 256 KiB`), rejects `notifications/*` carrying an `id` (`-32600`), and runs `Redactor.redact_claim_payload` across `(slot, payload)` to stop split-secret leaks on both ingress and egress. `norma mcp` uses `lazy_lock` by default so multiple MCP/CLI clients can coexist and read-only tools serve `chmod 0500/0400` stores cleanly (`--read-only` wraps the entire session in `ReadOnlyFs`; `--durability normal|full|bulk` tunes fsync policy; `--workspace-dir` confines file/region anchors).

## Configure a client

For clients that use `mcpServers`, replace both absolute paths below. Create an empty `0700` directory accessible only to your account and use a separate store per trust boundary. See [Security and privacy](../SECURITY.md).

```json
{
  "mcpServers": {
    "norma": {
      "command": "/absolute/path/to/Norma/target/release/norma",
      "args": ["--data-dir", "/absolute/path/to/demo-store", "mcp"]
    }
  }
}
```

## Two clients and a restart

Run this example from the repository root with Python 3.11+. It uses the repository's [stdio client](../scripts/memory_eval/eval_mcp_tool_calling.py), a second CLI process and a new private directory. The example assumes an independent check confirmed `9443`.

```bash
python3 -B - <<'PY'
import json
import subprocess
import tempfile
from pathlib import Path
from scripts.memory_eval.eval_mcp_tool_calling import DEFAULT_BIN, McpStdioClient, sanitized_env

slot = "svc:api.port"
with tempfile.TemporaryDirectory() as root:
    store = str(Path(root) / "store")
    env = sanitized_env(root)

    def open_client():
        return McpStdioClient(str(DEFAULT_BIN), store, env, 10)

    def call(client, tool, **args):
        ok, payload, message = client.call_tool(tool, {"space": "default", **args})
        assert ok, message
        return payload

    def project(client):
        return call(client, "mem_project", query="svc:api port", max_tokens=256)

    with open_client() as reader:
        first = call(reader, "mem_claim", slot=slot, value="8080")["claim"]
        cut = project(reader)["head_seq"]
        raw = subprocess.check_output(
            [DEFAULT_BIN, "--data-dir", store, "claim", "--slot", slot, "--value",
             "9090", "--causes", first["id"], "--json"], env=env, timeout=10)
        assert json.loads(raw)["superseded_ids"] == [first["id"]]

        ok, _, reason = reader.call_tool("mem_claim", {
            "space": "default", "slot": slot, "value": "7070", "read_cut_seq": cut,
        })
        assert not ok and "stale resurrection blocked" in reason, reason
        fresh = project(reader)
        assert '"9090"' in fresh["full_text"]
        print("Stale write rejected. New read point", fresh["head_seq"])

        # A separate independent observation deliberately creates a fork.
        fork = call(reader, "mem_claim", slot=slot, value="7070")
        assert fork["status"] == "contested"

    with open_client() as restarted:
        text = project(restarted)["full_text"]
        assert "ARBITRATION_REQUIRED" in text and '"9090"' not in text and '"7070"' not in text
        conflict, = call(restarted, "mem_inspect", list_contested=True)["contested"]
        assert conflict["conflict_id"] == fork["conflict_id"]
        tips = conflict["tip_ids"]
        merge = call(restarted, "mem_claim", slot=slot, value="9443", causes=tips)
        assert len(tips) == 2 and set(merge["superseded_ids"]) == set(tips)
        text = project(restarted)["full_text"]
        assert '"9443"' in text and "!CONFLICT" not in text
        print(text)
PY
```

Use the observed claim IDs in `causes`, or the observed `head_seq` in `read_cut_seq`. A future cut is invalid. An old cut that would replace a superseded parent fails. Read again before deciding whether to update. Omitting both pointers or using cut zero reports an independent observation. Passing only one contested parent leaves other branches live. The v2 write API rejects `frame_id`. A prefix hash controls text reuse.

Retry keys are scoped to a space and held in bounded memory. Recheck current state after a restart. Each trust boundary needs its own store. A space filters claims and their returned provenance, while blob IDs refer to the store-wide content catalog.

The compact `mem_project` JSON payload has a 32 KiB ceiling. If a large ranked list does not fit, the server returns its leading hits with `truncated: true`. A very large context can itself be shortened. Retry with a lower `limit`, smaller `max_tokens` or less metadata. Never treat an empty, truncated result as proof that no evidence exists. Use CLI `project --json` for a complete local ranking.

For an inline blob, pass `kind: "blob"` and `blob_data`. An omitted hint is derived after checking the full body. To reuse a blob, supply the existing `b3:` ID in `value`. The server rejects a reference if the field and content together fail the secret check. Submit only synthetic data in a disposable test store.

For `mem_deref`, request up to 20 IDs and a positive `byte_limit` up to 16384. Prefer full IDs. A short claim handle must be unique among the claims in the selected space. Blob handles must be unique across the store. An ambiguous handle appears in `not_found`. Retry with a longer prefix or the full ID.

The byte limit applies to blob bytes. On `truncated`, continue with fewer IDs or advance a blob's `byte_offset` by its **returned** `byte_len`. A UTF-8 page ends at a complete scalar. If a tiny budget yields zero bytes, retry with at least four bytes available. Binary slices can omit `text_utf8`. For a long chain, request the next parent IDs separately.
