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

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn uds_call(stream: &mut UnixStream, opcode: UdsOpcode, req_id: u64, body: &[u8]) -> (u16, String) {
    write_nrm2_frame(stream, opcode as u16, 0, 0, req_id, body).expect("uds write");
    let (hdr, resp) = read_nrm2_frame(stream, MAX_REQUEST_BODY_BYTES)
        .expect("uds read")
        .expect("uds frame");
    assert_eq!(hdr.request_id, req_id);
    (hdr.status_code, String::from_utf8_lossy(&resp).into_owned())
}

#[test]
fn bug_family4_uds_contract_redaction_and_idempotency_multi_seed() {
    let defs = tool_definitions();
    assert_eq!(defs.len(), 7, "MCP surface must expose exactly 7 tools");

    let dir = TempDirGuard::new("norma_srv_bug_fam4").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open store"));
    let sock_path = dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mut stream = UnixStream::connect(&sock_path).expect("connect uds");
    let _ = stream.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(UDS_IO_TIMEOUT));

    let mut rng = SplitMix64::new(0xB004_2026_4444_8888);
    let list_body = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/list",
        "params": {}
    }));
    for i in 0..8u64 {
        let _ = rng.next_u64();
        let (st, raw) = uds_call(
            &mut stream,
            UdsOpcode::ToolCall,
            10 + i,
            list_body.as_bytes(),
        );
        assert_eq!(st, STATUS_OK);
        let parsed: JsonValue = parse_json_slice(raw.as_bytes()).expect("valid json");
        let len = parsed["result"]["tools"].as_array().map_or(0, Vec::len);
        assert_eq!(len, 7);
    }

    let canary = ["sk", "_live_", "51Nx92AbCdEfGhIjKlMnOpQrStUvWxYz"].concat();
    let assert_body = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 2i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "kind": "state",
                "space_id": "srv_sp",
                "subject": "egress_check",
                "slot": "creds",
                "value": (format!("Authorization: Bearer {canary}")),
                "idempotency_key": "srv-idem-1"
            }
        }
    }));
    let (st, resp) = uds_call(&mut stream, UdsOpcode::ToolCall, 20, assert_body.as_bytes());
    assert_eq!(st, STATUS_OK, "mem_assert failed: {resp}");
    assert!(
        !resp.contains(&canary),
        "secret leaked in MCP egress response: {resp}"
    );

    let (st2, resp2) = uds_call(&mut stream, UdsOpcode::ToolCall, 21, assert_body.as_bytes());
    assert_eq!(st2, STATUS_OK);
    assert_eq!(
        resp, resp2,
        "idempotent MCP replay must return identical response"
    );

    drop(stream);
    handle.shutdown().expect("shutdown uds");
}
