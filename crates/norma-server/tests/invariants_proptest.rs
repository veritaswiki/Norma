#![forbid(unsafe_code)]

use std::os::unix::net::UnixStream;
use std::sync::Arc;

use norma_core::{JsonValue, json_obj, parse_json_slice, to_json_string};
use norma_server::schemas::tool_definitions;
use norma_server::{
    MAX_REQUEST_BODY_BYTES, STATUS_OK, UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame,
    spawn_uds, write_nrm2_frame,
};
use norma_store::{NormaStore, StoreConfig, TempDirGuard};

fn uds_call(stream: &mut UnixStream, opcode: UdsOpcode, req_id: u64, body: &[u8]) -> (u16, String) {
    write_nrm2_frame(stream, opcode as u16, 0, 0, req_id, body).expect("uds write");
    let (hdr, resp) = read_nrm2_frame(stream, MAX_REQUEST_BODY_BYTES)
        .expect("uds read")
        .expect("uds frame");
    assert_eq!(hdr.request_id, req_id);
    (hdr.status_code, String::from_utf8_lossy(&resp).into_owned())
}

#[test]
fn inv13_schemas_declare_idempotency_key_on_all_four_write_tools() {
    let defs = tool_definitions();
    for tool in [
        "mem_assert",
        "mem_blob_put",
        "mem_transition",
        "mem_feedback",
    ] {
        let found = defs
            .iter()
            .find(|d| d.get("name").and_then(JsonValue::as_str) == Some(tool));
        let Some(def) = found else {
            panic!("missing tool schema: {tool}");
        };
        let props = def
            .get("inputSchema")
            .and_then(|s| s.get("properties"))
            .and_then(JsonValue::as_object);
        assert!(
            props.is_some_and(|m| m.contains_key("idempotency_key")),
            "tool {tool} schema missing idempotency_key"
        );
    }
}

#[test]
fn inv13_and_inv15_mcp_idempotency_and_zero_width_forbid_guard() {
    let dir = TempDirGuard::new("norma_srv_inv_mcp").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open store"));
    let sock_path = dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mut stream = UnixStream::connect(&sock_path).expect("connect uds");
    let _ = stream.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(UDS_IO_TIMEOUT));

    let body = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "kind": "state",
                "space_id": "sp",
                "subject": "srv",
                "slot": "idem",
                "value": "ok",
                "witness_kind": "principal_directive",
                "idempotency_key": "idem-key-001"
            }
        }
    }));
    let (status, text) = uds_call(&mut stream, UdsOpcode::ToolCall, 1, body.as_bytes());
    assert_eq!(status, STATUS_OK);
    assert!(
        !text.contains("unknown field"),
        "idempotency_key rejected by schema: {text}"
    );
    let parsed: JsonValue = parse_json_slice(text.as_bytes()).expect("valid json");
    assert_ne!(parsed["result"]["isError"].as_bool(), Some(true));

    let bad_guard = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 2i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "kind": "guard",
                "space_id": "sp",
                "target": "ports",
                "polarity": "forbid",
                "rule": "no port 14242",
                "redirect": "\u{200B}\u{FEFF}",
                "witness_kind": "principal_directive"
            }
        }
    }));
    let (status2, text2) = uds_call(&mut stream, UdsOpcode::ToolCall, 2, bad_guard.as_bytes());
    assert_eq!(status2, STATUS_OK);
    assert!(
        text2.contains("\"isError\":true"),
        "zero-width !FORBID redirect must fail: {text2}"
    );

    drop(stream);
    handle.shutdown().expect("shutdown uds");
}
