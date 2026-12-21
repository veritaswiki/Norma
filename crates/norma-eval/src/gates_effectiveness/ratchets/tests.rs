use norma_core::json::JsonValue;
use norma_core::{AtomKind, AtomValue, Cardinality, GuardPolarity, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, DurabilityMode, MAX_DEREF_BYTES, NormaStore, StoreConfig};

use crate::eval_json as json;

use crate::harness::TempWorkDir;

use super::{
    extract_tool_payload, is_mcp_error, verify_auto_blob_offload_deref_ratchet,
    verify_ce02_wire_kv_prefix_ratchet,
};

#[test]
fn mcp_error_and_payload_extraction_boundaries() {
    assert!(is_mcp_error(&json!({ "error": { "code": -32600 } })));
    assert!(is_mcp_error(&json!({ "result": { "isError": true } })));
    assert!(!is_mcp_error(&json!({ "result": { "isError": false } })));
    assert!(!is_mcp_error(&json!({})));
    assert!(!is_mcp_error(&JsonValue::Null));
    assert!(!is_mcp_error(&json!(["not", "an", "object"])));

    let valid = json!({
        "result": {
            "content": [json!({ "text": "{\"ok\":true,\"count\":3}" })]
        }
    });
    let parsed = extract_tool_payload(&valid, "valid").expect("valid payload");
    assert_eq!(parsed.get("ok").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(parsed.get("count").and_then(JsonValue::as_u64), Some(3));

    for malformed in [
        json!({}),
        json!({ "result": { "content": [] } }),
        json!({ "result": { "content": [json!({ "text": 42 })] } }),
        json!({ "result": { "content": [json!({ "text": "{not-json" })] } }),
    ] {
        assert!(extract_tool_payload(&malformed, "bad").is_err());
    }
}

#[test]
fn auto_blob_and_ce02_wire_ratchets_pass_on_isolated_store() {
    let auto_blob = verify_auto_blob_offload_deref_ratchet(42).expect("auto-blob ratchet");
    assert_eq!(
        auto_blob.get("passed").and_then(JsonValue::as_bool),
        Some(true)
    );
    let observed = auto_blob
        .get("observed_capped_bytes")
        .and_then(JsonValue::as_u64)
        .expect("observed_capped_bytes");
    assert!(observed <= MAX_DEREF_BYTES as u64);

    let dir = TempWorkDir::new("ce02-unit").expect("temp work dir");
    let store = NormaStore::open(
        StoreConfig::new(dir.path().join("norma.db")).with_durability(DurabilityMode::Normal),
    )
    .expect("open store");
    for i in 0..8u64 {
        let kind = if i < 2 {
            AtomKind::Guard {
                target: format!("svc:wire_guard_{i}"),
                polarity: GuardPolarity::Forbid,
                rule: format!("must_keep_prefix_{i}"),
                redirect: Some("use_frozen_prefix".to_string()),
                hard_pin: i == 0,
            }
        } else {
            AtomKind::State {
                subject: format!("svc:wire_{i}"),
                slot: "probe".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("ce02 wire prefix invariance probe {i}")),
            }
        };
        let witness = if i < 2 {
            WitnessKind::PrincipalDirective
        } else {
            WitnessKind::ToolReceipt
        };
        store
            .assert_atom(AssertRequest::new(
                "ce02-unit",
                ScopeKey::global(),
                kind,
                witness,
            ))
            .expect("assert atom");
    }
    store.refresh_snapshot().expect("refresh snapshot");

    let ce02 = verify_ce02_wire_kv_prefix_ratchet(&store, "ce02-unit").expect("ce02 ratchet");
    assert_eq!(ce02.get("passed").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        ce02.get("short_circuit_ok").and_then(JsonValue::as_bool),
        Some(true)
    );
}
