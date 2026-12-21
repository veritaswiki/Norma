#![forbid(unsafe_code)]

use std::sync::Arc;

use norma_core::{JsonValue, MAX_COMPILE_BYTES, json_obj, parse_json};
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
        .handle_json_rpc(req, "test-harness", "wave1-test", "sess-wave1")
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
fn wave1_deep_blob_recall_auto_deref_and_epistemic_signal() {
    let (_dir, store) = open_test_store("wave1_blob_epistemic");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave1-srv-blob";

    let mut long_doc = String::from("architecture_header_overview ");
    for i in 0..160usize {
        long_doc.push_str(&format!("filler_segment_{i:03}_deterministic_kernel "));
    }
    long_doc.push_str("deep_token_celestia_77412_verified_payload");

    let a1 = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "doc:deep_spec",
            "slot": "body",
            "value": long_doc,
            "witness_kind": "principal_directive",
            "auto_offload_blob": true
        }),
    );
    assert!(!is_mcp_error(&a1), "assert failed: {a1}");

    let compiled = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "deep_token_celestia_77412_verified_payload",
            "max_tokens": 1024u32,
            "auto_deref_blobs": true,
            "include_evidence_report": true
        }),
    );
    assert!(!is_mcp_error(&compiled), "compile failed: {compiled}");
    let raw_text = compiled["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("raw text");
    assert!(raw_text.len() <= MAX_COMPILE_BYTES);

    let payload = extract_tool_payload(&compiled);
    let deref = payload["dereferenced_blobs"]
        .as_array()
        .expect("dereferenced_blobs array");
    assert!(!deref.is_empty(), "deep blob must be auto-dereferenced");
    let mut total_deref_bytes = 0usize;
    let mut found_deep_needle = false;
    for item in deref {
        let text = item["text_utf8"].as_str().unwrap_or("");
        total_deref_bytes += text.len();
        if text.contains("deep_token_celestia_77412_verified_payload") {
            found_deep_needle = true;
        }
    }
    assert!(total_deref_bytes <= MAX_DEREF_BYTES);
    assert!(
        found_deep_needle,
        "auto-dereferenced blob must expose deep needle payload"
    );

    let report = &payload["evidence_report"];
    let gaps = report["coverage_gaps"]
        .as_array()
        .expect("coverage_gaps array");
    assert!(
        !gaps
            .iter()
            .any(|g| g.as_str() == Some("deep_token_celestia_77412_verified_payload")),
        "dereferenced blob text must satisfy coverage_gaps: {gaps:?}"
    );
    let ep = &report["epistemic_signal"];
    assert_eq!(ep["abstention_recommended"].as_bool(), Some(false));
    assert!(ep["active_evidence_count"].as_u64().unwrap_or(0) >= 1);
}
