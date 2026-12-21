#![forbid(unsafe_code)]

use std::sync::Arc;

use norma_core::{
    JsonValue, MAX_ATOM_TOKENS, MAX_COMPILE_BYTES, json_obj, parse_json, to_json_string,
};
use norma_server::McpDispatcher;
use norma_store::{DurabilityMode, MAX_DEREF_BYTES, NormaStore, StoreConfig, TempDirGuard};

fn open_test_store(name: &str) -> (TempDirGuard, Arc<NormaStore>) {
    let dir = TempDirGuard::new(name).expect("tempdir");
    let store = NormaStore::open(
        StoreConfig::new(dir.path().join(format!("{name}.db")))
            .with_durability(DurabilityMode::Normal),
    )
    .expect("open store");
    (dir, Arc::new(store))
}

fn call_tool(dispatcher: &McpDispatcher, tool: &str, args: JsonValue) -> JsonValue {
    let req = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": args
        }
    });
    dispatcher
        .handle_json_rpc(req, "test-harness", "auto-blob-test", "sess-blob-1")
        .expect("json-rpc response")
}

fn is_mcp_error(resp: &JsonValue) -> bool {
    resp.get("error").is_some() || resp["result"]["isError"].as_bool() == Some(true)
}

fn extract_tool_payload(resp: &JsonValue) -> JsonValue {
    let text = resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("mcp tool text payload");
    parse_json(text).expect("parse tool json payload")
}

#[test]
fn auto_blob_offload_dedup_and_bounded_deref_roundtrip() {
    let (_dir, store) = open_test_store("auto_blob_roundtrip");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "blob-bridge-space";

    let mut oversized_segments = Vec::with_capacity(90);
    for i in 0..90usize {
        oversized_segments.push(format!("telemetry_segment_{i:03}_quantum_calibrator"));
    }
    let oversized_text = format!(
        "calibration_manifest_header {} final_tail_sentinel_omega99",
        oversized_segments.join(" ")
    );

    let rejected = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "subsystem:calibrator",
            "slot": "manifest",
            "value": (oversized_text.clone()),
            "witness_kind": "principal_directive",
            "auto_offload_blob": false
        }),
    );
    assert!(
        is_mcp_error(&rejected),
        "oversized assert with auto_offload_blob=false must fail: {rejected}"
    );

    let ok1 = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "subsystem:calibrator",
            "slot": "manifest",
            "value": (oversized_text.clone()),
            "witness_kind": "principal_directive",
            "auto_offload_blob": true
        }),
    );
    assert!(!is_mcp_error(&ok1), "auto offload failed: {ok1}");
    let p1 = extract_tool_payload(&ok1);
    let token_len_1 = p1["atom"]["token_len"].as_u64().expect("token_len");
    assert!(
        token_len_1 <= u64::from(MAX_ATOM_TOKENS),
        "inline atom must respect MAX_ATOM_TOKENS={MAX_ATOM_TOKENS}, got {token_len_1}"
    );
    let blob_id_1 = p1["atom"]["deref_blobs"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(JsonValue::as_str)
        .expect("deref_blobs[0]")
        .to_string();
    assert!(!blob_id_1.is_empty(), "expected non-empty blob_id");

    let ok2 = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "subsystem:calibrator_mirror",
            "slot": "manifest",
            "value": oversized_text,
            "witness_kind": "principal_directive",
            "auto_offload_blob": true
        }),
    );
    assert!(!is_mcp_error(&ok2), "second offload failed: {ok2}");
    let p2 = extract_tool_payload(&ok2);
    let blob_id_2 = p2["atom"]["deref_blobs"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(JsonValue::as_str)
        .expect("deref_blobs[0] 2")
        .to_string();
    assert_eq!(
        blob_id_1, blob_id_2,
        "EP-4: content-addressed blob deduplication must return identical blob_id"
    );

    let default_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "calibration_manifest_header quantum_calibrator"
        }),
    );
    assert!(
        !is_mcp_error(&default_compile),
        "default compile failed: {default_compile}"
    );
    let dc = extract_tool_payload(&default_compile);
    assert!(
        dc.get("dereferenced_blobs").is_none(),
        "wire compat: dereferenced_blobs must be omitted when auto_deref_blobs is false"
    );

    let deref_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "calibration_manifest_header quantum_calibrator",
            "auto_deref_blobs": true
        }),
    );
    assert!(
        !is_mcp_error(&deref_compile),
        "auto_deref compile failed: {deref_compile}"
    );
    let deref_raw_text = deref_compile["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("raw compile text");
    assert!(
        deref_raw_text.len() <= MAX_COMPILE_BYTES,
        "compile payload exceeded MAX_COMPILE_BYTES"
    );
    let dr = extract_tool_payload(&deref_compile);
    let blobs = dr["dereferenced_blobs"]
        .as_array()
        .expect("dereferenced_blobs array");
    assert!(!blobs.is_empty(), "expected at least one dereferenced blob");
    assert!(
        blobs.iter().any(|b| {
            b["meta"]["blob_id"].as_str() == Some(blob_id_1.as_str())
                && b["text_utf8"]
                    .as_str()
                    .is_some_and(|c| c.contains("final_tail_sentinel_omega99"))
        }),
        "expected full tail sentinel recovered via bounded auto-deref: {blobs:?}"
    );
}

#[test]
fn auto_blob_enforces_16kib_cap_secret_redaction_and_space_isolation() {
    let (_dir, store) = open_test_store("auto_blob_security");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "blob-sec-space";
    let other_space = "blob-other-space";

    let mut big_payload = String::from("archive_mega_payload_anchor ");
    for i in 0..1000usize {
        big_payload.push_str(&format!("block_{i:04}_abcdefghijklmnop "));
    }
    assert!(big_payload.len() > 24 * 1024);

    let offloaded = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "archive:mega",
            "slot": "dump",
            "value": big_payload,
            "witness_kind": "tool_receipt",
            "auto_offload_blob": true
        }),
    );
    assert!(
        !is_mcp_error(&offloaded),
        "mega offload failed: {offloaded}"
    );
    let off_payload = extract_tool_payload(&offloaded);
    let big_blob_id = off_payload["atom"]["deref_blobs"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(JsonValue::as_str)
        .expect("mega blob_id")
        .to_string();

    let capped_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "archive_mega_payload_anchor",
            "auto_deref_blobs": true,
            "deref_byte_limit": 65536usize
        }),
    );
    assert!(
        !is_mcp_error(&capped_compile),
        "capped compile failed: {capped_compile}"
    );
    let capped = extract_tool_payload(&capped_compile);
    let blobs = capped["dereferenced_blobs"]
        .as_array()
        .expect("dereferenced_blobs");
    let total_deref_bytes: usize = blobs
        .iter()
        .filter_map(|b| b["text_utf8"].as_str())
        .map(str::len)
        .sum();
    assert!(
        total_deref_bytes <= MAX_DEREF_BYTES,
        "deref bytes {total_deref_bytes} exceeded MAX_DEREF_BYTES ({MAX_DEREF_BYTES})"
    );
    assert_eq!(
        capped["deref_truncated"].as_bool(),
        Some(true),
        "expected deref_truncated=true when payload exceeds 16 KiB"
    );

    let cross_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": other_space,
            "query": "archive_mega_payload_anchor",
            "auto_deref_blobs": true
        }),
    );
    assert!(!is_mcp_error(&cross_compile));
    let cross_str = to_json_string(&cross_compile);
    assert!(
        !cross_str.contains(&big_blob_id),
        "cross-space compile leaked blob_id {big_blob_id}"
    );

    let canary_prefix = ["ghp", "_"].concat();
    let canary_secret = format!("{canary_prefix}ZyXwVuTsRqPoNmLkJiHgFeDcBa9876543210");
    let secret_oversized = format!(
        "secret_canary_audit_anchor {} {}",
        canary_secret,
        (0..90)
            .map(|i| format!("padding_word_{i:03}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let secret_resp = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "audit:canary",
            "slot": "payload",
            "value": secret_oversized,
            "witness_kind": "tool_receipt",
            "auto_offload_blob": true
        }),
    );
    let resp_serialized = to_json_string(&secret_resp);
    assert!(
        !resp_serialized.contains(&canary_secret),
        "EP-3: raw secret canary leaked in mem_assert response"
    );
    if !is_mcp_error(&secret_resp) {
        let audit_compile = call_tool(
            &dispatcher,
            "mem_compile",
            json_obj!({
                "space_id": space,
                "query": "secret_canary_audit_anchor",
                "auto_deref_blobs": true
            }),
        );
        assert!(
            !is_mcp_error(&audit_compile),
            "audit compile failed: {audit_compile}"
        );
        let audit_serialized = to_json_string(&audit_compile);
        assert!(
            !audit_serialized.contains(&canary_secret),
            "EP-3: raw secret canary leaked in auto-deref compile output"
        );
    }
}
