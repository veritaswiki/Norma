use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, GuardPolarity, JsonValue, MAX_OPERATOR_STEPS,
    json_obj,
};
use norma_store::bulk::BulkIngestItem;

use super::batch_parse::parse_batch_steps;
use super::{MAX_ASSERT_BATCH_ITEMS, parse_assert_batch_items};

#[test]
fn rejects_empty_oversized_and_malformed_batches() {
    assert!(parse_assert_batch_items(json_obj!({}), "h", "a", "s").is_err());
    assert!(parse_assert_batch_items(json_obj!({"items": []}), "h", "a", "s").is_err());

    let too_many: Vec<JsonValue> = (0..=MAX_ASSERT_BATCH_ITEMS)
        .map(|_| json_obj!({"kind": "state", "subject": "s", "slot": "k", "value": "v"}))
        .collect();
    let err = parse_assert_batch_items(
        json_obj!({"items": (JsonValue::Array(too_many))}),
        "h",
        "a",
        "s",
    )
    .expect_err("must reject oversized batch");
    assert!(err.contains("exceeds maximum"));
}

#[test]
fn parses_all_state_value_types_and_rejects_invalid_variants() {
    let payload = json_obj!({
        "space_id": "proj",
        "items": [
            {"kind": "state", "subject": "svc", "slot": "s1", "value": "hello"},
            {"kind": "state", "subject": "svc", "slot": "s2", "value_type": "int", "value": 42i64},
            {"kind": "state", "subject": "svc", "slot": "s3", "value_type": "bool", "value": "1"},
            {"kind": "state", "subject": "svc", "slot": "s4", "value_type": "sym", "value": "sym_a", "cardinality": "set"},
            {"kind": "state", "subject": "svc", "slot": "s5", "value_type": "blob_ref", "value": "b123"}
        ]
    });
    let (items, spaces) = parse_assert_batch_items(payload, "", "", "").expect("valid batch");
    assert_eq!(spaces, vec!["proj"]);
    assert_eq!(items.len(), 5);

    if let BulkIngestItem::Atom(a) = &items[3] {
        assert_eq!(a.actor_harness, "mcp");
        assert_eq!(a.actor_agent, "agent");
        assert_eq!(a.session_id, "default");
        assert_eq!(
            a.kind,
            AtomKind::State {
                subject: "svc".into(),
                slot: "s4".into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Sym("sym_a".into()),
            }
        );
    } else {
        panic!("expected Atom");
    }

    for bad in [
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value": [1i64, 2i64]}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value_type": "int", "value": "abc"}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value_type": "bool", "value": "maybe"}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value_type": "sym", "value": "   "}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value_type": "blob_ref", "value": ""}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value_type": "unknown", "value": "x"}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "cardinality": "many", "value": "x"}]}),
        json_obj!({"items": [{"kind": "state", "slot": "k", "value": "x"}]}),
        json_obj!({"items": [{"kind": "unknown"}]}),
    ] {
        assert!(parse_assert_batch_items(bad, "h", "a", "s").is_err());
    }
}

#[test]
fn parses_operator_guard_anchors_spaces_and_scope_precedence() {
    let payload = json_obj!({
        "space_id": "base_sp",
        "items": [
            {
                "kind": "operator",
                "domain": "deploy",
                "match_terms": ["rollout"],
                "steps": ["   ", "cargo test => 0 failed", "cargo build =>   "],
                "postcondition": "green",
                "anchor_file": "Cargo.toml",
                "anchor_digest": "abcd",
                "lease_seconds": (u64::MAX),
                "blob_ids": ["b1", "b2"],
                "deref_blobs": ["b2", "b3"],
                "target_scope": {"workspace": "ws_old", "repo": "r_old"},
                "workspace": "ws_new",
                "session": "sess_item"
            },
            {
                "space_id": "other_sp",
                "kind": "guard",
                "target": "db",
                "polarity": "forbid",
                "rule": "no drop table",
                "redirect": "use migration",
                "hard_pin": true
            }
        ]
    });
    let (items, spaces) = parse_assert_batch_items(payload, "cli", "bot", "fb").expect("valid");
    assert_eq!(spaces, vec!["base_sp", "other_sp"]);

    if let BulkIngestItem::Atom(op) = &items[0] {
        assert_eq!(op.scope.workspace.as_deref(), Some("ws_new"));
        assert_eq!(op.scope.repo.as_deref(), Some("r_old"));
        assert_eq!(op.session_id, "sess_item");
        assert_eq!(op.deref_blobs, vec!["b1", "b2", "b3"]);
        assert_eq!(op.anchors.len(), 2);
        assert!(matches!(op.anchors[0], Anchor::FileDigest { .. }));
        assert!(matches!(op.anchors[1], Anchor::LeaseUntilMs { unix_ms } if unix_ms == i64::MAX));
    } else {
        panic!("expected operator atom");
    }

    if let BulkIngestItem::Atom(g) = &items[1] {
        assert_eq!(
            g.kind,
            AtomKind::Guard {
                target: "db".into(),
                polarity: GuardPolarity::Forbid,
                rule: "no drop table".into(),
                redirect: Some("use migration".into()),
                hard_pin: true,
            }
        );
    } else {
        panic!("expected guard atom");
    }
}

#[test]
fn rejects_invalid_anchors_steps_and_witness_kind() {
    assert!(parse_batch_steps(vec![" => expect".into()], 0).is_err());
    let over_steps = vec!["   ".to_string(); MAX_OPERATOR_STEPS + 1];
    assert!(parse_batch_steps(over_steps, 0).is_err());

    for bad in [
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value": "v", "anchor_file": "a.rs"}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value": "v", "anchor_digest": "deadbeef"}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value": "v", "lease_seconds": 0u64}]}),
        json_obj!({"items": [{"kind": "state", "subject": "s", "slot": "k", "value": "v", "witness_kind": "bogus"}]}),
        json_obj!({"items": [{"kind": "guard", "target": "t", "polarity": "maybe", "rule": "r"}]}),
    ] {
        assert!(parse_assert_batch_items(bad, "h", "a", "s").is_err());
    }
}

#[test]
fn assert_batch_opt_in_consolidate_is_off_by_default_and_active_when_enabled() {
    use norma_core::{AtomKind, AtomValue};
    use norma_store::{NormaStore, RecallRequest};

    use crate::auth_policy::CallerContext;
    use crate::service::NormaService;

    let dir = std::env::temp_dir().join(format!(
        "norma_batch_consolidate_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let store = NormaStore::open_dir(&dir).expect("open store");
    let caller = CallerContext::local_admin();
    let svc = NormaService {
        store: &store,
        caller: &caller,
        metrics: None,
    };

    let bare_req = json_obj!({
        "space_id": "batch-bare",
        "items": [{
            "kind": "state",
            "subject": "turn:1",
            "slot": "text",
            "witness_kind": "corroboration",
            "value": "User: I moved to Kyoto yesterday and prefer vegan food."
        }]
    });
    let _ = svc
        .run_assert_batch(bare_req, "test", "agent", "sess-bare")
        .expect("bare batch");
    let bare_rec = store
        .recall(&RecallRequest::new(
            "batch-bare",
            "user:profile preference_diet",
        ))
        .expect("recall bare");
    assert!(
        !bare_rec.hits.iter().any(|h| matches!(
            &h.atom.kind,
            AtomKind::State { subject, .. } if subject == "user:profile"
        )),
        "default batch path must not emit consolidated atoms"
    );

    let opt_req = json_obj!({
        "space_id": "batch-opt",
        "consolidate": true,
        "items": [{
            "kind": "state",
            "subject": "turn:1",
            "slot": "text",
            "witness_kind": "corroboration",
            "value": "User: I prefer concise answers and moved to Kyoto yesterday."
        }]
    });
    let _ = svc
        .run_assert_batch(opt_req, "test", "agent", "sess-opt")
        .expect("opt-in batch");
    let opt_rec = store
        .recall(&RecallRequest::new(
            "batch-opt",
            "user:profile preference_style",
        ))
        .expect("recall opt");
    assert!(
        opt_rec.hits.iter().any(|h| matches!(
            &h.atom.kind,
            AtomKind::State { subject, value: AtomValue::Literal(v), .. }
                if subject == "user:profile" && v.contains("concise")
        )),
        "opt-in consolidate=true must emit UserProfilePreference atom"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mcp_assert_batch_canonicalize_dialogue_prevents_cross_space_bypass_and_enforces_cap() {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use norma_core::BitemporalAblationConfig;
    use norma_store::{CompileRequest, NormaStore, StoreConfig};

    use crate::auth_policy::{CallerContext, SpacePermission};
    use crate::mcp_dispatch::{JSONRPC_FORBIDDEN, McpDispatcher};

    let dir = std::env::temp_dir().join(format!(
        "norma_batch_p0_1_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let store = Arc::new(
        NormaStore::open(
            StoreConfig::new(&dir).with_bitemporal(BitemporalAblationConfig::all_enabled()),
        )
        .expect("open store"),
    );
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let restricted = CallerContext {
        key_id: "tenant_a_key".into(),
        allow_all_spaces: false,
        allowed_spaces: BTreeSet::from(["tenant_a".to_owned()]),
        permissions: BTreeSet::from([SpacePermission::Read, SpacePermission::Write]),
        strict_ingress_reject: true,
    };

    let req_no_top_space = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert_batch",
            "arguments": {
                "canonicalize_dialogue": true,
                "items": [{
                    "space_id": "tenant_a",
                    "kind": "state",
                    "subject": "session:s1:user",
                    "slot": "turn_1",
                    "value": "Marlo Quenby is famous for Bronze Lighthouse."
                }]
            }
        }
    });
    let resp1 = dispatcher
        .handle_json_rpc_with_caller(req_no_top_space, "mcp", "agent", "s1", &restricted, None)
        .expect("rpc resp 1");
    assert!(resp1.get("error").is_none(), "resp1 error: {resp1:?}");
    assert_ne!(
        resp1
            .pointer("/result/isError")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut global_req = CompileRequest::new("global");
    global_req.query = "Marlo Quenby famous".into();
    global_req.budget_tokens = 600;
    let global_compiled = store.compile(global_req).expect("compile global");
    assert!(
        !global_compiled.delta_block.contains("eav:marlo quenby")
            && !global_compiled.delta_block.contains("Bronze Lighthouse"),
        "unauthorized global space must stay completely empty: {}",
        global_compiled.delta_block
    );

    let mut tenant_req = CompileRequest::new("tenant_a");
    tenant_req.query = "Marlo Quenby famous".into();
    tenant_req.budget_tokens = 600;
    let tenant_compiled = store.compile(tenant_req).expect("compile tenant_a");
    assert!(
        tenant_compiled.delta_block.contains("eav:marlo quenby"),
        "derived EAV atom must be routed to tenant_a: {}",
        tenant_compiled.delta_block
    );

    let req_top_victim = json_obj!({
        "jsonrpc": "2.0",
        "id": 2i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert_batch",
            "arguments": {
                "space_id": "victim_space",
                "canonicalize_dialogue": true,
                "items": [{
                    "space_id": "tenant_a",
                    "kind": "state",
                    "subject": "session:s2:user",
                    "slot": "turn_2",
                    "value": "Marlo Quenby is famous for The Ivory Sundial."
                }]
            }
        }
    });
    let resp2 = dispatcher
        .handle_json_rpc_with_caller(req_top_victim, "mcp", "agent", "s2", &restricted, None)
        .expect("rpc resp 2");
    assert!(resp2.get("error").is_none(), "resp2 error: {resp2:?}");
    let mut victim_req = CompileRequest::new("victim_space");
    victim_req.query = "Marlo Quenby".into();
    victim_req.budget_tokens = 600;
    let victim_compiled = store.compile(victim_req).expect("compile victim");
    assert!(
        !victim_compiled.delta_block.contains("eav:marlo quenby")
            && !victim_compiled.delta_block.contains("Ivory Sundial"),
        "victim_space must have zero derived atoms: {}",
        victim_compiled.delta_block
    );

    let req_item_victim = json_obj!({
        "jsonrpc": "2.0",
        "id": 3i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert_batch",
            "arguments": {
                "canonicalize_dialogue": true,
                "items": [{
                    "space_id": "victim_space",
                    "kind": "state",
                    "subject": "session:s3:user",
                    "slot": "turn_3",
                    "value": "Marlo Quenby is famous for ForbiddenVal."
                }]
            }
        }
    });
    let resp3 = dispatcher
        .handle_json_rpc_with_caller(req_item_victim, "mcp", "agent", "s3", &restricted, None)
        .expect("rpc resp 3");
    assert_eq!(
        resp3.pointer("/error/code").and_then(JsonValue::as_i64),
        Some(JSONRPC_FORBIDDEN),
        "unauthorized item space must be rejected with JSONRPC_FORBIDDEN: {resp3:?}"
    );

    let oversized_items: Vec<JsonValue> = (0..1_200)
        .map(|i| {
            json_obj!({
                "space_id": "tenant_a",
                "kind": "state",
                "subject": (format!("session:cap_{i}:user")),
                "slot": (format!("turn_{i}")),
                "value": (format!("Author {i} is famous for Work {i}."))
            })
        })
        .collect();
    let req_cap = json_obj!({
        "jsonrpc": "2.0",
        "id": 4i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert_batch",
            "arguments": {
                "canonicalize_dialogue": true,
                "items": (JsonValue::Array(oversized_items))
            }
        }
    });
    let resp4 = dispatcher
        .handle_json_rpc_with_caller(req_cap, "mcp", "agent", "s_cap", &restricted, None)
        .expect("rpc resp 4");
    assert!(
        resp4.get("error").is_some()
            || resp4
                .pointer("/result/isError")
                .and_then(JsonValue::as_bool)
                == Some(true),
        "expanded batch exceeding MAX_ASSERT_BATCH_ITEMS must be rejected: {resp4:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
