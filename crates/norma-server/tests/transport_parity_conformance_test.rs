#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

use norma_core::{JsonValue, json_obj, parse_json, parse_json_slice, to_json_string};
use norma_server::stdio::run_stdio_io;
use norma_server::{
    AuthPolicyTable, MAX_REQUEST_BODY_BYTES, MCP_PROTOCOL_VERSION, McpDispatcher, Nrm2Header,
    STATUS_OK, STATUS_PAYLOAD_TOO_LARGE, ScopedKeyRecord, SpacePermission, StdioConfig,
    UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame, spawn_uds, write_nrm2_frame,
};
use norma_store::{DurabilityMode, NormaStore, StoreConfig, TempDirGuard};

const EXPECTED_TOOLS: [&str; 7] = [
    "mem_compile",
    "mem_deref",
    "mem_assert",
    "mem_blob_put",
    "mem_transition",
    "mem_feedback",
    "mem_status",
];

const FORBIDDEN_SCHEMA_KEYWORDS: [&str; 10] = [
    "$ref",
    "$defs",
    "definitions",
    "oneOf",
    "anyOf",
    "allOf",
    "not",
    "if",
    "then",
    "else",
];

fn open_temp_store(tmp: &TempDirGuard, name: &str) -> Arc<NormaStore> {
    let Ok(store) = NormaStore::open(
        StoreConfig::new(tmp.path().join(name)).with_durability(DurabilityMode::Normal),
    ) else {
        panic!("failed to open temp store {name}");
    };
    Arc::new(store)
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

fn call_mcp_uds_ok(sock_path: &Path, id: i64, name: &str, args: JsonValue) -> JsonValue {
    let body = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    }));
    let (st, rpc) = uds_call(sock_path, UdsOpcode::ToolCall, id as u64, body.as_bytes());
    assert_eq!(st, STATUS_OK, "UDS ToolCall {name} status {st}: {rpc}");
    extract_mcp_tool_json(&rpc, name)
}

fn run_stdio_lines(store: Arc<NormaStore>, cfg: StdioConfig, lines: &[String]) -> Vec<JsonValue> {
    let input = lines.join("\n") + "\n";
    let mut output = Vec::new();
    run_stdio_io(store, cfg, BufReader::new(input.as_bytes()), &mut output).expect("run_stdio_io");
    let out_str = String::from_utf8(output).expect("stdio utf8");
    out_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| parse_json(l).expect("stdio JSON-RPC line"))
        .collect()
}

fn run_stdio_requests(
    store: Arc<NormaStore>,
    cfg: StdioConfig,
    reqs: &[JsonValue],
) -> Vec<JsonValue> {
    let lines: Vec<String> = reqs.iter().map(to_json_string).collect();
    run_stdio_lines(store, cfg, &lines)
}

fn extract_mcp_tool_json(rpc: &JsonValue, tool_name: &str) -> JsonValue {
    assert!(
        rpc.get("error").is_none(),
        "MCP tool '{tool_name}' unexpected JSON-RPC error: {rpc}"
    );
    assert_eq!(
        rpc["result"]["isError"].as_bool(),
        Some(false),
        "MCP tool '{tool_name}' returned isError=true: {rpc}"
    );
    let text = rpc["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("missing content[0].text");
    parse_json(text).expect("tool text must be valid JSON")
}

fn assert_no_forbidden_schema_keywords(node: &JsonValue, path: &str) {
    match node {
        JsonValue::Object(m) => {
            for kw in FORBIDDEN_SCHEMA_KEYWORDS {
                assert!(
                    !m.contains_key(kw),
                    "forbidden schema keyword '{kw}' found at {path}"
                );
            }
            for (k, v) in m {
                assert_no_forbidden_schema_keywords(v, &format!("{path}.{k}"));
            }
        }
        JsonValue::Array(arr) => {
            for (idx, item) in arr.iter().enumerate() {
                assert_no_forbidden_schema_keywords(item, &format!("{path}[{idx}]"));
            }
        }
        _ => {}
    }
}

fn read_jsonl_event_for_atom(
    store: &NormaStore,
    tmp: &TempDirGuard,
    file_name: &str,
    space: &str,
    atom_id: &str,
) -> JsonValue {
    let export_path = tmp.path().join(file_name);
    store
        .export_jsonl(&export_path, Some(space))
        .expect("export_jsonl");
    let contents = fs::read_to_string(&export_path).expect("read jsonl");
    for line in contents.lines().filter(|l| !l.trim().is_empty()) {
        let row = parse_json(line).expect("parse jsonl row");
        if row.get("atom_id").and_then(JsonValue::as_str) == Some(atom_id) {
            return row;
        }
    }
    panic!("atom_id {atom_id} not found in exported JSONL");
}

#[test]
fn strict_flat_json_schema_conformance_uds_vs_stdio() {
    let tmp = TempDirGuard::new("parity_schema").expect("tempdir");
    let store = open_temp_store(&tmp, "schema_conformance");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let (st, uds_list) = uds_call(&sock_path, UdsOpcode::ToolsList, 1, b"");
    assert_eq!(st, STATUS_OK);
    let uds_tools = uds_list["tools"].as_array().expect("UDS tools array");

    let list_req = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/list",
        "params": {}
    });
    let stdio_resps = run_stdio_requests(Arc::clone(&store), StdioConfig::default(), &[list_req]);
    assert_eq!(stdio_resps.len(), 1);
    let stdio_tools = stdio_resps[0]["result"]["tools"]
        .as_array()
        .expect("stdio tools");

    assert_eq!(
        uds_tools, stdio_tools,
        "tools arrays from UDS ToolsList and stdio must be 100% identical"
    );
    assert_eq!(uds_tools.len(), EXPECTED_TOOLS.len());

    let actual_names: BTreeSet<&str> = uds_tools
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    let expected_names: BTreeSet<&str> = EXPECTED_TOOLS.into_iter().collect();
    assert_eq!(actual_names, expected_names);

    let mut saw_assert_auto_offload = false;
    let mut saw_compile_auto_deref = false;
    let mut saw_compile_deref_limit = false;

    for tool in uds_tools {
        let name = tool["name"].as_str().expect("tool name");
        let schema = tool.get("inputSchema").expect("inputSchema");
        assert_eq!(schema["type"].as_str(), Some("object"));
        assert_eq!(schema["additionalProperties"].as_bool(), Some(false));
        assert_no_forbidden_schema_keywords(schema, name);

        if name == "mem_assert" {
            assert_eq!(
                schema
                    .pointer("/properties/auto_offload_blob/type")
                    .and_then(JsonValue::as_str),
                Some("boolean")
            );
            saw_assert_auto_offload = true;
        }
        if name == "mem_compile" {
            assert_eq!(
                schema
                    .pointer("/properties/auto_deref_blobs/type")
                    .and_then(JsonValue::as_str),
                Some("boolean")
            );
            assert_eq!(
                schema
                    .pointer("/properties/deref_byte_limit/type")
                    .and_then(JsonValue::as_str),
                Some("integer")
            );
            saw_compile_auto_deref = true;
            saw_compile_deref_limit = true;
        }
    }

    assert!(saw_assert_auto_offload);
    assert!(saw_compile_auto_deref);
    assert!(saw_compile_deref_limit);

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn uds_mcp_and_stdio_wire_and_auto_blob_parity() {
    let tmp = TempDirGuard::new("parity_wire_blob").expect("tempdir");
    let store = open_temp_store(&tmp, "wire_blob");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");
    let space = "wire-blob-parity";

    let long_body = (0..110usize)
        .map(|i| format!("parity_chunk_{i:03}_verified"))
        .collect::<Vec<_>>()
        .join(" ");
    let val = format!("parity_header_anchor {long_body} parity_tail_anchor_9921");

    let asserted = call_mcp_uds_ok(
        &sock_path,
        1,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "svc:parity",
            "slot": "spec",
            "value": val,
            "witness_kind": "tool_receipt",
            "auto_offload_blob": true
        }),
    );
    let atom_id = asserted["atom"]["atom_id"]
        .as_str()
        .expect("atom_id")
        .to_string();
    let blob_id = asserted["atom"]["deref_blobs"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(JsonValue::as_str)
        .expect("blob_id")
        .to_string();

    let uds_mcp_comp = call_mcp_uds_ok(
        &sock_path,
        2,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "parity_header_anchor parity_tail_anchor_9921",
            "max_tokens": 1024u32,
            "auto_deref_blobs": true
        }),
    );
    let uds_comp_body = to_json_string(&json_obj!({
        "space_id": space,
        "query": "parity_header_anchor parity_tail_anchor_9921",
        "max_tokens": 1024u32,
        "auto_deref_blobs": true
    }));
    let (st_uc, uds_op_comp) =
        uds_call(&sock_path, UdsOpcode::Compile, 3, uds_comp_body.as_bytes());
    assert_eq!(st_uc, STATUS_OK);

    let stdio_resps = run_stdio_requests(
        Arc::clone(&store),
        StdioConfig::default(),
        &[json_obj!({
            "jsonrpc": "2.0",
            "id": 10i64,
            "method": "tools/call",
            "params": {
                "name": "mem_compile",
                "arguments": {
                    "space_id": space,
                    "query": "parity_header_anchor parity_tail_anchor_9921",
                    "max_tokens": 1024u32,
                    "auto_deref_blobs": true
                }
            }
        })],
    );
    let stdio_comp = extract_mcp_tool_json(&stdio_resps[0], "mem_compile");

    assert_eq!(uds_mcp_comp["prefix_hash"], uds_op_comp["prefix_hash"]);
    assert_eq!(uds_mcp_comp["prefix_hash"], stdio_comp["prefix_hash"]);
    for comp in [&uds_mcp_comp, &uds_op_comp, &stdio_comp] {
        let blobs = comp["dereferenced_blobs"].as_array().expect("deref blobs");
        assert!(blobs.iter().any(|b| {
            b["meta"]["blob_id"].as_str() == Some(blob_id.as_str())
                && b["text_utf8"]
                    .as_str()
                    .is_some_and(|t| t.contains("parity_tail_anchor_9921"))
        }));
    }

    let uds_deref_body = to_json_string(&json_obj!({
        "space_id": space,
        "atom_ids": [(atom_id.clone())],
        "blob_ids": [(blob_id.clone())]
    }));
    let (st_ud, uds_deref) = uds_call(&sock_path, UdsOpcode::Deref, 4, uds_deref_body.as_bytes());
    assert_eq!(st_ud, STATUS_OK);
    assert_eq!(uds_deref["atoms"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(uds_deref["blobs"].as_array().map_or(0, Vec::len), 1);

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn cross_space_ulid_isolation_and_scoped_auth_parity() {
    let tmp = TempDirGuard::new("parity_isolation").expect("tempdir");
    let store = open_temp_store(&tmp, "cross_space_isolation");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let alpha_marker = "ALPHA_ISOLATION_MARKER_771";
    let beta_marker = "BETA_ISOLATION_MARKER_992";

    let alpha_assert = call_mcp_uds_ok(
        &sock_path,
        1,
        "mem_assert",
        json_obj!({
            "space_id": "space-alpha",
            "kind": "state",
            "subject": "svc:alpha_node",
            "slot": "marker",
            "value": alpha_marker,
            "witness_kind": "tool_receipt",
            "evidence_ref": "iso-alpha"
        }),
    );
    let alpha_atom_id = alpha_assert["atom"]["atom_id"]
        .as_str()
        .expect("alpha_atom_id")
        .to_string();

    let beta_assert = call_mcp_uds_ok(
        &sock_path,
        2,
        "mem_assert",
        json_obj!({
            "space_id": "space-beta",
            "kind": "state",
            "subject": "svc:beta_node",
            "slot": "marker",
            "value": beta_marker,
            "witness_kind": "tool_receipt",
            "evidence_ref": "iso-beta"
        }),
    );
    let beta_atom_id = beta_assert["atom"]["atom_id"]
        .as_str()
        .expect("beta_atom_id")
        .to_string();

    let uds_mcp_compile = call_mcp_uds_ok(
        &sock_path,
        3,
        "mem_compile",
        json_obj!({
            "space_id": "space-alpha",
            "query": beta_marker,
            "max_tokens": 1024u32
        }),
    );
    let comp_str = to_json_string(&uds_mcp_compile);
    assert!(!comp_str.contains(&beta_atom_id));
    assert!(!comp_str.contains(beta_marker));

    let stdio_cross_deref = run_stdio_requests(
        Arc::clone(&store),
        StdioConfig::default(),
        &[json_obj!({
            "jsonrpc": "2.0",
            "id": 4i64,
            "method": "tools/call",
            "params": {
                "name": "mem_deref",
                "arguments": {
                    "space_id": "space-alpha",
                    "atom_ids": [(beta_atom_id.clone())]
                }
            }
        })],
    );
    let deref_out = extract_mcp_tool_json(&stdio_cross_deref[0], "mem_deref");
    assert_eq!(deref_out["atoms"].as_array().map_or(0, Vec::len), 0);

    let alpha_tok = ["parity", "alpha", "key"].join("-");
    let policy = AuthPolicyTable::enforced(vec![ScopedKeyRecord::from_plaintext_token(
        "alpha_only",
        &alpha_tok,
        vec!["space-alpha".into()],
        vec![SpacePermission::Read, SpacePermission::Write],
        true,
    )]);
    let caller = policy
        .authenticate_bearer(&alpha_tok, 1_000_000)
        .expect("authenticate bearer");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let denied = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 5i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_deref",
                    "arguments": { "atom_ids": [beta_atom_id] }
                }
            }),
            "parity",
            "agent",
            "sess",
            &caller,
            None,
        )
        .expect("rpc");
    assert!(denied.get("error").is_some());

    let allowed = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 6i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_deref",
                    "arguments": { "atom_ids": [alpha_atom_id] }
                }
            }),
            "parity",
            "agent",
            "sess",
            &caller,
            None,
        )
        .expect("rpc");
    assert!(allowed.get("error").is_none());

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn harness_and_agent_attribution_parity_uds_vs_stdio() {
    let tmp = TempDirGuard::new("parity_attribution").expect("tempdir");
    let store = open_temp_store(&tmp, "attribution_parity");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");
    let space = "attr-parity-space";

    let uds_assert = call_mcp_uds_ok(
        &sock_path,
        1,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "attr:uds_default",
            "slot": "origin",
            "value": "uds_socket",
            "witness_kind": "tool_receipt",
            "evidence_ref": "attr-1"
        }),
    );
    let uds_atom_id = uds_assert["atom"]["atom_id"].as_str().expect("uds_atom_id");
    let uds_events = store
        .inspect_events(Some(space), Some(uds_atom_id), 10)
        .expect("inspect");
    assert_eq!(uds_events.len(), 1);
    assert_eq!(uds_events[0].actor_harness, "norma-uds");
    let uds_jsonl = read_jsonl_event_for_atom(&store, &tmp, "attr_uds.jsonl", space, uds_atom_id);
    assert_eq!(uds_jsonl["actor_harness"].as_str(), Some("norma-uds"));

    let stdio_cfg = StdioConfig {
        default_harness: "fallback-stdio".into(),
        default_agent: "agent-stdio-custom".into(),
        default_session: "sess-stdio-attr".into(),
    };
    let stdio_resps = run_stdio_requests(
        Arc::clone(&store),
        stdio_cfg,
        &[
            json_obj!({
                "jsonrpc": "2.0",
                "id": 5i64,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "clientInfo": { "name": "stdio-client-harness", "version": "1.0.0" }
                }
            }),
            json_obj!({
                "jsonrpc": "2.0",
                "id": 6i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": space,
                        "kind": "state",
                        "subject": "attr:stdio_client",
                        "slot": "origin",
                        "value": "stdio_init_client",
                        "witness_kind": "tool_receipt",
                        "evidence_ref": "attr-2"
                    }
                }
            }),
        ],
    );
    let stdio_out = extract_mcp_tool_json(&stdio_resps[1], "mem_assert");
    let stdio_atom_id = stdio_out["atom"]["atom_id"]
        .as_str()
        .expect("stdio_atom_id");
    let stdio_jsonl =
        read_jsonl_event_for_atom(&store, &tmp, "attr_stdio.jsonl", space, stdio_atom_id);
    assert_eq!(
        stdio_jsonl["actor_harness"].as_str(),
        Some("stdio-client-harness")
    );
    assert_eq!(
        stdio_jsonl["actor_agent"].as_str(),
        Some("agent-stdio-custom")
    );

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn bounded_request_body_cap_parity_uds_vs_stdio() {
    let tmp = TempDirGuard::new("parity_body_cap").expect("tempdir");
    let store = open_temp_store(&tmp, "body_cap_parity");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let filler = "x".repeat(MAX_REQUEST_BODY_BYTES + 1024);
    let oversized_line = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": {
            "name": "mem_compile",
            "arguments": {
                "space_id": "global",
                "query": filler
            }
        }
    }));
    assert!(oversized_line.len() > MAX_REQUEST_BODY_BYTES);

    let mut s = UnixStream::connect(&sock_path).expect("connect uds");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    let hdr = Nrm2Header::new(
        UdsOpcode::ToolCall as u16,
        0,
        0,
        u32::try_from(oversized_line.len()).expect("len"),
        1,
    );
    s.write_all(&hdr.encode()).expect("hdr");
    s.flush().expect("flush");
    let (resp_hdr, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read 413")
        .expect("413 frame");
    assert_eq!(resp_hdr.status_code, STATUS_PAYLOAD_TOO_LARGE);
    drop(s);

    let followup_valid = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 2i64,
        "method": "tools/list",
        "params": {}
    }));
    let stdio_resps = run_stdio_lines(
        Arc::clone(&store),
        StdioConfig::default(),
        &[oversized_line, followup_valid],
    );
    assert_eq!(stdio_resps.len(), 2);
    assert_eq!(
        stdio_resps[0]
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(-32600)
    );
    assert_eq!(
        stdio_resps[1].get("id").and_then(JsonValue::as_i64),
        Some(2)
    );
    assert!(stdio_resps[1].get("error").is_none());
    let tools = stdio_resps[1]
        .pointer("/result/tools")
        .and_then(JsonValue::as_array)
        .expect("tools");
    assert_eq!(tools.len(), EXPECTED_TOOLS.len());

    handle.shutdown().expect("shutdown uds");
}

#[test]
fn deref_section_id_and_neighbor_radius_parity_uds_stdio_and_scoped_caller() {
    let tmp = TempDirGuard::new("parity_section_deref").expect("tempdir");
    let store = open_temp_store(&tmp, "section_parity");
    let sock_path = tmp.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mut alpha_ids = Vec::new();
    for idx in 1..=10 {
        let slot = format!("turn_1_{idx:02}");
        let val = format!(
            "Turn {idx}: Sector alpha monitor recorded calibration phase {idx} with nominal telemetry status."
        );
        let ev_ref = format!("alpha#{idx}");
        let r = call_mcp_uds_ok(
            &sock_path,
            idx,
            "mem_assert",
            json_obj!({
                "space_id": "space-alpha",
                "kind": "state",
                "subject": "session:alpha:ops",
                "slot": slot,
                "value": val,
                "witness_kind": "tool_receipt",
                "evidence_ref": ev_ref
            }),
        );
        alpha_ids.push(r["atom"]["atom_id"].as_str().expect("atom_id").to_owned());
    }

    let uds_sec_body = to_json_string(&json_obj!({
        "space_id": "space-alpha",
        "section_id": "all_arcs"
    }));
    let (st_uds_sec, uds_sec) = uds_call(&sock_path, UdsOpcode::Deref, 20, uds_sec_body.as_bytes());
    assert_eq!(st_uds_sec, STATUS_OK, "uds section_id deref: {uds_sec}");

    let stdio_sec_line = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 21i64,
        "method": "tools/call",
        "params": {
            "name": "mem_deref",
            "arguments": {
                "space_id": "space-alpha",
                "section_id": "all_arcs"
            }
        }
    }));
    let stdio_sec_resps = run_stdio_lines(
        Arc::clone(&store),
        StdioConfig::default(),
        &[stdio_sec_line],
    );
    let stdio_sec = extract_mcp_tool_json(&stdio_sec_resps[0], "mem_deref");
    assert_eq!(
        uds_sec["blobs"][0]["text_utf8"],
        stdio_sec["blobs"][0]["text_utf8"]
    );
    assert!(
        stdio_sec["blobs"][0]["text_utf8"]
            .as_str()
            .is_some_and(|s| s.contains("[DOCTREE_V3_L2_ARCS]"))
    );

    let target_nb_ids = vec![alpha_ids[4].clone()];
    let uds_nb_body = to_json_string(&json_obj!({
        "space_id": "space-alpha",
        "atom_ids": target_nb_ids,
        "neighbor_turn_radius": 1i64
    }));
    let (st_uds_nb, uds_nb) = uds_call(&sock_path, UdsOpcode::Deref, 22, uds_nb_body.as_bytes());
    assert_eq!(
        st_uds_nb, STATUS_OK,
        "uds neighbor_turn_radius deref: {uds_nb}"
    );
    let target_nb_ids_stdio = vec![alpha_ids[4].clone()];
    let stdio_nb_line = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 23i64,
        "method": "tools/call",
        "params": {
            "name": "mem_deref",
            "arguments": {
                "space_id": "space-alpha",
                "atom_ids": target_nb_ids_stdio,
                "neighbor_turn_radius": 1i64
            }
        }
    }));
    let stdio_nb_resps =
        run_stdio_lines(Arc::clone(&store), StdioConfig::default(), &[stdio_nb_line]);
    let stdio_nb = extract_mcp_tool_json(&stdio_nb_resps[0], "mem_deref");
    assert_eq!(uds_nb["atoms"].as_array().map_or(0, Vec::len), 3);
    assert_eq!(
        uds_nb["atoms"].as_array().map_or(0, Vec::len),
        stdio_nb["atoms"].as_array().map_or(0, Vec::len)
    );

    let alpha_tok = ["parity", "sec", "alpha"].join("-");
    let policy = AuthPolicyTable::enforced(vec![ScopedKeyRecord::from_plaintext_token(
        "alpha_sec",
        &alpha_tok,
        vec!["space-alpha".into()],
        vec![SpacePermission::Read],
        true,
    )]);
    let caller = policy
        .authenticate_bearer(&alpha_tok, 1_000_000)
        .expect("auth");
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let allowed = dispatcher
        .handle_json_rpc_with_caller(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 24i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_deref",
                    "arguments": {
                        "space_id": "space-alpha",
                        "section_id": "all_arcs"
                    }
                }
            }),
            "parity",
            "agent",
            "sess",
            &caller,
            None,
        )
        .expect("rpc");
    assert!(
        allowed.get("error").is_none(),
        "scoped caller section_id failed: {allowed}"
    );

    handle.shutdown().expect("shutdown uds");
}
