#![forbid(unsafe_code)]

use std::fs;
use std::sync::Arc;

use norma_core::{JsonValue, json_obj, parse_json};
use norma_server::McpDispatcher;
use norma_store::{DurabilityMode, NormaStore, StoreConfig, TempDirGuard};

fn call_tool(dispatcher: &McpDispatcher, tool: &str, args: JsonValue) -> JsonValue {
    let req = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": { "name": tool, "arguments": args }
    });
    dispatcher
        .handle_json_rpc(req, "test-harness", "anchor-test", "sess-anchor")
        .expect("json-rpc response")
}

fn extract_payload(resp: &JsonValue) -> JsonValue {
    assert!(resp.get("error").is_none(), "unexpected rpc error: {resp}");
    assert_ne!(
        resp["result"]["isError"].as_bool(),
        Some(true),
        "unexpected tool error: {resp}"
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("tool content text");
    parse_json(text).expect("parse tool payload")
}

#[test]
fn mcp_mem_compile_exposes_and_enforces_check_file_anchors_with_workspace_dir() {
    let defs = McpDispatcher::tool_definitions();
    let compile_def = defs
        .iter()
        .find(|t| t["name"].as_str() == Some("mem_compile"))
        .expect("mem_compile schema present");
    let props = compile_def["inputSchema"]["properties"]
        .as_object()
        .expect("mem_compile properties");
    assert_eq!(
        props
            .get("check_file_anchors")
            .and_then(|v| v["type"].as_str()),
        Some("boolean")
    );
    assert_eq!(
        props.get("workspace_dir").and_then(|v| v["type"].as_str()),
        Some("string")
    );

    let store_dir = TempDirGuard::new("norma-mcp-anchor-store").expect("store tempdir");
    let ws_dir = TempDirGuard::new("norma-mcp-anchor-ws").expect("ws tempdir");
    let store = Arc::new(
        NormaStore::open(
            StoreConfig::new(store_dir.path()).with_durability(DurabilityMode::Normal),
        )
        .expect("open store"),
    );
    let dispatcher = McpDispatcher::new(store);
    let space = "mcp-anchor-ws";

    let rel_file = "config/ports.toml";
    let ws_file = ws_dir.path().join(rel_file);
    fs::create_dir_all(ws_file.parent().expect("ws parent")).expect("mkdir ws");
    fs::write(&ws_file, b"port = 8080\n").expect("write ws file");
    let digest = blake3::hash(b"port = 8080\n").to_hex().to_string();

    // Place a stale decoy copy in store_dir to confirm workspace_dir overrides data_dir.
    let decoy = store_dir.path().join(rel_file);
    fs::create_dir_all(decoy.parent().expect("decoy parent")).expect("mkdir decoy");
    fs::write(&decoy, b"port = 8080\n").expect("write decoy");

    let assert_resp = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "svc:mcp_anchor",
            "slot": "port",
            "value": "8080",
            "witness_kind": "file_hash",
            "anchor_file": rel_file,
            "anchor_digest": digest,
        }),
    );
    let _ = extract_payload(&assert_resp);

    let ws_str = ws_dir.path().to_string_lossy().to_string();
    let before = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "svc:mcp_anchor port",
            "max_tokens": 256i64,
            "check_file_anchors": true,
            "workspace_dir": (ws_str.clone()),
        }),
    ));
    assert!(
        before["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("8080")),
        "matching file anchor must be included: {before}"
    );

    // Mutate file in workspace_dir; store_dir decoy remains unchanged.
    fs::write(&ws_file, b"port = 9090\n").expect("mutate ws file");

    let after_checked = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "svc:mcp_anchor port",
            "max_tokens": 256i64,
            "check_file_anchors": true,
            "workspace_dir": (ws_str.clone()),
        }),
    ));
    assert!(
        !after_checked["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("8080")),
        "drifted file anchor must be excluded when check_file_anchors=true: {after_checked}"
    );

    let after_unchecked = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "svc:mcp_anchor port",
            "max_tokens": 256i64,
            "check_file_anchors": false,
        }),
    ));
    assert!(
        after_unchecked["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("8080")),
        "check_file_anchors=false must skip disk verification"
    );

    let bad_ws_resp = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "svc:mcp_anchor port",
            "max_tokens": 256i64,
            "check_file_anchors": true,
            "workspace_dir": (ws_dir.path().join("missing-dir").to_string_lossy().to_string()),
        }),
    );
    assert_eq!(
        bad_ws_resp["result"]["isError"].as_bool(),
        Some(true),
        "nonexistent workspace_dir must fail explicitly"
    );
}
