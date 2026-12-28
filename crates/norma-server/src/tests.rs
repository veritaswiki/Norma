use std::collections::BTreeSet;
use std::fs;
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};

use norma_core::{
    AtomKind, AtomValue, Cardinality, JsonValue, ScopeKey, WitnessKind, json_obj, parse_json,
    parse_json_slice, to_json_string,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{AssertRequest, DurabilityMode, NormaStore, StoreConfig, TempDirGuard};

use crate::auth_policy::{CallerContext, SpacePermission};
use crate::firewall::ServerMetrics;
use crate::mcp_dispatch::args::parse_compile_args;
use crate::mcp_dispatch::{MAX_JSONRPC_BATCH_SIZE, McpDispatcher};
use crate::service::batch::MAX_UDS_ASSERT_BATCH_ITEMS;
use crate::service::uds_ops::{run_assert_batch_op, run_status_op};
use crate::service::{NormaService, ServiceError};
use crate::stdio::{StdioConfig, run_stdio_io};
use crate::sync_delta::SyncDeltaQuery;
use crate::uds::{
    DEFAULT_UDS_MAX_IN_FLIGHT, MAX_UDS_FRAME_BYTES, NRM2_FLAG_COMPRESSED, NRM2_HEADER_LEN,
    NRM2_MAGIC, NRM2_VERSION, Nrm2Header, STATUS_BAD_REQUEST, STATUS_OK, UDS_IO_TIMEOUT, UdsConfig,
    UdsOpcode, read_nrm2_frame, spawn_uds, write_nrm2_frame,
};
use crate::{MAX_REQUEST_BODY_BYTES, MCP_PROTOCOL_VERSION};

fn open_test_store() -> (TempDirGuard, Arc<NormaStore>) {
    let dir = TempDirGuard::new("norma_srv_unit").expect("temp dir");
    let cfg = StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal);
    let store = Arc::new(NormaStore::open(cfg).expect("open store"));
    (dir, store)
}

fn call_tool(disp: &McpDispatcher, id: i64, name: &str, args: JsonValue) -> JsonValue {
    let resp = disp
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }),
            "unit-harness",
            "unit-agent",
            "unit-sess",
        )
        .expect("rpc response");
    assert!(resp.get("error").is_none(), "rpc error: {resp}");
    assert_eq!(resp["result"]["isError"].as_bool(), Some(false), "{resp}");
    let txt = resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("tool text");
    parse_json(txt).expect("valid tool json")
}

fn uds_call(
    sock: &Path,
    opcode: UdsOpcode,
    flags: u16,
    req_id: u64,
    body: &[u8],
) -> (u16, JsonValue) {
    let mut s = UnixStream::connect(sock).expect("connect uds");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    write_nrm2_frame(&mut s, opcode as u16, 0, flags, req_id, body).expect("write");
    let (hdr, resp) = read_nrm2_frame(&mut s, MAX_UDS_FRAME_BYTES)
        .expect("read")
        .expect("frame");
    assert_eq!(hdr.request_id, req_id);
    (
        hdr.status_code,
        parse_json_slice(&resp).unwrap_or(JsonValue::Null),
    )
}

fn assert_no_forbidden_schema_keywords(node: &JsonValue, path: &str, is_root: bool) {
    const FORBIDDEN_KEYS: [&str; 6] = ["$ref", "$defs", "definitions", "oneOf", "anyOf", "allOf"];

    match node {
        JsonValue::Object(map) => {
            for key in FORBIDDEN_KEYS {
                assert!(
                    !map.contains_key(key),
                    "forbidden schema keyword '{key}' found at {path}"
                );
            }
            if !is_root {
                assert_ne!(
                    map.get("type").and_then(JsonValue::as_str),
                    Some("object"),
                    "nested type='object' found at {path}"
                );
            }
            for (k, v) in map {
                let child_path = format!("{path}.{k}");
                assert_no_forbidden_schema_keywords(v, &child_path, false);
            }
        }
        JsonValue::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                assert_no_forbidden_schema_keywords(item, &child_path, false);
            }
        }
        _ => {}
    }
}

#[test]
fn debug_summary_omits_service_error_payloads() {
    let value = "private-detail";
    let errors = [
        ServiceError::BadRequest(value.into()),
        ServiceError::BadJson(JsonValue::String(value.into())),
        ServiceError::Forbidden(value.into()),
        ServiceError::SecretRejected(value.into()),
        ServiceError::Internal(value.into()),
    ];
    for error in errors {
        assert!(!format!("{error:?}").contains(value));
    }
    assert!(format!("{:?}", ServiceError::BadRequest(value.into())).contains("BadRequest"));
}

#[test]
fn g09_flat_schema_recursive_ast_invariant() {
    let tools = McpDispatcher::tool_definitions();
    assert_eq!(tools.len(), 7, "expected exactly 7 MCP tools");

    let expected_names = [
        "mem_compile",
        "mem_deref",
        "mem_assert",
        "mem_blob_put",
        "mem_transition",
        "mem_feedback",
        "mem_status",
    ];
    let actual_names: Vec<&str> = tools
        .iter()
        .map(|t| {
            t.get("name")
                .and_then(JsonValue::as_str)
                .expect("tool name")
        })
        .collect();
    assert_eq!(actual_names, expected_names);

    for tool in &tools {
        let name = tool
            .get("name")
            .and_then(JsonValue::as_str)
            .expect("tool name");
        let schema = tool.get("inputSchema").expect("inputSchema present");
        assert_eq!(schema["type"].as_str(), Some("object"));
        assert_eq!(schema["additionalProperties"].as_bool(), Some(false));
        assert_no_forbidden_schema_keywords(schema, name, true);

        let props = schema
            .get("properties")
            .and_then(JsonValue::as_object)
            .expect("properties object");
        assert!(!props.is_empty());

        for (prop_name, prop_val) in props {
            let prop_obj = prop_val
                .as_object()
                .expect("property schema must be an object");
            let ty = prop_obj
                .get("type")
                .and_then(JsonValue::as_str)
                .expect("property type string");
            match ty {
                "string" | "integer" | "number" | "boolean" => {}
                "array" => {
                    let item_ty = prop_obj
                        .get("items")
                        .and_then(JsonValue::as_object)
                        .and_then(|i| i.get("type"))
                        .and_then(JsonValue::as_str)
                        .expect("array items must have primitive type");
                    assert!(matches!(item_ty, "string" | "integer"));
                }
                other => panic!("{name}.{prop_name} disallowed property type '{other}'"),
            }
        }
    }
}

#[test]
fn locked_constants_and_uds_config_validation() {
    assert_eq!(MAX_REQUEST_BODY_BYTES, 256 * 1024);
    assert_eq!(MCP_PROTOCOL_VERSION, "2025-03-26");
    assert_eq!(MAX_UDS_FRAME_BYTES, 16 * 1024 * 1024);
    assert_eq!(DEFAULT_UDS_MAX_IN_FLIGHT, 64);
    assert_eq!(NRM2_MAGIC, *b"NRM2");
    assert_eq!(NRM2_VERSION, 1);
    assert_eq!(NRM2_HEADER_LEN, 24);

    let hdr = Nrm2Header::new(UdsOpcode::Compile as u16, STATUS_OK, 1, 512, 99);
    let encoded = hdr.encode();
    let decoded = Nrm2Header::decode(&encoded).expect("decode Nrm2Header");
    assert_eq!(hdr, decoded);

    let mut bad_magic = encoded;
    bad_magic[0] = b'X';
    assert!(Nrm2Header::decode(&bad_magic).is_err());

    let mut bad_ver = encoded;
    bad_ver[4] = 9;
    assert!(Nrm2Header::decode(&bad_ver).is_err());

    let (_dir, store) = open_test_store();
    let bad_cfg = UdsConfig::new("/tmp/norma-zero.sock").with_max_in_flight(0);
    assert!(spawn_uds(store, bad_cfg).is_err());
}

#[test]
fn mcp_dispatcher_full_lifecycle_all_seven_tools_and_errors() {
    let (_dir, store) = open_test_store();
    let disp = McpDispatcher::new(Arc::clone(&store));

    let init = disp
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 1i64,
                "method": "initialize",
                "params": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }
            }),
            "h",
            "a",
            "s",
        )
        .expect("init");
    assert_eq!(
        init.pointer("/result/protocolVersion")
            .and_then(JsonValue::as_str),
        Some(MCP_PROTOCOL_VERSION)
    );

    assert!(
        disp.handle_json_rpc(
            json_obj!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            "h",
            "a",
            "s",
        )
        .is_none()
    );

    let ping = disp
        .handle_json_rpc(
            json_obj!({ "jsonrpc": "2.0", "id": 2i64, "method": "ping" }),
            "h",
            "a",
            "s",
        )
        .expect("ping");
    assert!(ping.get("result").is_some());

    let list = disp
        .handle_json_rpc(
            json_obj!({ "jsonrpc": "2.0", "id": 3i64, "method": "tools/list", "params": {} }),
            "h",
            "a",
            "s",
        )
        .expect("list");
    assert_eq!(list["result"]["tools"].as_array().map_or(0, Vec::len), 7);

    let space = "srv-lifecycle";
    let blob = call_tool(
        &disp,
        4,
        "mem_blob_put",
        json_obj!({
            "space_id": space,
            "kind": "log",
            "hint": "build",
            "content": "cargo test ok"
        }),
    );
    let blob_id = blob["blob_id"].as_str().expect("blob_id").to_string();

    let asserted = call_tool(
        &disp,
        5,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "ci",
            "slot": "status",
            "value": "green",
            "witness_kind": "test_pass",
            "blob_ids": [(blob_id.clone())]
        }),
    );
    let atom_id = asserted["atom"]["atom_id"]
        .as_str()
        .expect("atom_id")
        .to_string();

    let compiled = call_tool(
        &disp,
        6,
        "mem_compile",
        json_obj!({ "space_id": space, "query": "ci status green" }),
    );
    let frame_id = compiled["frame_id"].as_str().expect("frame_id").to_string();
    assert!(
        compiled["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("green"))
    );

    let derefed = call_tool(
        &disp,
        7,
        "mem_deref",
        json_obj!({
            "space_id": space,
            "atom_ids": [(atom_id.clone())],
            "blob_ids": [blob_id]
        }),
    );
    assert_eq!(derefed["atoms"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(derefed["blobs"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(
        derefed["blobs"][0]["text_utf8"].as_str(),
        Some("cargo test ok")
    );
    let slice = call_tool(
        &disp,
        71,
        "mem_deref",
        json_obj!({
            "space_id": space,
            "blob_ids": [(blob["blob_id"].clone())],
            "byte_offset": 1,
            "byte_limit": 1
        }),
    );
    assert_eq!(slice["blobs"][0]["text_utf8"].as_str(), Some("a"));

    let promoted = call_tool(
        &disp,
        8,
        "mem_transition",
        json_obj!({
            "space_id": space,
            "atom_id": (atom_id.clone()),
            "expected_rev": 1u64,
            "action": "promote",
            "target_tier": "e3_axiom",
            "witness_kind": "principal_directive"
        }),
    );
    assert_eq!(promoted["atom"]["tier"].as_str(), Some("e3_axiom"));

    let fb = call_tool(
        &disp,
        9,
        "mem_feedback",
        json_obj!({
            "frame_id": frame_id,
            "cited_atoms": [atom_id],
            "verdict": "verified_success"
        }),
    );
    assert!(
        fb["cited_updated"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );

    let st = call_tool(&disp, 10, "mem_status", json_obj!({ "space_id": space }));
    assert!(st["total_atoms"].as_u64().unwrap_or(0) >= 1);

    for (tool, args, expected) in [
        (
            "mem_deref",
            json_obj!({"atom_ids": ["a"], "byte_limit": 0}),
            "byte_limit",
        ),
        (
            "mem_compile",
            json_obj!({"deref_byte_limit": 0}),
            "deref_byte_limit",
        ),
        (
            "mem_feedback",
            json_obj!({"frame_id": "f", "verdict": "bad"}),
            "verified_success",
        ),
        (
            "mem_transition",
            json_obj!({"atom_id": "a", "action": "bad"}),
            "retract",
        ),
    ] {
        let reply = disp
            .handle_json_rpc(
                json_obj!({
                    "jsonrpc": "2.0", "id": 12i64, "method": "tools/call",
                    "params": {"name": tool, "arguments": (args)}
                }),
                "h",
                "a",
                "s",
            )
            .expect("invalid tool arguments must return a JSON-RPC response");
        assert_eq!(reply["result"]["isError"].as_bool(), Some(true), "{reply}");
        assert!(
            reply
                .pointer("/result/content/0/text")
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s.contains(expected)),
            "{reply}"
        );
    }

    let unknown_method = disp
        .handle_json_rpc(
            json_obj!({ "jsonrpc": "2.0", "id": 11i64, "method": "bogus/method" }),
            "h",
            "a",
            "s",
        )
        .expect("unknown method");
    assert_eq!(
        unknown_method
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );
}

#[test]
fn stdio_transport_framing_client_info_capture_and_strict_json_stdout() {
    let (_dir, store) = open_test_store();
    let reqs = format!(
        "{}\n{}\n{}\n",
        to_json_string(&json_obj!({
            "jsonrpc": "2.0",
            "id": 1i64,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "clientInfo": { "name": "codex-cli", "version": "1.0" }
            }
        })),
        to_json_string(&json_obj!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })),
        to_json_string(&json_obj!({
            "jsonrpc": "2.0",
            "id": 2i64,
            "method": "tools/call",
            "params": {
                "name": "mem_assert",
                "arguments": {
                    "space_id": "stdio-sp",
                    "kind": "state",
                    "subject": "stdio",
                    "slot": "harness",
                    "value": "captured",
                    "witness_kind": "tool_receipt"
                }
            }
        }))
    );
    let mut out = Vec::new();
    run_stdio_io(
        Arc::clone(&store),
        StdioConfig::default(),
        BufReader::new(reqs.as_bytes()),
        &mut out,
    )
    .expect("stdio");
    let text = String::from_utf8(out).expect("utf8");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    for l in &lines {
        let parsed = parse_json(l).expect("valid single-line JSON-RPC");
        assert_eq!(parsed["jsonrpc"].as_str(), Some("2.0"));
    }
    let events = store
        .inspect_events(Some("stdio-sp"), None, 5)
        .expect("events");
    assert_eq!(events[0].actor_harness, "codex-cli");
}

#[test]
fn uds_spawn_endpoints_and_security_guards() {
    let (dir, store) = open_test_store();
    let sock_path = dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mode = fs::symlink_metadata(&sock_path)
        .expect("stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let (st_ping, v_ping) = uds_call(&sock_path, UdsOpcode::Ping, 0, 1, b"");
    assert_eq!(st_ping, STATUS_OK);
    assert_eq!(v_ping["protocol"].as_str(), Some("NORM/1-BIN"));

    let batch_body = to_json_string(&json_obj!({
        "space_id": "uds-sp",
        "items": [{
            "kind": "state",
            "subject": "uds:node",
            "slot": "transport",
            "value": "norm_1_bin_fast",
            "witness_kind": "tool_receipt"
        }]
    }));
    let (st_b, v_b) = uds_call(
        &sock_path,
        UdsOpcode::AssertBatch,
        NRM2_FLAG_COMPRESSED,
        2,
        batch_body.as_bytes(),
    );
    assert_eq!(st_b, STATUS_OK);
    assert_eq!(v_b["atoms_inserted"].as_u64(), Some(1));

    let comp_body = to_json_string(&json_obj!({
        "space_id": "uds-sp",
        "query": "norm_1_bin_fast",
        "max_tokens": 1024u32
    }));
    let (st_c, v_c) = uds_call(&sock_path, UdsOpcode::Compile, 0, 3, comp_body.as_bytes());
    assert_eq!(st_c, STATUS_OK);
    assert!(
        v_c["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("norm_1_bin_fast"))
    );

    let rec_body = to_json_string(&json_obj!({
        "space_id": "uds-sp",
        "query": "norm_1_bin_fast",
        "limit": 5u64
    }));
    let (st_r, v_r) = uds_call(&sock_path, UdsOpcode::Recall, 0, 4, rec_body.as_bytes());
    assert_eq!(st_r, STATUS_OK);
    let atom_id = v_r["hits"][0]["atom"]["atom_id"]
        .as_str()
        .expect("atom_id")
        .to_string();

    let deref_body = to_json_string(&json_obj!({
        "space_id": "uds-sp",
        "atom_ids": [atom_id]
    }));
    let (st_d, v_d) = uds_call(&sock_path, UdsOpcode::Deref, 0, 5, deref_body.as_bytes());
    assert_eq!(st_d, STATUS_OK);
    assert_eq!(v_d["atoms"].as_array().map_or(0, Vec::len), 1);

    let ph_body = to_json_string(&json_obj!({ "space_id": "uds-sp" }));
    let (st_p, v_p) = uds_call(&sock_path, UdsOpcode::PrefixHash, 0, 6, ph_body.as_bytes());
    assert_eq!(st_p, STATUS_OK);
    assert_eq!(v_p["prefix_hash"], v_c["prefix_hash"]);

    let (st_bad, _) = uds_call(&sock_path, UdsOpcode::Compile, 0, 7, b"{invalid");
    assert_eq!(st_bad, STATUS_BAD_REQUEST);

    handle.shutdown().expect("shutdown");
}

#[test]
fn mcp_transitions_corroborate_supersede_retract_gc_and_batch() {
    let (_dir, store) = open_test_store();
    let disp = McpDispatcher::new(Arc::clone(&store));
    let space = "tx-space";

    let a1 = call_tool(
        &disp,
        1,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": "svc",
            "slot": "ver",
            "value": "v1",
            "witness_kind": "tool_receipt"
        }),
    );
    let id1 = a1["atom"]["atom_id"].as_str().expect("id1").to_string();

    let a2_resp = disp
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 2i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": space,
                        "kind": "state",
                        "subject": "svc",
                        "slot": "ver2",
                        "value": "v2",
                        "witness_kind": "tool_receipt"
                    }
                }
            }),
            "unit-harness-2",
            "unit-agent-2",
            "unit-sess-2",
        )
        .expect("a2");
    let a2 = parse_json(
        a2_resp["result"]["content"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|c| c["text"].as_str())
            .expect("a2 text"),
    )
    .expect("a2 json");
    let id2 = a2["atom"]["atom_id"].as_str().expect("id2").to_string();

    let cor_resp = disp
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 3i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_transition",
                    "arguments": {
                        "space_id": space,
                        "atom_id": (id1.clone()),
                        "action": "corroborate",
                        "source_event_seqs": [1u64, 2u64]
                    }
                }
            }),
            "corroborator-harness",
            "corroborator-agent",
            "corroborator-sess",
        )
        .expect("corroborate");
    assert_eq!(
        cor_resp["result"]["isError"].as_bool(),
        Some(false),
        "{cor_resp}"
    );
    let cor_txt = cor_resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("cor text");
    let cor = parse_json(cor_txt).expect("cor json");
    assert_eq!(cor["atom"]["status"].as_str(), Some("active"));

    let sup = call_tool(
        &disp,
        4,
        "mem_transition",
        json_obj!({
            "space_id": space,
            "atom_id": (id1.clone()),
            "action": "supersede",
            "new_atom_id": (id2.clone())
        }),
    );
    assert_eq!(sup["atom"]["status"].as_str(), Some("superseded"));

    let ret = call_tool(
        &disp,
        5,
        "mem_transition",
        json_obj!({
            "space_id": space,
            "atom_id": id2,
            "action": "retract"
        }),
    );
    assert_eq!(ret["atom"]["status"].as_str(), Some("tombstone"));

    let gc = call_tool(
        &disp,
        6,
        "mem_transition",
        json_obj!({
            "space_id": space,
            "action": "gc_compact",
            "retention_seq_delta": 0u64
        }),
    );
    assert!(gc.get("event_seq").is_some());

    let batch_raw = to_json_string(&json_obj!({
        "space_id": space,
        "items": [
            { "kind": "state", "subject": "b1", "slot": "k", "value": "1" },
            { "kind": "state", "subject": "b2", "slot": "k", "value": "2" }
        ]
    }));
    let b_res = run_assert_batch_op(
        &store,
        &CallerContext::local_admin(),
        None,
        batch_raw.as_bytes(),
    )
    .expect("batch");
    assert_eq!(b_res["atoms_inserted"].as_u64(), Some(2));
}

#[test]
fn stdio_rejects_oversized_line_and_continues() {
    let (_dir, store) = open_test_store();
    let big = "a".repeat(MAX_REQUEST_BODY_BYTES + 128);
    let line1 = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": { "name": "mem_compile", "arguments": { "query": big } }
    }));
    let line2 = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 2i64,
        "method": "ping"
    }));
    let input = format!("{line1}\n{line2}\n");
    let mut out = Vec::new();
    run_stdio_io(
        store,
        StdioConfig::default(),
        BufReader::new(input.as_bytes()),
        &mut out,
    )
    .expect("stdio");
    let s = String::from_utf8(out).expect("utf8");
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(lines.len(), 2);
    let r1 = parse_json(lines[0]).expect("r1");
    let r2 = parse_json(lines[1]).expect("r2");
    assert_eq!(
        r1.pointer("/error/code").and_then(JsonValue::as_i64),
        Some(-32600)
    );
    assert_eq!(r2["id"].as_i64(), Some(2));
    assert!(r2.get("error").is_none());
}

#[test]
fn mcp_fast_path_egress_redacts_echoed_fields_and_actionable_errors() {
    let (_dir, store) = open_test_store();
    let disp = McpDispatcher::new(Arc::clone(&store));
    let canary = ["ghp", "_", &"m".repeat(36)].concat();

    let resp = disp
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 1i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": "eg",
                        "kind": "invalid_kind_token",
                        "subject": "s",
                        "slot": "k",
                        "value": (canary.as_str())
                    }
                }
            }),
            "h",
            "a",
            "s",
        )
        .expect("err resp");
    assert_eq!(resp["result"]["isError"].as_bool(), Some(true));
    let txt = resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .unwrap_or("");
    assert!(txt.contains("expected:"));
    assert!(txt.contains("example:"));
    assert!(!txt.contains(&canary));
}

#[test]
fn chaos_metrics_batch_cap_and_space_guidance() {
    let (_dir, store) = open_test_store();
    let metrics = Arc::new(ServerMetrics::new());
    let disp = McpDispatcher::new(Arc::clone(&store));
    let mut too_many = Vec::with_capacity(MAX_UDS_ASSERT_BATCH_ITEMS + 1);
    for i in 0..=MAX_UDS_ASSERT_BATCH_ITEMS {
        too_many.push(json_obj!({
            "kind": "state",
            "subject": (format!("s_{i}")),
            "slot": "k",
            "value": "v"
        }));
    }
    let raw = to_json_string(&json_obj!({
        "space_id": "sp",
        "items": (JsonValue::Array(too_many))
    }));
    assert!(
        run_assert_batch_op(
            &store,
            &CallerContext::local_admin(),
            Some(&metrics),
            raw.as_bytes()
        )
        .is_err()
    );

    let batch_ok = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "space_id": "real-space",
                "kind": "state",
                "subject": "srv",
                "slot": "mode",
                "value": "ready",
                "idempotency_key": "k1"
            }
        }
    }));
    let req_arr = JsonValue::Array(vec![
        parse_json(&batch_ok).expect("p");
        MAX_JSONRPC_BATCH_SIZE + 1
    ]);
    let over = disp
        .handle_json_rpc(req_arr, "h", "a", "s")
        .expect("over batch");
    assert_eq!(
        over.pointer("/error/code").and_then(JsonValue::as_i64),
        Some(-32600)
    );

    let _ = call_tool(
        &disp,
        2,
        "mem_assert",
        json_obj!({
            "space_id": "real-space",
            "kind": "state",
            "subject": "srv",
            "slot": "mode",
            "value": "ready",
            "witness_kind": "tool_receipt"
        }),
    );
    let miss = call_tool(
        &disp,
        3,
        "mem_compile",
        json_obj!({ "space_id": "nonexistent", "query": "ready" }),
    );
    let avail: Vec<&str> = miss["available_spaces"]
        .as_array()
        .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    assert_eq!(avail, vec!["real-space"], "miss={miss}");
}

#[test]
fn sync_delta_cursor_is_authenticated_forward_ordered_and_untruncated() {
    let (_dir, store) = open_test_store();
    for i in 0..3u64 {
        store
            .assert_atom(AssertRequest::new(
                "infra-lab",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("delta:s{i}"),
                    slot: "k".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("val_{i}")),
                },
                WitnessKind::ToolReceipt,
            ))
            .expect("seed");
    }

    let restricted = CallerContext {
        key_id: "ro".into(),
        allowed_spaces: BTreeSet::from(["team-doc".into()]),
        allow_all_spaces: false,
        permissions: BTreeSet::from([SpacePermission::Read]),
        strict_ingress_reject: false,
    };
    let svc_denied = NormaService::new(&store, &restricted, None);
    assert!(
        svc_denied
            .sync_delta(SyncDeltaQuery {
                space: Some("infra-lab".into()),
                ..Default::default()
            })
            .is_err()
    );

    let admin = CallerContext::local_admin();
    let svc_ok = NormaService::new(&store, &admin, None);
    let page1 = svc_ok
        .sync_delta(SyncDeltaQuery {
            since_seq: Some(0),
            limit: Some(2),
            space: Some("infra-lab".into()),
        })
        .expect("page1");
    assert_eq!(page1["items"].as_array().map_or(0, Vec::len), 2);
    assert_eq!(page1["has_more"].as_bool(), Some(true));
    let next = page1["next_seq"].as_u64().expect("next_seq");
    let page2 = svc_ok
        .sync_delta(SyncDeltaQuery {
            since_seq: Some(next),
            limit: Some(10),
            space: Some("infra-lab".into()),
        })
        .expect("page2");
    assert_eq!(page2["items"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(page2["has_more"].as_bool(), Some(false));
}

#[test]
fn status_yang_yin_isolation_never_blocks_and_refreshes_cache() {
    let (_dir, store) = open_test_store();
    let cache = Mutex::new(None);
    let caller = CallerContext::local_admin();
    let (v1, needs_refresh) =
        run_status_op(&store, &caller, None, &cache, "/tmp/norma.sock").expect("status");
    assert!(needs_refresh);
    assert_eq!(v1["doctor"]["status"].as_str(), Some("pending"));
    assert_eq!(v1["doctor"]["stale"].as_bool(), Some(true));

    NormaService::refresh_doctor_cache(&store, &cache);
    let (v2, needs_refresh_2) =
        run_status_op(&store, &caller, None, &cache, "/tmp/norma.sock").expect("status 2");
    assert!(!needs_refresh_2);
    assert_eq!(v2["doctor"]["healthy"].as_bool(), Some(true));
}

#[test]
fn parse_compile_args_and_uds_compile_wire_question_date_and_reference_timestamp_ms() {
    let present = parse_compile_args(
        json_obj!({
            "space_id": "infra-lab",
            "query": "What happened two months ago?",
            "question_date": " 2023-05-25 ",
            "reference_timestamp_ms": 1_684_972_800_000_i64
        }),
        "sess-1",
    )
    .expect("parse compile args");
    assert_eq!(present.req.question_date.as_deref(), Some("2023-05-25"));
    assert_eq!(
        present.req.reference_timestamp_ms,
        Some(1_684_972_800_000_i64)
    );

    let (dir, store) = open_test_store();
    let space = "srv_qdate";
    let mut items = Vec::new();
    let mut target_item = BulkAtomInput::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:s1:user".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-03-25 | s1 | user] I bought a vintage Leica rangefinder camera at the market."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    target_item.session_id = "s1".into();
    items.push(BulkIngestItem::Atom(Box::new(target_item)));
    for i in 0..24usize {
        let sess = format!("pad_{i:02}");
        let mut p_item = BulkAtomInput::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:{sess}:user"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-01-{:02} | {sess} | user] Note {i:02}: I bought standard studio notebook item_{i:02}.",
                    (i % 28) + 1
                )),
            },
            WitnessKind::ToolReceipt,
        );
        p_item.session_id = sess;
        items.push(BulkIngestItem::Atom(Box::new(p_item)));
    }
    store.ingest_batch(items).expect("ingest temporal items");

    let sock_path = dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");
    let comp_req = to_json_string(&json_obj!({
        "space_id": space,
        "query": "What did I buy two months ago?",
        "question_date": "2023-05-25",
        "max_tokens": 350u32,
        "prefix_ratio": 0.0f64
    }));
    let (st_c, v_c) = uds_call(&sock_path, UdsOpcode::Compile, 0, 1, comp_req.as_bytes());
    assert_eq!(st_c, STATUS_OK);
    assert!(
        v_c["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("vintage Leica")
    );
    handle.shutdown().expect("shutdown");

    let disp = McpDispatcher::new(Arc::clone(&store));
    let mcp_payload = call_tool(
        &disp,
        1,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "What did I buy two months ago?",
            "reference_timestamp_ms": 1_684_972_800_000_i64,
            "max_tokens": 350u32,
            "prefix_ratio": 0.0f64
        }),
    );
    assert!(
        mcp_payload["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("vintage Leica")
    );
}
