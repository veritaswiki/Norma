#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use norma_core::{JsonValue, ToJson, json_obj, parse_json, parse_json_slice, to_json_string};
use norma_server::mcp_dispatch::{MAX_DEREF_HANDLES, MAX_JSONRPC_BATCH_SIZE};
use norma_server::{
    AuthPolicyTable, CallerContext, MAX_REQUEST_BODY_BYTES, MCP_PROTOCOL_VERSION, McpDispatcher,
    Nrm2Header, STATUS_BAD_REQUEST, STATUS_OK, STATUS_PAYLOAD_TOO_LARGE, ScopedKeyRecord,
    SpacePermission, UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame, spawn_uds,
    write_nrm2_frame,
};
use norma_store::{NormaStore, StoreConfig, TempDirGuard};

fn open_temp_store(tmp: &TempDirGuard, name: &str) -> Arc<NormaStore> {
    let Ok(store) = NormaStore::open(StoreConfig::new(tmp.path().join(name))) else {
        panic!("failed to open temp store {name}");
    };
    Arc::new(store)
}

fn connect_uds(sock_path: &Path) -> UnixStream {
    let s = UnixStream::connect(sock_path).expect("uds connect");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    s
}

fn uds_call(sock_path: &Path, opcode: UdsOpcode, req_id: u64, body: &[u8]) -> (u16, JsonValue) {
    let mut stream = connect_uds(sock_path);
    write_nrm2_frame(&mut stream, opcode as u16, 0, 0, req_id, body).expect("uds write");
    let (hdr, resp) = read_nrm2_frame(&mut stream, MAX_REQUEST_BODY_BYTES)
        .expect("uds read")
        .expect("uds frame");
    let parsed = parse_json_slice(&resp).unwrap_or(JsonValue::Null);
    (hdr.status_code, parsed)
}

fn call_uds_mcp(sock_path: &Path, id: i64, name: &str, args: JsonValue) -> JsonValue {
    let req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    }));
    let (st, rpc) = uds_call(sock_path, UdsOpcode::ToolCall, id as u64, req.as_bytes());
    assert_eq!(st, STATUS_OK, "tool {name} UDS status {st}: {rpc}");
    assert_eq!(rpc["result"]["isError"].as_bool(), Some(false), "{rpc}");
    let text = rpc["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("tool content text");
    parse_json(text).expect("tool JSON payload")
}

#[test]
fn external_agent_lifecycle_uds_and_mcp_parity() {
    let tmp = TempDirGuard::new("open_conn_lifecycle").expect("tempdir");
    let store = open_temp_store(&tmp, "lifecycle_parity");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let (st_init, init_json) = uds_call(&sock_path, UdsOpcode::Initialize, 1, b"");
    assert_eq!(st_init, STATUS_OK);
    assert_eq!(
        init_json.get("protocolVersion").and_then(JsonValue::as_str),
        Some(MCP_PROTOCOL_VERSION)
    );

    let (st_list, list_json) = uds_call(&sock_path, UdsOpcode::ToolsList, 2, b"");
    assert_eq!(st_list, STATUS_OK);
    let tool_names: Vec<&str> = list_json["tools"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default();
    for expected_tool in [
        "mem_assert",
        "mem_blob_put",
        "mem_compile",
        "mem_transition",
        "mem_feedback",
        "mem_deref",
        "mem_status",
    ] {
        assert!(
            tool_names.contains(&expected_tool),
            "ToolsList missing '{expected_tool}': {tool_names:?}"
        );
    }

    let space = "conformance_ops";
    let asserted = call_uds_mcp(
        &sock_path,
        3,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "edge_gateway",
            "slot": "tls_mode",
            "cardinality": "single",
            "value": "strict_mtls_v13",
            "value_type": "literal",
            "witness_kind": "model_assertion",
            "evidence_ref": "conformance-assert-1"
        }),
    );
    let atom_id = asserted
        .pointer("/atom/atom_id")
        .and_then(JsonValue::as_str)
        .expect("atom_id")
        .to_string();
    assert_eq!(
        asserted
            .pointer("/atom/revision")
            .and_then(JsonValue::as_u64),
        Some(1)
    );

    let promoted = call_uds_mcp(
        &sock_path,
        4,
        "mem_transition",
        json_obj!({
            "space_id": space,
            "atom_id": (atom_id.clone()),
            "expected_rev": 1u64,
            "action": "promote",
            "target_tier": "e2_verified",
            "witness_kind": "test_pass",
            "evidence_ref": "conformance:test_pass"
        }),
    );
    assert_eq!(
        promoted.pointer("/atom/tier").and_then(JsonValue::as_str),
        Some("e2_verified")
    );

    let mcp_compiled = call_uds_mcp(
        &sock_path,
        5,
        "mem_compile",
        json_obj!({ "space_id": space, "query": "edge_gateway tls_mode", "max_tokens": 1024u32 }),
    );
    let frame_id = mcp_compiled["frame_id"]
        .as_str()
        .expect("frame_id")
        .to_string();
    let full_text = mcp_compiled["full_text"].as_str().unwrap_or("");
    assert!(
        full_text.contains("strict_mtls_v13") || full_text.contains("edge_gateway"),
        "expected compiled text to reference atom, got: {mcp_compiled}"
    );

    let uds_comp_body = to_json_string(&json_obj!({
        "space_id": space,
        "query": "edge_gateway tls_mode",
        "max_tokens": 1024u32
    }));
    let (st_comp, uds_compiled) =
        uds_call(&sock_path, UdsOpcode::Compile, 6, uds_comp_body.as_bytes());
    assert_eq!(st_comp, STATUS_OK);
    assert_eq!(uds_compiled["prefix_hash"], mcp_compiled["prefix_hash"]);

    let deref = call_uds_mcp(
        &sock_path,
        7,
        "mem_deref",
        json_obj!({
            "space_id": space,
            "atom_ids": [(atom_id.clone())],
            "include_provenance": true
        }),
    );
    assert_eq!(deref["atoms"].as_array().map_or(0, Vec::len), 1);

    let fb = call_uds_mcp(
        &sock_path,
        8,
        "mem_feedback",
        json_obj!({
            "frame_id": frame_id,
            "cited_atoms": [(atom_id.clone())],
            "verdict": "verified_success",
            "evidence_ref": "conformance:fb"
        }),
    );
    assert!(
        fb["cited_updated"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );

    let (st_status, uds_status) = uds_call(&sock_path, UdsOpcode::Status, 9, b"");
    assert_eq!(st_status, STATUS_OK);
    assert!(uds_status["total_atoms"].as_u64().unwrap_or(0) >= 1);

    let ph_req = to_json_string(&json_obj!({ "space_id": space }));
    let (st_ph, ph_val) = uds_call(&sock_path, UdsOpcode::PrefixHash, 10, ph_req.as_bytes());
    assert_eq!(st_ph, STATUS_OK);
    assert_eq!(ph_val["prefix_hash"], mcp_compiled["prefix_hash"]);

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn scoped_auth_rejection_and_cross_space_isolation() {
    let tmp = TempDirGuard::new("open_conn_scoped_auth").expect("tempdir");
    let store = open_temp_store(&tmp, "scoped_auth");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    let alpha_token = ["conf", "alpha", "rw", "key"].join("-");
    let beta_token = ["conf", "beta", "ro", "key"].join("-");
    let revoked_token = ["conf", "revoked", "key"].join("-");
    let wrong_token = ["conf", "wrong", "key"].join("-");

    let alpha_rw = ScopedKeyRecord::from_plaintext_token(
        "alpha_rw",
        &alpha_token,
        vec!["space_alpha".to_string()],
        vec![
            SpacePermission::Read,
            SpacePermission::Write,
            SpacePermission::Transition,
        ],
        true,
    );
    let beta_ro = ScopedKeyRecord::from_plaintext_token(
        "beta_ro",
        &beta_token,
        vec!["space_beta".to_string()],
        vec![SpacePermission::Read],
        false,
    );
    let mut revoked_key = ScopedKeyRecord::from_plaintext_token(
        "revoked_key",
        &revoked_token,
        vec!["space_alpha".to_string()],
        vec![SpacePermission::Read],
        false,
    );
    revoked_key.revoked = true;

    let policy = AuthPolicyTable::enforced(vec![alpha_rw, beta_ro, revoked_key]);
    assert!(policy.authenticate_bearer("", 1_000_000).is_err());
    assert!(policy.authenticate_bearer(&wrong_token, 1_000_000).is_err());
    assert!(
        policy
            .authenticate_bearer(&revoked_token, 1_000_000)
            .is_err()
    );

    let alpha_caller = policy
        .authenticate_bearer(&alpha_token, 1_000_000)
        .expect("alpha caller");
    let beta_caller = policy
        .authenticate_bearer(&beta_token, 1_000_000)
        .expect("beta caller");

    let call_with = |caller: &CallerContext, name: &str, args: JsonValue| -> JsonValue {
        dispatcher
            .handle_json_rpc_with_caller(
                json_obj!({
                    "jsonrpc": "2.0",
                    "id": 1i64,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": args }
                }),
                "conformance",
                "agent",
                "sess",
                caller,
                None,
            )
            .expect("rpc resp")
    };

    let alpha_assert = call_with(
        &alpha_caller,
        "mem_assert",
        json_obj!({
            "space_id": "space_alpha",
            "kind": "state",
            "subject": "alpha_vault",
            "slot": "region",
            "value": "alpha_isolated_value",
            "witness_kind": "tool_receipt"
        }),
    );
    assert_eq!(alpha_assert["result"]["isError"].as_bool(), Some(false));
    let alpha_text = alpha_assert["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("alpha text");
    let alpha_payload = parse_json(alpha_text).expect("alpha json");
    let alpha_atom_id = alpha_payload["atom"]["atom_id"]
        .as_str()
        .expect("alpha_atom_id")
        .to_string();

    let cross_compile = call_with(
        &beta_caller,
        "mem_compile",
        json_obj!({ "space_id": "space_alpha", "query": "alpha_isolated_value" }),
    );
    assert!(cross_compile.get("error").is_some());

    let cross_deref = call_with(
        &beta_caller,
        "mem_deref",
        json_obj!({ "atom_ids": [alpha_atom_id] }),
    );
    assert!(cross_deref.get("error").is_some());

    let beta_ro_write = call_with(
        &beta_caller,
        "mem_assert",
        json_obj!({
            "space_id": "space_beta",
            "kind": "state",
            "subject": "b",
            "slot": "s",
            "value": "denied",
            "witness_kind": "tool_receipt"
        }),
    );
    assert!(beta_ro_write.get("error").is_some());

    let alpha_cross_beta = call_with(
        &alpha_caller,
        "mem_compile",
        json_obj!({ "space_id": "space_beta", "query": "anything" }),
    );
    assert!(alpha_cross_beta.get("error").is_some());
}

fn assert_no_torn_markers(text: &str) {
    for line in text.lines() {
        if let Some(idx) = line.find("TORN_CHECK_") {
            let suffix = &line[idx..];
            assert!(
                suffix.contains("_END"),
                "torn read detected in compiled text: {suffix}"
            );
        }
    }
}

#[test]
fn concurrent_multi_client_reads_writes_zero_torn_reads() {
    let tmp = TempDirGuard::new("open_conn_concurrent").expect("tempdir");
    let store = open_temp_store(&tmp, "concurrent");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mut threads = Vec::new();
    for wid in 0..4usize {
        let sp = sock_path.clone();
        threads.push(std::thread::spawn(move || {
            for iter in 0..6usize {
                let marker = format!("TORN_CHECK_{wid}_{iter}_PAYLOAD_END");
                let res = call_uds_mcp(
                    &sp,
                    (wid * 100 + iter + 1) as i64,
                    "mem_assert",
                    json_obj!({
                        "space_id": "conc_sp",
                        "kind": "state",
                        "subject": (format!("worker_{wid}")),
                        "slot": (format!("slot_{iter}")),
                        "value": marker,
                        "witness_kind": "tool_receipt"
                    }),
                );
                assert!(res["atom"]["atom_id"].as_str().is_some());
            }
        }));
    }
    for rid in 0..4usize {
        let sp = sock_path.clone();
        threads.push(std::thread::spawn(move || {
            for iter in 0..6usize {
                let body = to_json_string(&json_obj!({
                    "space_id": "conc_sp",
                    "query": "TORN_CHECK",
                    "max_tokens": 1024u32
                }));
                let (st, val) = uds_call(
                    &sp,
                    UdsOpcode::Compile,
                    (500 + rid * 10 + iter) as u64,
                    body.as_bytes(),
                );
                assert_eq!(st, STATUS_OK);
                if let Some(txt) = val.get("full_text").and_then(JsonValue::as_str) {
                    assert_no_torn_markers(txt);
                }
            }
        }));
    }
    for th in threads {
        th.join().expect("concurrent worker panicked");
    }

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn malformed_and_oversized_inputs_return_bounded_graceful_errors() {
    let tmp = TempDirGuard::new("open_conn_bounds").expect("tempdir");
    let store = open_temp_store(&tmp, "malformed_bounds");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let malformed = b"{not-json";
    let (st_mcp, _) = uds_call(&sock_path, UdsOpcode::ToolCall, 1, malformed);
    assert_eq!(st_mcp, STATUS_BAD_REQUEST);

    let (st_comp, _) = uds_call(&sock_path, UdsOpcode::Compile, 2, malformed);
    assert_eq!(st_comp, STATUS_BAD_REQUEST);

    let (st_deref, _) = uds_call(&sock_path, UdsOpcode::Deref, 3, malformed);
    assert_eq!(st_deref, STATUS_BAD_REQUEST);

    let (st_empty_batch, empty_batch) = uds_call(&sock_path, UdsOpcode::ToolCall, 4, b"[]");
    assert_eq!(st_empty_batch, STATUS_BAD_REQUEST);
    assert_eq!(
        empty_batch
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(-32600)
    );

    let oversized_batch_items: Vec<JsonValue> = (0..=MAX_JSONRPC_BATCH_SIZE)
        .map(|i| json_obj!({ "jsonrpc": "2.0", "id": (i as i64), "method": "ping" }))
        .collect();
    let batch_body = to_json_string(&JsonValue::Array(oversized_batch_items));
    let (st_over_batch, over_batch) =
        uds_call(&sock_path, UdsOpcode::ToolCall, 5, batch_body.as_bytes());
    assert_eq!(st_over_batch, STATUS_BAD_REQUEST);
    assert_eq!(
        over_batch
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(-32600)
    );

    let mut s = connect_uds(&sock_path);
    let oversized_len = u32::try_from(MAX_REQUEST_BODY_BYTES + 1024).expect("u32");
    let hdr = Nrm2Header::new(UdsOpcode::Compile as u16, 0, 0, oversized_len, 6);
    s.write_all(&hdr.encode()).expect("hdr");
    s.flush().expect("flush");
    let (hdr_413, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read 413")
        .expect("413 frame");
    assert_eq!(hdr_413.status_code, STATUS_PAYLOAD_TOO_LARGE);
    drop(s);

    let too_many_ids: Vec<String> = (0..=MAX_DEREF_HANDLES)
        .map(|i| format!("atom_missing_{i:04}"))
        .collect();
    let mcp_deref_body = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 50i64,
        "method": "tools/call",
        "params": {
            "name": "mem_deref",
            "arguments": { "atom_ids": (too_many_ids.to_json()) }
        }
    }));
    let (st_md, md_val) = uds_call(
        &sock_path,
        UdsOpcode::ToolCall,
        7,
        mcp_deref_body.as_bytes(),
    );
    assert_eq!(st_md, STATUS_OK);
    assert_eq!(
        md_val
            .pointer("/result/isError")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let uds_deref_body = to_json_string(&json_obj!({ "atom_ids": (too_many_ids.to_json()) }));
    let (st_ud, _) = uds_call(&sock_path, UdsOpcode::Deref, 8, uds_deref_body.as_bytes());
    assert_eq!(st_ud, STATUS_BAD_REQUEST);

    handle.shutdown().expect("shutdown uds");
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        panic!("failed to read directory {}", dir.display());
    };
    for entry in entries {
        let Ok(entry) = entry else {
            panic!("failed to read directory entry under {}", dir.display());
        };
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn production_module_loc_ceiling_enforced() {
    const MAX_PROD_MODULE_LOC: usize = 700;

    let Some(workspace_root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
    else {
        panic!("failed to resolve workspace root from CARGO_MANIFEST_DIR");
    };

    let src_dirs = [
        "crates/norma-core/src",
        "crates/norma-store/src",
        "crates/norma-server/src",
        "crates/norma-cli/src",
    ];

    let mut checked = 0usize;
    let mut violations = Vec::new();

    for rel_dir in src_dirs {
        let full_dir = workspace_root.join(rel_dir);
        let mut files = Vec::new();
        collect_rs_files(&full_dir, &mut files);
        files.sort();

        for file in files {
            let file_name = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if file_name.to_ascii_lowercase().contains("test") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&file) else {
                panic!("failed to read {}", file.display());
            };
            let loc = content.lines().count();
            checked += 1;
            if loc > MAX_PROD_MODULE_LOC {
                let rel = file.strip_prefix(workspace_root).unwrap_or(&file);
                violations.push(format!(
                    "{}: {loc} lines (ceiling: {MAX_PROD_MODULE_LOC})",
                    rel.display()
                ));
            }
        }
    }

    assert!(
        checked > 0,
        "expected at least one production .rs file to be checked"
    );
    assert!(
        violations.is_empty(),
        "production module LOC ceiling ({MAX_PROD_MODULE_LOC}) exceeded:\n{}",
        violations.join("\n")
    );
}
