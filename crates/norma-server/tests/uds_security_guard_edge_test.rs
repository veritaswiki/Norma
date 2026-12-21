#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use norma_core::{compact_codec, json_obj, to_json_string};
use norma_server::{
    MAX_REQUEST_BODY_BYTES, NRM2_FLAG_COMPRESSED, Nrm2Header, STATUS_OK, STATUS_PAYLOAD_TOO_LARGE,
    STATUS_SECRET_REJECTED, ServerError, UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame,
    spawn_uds, write_nrm2_frame,
};
use norma_store::{NormaStore, StoreConfig, TempDirGuard, ensure_dir_0700};

#[test]
fn uds_rejects_symlink_parent_non_0700_parent_and_symlink_socket() {
    let dir = TempDirGuard::new("uds_sec_paths").expect("tempdir");
    let store =
        Arc::new(NormaStore::open(StoreConfig::new(dir.path().join("store"))).expect("open"));

    let real_parent = dir.path().join("real_dir");
    ensure_dir_0700(&real_parent).expect("0700");
    let sym_parent = dir.path().join("sym_dir");
    symlink(&real_parent, &sym_parent).expect("symlink parent");
    let err_sym_parent = spawn_uds(
        Arc::clone(&store),
        UdsConfig::new(sym_parent.join("n.sock")),
    )
    .err()
    .expect("symlink parent must be rejected");
    assert!(matches!(err_sym_parent, ServerError::InvalidUdsPath { .. }));

    let loose_dir = dir.path().join("loose_dir");
    fs::create_dir_all(&loose_dir).expect("mkdir");
    fs::set_permissions(&loose_dir, fs::Permissions::from_mode(0o755)).expect("chmod 0755");
    let err_loose = spawn_uds(Arc::clone(&store), UdsConfig::new(loose_dir.join("n.sock")))
        .err()
        .expect("0755 parent must be rejected");
    assert!(matches!(err_loose, ServerError::InvalidUdsPath { .. }));

    let sym_sock = real_parent.join("sym.sock");
    symlink(real_parent.join("missing.sock"), &sym_sock).expect("symlink sock");
    let err_sym_sock = spawn_uds(Arc::clone(&store), UdsConfig::new(&sym_sock))
        .err()
        .expect("symlink socket must be rejected");
    assert!(matches!(err_sym_sock, ServerError::InvalidUdsPath { .. }));

    let nested_sub = real_parent.join("nested_sub");
    ensure_dir_0700(&nested_sub).expect("0700 nested_sub");
    let err_nested_sym_ancestor = spawn_uds(
        Arc::clone(&store),
        UdsConfig::new(sym_parent.join("nested_sub/norma.sock")),
    )
    .err()
    .expect("nested symlinked ancestor must be rejected");
    assert!(matches!(
        err_nested_sym_ancestor,
        ServerError::InvalidUdsPath { .. }
    ));

    let uncreated_leaf = sym_parent.join("nested_sub/uncreated_leaf");
    let err_nested_uncreated = spawn_uds(
        Arc::clone(&store),
        UdsConfig::new(uncreated_leaf.join("norma.sock")),
    )
    .err()
    .expect("uncreated child under symlinked ancestor must be rejected");
    assert!(matches!(
        err_nested_uncreated,
        ServerError::InvalidUdsPath { .. }
    ));
    assert!(!uncreated_leaf.exists());
}

#[test]
fn uds_enforces_0600_mode_413_frame_limit_ncz2_decompressed_limit_and_422_secret() {
    let dir = TempDirGuard::new("uds_sec_frames").expect("tempdir");
    let store =
        Arc::new(NormaStore::open(StoreConfig::new(dir.path().join("store"))).expect("open"));
    let sock_dir = dir.path().join("run");
    ensure_dir_0700(&sock_dir).expect("0700 run");
    let sock_path = sock_dir.join("norma.sock");
    let handle = spawn_uds(
        Arc::clone(&store),
        UdsConfig::new(&sock_path).with_strict_ingress_reject(true),
    )
    .expect("spawn_uds");

    let mode = fs::symlink_metadata(&sock_path)
        .expect("stat sock")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let mut s = UnixStream::connect(&sock_path).expect("connect");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));

    let hdr_over = Nrm2Header::new(
        UdsOpcode::Compile as u16,
        0,
        0,
        u32::try_from(MAX_REQUEST_BODY_BYTES + 1).expect("len"),
        1,
    );
    s.write_all(&hdr_over.encode()).expect("write");
    s.flush().expect("flush");
    let (hdr_413, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read 413")
        .expect("413 frame");
    assert_eq!(hdr_413.status_code, STATUS_PAYLOAD_TOO_LARGE);
    drop(s);

    let mut s = UnixStream::connect(&sock_path).expect("reconnect");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));

    let decompressed_bomb = vec![b'B'; MAX_REQUEST_BODY_BYTES + 512];
    let compressed_bomb = compact_codec::compress_frame(&decompressed_bomb);
    assert!(compressed_bomb.len() <= MAX_REQUEST_BODY_BYTES);
    let hdr = Nrm2Header::new(
        UdsOpcode::Compile as u16,
        0,
        NRM2_FLAG_COMPRESSED,
        u32::try_from(compressed_bomb.len()).expect("len"),
        2,
    );
    s.write_all(&hdr.encode()).expect("hdr");
    s.write_all(&compressed_bomb).expect("body");
    s.flush().expect("flush");
    let (hdr_bomb, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read bomb 413")
        .expect("bomb frame");
    assert_eq!(hdr_bomb.status_code, STATUS_PAYLOAD_TOO_LARGE);
    drop(s);

    let mut s = UnixStream::connect(&sock_path).expect("reconnect forged ncz2");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));

    let mut forged_ncz2 = Vec::from(compact_codec::COMPACT_FRAME_V2_MAGIC);
    forged_ncz2.push(0x00);
    compact_codec::write_u64_leb128(&mut forged_ncz2, (256 * 1024 * 1024) as u64);
    forged_ncz2.push(0x00);
    let hdr_forged = Nrm2Header::new(
        UdsOpcode::AssertBatch as u16,
        0,
        NRM2_FLAG_COMPRESSED,
        u32::try_from(forged_ncz2.len()).expect("len"),
        20,
    );
    s.write_all(&hdr_forged.encode()).expect("hdr forged");
    s.write_all(&forged_ncz2).expect("body forged");
    s.flush().expect("flush forged");
    let (hdr_forged_413, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read forged 413")
        .expect("forged 413 frame");
    assert_eq!(hdr_forged_413.status_code, STATUS_PAYLOAD_TOO_LARGE);
    drop(s);

    let mut s = UnixStream::connect(&sock_path).expect("reconnect 2");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));

    let canary = ["ghp", "_", &"q".repeat(36)].concat();
    let secret_req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 3i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "space_id": "sec",
                "kind": "state",
                "subject": "k",
                "slot": "v",
                "value": canary
            }
        }
    }));
    write_nrm2_frame(
        &mut s,
        UdsOpcode::ToolCall as u16,
        0,
        0,
        3,
        secret_req.as_bytes(),
    )
    .expect("write secret");
    let (hdr_422, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read 422")
        .expect("422 frame");
    assert_eq!(hdr_422.status_code, STATUS_SECRET_REJECTED);

    write_nrm2_frame(&mut s, UdsOpcode::Ping as u16, 0, 0, 4, b"").expect("ping");
    let (hdr_ok, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read ping")
        .expect("ping frame");
    assert_eq!(hdr_ok.status_code, STATUS_OK);

    drop(s);
    handle.shutdown().expect("shutdown uds");
}

#[test]
fn http_bridge_ingest_sessions_preserves_422_and_405() {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
    use std::time::Duration;

    use norma_server::{HttpBridgeConfig, spawn_http_bridge};

    let dir = TempDirGuard::new("norma-http-ingest-422-405").expect("tempdir");
    let store =
        Arc::new(NormaStore::open(StoreConfig::new(dir.path().join("store"))).expect("open store"));
    let sock_dir = dir.path().join("sock");
    ensure_dir_0700(&sock_dir).expect("0700 sock dir");
    let sock_path = sock_dir.join("norma.sock");
    let mut cfg = UdsConfig::new(&sock_path);
    cfg.strict_ingress_reject = true;
    let uds_handle = spawn_uds(Arc::clone(&store), cfg).expect("spawn uds");

    let bridge_cfg = HttpBridgeConfig::new(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        sock_path,
    );
    let bridge = spawn_http_bridge(bridge_cfg).expect("spawn http bridge");
    let addr = bridge.local_addr();

    let send_raw = |raw: &str| -> String {
        let mut tcp = TcpStream::connect(addr).expect("connect http");
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(5)));
        tcp.write_all(raw.as_bytes()).expect("write http");
        tcp.flush().expect("flush http");
        let _ = tcp.shutdown(std::net::Shutdown::Write);
        let mut resp = String::new();
        let _ = tcp.read_to_string(&mut resp);
        resp
    };

    let get_resp = send_raw(&format!(
        "GET /v1/ingest/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        addr.port()
    ));
    assert!(
        get_resp.starts_with("HTTP/1.1 405 Method Not Allowed"),
        "GET /v1/ingest/sessions must return 405: {get_resp}"
    );

    let canary = ["ghp", "_", &"z".repeat(36)].concat();
    let line = to_json_string(&json_obj!({
        "session_id": "s1",
        "role": "user",
        "content": (format!("my token is {canary}"))
    }));
    let body = to_json_string(&json_obj!({
        "space_id": "sec_http",
        "format": "jsonl",
        "input": line
    }));
    let post_resp = send_raw(&format!(
        "POST /v1/ingest/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        addr.port(),
        body.len(),
        body
    ));
    assert!(
        post_resp.starts_with("HTTP/1.1 422 Unprocessable Entity"),
        "secret-bearing POST /v1/ingest/sessions must return 422: {post_resp}"
    );
    assert!(
        !post_resp.contains(&canary),
        "422 response must never leak canary token"
    );

    bridge.shutdown().expect("shutdown bridge");
    uds_handle.shutdown().expect("shutdown uds");
}
