#![forbid(unsafe_code)]

use std::sync::Arc;

use norma_core::{JsonValue, MAX_BUDGET_TOKENS, MAX_COMPILE_BYTES, json_obj, parse_json};
use norma_server::McpDispatcher;
use norma_store::{DurabilityMode, NormaStore, StoreConfig, TempDirGuard};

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
        .handle_json_rpc(req, "test-harness", "wave2-test", "sess-wave2")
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
fn evidence_report_and_dynamic_budget_preserve_wire_compat_and_prefix_determinism() {
    let (_dir, store) = open_test_store("wave2_evidence_budget");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave2-srv-space";

    let mut oversized = String::from("architecture_chronicle_anchor ");
    for i in 0..85usize {
        oversized.push_str(&format!("module_segment_{i:03}_deterministic_kernel "));
    }

    let a1 = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "doc:chronicle",
            "slot": "overview",
            "value": oversized,
            "witness_kind": "principal_directive",
            "auto_offload_blob": true
        }),
    );
    assert!(!is_mcp_error(&a1), "assert failed: {a1}");

    let baseline = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "compare timeline across architecture_chronicle_anchor missing_quantum_token",
            "max_tokens": 920u32
        }),
    );
    assert!(
        !is_mcp_error(&baseline),
        "baseline compile failed: {baseline}"
    );
    let bp = extract_tool_payload(&baseline);
    assert!(
        bp.get("evidence_report").is_none(),
        "wire compat: evidence_report must be omitted when include_evidence_report is false"
    );
    assert_eq!(bp["tokens_budget"].as_u64(), Some(920));
    let baseline_prefix_hash = bp["prefix_hash"].as_str().expect("prefix_hash").to_string();

    let with_report = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "compare timeline across architecture_chronicle_anchor missing_quantum_token",
            "max_tokens": 920u32,
            "include_evidence_report": true,
            "dynamic_budget": true
        }),
    );
    assert!(
        !is_mcp_error(&with_report),
        "dynamic/report compile failed: {with_report}"
    );
    let raw_text = with_report["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("raw text");
    assert!(raw_text.len() <= MAX_COMPILE_BYTES);

    let rp = extract_tool_payload(&with_report);
    let eff_budget = rp["tokens_budget"].as_u64().expect("tokens_budget");
    assert!(
        eff_budget > 920 && eff_budget <= u64::from(MAX_BUDGET_TOKENS),
        "dynamic_budget=true must scale above 920-token baseline, got {eff_budget}"
    );
    assert_eq!(
        rp["prefix_hash"].as_str(),
        Some(baseline_prefix_hash.as_str()),
        "dynamic_budget must preserve frozen prefix_hash determinism"
    );

    let report = rp
        .get("evidence_report")
        .expect("evidence_report must be present when requested");
    assert_eq!(report["sufficient"].as_bool(), Some(false));
    assert_eq!(report["effective_budget_tokens"].as_u64(), Some(eff_budget));
    let gaps = report["coverage_gaps"].as_array().expect("coverage_gaps");
    assert!(
        gaps.iter()
            .any(|g| g.as_str() == Some("missing_quantum_token")),
        "expected missing_quantum_token in coverage_gaps: {gaps:?}"
    );
    let unexpanded = report["unexpanded_blob_handles"]
        .as_array()
        .expect("unexpanded_blob_handles");
    assert!(
        !unexpanded.is_empty(),
        "expected unexpanded @blob handle when auto_deref_blobs is false"
    );
    let followups = report["suggested_followup_queries"]
        .as_array()
        .expect("suggested_followup_queries");
    assert!(!followups.is_empty());
}

#[test]
fn static_zero_embedding_dependency_guard() {
    let workspace_toml = include_str!("../../../Cargo.toml");
    for forbidden in ["fastembed", "candle", "ort =", "onnx", "bge", "e5"] {
        assert!(
            !workspace_toml.to_ascii_lowercase().contains(forbidden),
            "ZERO-EMBEDDING RED LINE VIOLATED: found '{forbidden}' in workspace Cargo.toml"
        );
    }
}
