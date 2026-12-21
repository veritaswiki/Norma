use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use norma_core::{JsonValue, json_obj, parse_json_slice, to_json_string};
use norma_server::{
    MAX_REQUEST_BODY_BYTES, MAX_UDS_FRAME_BYTES, MCP_PROTOCOL_VERSION, NRM2_FLAG_COMPRESSED,
    Nrm2Header, STATUS_OK, STATUS_PAYLOAD_TOO_LARGE, STATUS_SECRET_REJECTED, UDS_IO_TIMEOUT,
    UdsOpcode, read_nrm2_frame, write_nrm2_frame,
};

use super::{
    init_params, parse_tool_call_json, run_kv_compile_triple, seed_kv_guards, state_args,
    validate_flat_schema_ast,
};
use crate::harness::ChildGuard;

fn uds_call(
    stream: &mut UnixStream,
    opcode: UdsOpcode,
    flags: u16,
    req_id: u64,
    payload: &[u8],
    max_resp_bytes: usize,
) -> Result<(u16, JsonValue), String> {
    write_nrm2_frame(stream, opcode as u16, 0, flags, req_id, payload)
        .map_err(|e| format!("UDS write failed: {e}"))?;
    let (hdr, body) = read_nrm2_frame(stream, max_resp_bytes)
        .map_err(|e| format!("UDS read failed: {e}"))?
        .ok_or_else(|| "UDS unexpected EOF".to_string())?;
    if hdr.request_id != req_id {
        return Err(format!(
            "request_id mismatch: got {}, expected {req_id}",
            hdr.request_id
        ));
    }
    let val = parse_json_slice(&body).map_err(|e| format!("invalid JSON in UDS response: {e}"))?;
    Ok((hdr.status_code, val))
}

fn connect_uds(sock_path: &Path) -> Result<UnixStream, String> {
    let s = UnixStream::connect(sock_path)
        .map_err(|e| format!("connect UDS {}: {e}", sock_path.display()))?;
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    Ok(s)
}

pub(super) fn run_uds_e2e(norma_bin: &Path, data_dir: &Path) -> Result<JsonValue, String> {
    let sock_path = data_dir.join("norma.sock");
    let mut child = Command::new(norma_bin)
        .args(["--data-dir"])
        .arg(data_dir)
        .arg("--strict-reject-secrets")
        .args(["serve", "--uds"])
        .arg(&sock_path)
        .args(["--max-in-flight", "16"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn norma serve --uds: {e}"))?;

    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "missing stderr".to_string())?;
    let guard = ChildGuard::new(child);

    let (tx, rx) = std::sync::mpsc::channel();
    let stderr_drainer = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let mut found = false;
        let mut total = 0usize;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total += n;
                    if !found && line.trim_start().starts_with("NORMA_UDS_LISTENING=") {
                        found = true;
                        let _ = tx.send(line.trim().to_string());
                    }
                }
            }
        }
        total
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let banner = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| "timed out waiting for NORMA_UDS_LISTENING on stderr".to_string())?;
    if !banner.contains("norma.sock") {
        return Err(format!("unexpected UDS banner: {banner}"));
    }

    let meta = fs::symlink_metadata(&sock_path)
        .map_err(|e| format!("stat socket {}: {e}", sock_path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
        return Err("UDS socket path must be a real unix socket".into());
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode != 0o600 {
        return Err(format!("expected 0600 UDS socket, found {mode:04o}"));
    }

    let mut s = connect_uds(&sock_path)?;
    let (st_ping, v_ping) = uds_call(&mut s, UdsOpcode::Ping, 0, 1, b"", MAX_REQUEST_BODY_BYTES)?;
    if st_ping != STATUS_OK
        || v_ping.get("protocol").and_then(JsonValue::as_str) != Some("NORM/1-BIN")
    {
        return Err(format!("UDS Ping failed ({st_ping}): {v_ping}"));
    }

    let (st_init, v_init) = uds_call(
        &mut s,
        UdsOpcode::Initialize,
        0,
        2,
        b"",
        MAX_REQUEST_BODY_BYTES,
    )?;
    if st_init != STATUS_OK
        || v_init.get("protocolVersion").and_then(JsonValue::as_str) != Some(MCP_PROTOCOL_VERSION)
    {
        return Err(format!("UDS Initialize failed ({st_init}): {v_init}"));
    }

    let (st_list, v_list) = uds_call(
        &mut s,
        UdsOpcode::ToolsList,
        0,
        3,
        b"",
        MAX_REQUEST_BODY_BYTES,
    )?;
    let tools = v_list
        .get("tools")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("UDS ToolsList missing tools ({st_list}): {v_list}"))?;
    let _ = validate_flat_schema_ast(tools)?;

    let hdr_413 = Nrm2Header::new(
        UdsOpcode::Compile as u16,
        0,
        0,
        u32::try_from(MAX_REQUEST_BODY_BYTES + 128).map_err(|e| e.to_string())?,
        4,
    );
    std::io::Write::write_all(&mut s, &hdr_413.encode())
        .map_err(|e| format!("UDS 413 header write failed: {e}"))?;
    std::io::Write::flush(&mut s).map_err(|e| format!("UDS 413 flush failed: {e}"))?;
    let (resp_413, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .map_err(|e| format!("UDS 413 read failed: {e}"))?
        .ok_or_else(|| "UDS 413 EOF".to_string())?;
    let st_413 = resp_413.status_code;
    if st_413 != STATUS_PAYLOAD_TOO_LARGE {
        return Err(format!(
            "expected 413 for >256KiB non-AssertBatch frame, got {st_413}"
        ));
    }
    drop(s);

    let mut s = connect_uds(&sock_path)?;
    let canary = ["ghp", "_", &"z".repeat(36)].concat();
    let secret_rpc = json_obj!({
        "jsonrpc": "2.0",
        "id": 10i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": (state_args("g09-uds", "svc:secret", &canary, "g09:sec", &[]))
        }
    });
    let (st_422, _) = uds_call(
        &mut s,
        UdsOpcode::ToolCall,
        0,
        5,
        to_json_string(&secret_rpc).as_bytes(),
        MAX_REQUEST_BODY_BYTES,
    )?;
    if st_422 != STATUS_SECRET_REJECTED {
        return Err(format!("expected 422 for secret canary, got {st_422}"));
    }

    let batch_body = to_json_string(&json_obj!({
        "space_id": "g09-uds",
        "items": [
            {
                "kind": "state",
                "subject": "svc:uds_batch",
                "slot": "mode",
                "value": "norm_1_bin_compressed",
                "witness_kind": "tool_receipt",
                "evidence_ref": "g09:uds_batch"
            }
        ]
    }));
    let (st_batch, v_batch) = uds_call(
        &mut s,
        UdsOpcode::AssertBatch,
        NRM2_FLAG_COMPRESSED,
        6,
        batch_body.as_bytes(),
        MAX_UDS_FRAME_BYTES,
    )?;
    if st_batch != STATUS_OK || v_batch.get("atoms_inserted").and_then(JsonValue::as_u64) != Some(1)
    {
        return Err(format!("UDS AssertBatch failed ({st_batch}): {v_batch}"));
    }

    let rpc_call = |stream: &mut UnixStream,
                    id: i64,
                    name: &str,
                    args: JsonValue|
     -> Result<JsonValue, String> {
        let req = json_obj!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        });
        let (st, resp) = uds_call(
            stream,
            UdsOpcode::ToolCall,
            0,
            70 + id as u64,
            to_json_string(&req).as_bytes(),
            MAX_REQUEST_BODY_BYTES,
        )?;
        if st != STATUS_OK {
            return Err(format!("UDS ToolCall {name} status {st}: {resp}"));
        }
        parse_tool_call_json(&resp, id, name)
    };

    let init_rpc = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "initialize",
        "params": (init_params("norma-eval-uds"))
    });
    let (st_init_rpc, _) = uds_call(
        &mut s,
        UdsOpcode::ToolCall,
        0,
        7,
        to_json_string(&init_rpc).as_bytes(),
        MAX_REQUEST_BODY_BYTES,
    )?;
    if st_init_rpc != STATUS_OK {
        return Err(format!("UDS JSON-RPC initialize failed: {st_init_rpc}"));
    }

    let a_val = rpc_call(
        &mut s,
        2,
        "mem_assert",
        state_args(
            "g09-uds",
            "svc:uds_e2e",
            "verified_over_uds",
            "g09:uds",
            &[],
        ),
    )?;
    let atom_id = a_val
        .pointer("/atom/atom_id")
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing atom_id: {a_val}"))?;

    seed_kv_guards("g09-uds", "g09:uds_kv", |args| {
        rpc_call(&mut s, 3, "mem_assert", args)
    })?;
    let _ = rpc_call(
        &mut s,
        4,
        "mem_assert",
        state_args("g09-uds", "svc:uds_tail_b", "tail_b_val", "g09:uds_kv", &[]),
    )?;

    let (_, uds_kv_ratio) = run_kv_compile_triple(
        "g09-uds",
        "svc:uds_e2e verified_over_uds",
        "svc:uds_tail_b tail_b_val",
        "UDS Compile",
        |cargs| {
            let (st, v) = uds_call(
                &mut s,
                UdsOpcode::Compile,
                0,
                20,
                to_json_string(&cargs).as_bytes(),
                MAX_REQUEST_BODY_BYTES,
            )?;
            if st != STATUS_OK {
                return Err(format!("UDS Compile status {st}: {v}"));
            }
            Ok(v)
        },
    )?;

    let deref_req = to_json_string(&json_obj!({
        "space_id": "g09-uds",
        "atom_ids": [atom_id],
        "include_provenance": true
    }));
    let (st_deref, v_deref) = uds_call(
        &mut s,
        UdsOpcode::Deref,
        0,
        21,
        deref_req.as_bytes(),
        MAX_REQUEST_BODY_BYTES,
    )?;
    if st_deref != STATUS_OK
        || v_deref
            .get("atoms")
            .and_then(JsonValue::as_array)
            .map_or(0, Vec::len)
            != 1
    {
        return Err(format!("UDS Deref failed ({st_deref}): {v_deref}"));
    }

    let ph_req = to_json_string(&json_obj!({ "space_id": "g09-uds" }));
    let (st_ph, v_ph) = uds_call(
        &mut s,
        UdsOpcode::PrefixHash,
        0,
        22,
        ph_req.as_bytes(),
        MAX_REQUEST_BODY_BYTES,
    )?;
    if st_ph != STATUS_OK
        || v_ph
            .get("prefix_hash")
            .and_then(JsonValue::as_str)
            .is_none_or(str::is_empty)
    {
        return Err(format!("UDS PrefixHash failed ({st_ph}): {v_ph}"));
    }

    let mut handles = Vec::new();
    for tid in 0..8usize {
        let sp = sock_path.clone();
        handles.push(thread::spawn(move || -> Result<(), String> {
            let mut cs = connect_uds(&sp)?;
            let body = to_json_string(&json_obj!({
                "space_id": "g09-uds",
                "query": "svc:uds_e2e verified_over_uds",
                "max_tokens": 1024u32,
                "prefix_ratio": 0.8f64
            }));
            let (st, v) = uds_call(
                &mut cs,
                UdsOpcode::Compile,
                0,
                100 + tid as u64,
                body.as_bytes(),
                MAX_REQUEST_BODY_BYTES,
            )?;
            if st != STATUS_OK || v.get("frame_id").and_then(JsonValue::as_str).is_none() {
                return Err(format!("concurrent thread {tid} failed ({st}): {v}"));
            }
            Ok(())
        }));
    }
    for h in handles {
        h.join()
            .map_err(|_| "UDS client thread panicked".to_string())??;
    }

    let (st_sd, _) = uds_call(
        &mut s,
        UdsOpcode::Shutdown,
        0,
        999,
        b"",
        MAX_REQUEST_BODY_BYTES,
    )?;
    if st_sd != STATUS_OK {
        return Err(format!("UDS Shutdown failed: {st_sd}"));
    }
    drop(s);

    let exit_status = guard.wait()?;
    let _ = stderr_drainer.join();
    if !exit_status.success() {
        return Err(format!("norma serve --uds exited non-zero: {exit_status}"));
    }

    Ok(json_obj!({
        "protocol": "NORM/1-BIN",
        "socket_mode": "0600",
        "oversize_frame_status": 413u64,
        "secret_canary_status": 422u64,
        "concurrent_clients": 8u64,
        "uds_kv_shared_prefix_ratio_milli": uds_kv_ratio
    }))
}
