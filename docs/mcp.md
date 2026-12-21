# Use Norma over MCP

This example runs the same port change as the [CLI walkthrough](../README.md#try-the-cli) through Model Context Protocol over stdio. It uses a fresh store and a local subprocess. No client SDK, HTTP listener or model is required.

## Run a round trip

Build `norma-cli` as shown in the walkthrough. From the repository root, paste the following block into Bash with Python 3.9 or newer installed. It sends one JSON-RPC message per line and waits for each reply before the next request.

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
            "name": name, "arguments": {"space_id": "default", **args},
        }, request_id)
        assert not result.get("isError"), result
        return json.loads(result["content"][0]["text"])

    send("initialize", {
        "protocolVersion": "2025-03-26", "capabilities": {},
        "clientInfo": {"name": "port-demo", "version": "1"},
    }, 1)
    send("notifications/initialized", {})
    port = dict(kind="state", subject="svc:api", slot="port",
                witness_kind="tool_receipt")
    first = call(2, "mem_assert", **port, value="8080",
                 evidence_ref="demo:8080")
    old = first["atom"]["atom_id"]
    update = call(3, "mem_assert", **port, value="9090",
                  evidence_ref="demo:9090", supersedes_id=old)
    assert old in update["superseded_ids"]
    result = call(4, "mem_compile", query="svc:api port", max_tokens=256)
    text = result["full_text"]
    assert 'svc:api.port = "9090"' in text and '"8080"' not in text
    print(text)
PY
```

The `SCOPED_DELTA` section should show `svc:api.port = "9090"`. Python closes the server's input and removes the temporary store on exit.

## Configure a client

For the installed Linux preview, see [client commands, verification and removal · 客户端接入、验证和移除](clients.md).

For clients that use `mcpServers`, replace both absolute paths below. Create an empty directory accessible only to your account. Use a separate store for each trust boundary. See [Security and privacy](../SECURITY.md).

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

If a query returns nothing, check that both calls use the same store, `space_id` and scope. Use `tools/list` to inspect the running server's tool definitions.

## Update only what you observed

Use `supersedes_id` when you know which record changed. If the client just compiled the same scope in this live process, it can instead pass the returned `frame_id`. A restarted server may no longer recognize that cached frame. Compile again or pass the `snapshot_seq` you actually observed as `read_cut_seq`.

Check `superseded_ids` and `contested_conflict_group` after a write. If two reports conflict, obtain fresh evidence before acting. The server can omit conflicting values from its response, so check the conflict marker rather than parsing specific port numbers.
