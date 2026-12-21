use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use norma_core::{JsonValue, json_obj, parse_json, to_json_string};
use norma_server::http_bridge::HTTP_BRIDGE_AUTH_BOUNDARY;
use norma_server::{
    AuthPolicyTable, HttpBridgeConfig, ScopedKeyRecord, SpacePermission, UdsConfig, UdsHandle,
    spawn_http_bridge, spawn_uds,
};
use norma_store::{NormaStore, StoreConfig};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "bridge-http-scope-{tag}-{}-{nanos}-{seq}",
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

fn spawn_test_uds(tag: &str) -> (TempDir, PathBuf, UdsHandle) {
    let tmp = TempDir::new(tag);
    let store =
        Arc::new(NormaStore::open(StoreConfig::new(tmp.0.join("store"))).expect("open store"));
    let sock = tmp.0.join("bridge.sock");
    let uds = spawn_uds(store, UdsConfig::new(sock.clone())).expect("spawn uds");
    (tmp, sock, uds)
}

fn runtime_synthetic_token(label: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("syn-{label}-{}-{nanos}-{seq}", std::process::id())
}

fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, HashMap<String, String>, String) {
    let mut stream = TcpStream::connect(addr).expect("connect http bridge");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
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
        stream.write_all(body).expect("write req body");
    }
    stream.flush().expect("flush req");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read resp");
    let raw_str = String::from_utf8_lossy(&raw).into_owned();
    let (head, body_str) = raw_str.split_once("\r\n\r\n").expect("split http resp");
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .expect("status line")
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

fn post_json(
    addr: SocketAddr,
    path: &str,
    host: &str,
    auth: Option<&str>,
    sid: Option<&str>,
    body: &str,
) -> (u16, HashMap<String, String>, String) {
    let mut hdrs = vec![("Host", host), ("Content-Type", "application/json")];
    if let Some(a) = auth {
        hdrs.push(("Authorization", a));
    }
    if let Some(s) = sid {
        hdrs.push(("Mcp-Session-Id", s));
    }
    send_http(addr, "POST", path, &hdrs, body.as_bytes())
}

fn rpc_body(id: i64, method: &str, params: JsonValue) -> String {
    to_json_string(&json_obj!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
}

fn mcp_initialize(id: i64) -> String {
    rpc_body(
        id,
        "initialize",
        json_obj!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "scope-boundary-test", "version": "1.0" }
        }),
    )
}

fn mcp_tool(id: i64, name: &str, arguments: JsonValue) -> String {
    rpc_body(
        id,
        "tools/call",
        json_obj!({ "name": name, "arguments": arguments }),
    )
}

fn mcp_assert(id: i64, space: &str, subject: &str, value: &str) -> String {
    mcp_tool(
        id,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": subject,
            "slot": "status",
            "value": value,
            "witness_kind": "test_pass",
            "evidence_ref": "test://http-scope-boundary"
        }),
    )
}

fn ingest_body(space: &str, marker: &str) -> String {
    let line = to_json_string(&json_obj!({
        "session_id": "s-scope",
        "role": "user",
        "content": (format!("deployment policy {marker}"))
    }));
    to_json_string(&json_obj!({ "space_id": space, "format": "jsonl", "input": line }))
}

fn assert_forbidden_scoped(
    status: u16,
    hdrs: &HashMap<String, String>,
    body: &str,
    secret_tok: &str,
) {
    assert_eq!(status, 403);
    assert!(!hdrs.contains_key("www-authenticate"));
    assert!(!body.contains(secret_tok));
    let parsed = parse_json(body).expect("403 json");
    assert_eq!(
        parsed.get("error").and_then(JsonValue::as_str),
        Some("scoped_identity_unsupported")
    );
    assert_eq!(
        parsed.get("auth_boundary").and_then(JsonValue::as_str),
        Some(HTTP_BRIDGE_AUTH_BOUNDARY)
    );
}

fn assert_unauthorized(
    status: u16,
    hdrs: &HashMap<String, String>,
    body: &str,
    secret_tok: Option<&str>,
) {
    assert_eq!(status, 401);
    assert_eq!(
        hdrs.get("www-authenticate").map(String::as_str),
        Some("Bearer")
    );
    if let Some(tok) = secret_tok {
        assert!(!body.contains(tok));
    }
    let parsed = parse_json(body).expect("401 json");
    assert_eq!(
        parsed.get("error").and_then(JsonValue::as_str),
        Some("unauthorized")
    );
}

fn key_rec(
    id: &str,
    tok: &str,
    spaces: &[&str],
    perms: impl IntoIterator<Item = SpacePermission>,
    strict: bool,
) -> ScopedKeyRecord {
    ScopedKeyRecord::from_plaintext_token(
        id,
        tok,
        spaces.iter().map(|s| (*s).to_string()),
        perms,
        strict,
    )
}

#[test]
fn scoped_and_restricted_principals_fail_closed_across_mcp_and_write_entrypoints() {
    let (_tmp, sock, uds) = spawn_test_uds("matrix");

    let [
        admin_tok,
        space_scoped_tok,
        ro_wildcard_tok,
        non_admin_rw_tok,
        strict_admin_tok,
        revoked_admin_tok,
        expired_admin_tok,
        revoked_scoped_tok,
        unknown_tok,
    ] = [
        "admin",
        "space-alpha",
        "ro-wild",
        "rw-no-admin",
        "strict-admin",
        "revoked-admin",
        "expired-admin",
        "revoked-scoped",
        "unknown",
    ]
    .map(runtime_synthetic_token);
    let admin = |id, tok: &str| key_rec(id, tok, &["*"], [SpacePermission::Admin], false);
    let mut revoked_admin = admin("revoked-admin", &revoked_admin_tok);
    revoked_admin.revoked = true;
    let mut expired_admin = admin("expired-admin", &expired_admin_tok);
    expired_admin.expires_at_ms = Some(1);
    let mut revoked_scoped = key_rec(
        "revoked-scoped",
        &revoked_scoped_tok,
        &["alpha"],
        [SpacePermission::Read],
        false,
    );
    revoked_scoped.revoked = true;
    let policy = Arc::new(AuthPolicyTable::enforced(vec![
        admin("admin", &admin_tok),
        key_rec(
            "alpha",
            &space_scoped_tok,
            &["alpha"],
            SpacePermission::all(),
            false,
        ),
        key_rec(
            "reader",
            &ro_wildcard_tok,
            &["*"],
            [SpacePermission::Read],
            false,
        ),
        key_rec(
            "writer",
            &non_admin_rw_tok,
            &["*"],
            [
                SpacePermission::Read,
                SpacePermission::Write,
                SpacePermission::Transition,
            ],
            false,
        ),
        key_rec(
            "strict",
            &strict_admin_tok,
            &["*"],
            SpacePermission::all(),
            true,
        ),
        revoked_admin,
        expired_admin,
        revoked_scoped,
    ]));

    let allowed_peer_host = "allowed-peer.example:8445";
    let bridge = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock)
            .with_allowed_hosts([allowed_peer_host.to_string()])
            .with_auth_policy(Some(policy)),
    )
    .expect("spawn bridge");
    let addr = bridge.local_addr();
    let host = addr.to_string();
    let admin_hdr = format!("Bearer {admin_tok}");
    let upper_admin_hdr = format!("BEARER {admin_tok}");

    let (st_hz, _, body_hz) = send_http(addr, "GET", "/healthz", &[("Host", &host)], b"");
    assert_eq!(st_hz, 200);
    assert_eq!(
        parse_json(&body_hz).expect("health").get("backend"),
        Some(&JsonValue::Null)
    );
    let (_, _, admin_health) = send_http(
        addr,
        "GET",
        "/healthz",
        &[("Host", &host), ("Authorization", &admin_hdr)],
        b"",
    );
    assert!(
        parse_json(&admin_health)
            .expect("health")
            .get("backend")
            .is_some_and(JsonValue::is_object)
    );
    assert_eq!(
        parse_json(&body_hz)
            .expect("healthz json")
            .get("auth_boundary")
            .and_then(JsonValue::as_str),
        Some(HTTP_BRIDGE_AUTH_BOUNDARY)
    );

    let (st_init, hdr_init, _) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", allowed_peer_host),
            ("Origin", "https://allowed-peer.example:8445"),
            ("Authorization", &upper_admin_hdr),
            ("Content-Type", "application/json"),
        ],
        mcp_initialize(1).as_bytes(),
    );
    assert_eq!(st_init, 200);
    let sid = hdr_init
        .get("mcp-session-id")
        .expect("admin session id")
        .clone();

    let notif =
        to_json_string(&json_obj!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let (st_notif, _, _) = post_json(addr, "/mcp", &host, Some(&admin_hdr), Some(&sid), &notif);
    assert_eq!(st_notif, 202);

    let (st_seed, _, body_seed) = post_json(
        addr,
        "/mcp",
        &host,
        Some(&admin_hdr),
        Some(&sid),
        &mcp_assert(2, "alpha", "seed-svc", "v1-admin"),
    );
    assert_eq!(st_seed, 200);
    let seed_atom_id = parse_json(
        parse_json(&body_seed)
            .expect("seed rpc")
            .pointer("/result/content/0/text")
            .and_then(JsonValue::as_str)
            .expect("seed text"),
    )
    .expect("seed payload")
    .pointer("/atom/atom_id")
    .and_then(JsonValue::as_str)
    .expect("seed atom_id")
    .to_string();

    let (st_ing_ok, _, _) = post_json(
        addr,
        "/v1/ingest/sessions",
        &host,
        Some(&admin_hdr),
        None,
        &ingest_body("alpha", "admin-baseline"),
    );
    assert_eq!(st_ing_ok, 200);

    let read_total = |space: &str| -> u64 {
        let req = mcp_tool(99, "mem_status", json_obj!({ "space_id": space }));
        let (st, _, body) = post_json(addr, "/mcp", &host, Some(&admin_hdr), Some(&sid), &req);
        assert_eq!(st, 200);
        parse_json(
            parse_json(&body)
                .expect("status rpc")
                .pointer("/result/content/0/text")
                .and_then(JsonValue::as_str)
                .expect("status text"),
        )
        .expect("status payload")
        .get("total_atoms")
        .and_then(JsonValue::as_u64)
        .expect("total_atoms")
    };
    let alpha_before = read_total("alpha");
    let beta_before = read_total("beta");

    let tools_list = rpc_body(11, "tools/list", json_obj!({}));
    let blob_put = mcp_tool(
        14,
        "mem_blob_put",
        json_obj!({
            "space_id": "alpha",
            "kind": "log",
            "hint": "scope-boundary",
            "content": "restricted-principal-must-not-write"
        }),
    );
    let transition = mcp_tool(
        15,
        "mem_transition",
        json_obj!({
            "space_id": "alpha",
            "atom_id": (seed_atom_id.clone()),
            "expected_rev": 1u64,
            "action": "promote",
            "target_tier": "e3_axiom",
            "witness_kind": "principal_directive"
        }),
    );
    let compile = mcp_tool(
        16,
        "mem_compile",
        json_obj!({ "space_id": "alpha", "query": "seed-svc", "max_tokens": 256 }),
    );
    let deref = mcp_tool(
        17,
        "mem_deref",
        json_obj!({ "space_id": "alpha", "atom_ids": [seed_atom_id] }),
    );

    for (scheme, restricted_tok) in [
        ("Bearer", &space_scoped_tok),
        ("bearer", &ro_wildcard_tok),
        ("BEARER", &non_admin_rw_tok),
        ("Bearer", &strict_admin_tok),
    ] {
        let bearer = format!("{scheme} {restricted_tok}");
        let (st, h, b) = post_json(
            addr,
            "/mcp",
            &host,
            Some(&bearer),
            None,
            &mcp_initialize(10),
        );
        assert_forbidden_scoped(st, &h, &b, restricted_tok);

        for req_body in [
            tools_list.as_str(),
            &mcp_assert(12, "alpha", "evil-write", "must-not-land"),
            &mcp_assert(13, "beta", "cross-space", "must-not-land"),
            blob_put.as_str(),
            transition.as_str(),
            compile.as_str(),
            deref.as_str(),
        ] {
            let (st, h, b) = post_json(addr, "/mcp", &host, Some(&bearer), Some(&sid), req_body);
            assert_forbidden_scoped(st, &h, &b, restricted_tok);
        }

        let (st_i, h_i, b_i) = post_json(
            addr,
            "/v1/ingest/sessions",
            &host,
            Some(&bearer),
            None,
            &ingest_body("alpha", "restricted-ingest"),
        );
        assert_forbidden_scoped(st_i, &h_i, &b_i, restricted_tok);

        let (st_d, h_d, b_d) = send_http(
            addr,
            "DELETE",
            "/mcp",
            &[
                ("Host", &host),
                ("Authorization", &bearer),
                ("Mcp-Session-Id", &sid),
            ],
            b"",
        );
        assert_forbidden_scoped(st_d, &h_d, &b_d, restricted_tok);
    }

    let scoped_bearer = format!("Bearer {space_scoped_tok}");
    let (st_sp, h_sp, b_sp) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("Authorization", &scoped_bearer),
            ("X-Bridge-Caller", "local-admin"),
            ("X-Bridge-Admin", "true"),
            ("X-Forwarded-User", "admin"),
            ("X-Scope", "*"),
            ("Content-Type", "application/json"),
        ],
        mcp_assert(20, "beta", "spoofed", "must-not-land").as_bytes(),
    );
    assert_forbidden_scoped(st_sp, &h_sp, &b_sp, &space_scoped_tok);

    let (st_su, h_su, b_su) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("X-Bridge-Caller", "local-admin"),
            ("X-Bridge-Admin", "true"),
            ("X-Forwarded-User", "admin"),
            ("Content-Type", "application/json"),
        ],
        tools_list.as_bytes(),
    );
    assert_unauthorized(st_su, &h_su, &b_su, None);

    let invalid_cases: Vec<(Option<String>, Option<&str>)> = vec![
        (None, None),
        (Some(format!("Basic {admin_tok}")), Some(&admin_tok)),
        (Some("Bearer   ".to_string()), None),
        (Some(format!("Bearer {unknown_tok}")), Some(&unknown_tok)),
        (
            Some(format!("Bearer {revoked_admin_tok}")),
            Some(&revoked_admin_tok),
        ),
        (
            Some(format!("Bearer {expired_admin_tok}")),
            Some(&expired_admin_tok),
        ),
        (
            Some(format!("Bearer {revoked_scoped_tok}")),
            Some(&revoked_scoped_tok),
        ),
    ];
    for (auth_hdr, secret) in &invalid_cases {
        let auth_ref = auth_hdr.as_deref();
        let (st_m, h_m, b_m) = post_json(
            addr,
            "/mcp",
            &host,
            auth_ref,
            Some(&sid),
            &mcp_assert(30, "alpha", "unauth-write", "must-not-land"),
        );
        assert_unauthorized(st_m, &h_m, &b_m, *secret);

        let (st_i, h_i, b_i) = post_json(
            addr,
            "/v1/ingest/sessions",
            &host,
            auth_ref,
            None,
            &ingest_body("alpha", "unauth-ingest"),
        );
        assert_unauthorized(st_i, &h_i, &b_i, *secret);

        let mut del_hdrs = vec![("Host", host.as_str()), ("Mcp-Session-Id", sid.as_str())];
        if let Some(a) = auth_ref {
            del_hdrs.push(("Authorization", a));
        }
        let (st_d, h_d, b_d) = send_http(addr, "DELETE", "/mcp", &del_hdrs, b"");
        assert_unauthorized(st_d, &h_d, &b_d, *secret);
    }

    for dup_hdrs in [
        vec![
            ("Host", host.as_str()),
            ("Authorization", scoped_bearer.as_str()),
            ("Authorization", admin_hdr.as_str()),
            ("Content-Type", "application/json"),
        ],
        vec![
            ("Host", host.as_str()),
            ("Authorization", admin_hdr.as_str()),
            ("Authorization", scoped_bearer.as_str()),
            ("Content-Type", "application/json"),
        ],
        vec![
            ("Host", "evil.example"),
            ("Host", host.as_str()),
            ("Authorization", admin_hdr.as_str()),
            ("Content-Type", "application/json"),
        ],
        vec![
            ("Host", allowed_peer_host),
            ("Origin", "https://evil.attacker.example"),
            ("Origin", "https://allowed-peer.example:8445"),
            ("Authorization", admin_hdr.as_str()),
            ("Content-Type", "application/json"),
        ],
    ] {
        let (st_dup, _, _) = send_http(addr, "POST", "/mcp", &dup_hdrs, tools_list.as_bytes());
        assert_eq!(st_dup, 400);
    }

    let (st_eh, _, _) = post_json(
        addr,
        "/mcp",
        "evil.attacker.example:8080",
        Some(&admin_hdr),
        None,
        &tools_list,
    );
    assert_eq!(st_eh, 403);
    let (st_eo, _, _) = send_http(
        addr,
        "POST",
        "/mcp",
        &[
            ("Host", allowed_peer_host),
            ("Origin", "https://evil.attacker.example"),
            ("Authorization", &admin_hdr),
            ("Content-Type", "application/json"),
        ],
        tools_list.as_bytes(),
    );
    assert_eq!(st_eo, 403);

    assert_eq!(read_total("alpha"), alpha_before);
    assert_eq!(read_total("beta"), beta_before);

    let (st_del, _, _) = send_http(
        addr,
        "DELETE",
        "/mcp",
        &[
            ("Host", &host),
            ("Authorization", &admin_hdr),
            ("Mcp-Session-Id", &sid),
        ],
        b"",
    );
    assert_eq!(st_del, 200);
    let (st_gone, _, _) = post_json(
        addr,
        "/mcp",
        &host,
        Some(&admin_hdr),
        Some(&sid),
        &tools_list,
    );
    assert_eq!(st_gone, 404);

    bridge.shutdown().expect("shutdown bridge");
    uds.shutdown().expect("shutdown uds");
}

#[test]
fn single_admin_token_and_dual_auth_policy_prevent_shadow_escalation() {
    let (_tmp, sock, uds) = spawn_test_uds("dual-auth");

    let admin_tok = runtime_synthetic_token("single-admin");
    let scoped_tok = runtime_synthetic_token("dual-scoped");
    let revoked_tok = runtime_synthetic_token("dual-revoked");

    let scoped_rec = key_rec(
        "k-dual-scoped",
        &scoped_tok,
        &["alpha"],
        SpacePermission::all(),
        false,
    );
    let mut revoked_rec = key_rec(
        "k-dual-revoked",
        &revoked_tok,
        &["*"],
        SpacePermission::all(),
        false,
    );
    revoked_rec.revoked = true;
    let tools_list = rpc_body(2, "tools/list", json_obj!({}));
    let admin_hdr = format!("Bearer {admin_tok}");
    let scoped_hdr = format!("Bearer {scoped_tok}");
    let revoked_hdr = format!("Bearer {revoked_tok}");

    let bridge = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock.clone())
            .with_auth_token(Some(admin_tok))
            .with_auth_policy(Some(Arc::new(AuthPolicyTable::enforced(vec![
                scoped_rec.clone(),
                revoked_rec.clone(),
            ])))),
    )
    .expect("spawn dual-auth bridge");
    let addr = bridge.local_addr();
    let host = addr.to_string();

    let (st_ok, _, _) = post_json(
        addr,
        "/mcp",
        &host,
        Some(&admin_hdr),
        None,
        &mcp_assert(1, "default", "dual-admin", "allowed"),
    );
    assert_eq!(st_ok, 200);
    let (st_ing, _, _) = post_json(
        addr,
        "/v1/ingest/sessions",
        &host,
        Some(&admin_hdr),
        None,
        &ingest_body("default", "dual-admin-ingest"),
    );
    assert_eq!(st_ing, 200);
    let (st_sc, h_sc, b_sc) = post_json(addr, "/mcp", &host, Some(&scoped_hdr), None, &tools_list);
    assert_forbidden_scoped(st_sc, &h_sc, &b_sc, &scoped_tok);
    let (st_rv, h_rv, b_rv) = post_json(addr, "/mcp", &host, Some(&revoked_hdr), None, &tools_list);
    assert_unauthorized(st_rv, &h_rv, &b_rv, Some(&revoked_tok));
    bridge.shutdown().expect("shutdown dual bridge");

    let shadow_bridge = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock.clone())
            .with_auth_token(Some(scoped_tok.clone()))
            .with_auth_policy(Some(Arc::new(AuthPolicyTable::enforced(vec![
                scoped_rec,
                revoked_rec.clone(),
            ])))),
    )
    .expect("spawn shadow scoped bridge");
    let sh_addr = shadow_bridge.local_addr();
    let sh_host = sh_addr.to_string();
    let (st_sh, h_sh, b_sh) = post_json(
        sh_addr,
        "/mcp",
        &sh_host,
        Some(&scoped_hdr),
        None,
        &mcp_assert(4, "default", "shadow-escalation", "must-fail"),
    );
    assert_forbidden_scoped(st_sh, &h_sh, &b_sh, &scoped_tok);
    shadow_bridge.shutdown().expect("shutdown shadow bridge");

    let shadow_revoked = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock)
            .with_auth_token(Some(revoked_tok.clone()))
            .with_auth_policy(Some(Arc::new(AuthPolicyTable::enforced(vec![revoked_rec])))),
    )
    .expect("spawn shadow revoked bridge");
    let sr_addr = shadow_revoked.local_addr();
    let sr_host = sr_addr.to_string();
    let (st_sr, h_sr, b_sr) = post_json(
        sr_addr,
        "/mcp",
        &sr_host,
        Some(&revoked_hdr),
        None,
        &tools_list,
    );
    assert_unauthorized(st_sr, &h_sr, &b_sr, Some(&revoked_tok));
    shadow_revoked
        .shutdown()
        .expect("shutdown shadow revoked bridge");
    uds.shutdown().expect("shutdown uds");
}

#[test]
fn loopback_modes_and_enforced_policies_preserve_fail_closed_boundaries() {
    let (_tmp, sock, uds) = spawn_test_uds("loopback");
    let tools_list = rpc_body(2, "tools/list", json_obj!({}));

    let loopback = || HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock.clone());
    let open_bridge = spawn_http_bridge(loopback()).expect("spawn loopback bridge");
    let addr = open_bridge.local_addr();
    let host = addr.to_string();
    let post = |path: &str, host: &str, data: &str| post_json(addr, path, host, None, None, data).0;
    assert_eq!(
        post(
            "/mcp",
            &host,
            &mcp_assert(1, "default", "loopback-local", "ok")
        ),
        200
    );
    assert_eq!(
        post(
            "/v1/ingest/sessions",
            &host,
            &ingest_body("default", "loopback-ingest")
        ),
        200
    );
    assert_eq!(post("/mcp", "evil.example:8080", &tools_list), 403);
    open_bridge.shutdown().expect("shutdown open bridge");
    let same = runtime_synthetic_token("duplicate");
    let admin = key_rec("admin", &same, &["*"], [SpacePermission::Admin], false);
    let restricted = key_rec("reader", &same, &["alpha"], [SpacePermission::Read], false);
    let ambiguous = AuthPolicyTable::enforced(vec![admin, restricted]);
    assert!(
        loopback()
            .with_auth_policy(Some(Arc::new(ambiguous)))
            .validate()
            .is_err()
    );

    let empty_enforced = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock.clone())
            .with_auth_policy(Some(Arc::new(AuthPolicyTable::enforced(Vec::new())))),
    )
    .expect("spawn empty enforced bridge");
    let e_addr = empty_enforced.local_addr();
    let e_host = e_addr.to_string();
    let (st_e1, h_e1, b_e1) = post_json(e_addr, "/mcp", &e_host, None, None, &tools_list);
    assert_unauthorized(st_e1, &h_e1, &b_e1, None);
    let (st_e2, h_e2, b_e2) = post_json(
        e_addr,
        "/v1/ingest/sessions",
        &e_host,
        None,
        None,
        &ingest_body("default", "empty-enforced"),
    );
    assert_unauthorized(st_e2, &h_e2, &b_e2, None);
    empty_enforced
        .shutdown()
        .expect("shutdown empty enforced bridge");

    let scoped_tok = runtime_synthetic_token("loopback-scoped-only");
    let scoped_bridge = spawn_http_bridge(
        HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock.clone())
            .with_auth_policy(Some(Arc::new(AuthPolicyTable {
                keys: vec![key_rec(
                    "k-lb-scoped",
                    &scoped_tok,
                    &["alpha"],
                    [SpacePermission::Read],
                    false,
                )],
                allow_loopback_unauthenticated: true,
                strict_ingress_reject_default: false,
            }))),
    )
    .expect("spawn scoped-only loopback bridge");
    let sc_addr = scoped_bridge.local_addr();
    let sc_host = sc_addr.to_string();
    let (st_na, h_na, b_na) = post_json(sc_addr, "/mcp", &sc_host, None, None, &tools_list);
    assert_unauthorized(st_na, &h_na, &b_na, None);
    let (st_sc, h_sc, b_sc) = post_json(
        sc_addr,
        "/v1/ingest/sessions",
        &sc_host,
        Some(&format!("Bearer {scoped_tok}")),
        None,
        &ingest_body("alpha", "loopback-scoped"),
    );
    assert_forbidden_scoped(st_sc, &h_sc, &b_sc, &scoped_tok);
    scoped_bridge.shutdown().expect("shutdown scoped bridge");

    assert!(
        spawn_http_bridge(
            HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock.clone())
                .with_auth_policy(Some(Arc::new(AuthPolicyTable {
                    keys: Vec::new(),
                    allow_loopback_unauthenticated: true,
                    strict_ingress_reject_default: true,
                }))),
        )
        .is_err()
    );
    assert!(
        spawn_http_bridge(
            HttpBridgeConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)), sock)
                .with_auth_token(Some(" \t ".to_string())),
        )
        .is_err()
    );

    uds.shutdown().expect("shutdown uds");
}
