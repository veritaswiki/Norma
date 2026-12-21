#![forbid(unsafe_code)]

use std::sync::Arc;

use norma_core::{
    ArithmeticHeaderSnapshot, ClaimAssertion, JsonValue, MAX_COMPILE_BYTES, VerifierIssueKind,
    json_obj, parse_json, verify_claims_against_evidence,
};
use norma_server::McpDispatcher;
use norma_store::{
    DerefRequest, DurabilityMode, MAX_DEREF_BYTES, NormaStore, StoreConfig, TempDirGuard,
    project_chronological_timeline, project_deduplicated_set_enumeration,
};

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
        .handle_json_rpc(req, "test-harness", "wave3-test", "sess-wave3-1")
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
fn default_compile_omits_wave3_fields_for_wire_compat() {
    let (_dir, store) = open_test_store("wave3_wire_compat");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave3-compat-space";

    let assert_resp = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "service:billing",
            "slot": "currency",
            "value": "USD",
            "witness_kind": "principal_directive"
        }),
    );
    assert!(!is_mcp_error(&assert_resp), "assert failed: {assert_resp}");

    let compile_resp = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "billing currency"
        }),
    );
    assert!(
        !is_mcp_error(&compile_resp),
        "compile failed: {compile_resp}"
    );
    let payload = extract_tool_payload(&compile_resp);
    assert!(payload.get("iterative_trace").is_none());
    assert!(payload.get("arithmetic_headers").is_none());
    assert!(payload.get("verification_report").is_none());
}

#[test]
fn verify_evidence_triggers_abstention_on_empty_and_passes_on_active_evidence() {
    let (_dir, store) = open_test_store("wave3_verify_gate");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave3-verify-space";

    let empty_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "nonexistent_quantum_flux_anchor",
            "verify_evidence": true
        }),
    );
    assert!(
        !is_mcp_error(&empty_compile),
        "empty verify compile failed: {empty_compile}"
    );
    let empty_payload = extract_tool_payload(&empty_compile);
    let empty_arith = empty_payload
        .get("arithmetic_headers")
        .expect("arithmetic_headers present on empty verify");
    assert_eq!(empty_arith["active_set_count"].as_u64(), Some(0));
    let empty_report = empty_payload
        .get("verification_report")
        .expect("verification_report present on empty verify");
    assert_eq!(empty_report["abstention_triggered"].as_bool(), Some(true));
    assert_eq!(empty_report["active_evidence_count"].as_u64(), Some(0));

    for (subj, slot, val) in [
        (
            "release:v1",
            "ship_date",
            "2026-01-10 deployment milestone alpha",
        ),
        (
            "release:v2",
            "ship_date",
            "2026-01-25 deployment milestone beta",
        ),
    ] {
        let res = call_tool(
            &dispatcher,
            "mem_assert",
            json_obj!({
                "space_id": space,
                "kind": "state",
                "subject": subj,
                "slot": slot,
                "value": val,
                "witness_kind": "tool_receipt"
            }),
        );
        assert!(!is_mcp_error(&res), "assert failed: {res}");
    }

    let active_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "deployment milestone ship_date",
            "verify_evidence": true
        }),
    );
    assert!(
        !is_mcp_error(&active_compile),
        "active verify compile failed: {active_compile}"
    );
    let active_payload = extract_tool_payload(&active_compile);
    let active_report = active_payload
        .get("verification_report")
        .expect("verification_report present on active verify");
    assert_eq!(active_report["passed"].as_bool(), Some(true));
    assert_eq!(active_report["abstention_triggered"].as_bool(), Some(false));
    assert_eq!(active_report["rejected_claims"].as_u64(), Some(0));
    assert!(
        active_report["active_evidence_count"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    );
    let active_arith = active_payload
        .get("arithmetic_headers")
        .expect("arithmetic_headers present on active verify");
    assert!(
        active_arith["active_set_count"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    );
}

#[test]
fn bounded_iterative_compile_respects_round_bounds_and_size_cap() {
    let (_dir, store) = open_test_store("wave3_iterative_rounds");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave3-iter-space";

    for (subj, slot, val) in [
        (
            "user:profile",
            "cardio",
            "weekly trail running and endurance training",
        ),
        (
            "user:profile",
            "nutrition",
            "high protein recovery meals after workout",
        ),
        (
            "user:profile",
            "budget",
            "monthly savings allocation and expense tracker",
        ),
    ] {
        let res = call_tool(
            &dispatcher,
            "mem_assert",
            json_obj!({
                "space_id": space,
                "kind": "state",
                "subject": subj,
                "slot": slot,
                "value": val,
                "witness_kind": "tool_receipt"
            }),
        );
        assert!(!is_mcp_error(&res), "assert failed: {res}");
    }

    let out_of_bounds = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "health fitness routine",
            "max_compile_rounds": 4u64
        }),
    );
    assert!(is_mcp_error(&out_of_bounds));

    let zero_rounds = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "health fitness routine",
            "max_compile_rounds": 0u64
        }),
    );
    assert!(is_mcp_error(&zero_rounds));

    let iter_compile = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "health fitness routine",
            "max_compile_rounds": 3u64,
            "verify_evidence": true
        }),
    );
    assert!(
        !is_mcp_error(&iter_compile),
        "iterative compile failed: {iter_compile}"
    );
    let raw_text = iter_compile["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("raw compile json");
    assert!(raw_text.len() <= MAX_COMPILE_BYTES);

    let payload = extract_tool_payload(&iter_compile);
    let trace = payload
        .get("iterative_trace")
        .expect("iterative_trace present when max_compile_rounds > 1");
    let rounds = trace["rounds_executed"].as_u64().expect("rounds_executed");
    assert!((1..=3).contains(&rounds));
}

#[test]
fn verifier_rejects_superseded_citations_and_arithmetic_mismatches() {
    let (_dir, store) = open_test_store("wave3_superseded_verifier");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave3-superseded-space";

    let old_resp = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "cluster:primary",
            "slot": "region",
            "value": "us-east-1 on 2026-02-01",
            "witness_kind": "tool_receipt"
        }),
    );
    assert!(!is_mcp_error(&old_resp), "old assert failed: {old_resp}");
    let old_id = extract_tool_payload(&old_resp)["atom"]["atom_id"]
        .as_str()
        .expect("old atom_id")
        .to_string();

    let new_resp = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "cluster:primary",
            "slot": "region",
            "value": "us-west-2 on 2026-02-15",
            "witness_kind": "tool_receipt",
            "supersedes_id": (old_id.clone())
        }),
    );
    assert!(!is_mcp_error(&new_resp), "new assert failed: {new_resp}");
    let new_id = extract_tool_payload(&new_resp)["atom"]["atom_id"]
        .as_str()
        .expect("new atom_id")
        .to_string();

    let deref_resp = store
        .deref(DerefRequest {
            space_id: Some(space.into()),
            atom_ids: vec![old_id.clone(), new_id.clone()],
            blob_ids: Vec::new(),
            byte_offset: 0,
            byte_limit: MAX_DEREF_BYTES,
            include_quarantined: false,
            include_superseded: true,
            include_provenance: false,
            ..DerefRequest::default()
        })
        .expect("deref both atoms");

    let set_enum = project_deduplicated_set_enumeration(&deref_resp.atoms);
    let timeline = project_chronological_timeline(&deref_resp.atoms, None);
    let arith = ArithmeticHeaderSnapshot {
        active_set_count: Some(set_enum.total_matched),
        timeline_event_count: Some(timeline.entries.len()),
        timeline_span_days: timeline.span_days,
        timeline_dates_iso: timeline
            .entries
            .iter()
            .map(|e| e.iso_date.clone())
            .collect(),
    };

    let superseded_claim = vec![ClaimAssertion {
        claim_id: "c_stale".into(),
        cited_atom_ids: vec![old_id],
        claimed_count: None,
        claimed_date_iso: None,
        claimed_span_days: None,
    }];
    let stale_report =
        verify_claims_against_evidence(&superseded_claim, &deref_resp.atoms, Some(&arith));
    assert!(!stale_report.passed);
    assert_eq!(stale_report.rejected_claims, 1);
    assert!(
        stale_report
            .issues
            .iter()
            .any(|i| i.kind == VerifierIssueKind::SupersededCitation)
    );

    let bad_count_claim = vec![ClaimAssertion {
        claim_id: "c_bad_count".into(),
        cited_atom_ids: vec![new_id.clone()],
        claimed_count: Some(99),
        claimed_date_iso: None,
        claimed_span_days: None,
    }];
    let count_report =
        verify_claims_against_evidence(&bad_count_claim, &deref_resp.atoms, Some(&arith));
    assert!(!count_report.passed);
    assert!(
        count_report
            .issues
            .iter()
            .any(|i| i.kind == VerifierIssueKind::CountMismatch)
    );

    let uncited_claim = vec![ClaimAssertion {
        claim_id: "c_missing".into(),
        cited_atom_ids: Vec::new(),
        claimed_count: None,
        claimed_date_iso: None,
        claimed_span_days: None,
    }];
    let missing_report =
        verify_claims_against_evidence(&uncited_claim, &deref_resp.atoms, Some(&arith));
    assert!(!missing_report.passed);
    assert!(
        missing_report
            .issues
            .iter()
            .any(|i| i.kind == VerifierIssueKind::MissingEvidenceCitation)
    );

    let valid_claim = vec![ClaimAssertion {
        claim_id: "c_valid".into(),
        cited_atom_ids: vec![new_id],
        claimed_count: arith.active_set_count,
        claimed_date_iso: None,
        claimed_span_days: None,
    }];
    let valid_report =
        verify_claims_against_evidence(&valid_claim, &deref_resp.atoms, Some(&arith));
    assert!(valid_report.passed);
    assert_eq!(valid_report.verified_claims, 1);
    assert_eq!(valid_report.rejected_claims, 0);
}

#[test]
fn feedback_accepts_valid_outcome_kind_and_rejects_unknown_value() {
    let (_dir, store) = open_test_store("wave3_feedback_outcome");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "wave3-feedback-space";

    let assert_resp = call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "router:epistemic",
            "slot": "mode",
            "value": "calibrated",
            "witness_kind": "tool_receipt"
        }),
    );
    assert!(!is_mcp_error(&assert_resp), "assert failed: {assert_resp}");
    let atom_id = extract_tool_payload(&assert_resp)["atom"]["atom_id"]
        .as_str()
        .expect("atom_id")
        .to_string();

    let compile_resp = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "epistemic router calibrated"
        }),
    );
    assert!(
        !is_mcp_error(&compile_resp),
        "compile failed: {compile_resp}"
    );
    let frame_id = extract_tool_payload(&compile_resp)["frame_id"]
        .as_str()
        .expect("frame_id")
        .to_string();

    let ok_fb = call_tool(
        &dispatcher,
        "mem_feedback",
        json_obj!({
            "frame_id": (frame_id.clone()),
            "cited_atoms": [atom_id],
            "verdict": "verified_success",
            "outcome_kind": "late_deref_rescue"
        }),
    );
    assert!(
        !is_mcp_error(&ok_fb),
        "feedback with valid outcome_kind failed: {ok_fb}"
    );
    let weights = store.space_routing_weights(space);
    assert!(weights.revision >= 1);
    assert!(weights.blob_index_milli > 1_000);

    let bad_fb = call_tool(
        &dispatcher,
        "mem_feedback",
        json_obj!({
            "frame_id": frame_id,
            "verdict": "verified_failure",
            "outcome_kind": "bogus_outcome"
        }),
    );
    assert!(is_mcp_error(&bad_fb));
}
