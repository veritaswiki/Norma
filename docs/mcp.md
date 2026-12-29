# Use Norma over MCP

This example runs the same port change as the [CLI walkthrough](../README.md#try-the-cli) through Model Context Protocol over stdio using Norma v2's 4 native flat-schema tools (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`). It uses a fresh temporary store and a local subprocess. No client SDK, HTTP listener, or model is required.

## Run a round trip

Build `norma` with `blood build --release norma_cli.main -o target/release/norma`. From the repository root, run the following Python 3.9+ snippet. It sends one NDJSON JSON-RPC 2.0 message per line and waits for each reply.

```bash
python3 - <<'PY'
import json
import subprocess
import tempfile

with tempfile.TemporaryDirectory() as store, subprocess.Popen(
    ["./target/release/norma", "--data-dir", store, "mcp"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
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
| `mem_claim` | Append a causal `fact`, `rule`, `procedure`, `blob`, or `retract` claim; pass `causes` to supersede or merge contested tips. |
| `mem_project` | Project deterministic KV-cached `NORM/2` context within `max_tokens` (`64..=16384`) with optional `known_prefix_hash` short-circuit, `include_evidence`, and `explain`. |
| `mem_deref` | Fetch bounded (`<= 16 KiB`) claim/blob payloads and O(1) causal provenance chains by ID. |
| `mem_inspect` | Inspect space counts (`active`, `contested`, `tentative`, `historical`, `drifted`), conflict/drift lists, slot history, and store `doctor` health. |

All 4 tool schemas are flat Draft 2020-12 JSON Schema objects with zero `$ref`, `$defs`, `oneOf`, `anyOf`, or `allOf`, and reject unknown fields (`-32602`).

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

## Update only what you observed

Pass `causes: [prior_claim_id]` (or `read_cut_seq`) when updating a slot you have already read. Writing an uncaused competing claim on an occupied `Single` slot creates a `Contested` fork and surfaces a value-free `!CONFLICT ... => ARBITRATION_REQUIRED` marker in `mem_project`. Resolve a fork atomically by passing all contested tip IDs in `causes`.
