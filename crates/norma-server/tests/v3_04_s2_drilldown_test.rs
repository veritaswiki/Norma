#![forbid(unsafe_code)]

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, JsonValue, NarrativeSliceAblationConfig, ScopeKey,
    WitnessKind, estimate_tokens, json_obj, parse_json, parse_json_slice, to_json_string,
};
use norma_server::schemas::{TOOL_MEM_COMPILE, TOOL_MEM_DEREF, tool_definitions};
use norma_server::{
    AuthPolicyTable, MAX_REQUEST_BODY_BYTES, McpDispatcher, STATUS_BAD_REQUEST, STATUS_OK,
    ScopedKeyRecord, SpacePermission, UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame,
    spawn_uds, write_nrm2_frame,
};
use norma_store::{
    AssertRequest, MAX_DEREF_BYTES, NormaStore, PutBlobRequest, StoreConfig, TempDirGuard,
};

fn extract_mcp_payload(raw: &JsonValue) -> JsonValue {
    let text = raw
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(JsonValue::as_str)
        .expect("mcp tool text");
    parse_json(text).expect("tool json")
}

fn uds_call(sock_path: &Path, opcode: UdsOpcode, req_id: u64, body: &[u8]) -> (u16, JsonValue) {
    let mut s = UnixStream::connect(sock_path).expect("connect uds");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    write_nrm2_frame(&mut s, opcode as u16, 0, 0, req_id, body).expect("write uds");
    let (hdr, resp) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read uds")
        .expect("uds frame");
    let parsed = parse_json_slice(&resp).unwrap_or(JsonValue::Null);
    (hdr.status_code, parsed)
}

fn populate_incident_turns(store: &NormaStore, space: &str) -> Vec<String> {
    let mut atom_ids = Vec::new();
    for idx in 1..=24 {
        let (role, body) = match idx {
            10 => (
                "user",
                "[turn_10] Operator asked: Why did cooling valve V-402 trigger a pressure alarm during inspection?"
                    .to_owned(),
            ),
            11 => (
                "assistant",
                "[turn_11] Because the secondary diaphragm seal had hairline fractures, the technician installed titanium gasket TG-9."
                    .to_owned(),
            ),
            _ => (
                if idx % 2 == 0 { "user" } else { "assistant" },
                format!(
                    "[turn_{idx:02}] Routine station checklist item {idx}: coolant flow nominal, telemetry bus healthy, ambient reading steady across shift {idx}."
                ),
            ),
        };
        let mut req = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:station:{role}"),
                slot: format!("turn_1_{idx:02}"),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(body),
            },
            WitnessKind::ToolReceipt,
        );
        req.evidence_ref = format!("station#{idx}");
        let r = store.assert_atom(req).expect("assert");
        atom_ids.push(r.atom.atom_id);
    }
    atom_ids
}

#[test]
fn g09_flat_seven_tools_and_s2_drilldown_protocol_e2e() {
    let defs = tool_definitions();
    assert_eq!(defs.len(), 7, "G09 must preserve exact 7 flat MCP tools");
    let deref_def = defs
        .iter()
        .find(|d| d.get("name").and_then(JsonValue::as_str) == Some(TOOL_MEM_DEREF))
        .expect("mem_deref tool");
    let props = deref_def
        .get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(JsonValue::as_object)
        .expect("flat properties");
    assert!(props.contains_key("neighbor_turn_radius"));
    assert!(props.contains_key("section_id"));

    let dir = TempDirGuard::new("norma-v3-04-s2").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open"));
    let atom_ids = populate_incident_turns(&store, "station_s2");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    let query = "Why did cooling valve V-402 trigger a pressure alarm during inspection?";
    let budget: i64 = 280;

    let raw_r1 = dispatcher
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 1i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_COMPILE,
                    "arguments": {
                        "space_id": "station_s2",
                        "query": query,
                        "max_tokens": budget,
                        "max_compile_rounds": 1i64
                    }
                }
            }),
            "test",
            "v3-04",
            "s1",
        )
        .expect("compile r1");
    let parsed_r1 = extract_mcp_payload(&raw_r1);
    let delta_r1 = parsed_r1
        .get("delta_block")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        !delta_r1.contains("titanium gasket TG-9"),
        "Round 1 must not already contain adjacent causal turn (prevents false-positive S-2 test): {delta_r1}"
    );

    let raw_r2 = dispatcher
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 2i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_COMPILE,
                    "arguments": {
                        "space_id": "station_s2",
                        "query": query,
                        "max_tokens": budget,
                        "max_compile_rounds": 2i64,
                        "include_evidence_report": true
                    }
                }
            }),
            "test",
            "v3-04",
            "s1",
        )
        .expect("compile r2");
    let parsed_r2 = extract_mcp_payload(&raw_r2);
    let delta_r2 = parsed_r2
        .get("delta_block")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let full_r2 = parsed_r2
        .get("full_text")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let reported_tok = parsed_r2
        .get("tokens_used")
        .and_then(JsonValue::as_u64)
        .expect("tokens_used") as u32;
    let actual_tok = estimate_tokens(full_r2);

    assert!(
        delta_r2.contains("titanium gasket TG-9"),
        "Round 2 S-2 drilldown must surface adjacent causal neighbor turn: {delta_r2}"
    );
    assert_eq!(
        reported_tok, actual_tok,
        "tokens_used must accurately match full_text after S-2 injection"
    );
    assert!(
        actual_tok <= budget as u32,
        "S-2 drilldown must strictly obey max_tokens={budget}, got {actual_tok}"
    );
    let trace = parsed_r2
        .get("iterative_trace")
        .expect("iterative_trace present");
    assert!(
        trace
            .get("rounds_executed")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0)
            >= 2
    );
    assert!(
        trace
            .get("extra_atoms_discovered")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0)
            >= 1
    );

    let rep = parsed_r2
        .get("evidence_report")
        .expect("evidence_report present");
    assert!(
        rep.get("subquery_coverage")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty())
    );
    assert!(
        rep.get("recommended_derefs")
            .and_then(JsonValue::as_array)
            .is_some()
    );

    let dir_off = TempDirGuard::new("norma-v3-04-s2-off").expect("tempdir off");
    let store_off = Arc::new(
        NormaStore::open(
            StoreConfig::new(dir_off.path())
                .with_narrative_slice(NarrativeSliceAblationConfig::all_disabled()),
        )
        .expect("open off"),
    );
    populate_incident_turns(&store_off, "station_s2");
    let disp_off = McpDispatcher::new(Arc::clone(&store_off));
    let raw_off = disp_off
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 3i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_COMPILE,
                    "arguments": {
                        "space_id": "station_s2",
                        "query": query,
                        "max_tokens": budget,
                        "max_compile_rounds": 2i64
                    }
                }
            }),
            "test",
            "v3-04",
            "s1",
        )
        .expect("compile off");
    let parsed_off = extract_mcp_payload(&raw_off);
    let delta_off = parsed_off
        .get("delta_block")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        !delta_off.contains("titanium gasket TG-9"),
        "disabling S-2 ablation flag must prevent Round 2 neighbor injection: {delta_off}"
    );

    let target_ids = vec![atom_ids[9].clone()];
    let raw_deref = dispatcher
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 4i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_DEREF,
                    "arguments": {
                        "space_id": "station_s2",
                        "atom_ids": target_ids,
                        "neighbor_turn_radius": 1i64
                    }
                }
            }),
            "test",
            "v3-04",
            "s1",
        )
        .expect("deref resp");
    let text_deref = raw_deref
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(JsonValue::as_str)
        .expect("deref text");
    assert!(text_deref.len() <= MAX_DEREF_BYTES);
    assert!(text_deref.contains("titanium gasket TG-9"));
}

#[test]
fn s2_blob_tile_drilldown_strictly_obeys_max_tokens_and_reports_accurate_tokens_used() {
    let dir = TempDirGuard::new("norma-v3-04-s2-budget").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open"));

    let mut doc = String::with_capacity(64_000);
    for i in 0..700 {
        doc.push_str(&format!(
            "Telemetry entry {i}: Cryo loop maintained constant helium pressure in sector north.\n"
        ));
    }
    doc.push_str(
        "CRITICAL EVENT: Auxiliary pump Kestrel-88 tripped due to resonant impeller bearing fatigue at 04:15 UTC.\n",
    );
    let meta = store
        .put_blob(PutBlobRequest {
            space_id: "cryo".into(),
            kind: BlobKind::TextUtf8,
            hint: "cryo_log.txt".into(),
            data: doc.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_020),
        })
        .expect("put_blob");
    let mut req = AssertRequest::new(
        "cryo",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:cryo".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Cryo plant weekly digest.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req.deref_blobs = vec![meta.blob_id];
    store.assert_atom(req).expect("assert");

    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let budget: u32 = 200;
    let budget_i64 = i64::from(budget);
    let raw = dispatcher
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 10i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_COMPILE,
                    "arguments": {
                        "space_id": "cryo",
                        "query": "Why did auxiliary pump Kestrel-88 trip at 04:15 UTC?",
                        "max_tokens": budget_i64,
                        "max_compile_rounds": 2i64
                    }
                }
            }),
            "test",
            "v3-04",
            "s1",
        )
        .expect("compile");
    let parsed = extract_mcp_payload(&raw);
    let full = parsed
        .get("full_text")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let reported = parsed
        .get("tokens_used")
        .and_then(JsonValue::as_u64)
        .expect("tokens_used") as u32;
    let actual = estimate_tokens(full);
    assert_eq!(
        reported, actual,
        "tokens_used must equal estimate_tokens(full_text)"
    );
    assert!(
        actual <= budget,
        "full_text tokens {actual} exceeded max_tokens budget {budget}"
    );
}

#[test]
fn section_id_deref_enforces_scoped_caller_acl_and_uds_transport_parity() {
    let dir = TempDirGuard::new("norma-v3-04-sec-acl").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open"));
    let alpha_ids = populate_incident_turns(&store, "space-alpha");
    let _beta_ids = populate_incident_turns(&store, "space-beta");

    let alpha_tok = ["v304", "alpha", "scoped"].join("-");
    let policy = AuthPolicyTable::enforced(vec![ScopedKeyRecord::from_plaintext_token(
        "alpha_reader",
        &alpha_tok,
        vec!["space-alpha".into()],
        vec![SpacePermission::Read],
        true,
    )]);
    let caller = policy
        .authenticate_bearer(&alpha_tok, 1_000_000)
        .expect("auth");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    let ok_resp = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 1i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_DEREF,
                    "arguments": {
                        "space_id": "space-alpha",
                        "section_id": "all_arcs"
                    }
                }
            }),
            "test",
            "agent",
            "s1",
            &caller,
            None,
        )
        .expect("scoped allowed");
    assert!(
        ok_resp.get("error").is_none(),
        "authorized scoped caller must succeed on section_id: {ok_resp}"
    );
    let ok_payload = extract_mcp_payload(&ok_resp);
    let sec_txt = ok_payload["blobs"][0]["text_utf8"].as_str().unwrap_or("");
    assert!(sec_txt.contains("[DOCTREE_V3_L2_ARCS]"));

    let denied_foreign = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 2i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_DEREF,
                    "arguments": {
                        "space_id": "space-beta",
                        "section_id": "all_arcs"
                    }
                }
            }),
            "test",
            "agent",
            "s1",
            &caller,
            None,
        )
        .expect("scoped foreign");
    assert_eq!(
        denied_foreign
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(-32003),
        "unauthorized space_id on section_id must be forbidden: {denied_foreign}"
    );

    let denied_missing_space = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 3i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_DEREF,
                    "arguments": {
                        "section_id": "all_arcs"
                    }
                }
            }),
            "test",
            "agent",
            "s1",
            &caller,
            None,
        )
        .expect("scoped missing space");
    assert_eq!(
        denied_missing_space
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(-32003),
        "scoped caller omitting space_id on section_id must fail-closed: {denied_missing_space}"
    );

    let sock_path = dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let uds_sec_body = to_json_string(&json_obj!({
        "space_id": "space-alpha",
        "section_id": "all_arcs"
    }));
    let (st_sec, body_sec) = uds_call(&sock_path, UdsOpcode::Deref, 1, uds_sec_body.as_bytes());
    assert_eq!(st_sec, STATUS_OK, "UDS Deref section_id failed: {body_sec}");
    assert!(
        body_sec["blobs"][0]["text_utf8"]
            .as_str()
            .is_some_and(|s| s.contains("[DOCTREE_V3_L2_ARCS]"))
    );

    let alpha_target = vec![alpha_ids[9].clone()];
    let uds_nb_body = to_json_string(&json_obj!({
        "space_id": "space-alpha",
        "atom_ids": alpha_target,
        "neighbor_turn_radius": 1i64
    }));
    let (st_nb, body_nb) = uds_call(&sock_path, UdsOpcode::Deref, 2, uds_nb_body.as_bytes());
    assert_eq!(
        st_nb, STATUS_OK,
        "UDS Deref neighbor_turn_radius failed: {body_nb}"
    );
    assert_eq!(body_nb["atoms"].as_array().map_or(0, Vec::len), 3);

    let uds_bad_rad = to_json_string(&json_obj!({
        "space_id": "space-alpha",
        "section_id": "all_arcs",
        "neighbor_turn_radius": 9i64
    }));
    let (st_bad, _) = uds_call(&sock_path, UdsOpcode::Deref, 3, uds_bad_rad.as_bytes());
    assert_eq!(st_bad, STATUS_BAD_REQUEST);

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn section_id_deref_allows_authorized_scoped_caller_with_colon_in_space_id() {
    let dir = TempDirGuard::new("norma-v3-04-section-colon-acl").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open"));

    let mut items = Vec::new();
    for i in 0..18usize {
        items.push((
            format!("s_{i:02}"),
            "user",
            format!("turn_{i:02}"),
            format!("Colon-space station telemetry log {i}: cryo valve pressure nominal."),
        ));
    }
    let jsonl: String = items
        .iter()
        .map(|(s, r, _id, c)| {
            format!(
                "{{\"session_id\":\"{s}\",\"timestamp\":\"2026-04-01\",\"role\":\"{r}\",\"content\":\"{c}\"}}\n"
            )
        })
        .collect();
    store
        .ingest_sessions(
            "space:alpha",
            norma_store::SessionFormat::Jsonl,
            &jsonl,
            &norma_core::BitemporalAblationConfig::all_enabled(),
        )
        .expect("ingest space:alpha");

    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let colon_tok = ["v304", "colon", "scoped"].join("-");
    let policy = AuthPolicyTable::enforced(vec![ScopedKeyRecord::from_plaintext_token(
        "colon_reader",
        &colon_tok,
        vec!["space:alpha".into()],
        vec![SpacePermission::Read],
        true,
    )]);
    let caller = policy
        .authenticate_bearer(&colon_tok, 1_000_000)
        .expect("auth");

    let allowed = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 101i64,
                "method": "tools/call",
                "params": {
                    "name": TOOL_MEM_DEREF,
                    "arguments": {
                        "space_id": "space:alpha",
                        "section_id": "all_arcs"
                    }
                }
            }),
            "test",
            "agent",
            "s1",
            &caller,
            None,
        )
        .expect("scoped colon space_id section_id");
    assert!(
        allowed.get("error").is_none(),
        "authorized scoped caller with colon in space_id must succeed: {allowed}"
    );
    let txt = allowed
        .pointer("/result/content/0/text")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        txt.contains("[DOCTREE_V3_L2_ARCS]"),
        "expected DocTree V3 arcs in deref response: {txt}"
    );
}
