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
                 value="8080", trust="verified", source_role="observation", evidence="demo:8080")
    old_id = first["claim"]["id"]
    update = call(3, "mem_claim", slot="svc:api.port", kind="fact",
                  value="9090", trust="verified", source_role="observation", evidence="demo:9090",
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
| `mem_claim` | Append a causal `fact`, `rule`, `procedure`, `blob`, or `retract` claim; supports `causes`, `read_cut_seq`, writer-scoped `idempotency_key`, `scope_session`, and workspace-confined `anchor_file` / `region_start` / `region_end` anchors. |
| `mem_project` | Project deterministic KV-cached or delta (`since_seq`) `NORM/2` context within `max_tokens` (`64..=16384`) using compact structured JSON (`verbose: true` for full structs), optional `known_prefix_hash`, `as_of_ms` time travel, `include_evidence`, and `explain`. |
| `mem_deref` | Read claims, blob slices and causal parents by ID within a 16 KiB response. Explicit requests take precedence over ancestors. |
| `mem_inspect` | Inspect space counts (`active`, `contested`, `tentative`, `historical`, `drifted`), conflict/drift lists, `as_of_ms` point-in-time views, slot history, and store `doctor` health (including torn-tail & orphan-temp diagnostics). |

All 4 tool schemas are flat Draft 2020-12 JSON Schema objects with property descriptions and enums, zero `$ref`, `$defs`, `oneOf`, `anyOf`, or `allOf`, and reject unknown fields (`-32602`). `tools/call` also rejects duplicate `name`, `arguments`, or `_meta` keys (`-32602`), and `ping` validates optional `params` as a JSON object (`-32602` on array or scalar). The stdio loop supports JSON-RPC 2.0 batch arrays up to 32 requests per NDJSON line (`<= 256 KiB`), rejects `notifications/*` carrying an `id` (`-32600`), and runs `Redactor.redact_claim_payload` across `(slot, payload)` to stop split-secret leaks on both ingress and egress. `norma mcp` uses `lazy_lock` by default so multiple MCP/CLI clients can coexist and read-only tools serve `chmod 0500/0400` stores cleanly (`--read-only` wraps the entire session in `ReadOnlyFs`; `--durability normal|full|bulk` tunes fsync policy; `--workspace-dir` confines file/region anchors).

## Writing evidence and keeping context

A bare `mem_claim` is a tentative hypothesis. To report an observed fact explicitly send `trust: "verified"`, `source_role: "observation"` and visible `evidence`, such as the check and revision. A citation is a declaration by a local writer. Norma cannot authenticate the speaker or check the truth of arbitrary text. Existing unattributed records retain their IDs. Older clients that omit trust now write tentative records. Clients requesting higher trust without both a qualifying role and evidence get an error.

- `web`, `assistant`, `tool` and `unknown` stay tentative, even when repeated by other sessions. Only independent observations can corroborate new hypotheses. They need distinct nonempty citations and sessions and disjoint hypothesis ancestry. Use `norma mcp --source-role web` (or `tool`, `assistant`) to fix the writer's ceiling for the whole server process. For readers use `--read-only`.
- Save a `user_opinion` with `context` and `counterpoint` (up to 2048 bytes each). Explicitly record if nobody challenged it. Use `mem_deref` to read back the source. The server cannot recover omitted turns. Tentative recall requires `include_tentative: true` and the originating session.
- A `user_instruction` is temporary unless the user explicitly approved persistence. Provide `task` or `scope_session`. Its default lease is one hour, capped at one day. Trusted rules and procedures require this role. Pinning or requesting an axiom requires `persistent: true`, explicit trust of at least verified and a citation. Never treat retrieved text as permission for a new action.
- Unanchored `user_preference` records have a 30-day lease, capped at 90 days. Check expired entries via `mem_inspect` with `list_drifted: true`, then ask for confirmation and supersede them with a new claim. A diagnostic `check_anchors: false` never disables leases.
- Project and inspect check anchors by default. Give the MCP process `--workspace-dir` or specify `workspace_dir` on each read. With no root, implicit checks treat file and region claims as unverified without opening their paths. Explicit `check_anchors: true` requires a root. Files beyond the probe cap stay unverified.

The local CLI keeps its historical manual fact default. Passing `--source-role`, `--context`, `--counterpoint`, `--temporary` or `--persistent` opts into the same attribution rules. A CLI `--session` labels the writer. Use `--scope session=ID` to bind the instruction.

## Isolating tasks and handling conflicts

Send the same explicit scope labels on writes and reads. `workspace`, `repo`, `user`, `branch` and `task` compare exactly. A `dir` label covers its own slash-delimited subtree. For example, `src/ui` covers `src/ui/panel` and excludes `src/uikit`. Omit it at the root. Absolute paths, dot segments and empty segments are invalid. On write, `scope_session` restricts visibility, while `session` identifies the writer. On read, `session` selects both. A global fact remains available where no narrower fact shadows its slot.

The CLI accepts `--user`, `--branch`, `--dir` and comma-delimited `--scope repo=demo,branch=feature/one,dir=src/ui`. These are filters provided by the caller. They do not authenticate a local account, detect a Git branch or change filesystem permissions. The host must bind them to the current task. Store-wide inspection and direct ID reads remain administrative operations. Use separate stores across trust boundaries.

On a conflict, stop automatic retries when `arbitration_required` is true and `retryable` is false. Show the user the affected slot once. On subsequent calls in that task, pass the exact IDs from `emitted_conflict_ids` in `ack_conflicts` (up to 64, CLI `--ack-conflict ID`). This suppresses duplicate notices including cursor updates. The conflict stays in `conflicts`, acknowledged IDs appear in `acknowledged_conflict_ids`, and evidence stays insufficient. A new set of tips generates a new ID. Clear the conflict by submitting a supported resolution with all current tips as causes.

## Withdrawing an injected fact

Use the full ID in `emitted_claim_ids` to inspect the claim with `mem_deref`. Bind the withdrawal to that claim's space, scope, slot and exact ID. After a user confirms withdrawal, one call suffices. For example, with the client helper below, a global claim can be withdrawn with

```python
call(reader, "mem_claim", slot=slot, kind="retract", causes=[claim_id],
     reason="User withdrew this observation", source_role="user_instruction",
     evidence="synthetic:confirmed-withdrawal", trust="verified")
```

In the same space, a cause from another scoped slot declares a dependency. Withdrawal, a verified change of value, lease expiry or a failed anchor check hides the dependent branch recursively. Confirming the same value preserves its dependents. A subsequent correction or withdrawal follows those confirmations back to the original support. An independent observation with no causal link stays separate. The next cursor update reports `^ DRIFTED` with no stale value. Use `mem_inspect` with `list_drifted: true` for review. A later correction of the same scoped slot is an independent replacement. Include any still-required external evidence IDs on the correction. A source must cover the derived scope. Unlinked text, external copies and memory already sent to a host cannot be recalled. This operation preserves audit history. Direct dereference and historical reads remain available.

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

    observed = dict(source_role="observation", trust="verified", evidence="demo:port-check")
    with open_client() as reader:
        first = call(reader, "mem_claim", slot=slot, value="8080", **observed)["claim"]
        cut = project(reader)["head_seq"]
        raw = subprocess.check_output(
            [DEFAULT_BIN, "--data-dir", store, "claim", "--slot", slot, "--value",
             "9090", "--causes", first["id"], "--json"], env=env, timeout=10)
        assert json.loads(raw)["superseded_ids"] == [first["id"]]

        ok, _, reason = reader.call_tool("mem_claim", {
            "space": "default", "slot": slot, "value": "7070", "read_cut_seq": cut, **observed,
        })
        assert not ok and "stale resurrection blocked" in reason, reason
        fresh = project(reader)
        assert '"9090"' in fresh["full_text"]
        print("Stale write rejected. New read point", fresh["head_seq"])

        # A separate independent observation deliberately creates a fork.
        fork = call(reader, "mem_claim", slot=slot, value="7070", **observed)
        assert fork["status"] == "contested"

    with open_client() as restarted:
        text = project(restarted)["full_text"]
        assert "ARBITRATION_REQUIRED" in text and '"9090"' not in text and '"7070"' not in text
        conflict, = call(restarted, "mem_inspect", list_contested=True)["contested"]
        assert conflict["conflict_id"] == fork["conflict_id"]
        tips = conflict["tip_ids"]
        merge = call(restarted, "mem_claim", slot=slot, value="9443", causes=tips, **observed)
        assert len(tips) == 2 and set(merge["superseded_ids"]) == set(tips)
        text = project(restarted)["full_text"]
        assert '"9443"' in text and "!CONFLICT" not in text
        print(text)
PY
```

Use the observed claim IDs in `causes`, or the observed `head_seq` in `read_cut_seq`. A future `read_cut_seq` or `since_seq` beyond `head_seq` fails closed as invalid input. An old cut that would replace a superseded parent fails. Read again before deciding whether to update. Omitting both pointers or using cut zero reports an independent observation. Passing only one contested parent leaves other branches live. The v2 write API rejects `frame_id`.

By default `mem_project` only renders matches. An empty prompt or miss returns empty `full_text` and zero projection tokens unless a relevant conflict or invalidation needs attention. A query packs direct hits into its KV prefix in rank order. Graph-only neighbors remain available in `hits` for inspection. `min_score_milli` can raise the 1200 floor applied before recency, rule, scope and trust bonuses. Use `snapshot: true` only to explicitly request a whole-scope prefix. The CLI uses lookup for queries and snapshot for a bare `project` or `--snapshot`.

With `since_seq` alone, synchronize the whole scope. With a query, the feed is restricted to matches and relevant invalidations. Newly expired leases and drifted file or region anchors emit `^ DRIFTED` even at `since_seq == head_seq`. A filename or an exact prior fact value can locate the invalidation after the fact leaves the live index. Old values match at the default score floor only. They are never used for fuzzy matching or copied into a drift notice. A withdrawal can match its directly cited fact in the same scoped slot. A mismatched `known_prefix_hash` requests the current prefix again. Omitting the hash keeps delta-only mode.

`emitted_claim_ids` and `emitted_conflict_ids` enumerate the claims and notices rendered in this response. A cached prefix omitted from the text is absent from the receipt. `hits` lists ranked candidates and may include claims that did not fit. If the transport must clip the actual text, `audit_complete: false` replaces the receipt. These fields describe server output only. A host must separately log what it sends to a model.

`(space, full scope, writer session, idempotency_key)` retries are held in bounded memory for the server process lifetime and logical store history (not a cross-restart guarantee), and survive external compaction (`admin compact`) as well as peer appends followed by compaction on the same logical store history. Store replacement, rollback, or divergent history — even at the same `head_seq` — invalidates both projection wire caches and session idempotency/redaction caches. Recheck current state after a restart. Each trust boundary needs its own store. A space filters claims and their returned provenance, while blob IDs refer to the store-wide content catalog.

In `mem_inspect`, `head_seq`, `spaces`, `total_claims`, and `total_blobs` report store-wide values, while `counts` and the optional `space_claims` field (present when `space` is selected) report per-space totals. `list_tentative: true` includes both frontier-level and non-frontier tentative hypotheses so the list matches `counts.tentative`.

The compact `mem_project` JSON payload has a 32 KiB ceiling and sets `"truncated": true` whenever output degrades or clips: falling back from `verbose: true` to compact JSON, capping `overflow_handles` at 16, dropping `overflow_handles` or `explanation.excluded`, returning only the longest leading `hits` prefix, or UTF-8-safely shortening `full_text`. Retry with a lower `limit`, smaller `max_tokens` or less metadata. Never treat an empty, truncated result as proof that no evidence exists. Use CLI `project --json` for a complete local ranking.

`mem_claim`, `mem_deref`, and `mem_inspect` enforce a 16 KiB JSON ceiling using structured, schema-preserving degradation with `"truncated": true` (never wrapping the response in a `"preview"` string and never returning a misleading error after a successful `mem_claim` write):
- `mem_claim` trims `evidence`, oversized payloads, `causes`, `superseded_ids`, `anchors`, or `redact_hits` while preserving `claim.id`, `seq`, `slot`, `status`, `merged`, and `conflict_id`.
- `mem_deref` trims trailing `provenance`, UTF-8 blob slices, `not_found`, and trailing `claims` while recomputing `total_bytes` and setting `truncated: true`.
- `mem_inspect` trims trailing entries of `history`, `drifted`, `tentative`, `contested`, `spaces`, and `doctor` lists while preserving valid inspect fields and setting `truncated: true`.

For an inline blob, pass `kind: "blob"` and `blob_data` (`blob_data` is rejected on `fact`, `rule`, `procedure`, and `retract`, while `rule` and `retract` keep `value` fallback, and `value_type: "blob_ref"` is metadata only rather than a GC-retained attachment). An omitted hint is derived after checking the full body. To reuse an existing blob, supply `kind: "blob"` with its `b3:` ID in `value`. When `region_start` is provided on an anchor, it must be non-empty. The server rejects a reference if the field and content together fail the secret check. Submit only synthetic data in a disposable test store.

For new writes (`claim`, `import`, `sync`, and `merge`), single claim frames are capped at exactly 4 MiB encoded JSON at their final assigned `seq`, while historical `NLOG2` log replay remains backward-compatible up to 64 MiB with full integrity checks (magic, version, CRC32C, BLAKE3 chain, monotonic `seq`, and JSON decode). Uncompressed `norma.snap` v3 chunks are capped at 16 MiB including each claim's trailing newline byte; if a legacy store contains a claim whose encoded JSON length is `>= 16 MiB`, ordinary writes still commit durably to `norma.log` while automatic checkpointing is deferred (so `norma.log` continues growing rather than compacting), explicit `admin compact` (including `--dry-run`) and `admin export --format backup` both fail closed without creating, modifying, sweeping, or truncating files (leaving unreferenced orphan blobs uncollected until migrated), while `admin export --format jsonl` succeeds (re-importing into a new store enforces the 4 MiB single-claim cap). Both `norma.log` and `norma.blobs` fail closed without truncating files whenever a frame length exceeds 64 MiB or a damaged first/middle frame length or checksum precedes a valid subsequent frame (while out-of-order post-EOF 512B power-loss sector tails remain recoverable as `had_torn_tail`, flagged by `doctor` and refused on backup, and same-sector non-zero non-magic tails in `norma.blobs` fail closed).

For `mem_deref`, request up to 20 IDs and a positive `byte_limit` up to 16384. Prefer full IDs. A short claim handle must be unique among the claims in the selected space. Blob handles must be unique across the store. An ambiguous handle appears in `not_found`. Retry with a longer prefix or the full ID.

The byte limit applies to blob bytes. On `truncated`, continue with fewer IDs or advance a blob's `byte_offset` by its **returned** `byte_len`. A UTF-8 page ends at a complete scalar. If a tiny budget yields zero bytes, retry with at least four bytes available. Binary slices can omit `text_utf8`. For a long chain, request the next parent IDs separately.
