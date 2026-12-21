#![forbid(unsafe_code)]

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

use norma_core::{
    AtomKind, AtomValue, Cardinality, JsonValue, ScopeKey, WitnessKind, json_obj, parse_json,
    parse_json_slice, to_json_string,
};
use norma_server::{
    MAX_REQUEST_BODY_BYTES, McpDispatcher, STATUS_OK, UDS_IO_TIMEOUT, UdsConfig, UdsOpcode,
    read_nrm2_frame, spawn_uds, write_nrm2_frame,
};
use norma_store::{AssertRequest, NormaStore, StoreConfig, TempDirGuard};

fn open_store(tmp: &TempDirGuard, name: &str) -> Arc<NormaStore> {
    let Ok(store) = NormaStore::open(StoreConfig::new(tmp.path().join(name))) else {
        panic!("failed to open temp store {name}");
    };
    Arc::new(store)
}

fn seed_real_atom(store: &NormaStore, space: &str, subject: &str, value: &str) {
    let Ok(_) = store.assert_atom(AssertRequest {
        space_id: space.into(),
        scope: ScopeKey::global(),
        kind: AtomKind::State {
            subject: subject.into(),
            slot: "state".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.into()),
        },
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "m6-ghost".into(),
        actor_harness: "m6".into(),
        actor_agent: "tester".into(),
        session_id: "seed".into(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(10_000),
    }) else {
        panic!("seed_real_atom failed for {space}");
    };
}

fn call_mcp_tool(dispatcher: &McpDispatcher, id: i64, name: &str, args: JsonValue) -> JsonValue {
    let req = json_obj!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    });
    let Some(resp) = dispatcher.handle_json_rpc(req, "m6-test", "agent", "sess-1") else {
        panic!("expected JSON-RPC response for {name}");
    };
    let Some(text) = resp
        .pointer("/result/content/0/text")
        .and_then(JsonValue::as_str)
    else {
        panic!("missing text payload for {name}: {resp}");
    };
    let Ok(parsed) = parse_json(text) else {
        panic!("non-JSON tool output for {name}: {text}");
    };
    parsed
}

fn send_uds_json(sock_path: &Path, opcode: UdsOpcode, req_id: u64, body: &str) -> (u16, JsonValue) {
    let Ok(mut stream) = UnixStream::connect(sock_path) else {
        panic!("uds connect failed");
    };
    let _ = stream.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(UDS_IO_TIMEOUT));
    write_nrm2_frame(&mut stream, opcode as u16, 0, 0, req_id, body.as_bytes()).expect("uds write");
    let (hdr, resp_bytes) = read_nrm2_frame(&mut stream, MAX_REQUEST_BODY_BYTES)
        .expect("uds read")
        .expect("uds frame");
    let parsed = parse_json_slice(&resp_bytes).unwrap_or(JsonValue::Null);
    (hdr.status_code, parsed)
}

#[test]
fn ghost_space_frame_activity_never_pollutes_guidance_or_status() {
    let Ok(tmp) = TempDirGuard::new("norma_ghost_seq") else {
        panic!("tempdir failed");
    };
    let store = open_store(&tmp, "ghost_seq");
    seed_real_atom(&store, "real_alpha", "auth_gateway", "uses_blake3_tokens");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    let ghost_names = ["ghost_missing_1", "ghost_missing_2", "ghost_after_frame"];
    for (idx, ghost) in ghost_names.iter().enumerate() {
        for repeat in 0..3 {
            let compiled = call_mcp_tool(
                &dispatcher,
                i64::try_from(idx * 10 + repeat + 1).unwrap_or(1),
                "mem_compile",
                json_obj!({ "space_id": (*ghost), "query": "auth_gateway", "max_tokens": 512u32 }),
            );
            let avail: Vec<&str> = compiled
                .get("available_spaces")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
                .unwrap_or_default();
            assert_eq!(
                avail,
                vec!["real_alpha"],
                "ghost='{ghost}' repeat={repeat}: guidance must list only real_alpha, got {compiled}"
            );
            assert!(
                compiled
                    .get("space_hint")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|h| !h.is_empty()),
                "ghost='{ghost}' repeat={repeat}: missing space_hint in {compiled}"
            );
        }

        let ghost_status = call_mcp_tool(
            &dispatcher,
            i64::try_from(100 + idx).unwrap_or(100),
            "mem_status",
            json_obj!({ "space_id": (*ghost) }),
        );
        let avail: Vec<&str> = ghost_status
            .get("available_spaces")
            .and_then(JsonValue::as_array)
            .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
            .unwrap_or_default();
        assert_eq!(
            avail,
            vec!["real_alpha"],
            "mem_status on ghost='{ghost}' must guide to real_alpha, got {ghost_status}"
        );
    }

    let omitted_compile = call_mcp_tool(
        &dispatcher,
        200,
        "mem_compile",
        json_obj!({ "query": "auth_gateway" }),
    );
    let omitted_avail: Vec<&str> = omitted_compile
        .get("available_spaces")
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    assert_eq!(omitted_avail, vec!["real_alpha"]);

    let global_status = call_mcp_tool(&dispatcher, 201, "mem_status", json_obj!({}));
    let listed: Vec<&str> = global_status
        .get("available_spaces")
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    assert_eq!(listed, vec!["real_alpha"]);
    for ghost in ghost_names {
        assert!(
            !listed.contains(&ghost),
            "ghost space '{ghost}' leaked into available_spaces"
        );
    }

    let Ok(rows) = store.list_spaces_summary() else {
        panic!("list_spaces_summary failed");
    };
    for row in rows {
        if ghost_names.contains(&row.space_id.as_str()) {
            assert_eq!(row.total_atoms, 0);
            assert_eq!(row.head_seq, 0);
        }
    }
}

#[test]
fn ghost_space_concurrent_mcp_and_uds_race_regression() {
    let Ok(tmp) = TempDirGuard::new("norma_ghost_race") else {
        panic!("tempdir failed");
    };
    let store = open_store(&tmp, "ghost_race");
    seed_real_atom(&store, "ops-real", "deploy_target", "loopback_only");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mut tasks = Vec::new();
    for i in 0..8usize {
        let d = dispatcher.clone();
        let sp = sock_path.clone();
        tasks.push(std::thread::spawn(move || {
            let ghost = format!("ghost_race_{i}");
            for r in 0..4usize {
                let comp = call_mcp_tool(
                    &d,
                    i64::try_from(i * 10 + r + 1).unwrap_or(1),
                    "mem_compile",
                    json_obj!({ "space_id": (ghost.clone()), "query": "deploy_target" }),
                );
                let avail: Vec<&str> = comp
                    .get("available_spaces")
                    .and_then(JsonValue::as_array)
                    .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
                    .unwrap_or_default();
                assert_eq!(
                    avail,
                    vec!["ops-real"],
                    "MCP race ghost='{ghost}' r={r}: {comp}"
                );
            }
            let body = to_json_string(&json_obj!({
                "space_id": (ghost.clone()),
                "query": "deploy_target"
            }));
            let (st, val) = send_uds_json(&sp, UdsOpcode::Compile, 100 + i as u64, &body);
            assert_eq!(st, STATUS_OK, "UDS Compile failed for {ghost}: {val}");
            let avail: Vec<&str> = val
                .get("available_spaces")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
                .unwrap_or_default();
            assert_eq!(
                avail,
                vec!["ops-real"],
                "UDS Compile race ghost='{ghost}': {val}"
            );

            let (st_r, val_r) = send_uds_json(&sp, UdsOpcode::Recall, 200 + i as u64, &body);
            assert_eq!(st_r, STATUS_OK, "UDS Recall failed for {ghost}: {val_r}");
            let avail_r: Vec<&str> = val_r
                .get("available_spaces")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
                .unwrap_or_default();
            assert_eq!(
                avail_r,
                vec!["ops-real"],
                "UDS Recall race ghost='{ghost}': {val_r}"
            );
        }));
    }

    for t in tasks {
        if t.join().is_err() {
            panic!("concurrent ghost-space task panicked");
        }
    }

    let (st_status, uds_status) = send_uds_json(&sock_path, UdsOpcode::Status, 999, "");
    assert_eq!(st_status, STATUS_OK);
    let spaces: Vec<&str> = uds_status
        .get("spaces")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|o| o.get("space_id").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        spaces,
        vec!["ops-real"],
        "UDS Status leaked ghost spaces: {uds_status}"
    );

    handle.shutdown().expect("shutdown uds");
}
