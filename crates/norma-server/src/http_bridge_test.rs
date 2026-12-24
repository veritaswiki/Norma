use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use norma_core::{JsonValue, json_obj, parse_json, to_json_string};
use norma_store::{NormaStore, StoreConfig};

use crate::http_bridge::{
    HttpBridgeConfig, is_allowed_host, is_allowed_origin, parse_allowed_hosts, spawn_http_bridge,
};
use crate::uds::{UdsConfig, spawn_uds};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "norma-http-bridge-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .expect("chmod 0700");
        }
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, HashMap<String, String>, String) {
    let mut stream = TcpStream::connect(addr).expect("connect http bridge");
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    for (k, v) in headers {
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write req head");
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read resp");
    let raw_str = String::from_utf8_lossy(&raw).into_owned();
    let (head, body_str) = raw_str.split_once("\r\n\r\n").expect("split http response");
    let mut lines = head.lines();
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("parse status");
    let mut hdrs = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    (status, hdrs, body_str.to_string())
}

#[test]
fn host_validation_and_dns_rebinding_policy() {
    let parsed = parse_allowed_hosts("gateway.example.test:8445, gateway.example.test")
        .expect("parse allowed hosts");
    assert_eq!(parsed.len(), 2);
    assert!(is_allowed_host("127.0.0.1:19420", &[]));
    assert!(is_allowed_host("localhost:19420", &[]));
    assert!(is_allowed_host("[::1]:19420", &[]));
    assert!(is_allowed_host("gateway.example.test:8445", &parsed));
    assert!(!is_allowed_host("evil.attacker.example:19420", &parsed));
    assert!(!is_allowed_host("gateway.example.test:9999", &parsed));
    assert!(is_allowed_origin(
        "https://gateway.example.test:8445",
        &parsed
    ));
    assert!(!is_allowed_origin("https://evil.attacker.example", &parsed));
    assert!(parse_allowed_hosts("*.evil.example").is_err());
    assert!(parse_allowed_hosts("bad/host").is_err());
}

#[test]
fn non_loopback_bind_rejected_without_explicit_flag_and_auth() {
    let cfg = HttpBridgeConfig::new(
        SocketAddr::from(([0, 0, 0, 0], 0)),
        PathBuf::from("/tmp/norma-unused.sock"),
    );
    assert!(cfg.validate().is_err());
    let cfg_flag_only = cfg.clone().with_allow_non_loopback(true);
    assert!(cfg_flag_only.validate().is_err());
    let synthetic_tok = format!("tok-{}-{}", std::process::id(), 42);
    let cfg_ok = cfg_flag_only.with_auth_token(Some(synthetic_tok));
    assert!(cfg_ok.validate().is_ok());
}

#[test]
fn http_bridge_e2e_healthz_dns_rebinding_auth_and_mcp_tools() {
    let tmp = TempDir::new("e2e");
    let store = Arc::new(NormaStore::open(StoreConfig::new(tmp.0.clone())).expect("open store"));
    let sock = tmp.0.join("norma.sock");
    let uds = spawn_uds(Arc::clone(&store), UdsConfig::new(sock.clone())).expect("spawn uds");

    let synthetic_tok = format!("norma-test-bearer-{}", std::process::id());
    let tailscale_host = "gateway.example.test:8445";
    let bridge = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock)
            .with_allowed_hosts([tailscale_host.to_string()])
            .with_auth_token(Some(synthetic_tok.clone())),
    )
    .expect("spawn bridge");
    let addr = bridge.local_addr();
    let local_host = addr.to_string();
    let auth_val = format!("Bearer {synthetic_tok}");

    let (st, _, body) = send_http(addr, "GET", "/healthz", &[("Host", &local_host)], b"");
    assert_eq!(st, 200);
    let hj = parse_json(&body).expect("healthz json");
    assert_eq!(hj.get("status").and_then(JsonValue::as_str), Some("ok"));
    assert_eq!(
        hj.get("transport").and_then(JsonValue::as_str),
        Some("http-uds-bridge")
    );
    assert_eq!(
        hj.get("uds_protocol").and_then(JsonValue::as_str),
        Some("NORM/1-BIN")
    );

    let (st_evil_host, _, _) = send_http(
        addr,
        "GET",
        "/healthz",
        &[("Host", "evil.attacker.example:19420")],
        b"",
    );
    assert_eq!(st_evil_host, 403);

    let (st_evil_origin, _, _) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Origin", "https://evil.attacker.example"),
            ("Authorization", &auth_val),
        ],
        b"{}",
    );
    assert_eq!(st_evil_origin, 403);

    let (st_no_auth, _, _) = send_http(addr, "POST", "/mcp", &[("Host", tailscale_host)], b"{}");
    assert_eq!(st_no_auth, 401);

    let init_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "bridge-test", "version": "1.0" }
        }
    }));
    let (st_init, hdr_init, body_init) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Origin", "https://gateway.example.test:8445"),
            ("Authorization", &auth_val),
            ("Content-Type", "application/json"),
        ],
        init_req.as_bytes(),
    );
    assert_eq!(st_init, 200);
    let sid = hdr_init
        .get("mcp-session-id")
        .expect("Mcp-Session-Id header")
        .clone();
    let init_json = parse_json(&body_init).expect("init json");
    assert_eq!(
        init_json
            .pointer("/result/protocolVersion")
            .and_then(JsonValue::as_str),
        Some("2025-03-26")
    );

    let notif_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }));
    let (st_notif, _, _) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &local_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        notif_req.as_bytes(),
    );
    assert_eq!(st_notif, 202);

    let list_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 2i64,
        "method": "tools/list",
        "params": {}
    }));
    let (st_list, _, body_list) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        list_req.as_bytes(),
    );
    assert_eq!(st_list, 200);
    let list_json = parse_json(&body_list).expect("tools/list json");
    let tools = list_json
        .pointer("/result/tools")
        .and_then(JsonValue::as_array)
        .expect("tools array");
    assert!(tools.len() >= 7);

    let assert_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 3i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "space_id": "default",
                "kind": "state",
                "subject": "bridge-service",
                "slot": "transport",
                "value": "uds-norm1-bin",
                "witness_kind": "test_pass",
                "evidence_ref": "test://http-bridge"
            }
        }
    }));
    let (st_assert, _, body_assert) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        assert_req.as_bytes(),
    );
    assert_eq!(st_assert, 200);
    let assert_json = parse_json(&body_assert).expect("mem_assert json");
    assert!(assert_json.get("error").is_none());
    assert_ne!(
        assert_json
            .pointer("/result/isError")
            .and_then(JsonValue::as_bool),
        Some(true),
        "mem_assert returned isError: {body_assert}"
    );
    let assert_text = assert_json
        .pointer("/result/content/0/text")
        .and_then(JsonValue::as_str)
        .expect("mem_assert content text");
    let assert_payload = parse_json(assert_text).expect("mem_assert payload");
    let atom_id = assert_payload
        .pointer("/atom/atom_id")
        .and_then(JsonValue::as_str)
        .expect("atom_id")
        .to_string();

    let blob_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 31i64,
        "method": "tools/call",
        "params": {
            "name": "mem_blob_put",
            "arguments": {
                "space_id": "default",
                "kind": "log",
                "hint": "bridge-smoke",
                "content": "bridge-blob-evidence-payload"
            }
        }
    }));
    let (st_blob, _, body_blob) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        blob_req.as_bytes(),
    );
    assert_eq!(st_blob, 200);
    let blob_json = parse_json(&body_blob).expect("mem_blob_put json");
    assert_ne!(
        blob_json
            .pointer("/result/isError")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let blob_text = blob_json
        .pointer("/result/content/0/text")
        .and_then(JsonValue::as_str)
        .expect("blob content text");
    let blob_id = parse_json(blob_text)
        .expect("blob payload")
        .get("blob_id")
        .and_then(JsonValue::as_str)
        .expect("blob_id")
        .to_string();

    let compile_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 4i64,
        "method": "tools/call",
        "params": {
            "name": "mem_compile",
            "arguments": {
                "space_id": "default",
                "query": "bridge-service transport",
                "max_tokens": 512
            }
        }
    }));
    let (st_compile, _, body_compile) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &local_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        compile_req.as_bytes(),
    );
    assert_eq!(st_compile, 200);
    assert!(
        body_compile.contains("uds-norm1-bin"),
        "unexpected compile body: {body_compile}"
    );
    let compile_json = parse_json(&body_compile).expect("compile json");
    let compile_text = compile_json
        .pointer("/result/content/0/text")
        .and_then(JsonValue::as_str)
        .expect("compile text");
    let frame_id = parse_json(compile_text)
        .expect("compile payload")
        .get("frame_id")
        .and_then(JsonValue::as_str)
        .expect("frame_id")
        .to_string();

    let deref_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 41i64,
        "method": "tools/call",
        "params": {
            "name": "mem_deref",
            "arguments": {
                "space_id": "default",
                "atom_ids": [(atom_id.clone())],
                "blob_ids": [(blob_id.clone())]
            }
        }
    }));
    let (st_deref, _, body_deref) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        deref_req.as_bytes(),
    );
    assert_eq!(st_deref, 200);
    assert!(body_deref.contains("bridge-blob-evidence-payload"));

    let trans_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 42i64,
        "method": "tools/call",
        "params": {
            "name": "mem_transition",
            "arguments": {
                "space_id": "default",
                "atom_id": (atom_id.clone()),
                "expected_rev": 1u64,
                "action": "promote",
                "target_tier": "e3_axiom",
                "witness_kind": "principal_directive"
            }
        }
    }));
    let (st_tr, _, body_tr) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        trans_req.as_bytes(),
    );
    assert_eq!(st_tr, 200);
    let tr_json = parse_json(&body_tr).expect("transition json");
    assert_ne!(
        tr_json
            .pointer("/result/isError")
            .and_then(JsonValue::as_bool),
        Some(true),
        "mem_transition failed: {body_tr}"
    );

    let feedback_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 43i64,
        "method": "tools/call",
        "params": {
            "name": "mem_feedback",
            "arguments": {
                "frame_id": (frame_id.clone()),
                "cited_atoms": [(atom_id.clone())],
                "verdict": "verified_success"
            }
        }
    }));
    let (st_fb, _, body_fb) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &local_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        feedback_req.as_bytes(),
    );
    assert_eq!(st_fb, 200);
    let fb_json = parse_json(&body_fb).expect("feedback json");
    assert_ne!(
        fb_json
            .pointer("/result/isError")
            .and_then(JsonValue::as_bool),
        Some(true),
        "mem_feedback failed: {body_fb}"
    );

    let status_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 5i64,
        "method": "tools/call",
        "params": {
            "name": "mem_status",
            "arguments": { "space_id": "default" }
        }
    }));
    let (st_status, _, body_status) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", tailscale_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        status_req.as_bytes(),
    );
    assert_eq!(st_status, 200);
    let status_json = parse_json(&body_status).expect("mem_status json");
    assert!(status_json.get("error").is_none());

    let (st_del, _, _) = send_http(
        addr,
        "DELETE",
        "/mcp",
        &[
            ("Host", &local_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
        ],
        b"",
    );
    assert_eq!(st_del, 200);

    let (st_after_del, _, _) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &local_host),
            ("Authorization", &auth_val),
            ("Mcp-Session-Id", &sid),
            ("Content-Type", "application/json"),
        ],
        list_req.as_bytes(),
    );
    assert_eq!(st_after_del, 404);

    let oversized = vec![b'a'; crate::MAX_REQUEST_BODY_BYTES + 1];
    let (st_large, _, _) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &local_host),
            ("Authorization", &auth_val),
            ("Content-Type", "application/json"),
        ],
        &oversized,
    );
    assert_eq!(st_large, 413);

    bridge.shutdown().expect("shutdown bridge");
    uds.shutdown().expect("shutdown uds");
}

#[test]
fn config_validate_enforces_local_admin_boundary_and_rejects_downgrades() {
    use crate::auth_policy::{AuthPolicyTable, ScopedKeyRecord, SpacePermission};

    let make_tok = |tag: &str| {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        format!("bridge-unit-{tag}-{}-{seq}", std::process::id())
    };
    let non_loopback = SocketAddr::from(([0, 0, 0, 0], 0));
    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    let sock = PathBuf::from("/tmp/bridge-unused.sock");

    let space_scoped = ScopedKeyRecord::from_plaintext_token(
        "k-space",
        &make_tok("space"),
        ["alpha".to_string()],
        SpacePermission::all(),
        false,
    );
    let ro_wildcard = ScopedKeyRecord::from_plaintext_token(
        "k-ro",
        &make_tok("ro"),
        ["*".to_string()],
        [SpacePermission::Read],
        false,
    );
    let strict_admin = ScopedKeyRecord::from_plaintext_token(
        "k-strict",
        &make_tok("strict"),
        ["*".to_string()],
        SpacePermission::all(),
        true,
    );
    let mut revoked_admin = ScopedKeyRecord::from_plaintext_token(
        "k-revoked",
        &make_tok("revoked"),
        ["*".to_string()],
        SpacePermission::all(),
        false,
    );
    revoked_admin.revoked = true;
    let mut expired_admin = ScopedKeyRecord::from_plaintext_token(
        "k-expired",
        &make_tok("expired"),
        ["*".to_string()],
        SpacePermission::all(),
        false,
    );
    expired_admin.expires_at_ms = Some(1);
    let full_admin = ScopedKeyRecord::from_plaintext_token(
        "k-admin",
        &make_tok("admin"),
        ["*".to_string()],
        [SpacePermission::Admin],
        false,
    );

    for rec in [
        space_scoped,
        ro_wildcard,
        strict_admin,
        revoked_admin,
        expired_admin,
    ] {
        let cfg = HttpBridgeConfig::new(non_loopback, sock.clone())
            .with_allow_non_loopback(true)
            .with_auth_policy(Some(Arc::new(AuthPolicyTable::enforced(vec![rec]))));
        assert!(cfg.validate().is_err());
    }

    let cfg_admin_ok = HttpBridgeConfig::new(non_loopback, sock.clone())
        .with_allow_non_loopback(true)
        .with_auth_policy(Some(Arc::new(AuthPolicyTable::enforced(vec![full_admin]))));
    assert!(cfg_admin_ok.validate().is_ok());

    let strict_default_pol = Arc::new(AuthPolicyTable {
        keys: Vec::new(),
        allow_loopback_unauthenticated: true,
        strict_ingress_reject_default: true,
    });
    assert!(
        HttpBridgeConfig::new(loopback, sock.clone())
            .with_auth_policy(Some(Arc::clone(&strict_default_pol)))
            .validate()
            .is_err()
    );
    assert!(
        HttpBridgeConfig::new(non_loopback, sock.clone())
            .with_allow_non_loopback(true)
            .with_auth_token(Some(make_tok("strict-default")))
            .with_auth_policy(Some(strict_default_pol))
            .validate()
            .is_err()
    );

    assert!(
        HttpBridgeConfig::new(loopback, sock.clone())
            .with_auth_token(Some("   ".to_string()))
            .validate()
            .is_err()
    );
    assert!(
        HttpBridgeConfig::new(non_loopback, sock)
            .with_allow_non_loopback(true)
            .with_auth_token(Some("   ".to_string()))
            .validate()
            .is_err()
    );
}

#[test]
fn http_bridge_config_and_scoped_key_debug_redact_secrets() {
    use crate::{AuthPolicyTable, ScopedKeyRecord, SpacePermission};
    let raw_token = "tok-bridge-synthetic-a1b2c3d4";
    let raw_scoped = "tok-scoped-synthetic-e5f6a7b8";
    let rec = ScopedKeyRecord::from_plaintext_token(
        "k-debug-test",
        raw_scoped,
        vec!["*".to_string()],
        vec![SpacePermission::Read],
        false,
    );
    let rec_dbg = format!("{rec:?}");
    assert!(!rec_dbg.contains(raw_scoped), "plaintext token leaked");
    assert!(
        !rec_dbg.contains(&rec.token_blake3_hex),
        "token_blake3_hex leaked in Debug: {rec_dbg}"
    );
    assert!(rec_dbg.contains("[BLAKE3_DIGEST]"));

    let cfg = HttpBridgeConfig::new(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        std::path::PathBuf::from("/tmp/norma-debug-test.sock"),
    )
    .with_auth_token(Some(raw_token.to_string()))
    .with_auth_policy(Some(Arc::new(AuthPolicyTable {
        keys: vec![rec],
        allow_loopback_unauthenticated: false,
        strict_ingress_reject_default: false,
    })));
    let cfg_dbg = format!("{cfg:?}");
    assert!(!cfg_dbg.contains(raw_token), "auth_token leaked: {cfg_dbg}");
    assert!(cfg_dbg.contains("[REDACTED]"));
    assert!(cfg_dbg.contains("auth_policy_key_count: 1"));
}
