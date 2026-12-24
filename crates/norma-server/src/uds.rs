use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use norma_core::{JsonValue, RedactMode, json_obj, parse_json, parse_json_slice, to_json_string};
use norma_store::{NormaStore, ensure_dir_0700};

use crate::MCP_PROTOCOL_VERSION;
use crate::auth_policy::CallerContext;
use crate::embed_spi::EmbedSpiClient;
use crate::error::ServerError;
use crate::firewall::ServerMetrics;
use crate::mcp_dispatch::{JSONRPC_FORBIDDEN, JSONRPC_SECRET_REJECTED, McpDispatcher};
use crate::query_view::CachedDoctor;
use crate::service::uds_ops::{
    run_assert_batch_op, run_compile_op, run_deref_op, run_ingest_sessions_op, run_prefix_hash_op,
    run_recall_op, run_status_op,
};
use crate::service::{NormaService, ServiceError};
use crate::uds_frame::{CompressedFrameBoundError, InFlightGate, decompress_nrm2_payload};
pub use crate::uds_frame::{
    DEFAULT_UDS_MAX_IN_FLIGHT, MAX_UDS_FRAME_BYTES, NRM2_FLAG_COMPRESSED, NRM2_FLAG_ERROR,
    NRM2_HEADER_LEN, NRM2_MAGIC, NRM2_VERSION, Nrm2Header, STATUS_BAD_REQUEST, STATUS_FORBIDDEN,
    STATUS_INTERNAL, STATUS_OK, STATUS_PAYLOAD_TOO_LARGE, STATUS_SECRET_REJECTED, UDS_IO_TIMEOUT,
    UdsConfig, UdsOpcode, read_nrm2_frame, write_nrm2_frame,
};

pub struct UdsHandle {
    socket_path: PathBuf,
    shutdown_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<Result<(), ServerError>>>,
}

impl UdsHandle {
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn shutdown(mut self) -> Result<(), ServerError> {
        self.trigger_shutdown();
        if let Some(jh) = self.join_handle.take() {
            jh.join()
                .map_err(|_| ServerError::Runtime("UDS server thread panicked".into()))?
        } else {
            Ok(())
        }
    }

    fn trigger_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            let _ = UnixStream::connect(&self.socket_path);
        }
    }
}

impl Drop for UdsHandle {
    fn drop(&mut self) {
        self.trigger_shutdown();
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

struct UdsState {
    store: Arc<NormaStore>,
    embed_spi: Arc<EmbedSpiClient>,
    dispatcher: McpDispatcher,
    caller: CallerContext,
    metrics: Arc<ServerMetrics>,
    doctor_cache: Arc<Mutex<Option<CachedDoctor>>>,
    doctor_refreshing: Arc<AtomicBool>,
    socket_path: PathBuf,
    socket_label: String,
    shutdown_flag: Arc<AtomicBool>,
}

#[cfg(unix)]
fn validate_and_bind_uds(socket_path: &Path) -> Result<UnixListener, ServerError> {
    let path_str = socket_path.display().to_string();
    let err = |reason: &str| ServerError::InvalidUdsPath {
        path: path_str.clone(),
        reason: reason.to_string(),
    };
    if socket_path.as_os_str().is_empty() {
        return Err(err("socket path must not be empty"));
    }
    if socket_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(err("socket path must not contain '..'"));
    }
    let Some(file_name) = socket_path.file_name() else {
        return Err(err("socket path missing file name"));
    };
    if file_name.is_empty() {
        return Err(err("socket file name must not be empty"));
    }
    let Some(parent) = socket_path.parent() else {
        return Err(err("socket path missing parent directory"));
    };
    if parent.as_os_str().is_empty() {
        return Err(err("socket parent directory must not be empty"));
    }

    let uid = norma_sys::current_euid();

    let mut ancestor = Some(parent);
    while let Some(dir) = ancestor {
        if dir.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(err(&format!(
                        "symlinked parent directory rejected: {}",
                        dir.display()
                    )));
                }
                if !meta.is_dir() {
                    return Err(err(&format!(
                        "ancestor path is not a directory: {}",
                        dir.display()
                    )));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(err(&format!("failed to inspect parent dir: {e}"))),
        }
        ancestor = dir.parent();
    }

    if fs::symlink_metadata(parent).is_err() {
        ensure_dir_0700(parent)
            .map_err(|e| err(&format!("failed to create 0700 parent dir: {e}")))?;
    }
    let parent_meta = fs::symlink_metadata(parent)
        .map_err(|e| err(&format!("failed to stat parent directory: {e}")))?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(err("parent path must be a real directory, not a symlink"));
    }
    if parent_meta.uid() != uid {
        return Err(err("parent directory is not owned by current user"));
    }
    let parent_mode = parent_meta.mode() & 0o777;
    if parent_mode != 0o700 {
        return Err(err(&format!(
            "parent directory mode must be 0700, found {parent_mode:04o}"
        )));
    }

    match fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(err("socket path must not be a symlink"));
            }
            if !meta.file_type().is_socket() {
                return Err(err("existing path is not a unix domain socket"));
            }
            if meta.uid() != uid {
                return Err(err("existing socket is not owned by current user"));
            }
            fs::remove_file(socket_path).map_err(|e| ServerError::Bind {
                addr: path_str.clone(),
                source: e,
            })?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(err(&format!("failed to inspect socket path: {e}"))),
    }

    let listener = UnixListener::bind(socket_path).map_err(|source| ServerError::Bind {
        addr: path_str.clone(),
        source,
    })?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
        let _ = fs::remove_file(socket_path);
        err(&format!("failed to set socket mode 0600: {e}"))
    })?;
    Ok(listener)
}

pub fn serve_uds(store: Arc<NormaStore>, config: UdsConfig) -> Result<(), ServerError> {
    serve_uds_with_embed_spi(store, config, Arc::new(EmbedSpiClient::from_env()))
}

pub fn serve_uds_with_embed_spi(
    store: Arc<NormaStore>,
    config: UdsConfig,
    embed_spi: Arc<EmbedSpiClient>,
) -> Result<(), ServerError> {
    let (listener, state, gate) = prepare_uds(store, config, embed_spi, None)?;
    run_accept_loop(listener, state, gate, false)
}

pub fn spawn_uds(store: Arc<NormaStore>, config: UdsConfig) -> Result<UdsHandle, ServerError> {
    spawn_uds_with_embed_spi(store, config, Arc::new(EmbedSpiClient::from_env()))
}

pub fn spawn_uds_with_embed_spi(
    store: Arc<NormaStore>,
    config: UdsConfig,
    embed_spi: Arc<EmbedSpiClient>,
) -> Result<UdsHandle, ServerError> {
    let socket_path = config.socket_path.clone();
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let (listener, state, gate) =
        prepare_uds(store, config, embed_spi, Some(Arc::clone(&shutdown_flag)))?;
    let jh = std::thread::spawn(move || run_accept_loop(listener, state, gate, true));
    Ok(UdsHandle {
        socket_path,
        shutdown_flag,
        join_handle: Some(jh),
    })
}

fn prepare_uds(
    store: Arc<NormaStore>,
    config: UdsConfig,
    embed_spi: Arc<EmbedSpiClient>,
    shutdown_override: Option<Arc<AtomicBool>>,
) -> Result<(UnixListener, Arc<UdsState>, Arc<InFlightGate>), ServerError> {
    if config.max_in_flight == 0 {
        return Err(ServerError::Runtime(
            "max_in_flight must be >= 1".to_string(),
        ));
    }
    #[cfg(not(unix))]
    {
        let _ = (store, config, embed_spi, shutdown_override);
        return Err(ServerError::Runtime(
            "UDS transport is only supported on Unix platforms".into(),
        ));
    }
    #[cfg(unix)]
    {
        let listener = validate_and_bind_uds(&config.socket_path)?;
        let strict =
            config.strict_ingress_reject || store.config().redact_mode == RedactMode::StrictReject;
        let caller = CallerContext::local_admin_with_strict(strict);
        let socket_label = config.socket_path.display().to_string();
        let state = Arc::new(UdsState {
            dispatcher: McpDispatcher::with_embed_spi(Arc::clone(&store), Arc::clone(&embed_spi)),
            store,
            embed_spi,
            caller,
            metrics: Arc::new(ServerMetrics::new()),
            doctor_cache: Arc::new(Mutex::new(None)),
            doctor_refreshing: Arc::new(AtomicBool::new(false)),
            socket_path: config.socket_path,
            socket_label,
            shutdown_flag: shutdown_override.unwrap_or_else(|| Arc::new(AtomicBool::new(false))),
        });
        let gate = Arc::new(InFlightGate::new(config.max_in_flight));
        Ok((listener, state, gate))
    }
}

#[cfg(unix)]
fn run_accept_loop(
    listener: UnixListener,
    state: Arc<UdsState>,
    gate: Arc<InFlightGate>,
    suppress_banner: bool,
) -> Result<(), ServerError> {
    if !suppress_banner {
        eprintln!("NORMA_UDS_LISTENING={}", state.socket_label);
    }
    for incoming in listener.incoming() {
        if state.shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        let stream = match incoming {
            Ok(s) => s,
            Err(e) => {
                if state.shutdown_flag.load(Ordering::Acquire) {
                    break;
                }
                eprintln!("WARN uds accept error: {e}");
                continue;
            }
        };
        if state.shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        let permit = gate.acquire();
        let st = Arc::clone(&state);
        std::thread::spawn(move || {
            let _permit = permit;
            handle_uds_connection(stream, &st);
        });
    }
    gate.wait_idle();
    let _ = fs::remove_file(&state.socket_path);
    Ok(())
}

#[cfg(unix)]
fn handle_uds_connection(mut stream: UnixStream, state: &UdsState) {
    let _ = stream.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(UDS_IO_TIMEOUT));
    loop {
        if state.shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        let mut hdr_buf = [0u8; NRM2_HEADER_LEN];
        let mut read = 0usize;
        let eof = loop {
            if read >= NRM2_HEADER_LEN {
                break false;
            }
            let Some(dst) = hdr_buf.get_mut(read..) else {
                break false;
            };
            match stream.read(dst) {
                Ok(0) => break true,
                Ok(n) => read += n,
                Err(_) => return,
            }
        };
        if eof {
            break;
        }
        let hdr = match Nrm2Header::decode(&hdr_buf) {
            Ok(h) => h,
            Err(msg) => {
                let err_body = to_json_string(&json_obj!({ "error": msg }));
                let _ = write_nrm2_frame(
                    &mut stream,
                    0,
                    STATUS_BAD_REQUEST,
                    NRM2_FLAG_ERROR,
                    0,
                    err_body.as_bytes(),
                );
                break;
            }
        };
        let Some(opcode) = UdsOpcode::from_u16(hdr.opcode) else {
            let err_body = to_json_string(&json_obj!({
                "error": (format!("unknown opcode {}", hdr.opcode))
            }));
            let _ = write_nrm2_frame(
                &mut stream,
                hdr.opcode,
                STATUS_BAD_REQUEST,
                NRM2_FLAG_ERROR,
                hdr.request_id,
                err_body.as_bytes(),
            );
            break;
        };
        let max_len = opcode.max_payload_bytes();
        let len = hdr.payload_len as usize;
        if len > max_len {
            let err_body = to_json_string(&json_obj!({
                "error": "payload_too_large",
                "max_bytes": max_len
            }));
            let _ = write_nrm2_frame(
                &mut stream,
                hdr.opcode,
                STATUS_PAYLOAD_TOO_LARGE,
                NRM2_FLAG_ERROR,
                hdr.request_id,
                err_body.as_bytes(),
            );
            break;
        }
        let mut raw = vec![0u8; len];
        if len > 0 && stream.read_exact(&mut raw).is_err() {
            break;
        }
        let payload = if (hdr.flags & NRM2_FLAG_COMPRESSED) != 0 {
            match decompress_nrm2_payload(&raw, max_len) {
                Ok(dec) => dec,
                Err(CompressedFrameBoundError::PayloadTooLarge(_)) => {
                    let err_body = to_json_string(&json_obj!({
                        "error": "payload_too_large",
                        "max_bytes": max_len
                    }));
                    let _ = write_nrm2_frame(
                        &mut stream,
                        hdr.opcode,
                        STATUS_PAYLOAD_TOO_LARGE,
                        NRM2_FLAG_ERROR,
                        hdr.request_id,
                        err_body.as_bytes(),
                    );
                    break;
                }
                Err(CompressedFrameBoundError::Malformed(detail)) => {
                    let err_body = to_json_string(&json_obj!({
                        "error": "invalid_compressed_frame",
                        "detail": detail
                    }));
                    let _ = write_nrm2_frame(
                        &mut stream,
                        hdr.opcode,
                        STATUS_BAD_REQUEST,
                        NRM2_FLAG_ERROR,
                        hdr.request_id,
                        err_body.as_bytes(),
                    );
                    continue;
                }
            }
        } else {
            raw
        };

        state.metrics.requests_total.fetch_add(1, Ordering::Relaxed);
        state
            .metrics
            .active_in_flight
            .fetch_add(1, Ordering::Relaxed);
        let (status_code, resp_bytes, should_shutdown) =
            dispatch_uds_opcode(opcode, &payload, state);
        state
            .metrics
            .active_in_flight
            .fetch_sub(1, Ordering::Relaxed);

        let flags = if status_code == STATUS_OK {
            0
        } else {
            NRM2_FLAG_ERROR
        };
        if write_nrm2_frame(
            &mut stream,
            hdr.opcode,
            status_code,
            flags,
            hdr.request_id,
            &resp_bytes,
        )
        .is_err()
        {
            break;
        }
        if should_shutdown {
            state.shutdown_flag.store(true, Ordering::Release);
            let _ = UnixStream::connect(&state.socket_path);
            break;
        }
    }
}

fn map_service_err(err: ServiceError) -> (u16, JsonValue) {
    match err {
        ServiceError::BadRequest(msg) => (STATUS_BAD_REQUEST, json_obj!({ "error": msg })),
        ServiceError::BadJson(val) => (STATUS_BAD_REQUEST, val),
        ServiceError::Forbidden(msg) => (
            STATUS_FORBIDDEN,
            json_obj!({ "error": "forbidden", "detail": msg }),
        ),
        ServiceError::SecretRejected(rid) => (
            STATUS_SECRET_REJECTED,
            json_obj!({ "error": "secret_detected", "rule_id": rid }),
        ),
        ServiceError::Internal(msg) => (
            STATUS_INTERNAL,
            json_obj!({ "error": "internal", "detail": msg }),
        ),
    }
}

fn spawn_doctor_refresh(state: &UdsState) {
    if state
        .doctor_refreshing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let store = Arc::clone(&state.store);
    let cache = Arc::clone(&state.doctor_cache);
    let flag = Arc::clone(&state.doctor_refreshing);
    std::thread::spawn(move || {
        NormaService::refresh_doctor_cache(&store, &cache);
        flag.store(false, Ordering::Release);
    });
}

fn dispatch_uds_opcode(
    opcode: UdsOpcode,
    payload: &[u8],
    state: &UdsState,
) -> (u16, Vec<u8>, bool) {
    if opcode == UdsOpcode::Compile {
        return match run_compile_op(
            &state.store,
            &state.embed_spi,
            &state.caller,
            Some(&state.metrics),
            payload,
        ) {
            Ok(s) => (STATUS_OK, s.into_bytes(), false),
            Err(e) => {
                let (st, v) = map_service_err(e);
                (st, to_json_string(&v).into_bytes(), false)
            }
        };
    }
    let (status, val, shut) = dispatch_uds_json_opcode(opcode, payload, state);
    (status, to_json_string(&val).into_bytes(), shut)
}

fn dispatch_uds_json_opcode(
    opcode: UdsOpcode,
    payload: &[u8],
    state: &UdsState,
) -> (u16, JsonValue, bool) {
    match opcode {
        UdsOpcode::Ping => (
            STATUS_OK,
            json_obj!({
                "status": "ok",
                "service": "norma",
                "protocol": "NORM/1-BIN",
                "soa_meta_rebuilds": (state.store.soa_meta_rebuild_count()),
                "checkpoints_completed": (state.store.checkpoints_completed())
            }),
            false,
        ),
        UdsOpcode::Initialize => (
            STATUS_OK,
            json_obj!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "norma", "version": (env!("CARGO_PKG_VERSION")) }
            }),
            false,
        ),
        UdsOpcode::ToolsList => (
            STATUS_OK,
            json_obj!({ "tools": (JsonValue::Array(McpDispatcher::tool_definitions())) }),
            false,
        ),
        UdsOpcode::ToolCall => {
            let val = match parse_json_slice(payload) {
                Ok(v) => v,
                Err(e) => {
                    return (
                        STATUS_BAD_REQUEST,
                        json_obj!({ "error": "invalid_json", "detail": (e.to_string()) }),
                        false,
                    );
                }
            };
            if val.is_array() || val.get("method").is_some() || val.get("jsonrpc").is_some() {
                let Some(resp) = state.dispatcher.handle_json_rpc_with_caller(
                    val,
                    "norma-uds",
                    "agent",
                    "uds",
                    &state.caller,
                    Some(Arc::clone(&state.metrics)),
                ) else {
                    return (STATUS_OK, JsonValue::Object(BTreeMap::new()), false);
                };
                let code = resp
                    .pointer("/error/code")
                    .and_then(JsonValue::as_i64)
                    .map_or(STATUS_OK, |c| match c {
                        JSONRPC_SECRET_REJECTED => STATUS_SECRET_REJECTED,
                        JSONRPC_FORBIDDEN => STATUS_FORBIDDEN,
                        _ => STATUS_BAD_REQUEST,
                    });
                return (code, resp, false);
            }
            let Some(name) = val.get("name").and_then(JsonValue::as_str) else {
                return (
                    STATUS_BAD_REQUEST,
                    json_obj!({ "error": "missing tool 'name'" }),
                    false,
                );
            };
            let args = val
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(BTreeMap::new()));
            let svc = NormaService::new(&state.store, &state.caller, Some(&state.metrics));
            match svc.mcp_tool(name, args, "norma-uds", "agent", "uds", Vec::new(), false) {
                Ok(txt) => {
                    let parsed = parse_json(&txt).unwrap_or(JsonValue::String(txt));
                    (STATUS_OK, parsed, false)
                }
                Err(e) => {
                    let (st, v) = map_service_err(e);
                    (st, v, false)
                }
            }
        }
        UdsOpcode::Compile => (STATUS_OK, JsonValue::Null, false),
        UdsOpcode::Recall => match run_recall_op(
            &state.store,
            &state.embed_spi,
            &state.caller,
            Some(&state.metrics),
            payload,
        ) {
            Ok(v) => (STATUS_OK, v, false),
            Err(e) => {
                let (st, v) = map_service_err(e);
                (st, v, false)
            }
        },
        UdsOpcode::Deref => {
            match run_deref_op(&state.store, &state.caller, Some(&state.metrics), payload) {
                Ok(v) => (STATUS_OK, v, false),
                Err(e) => {
                    let (st, v) = map_service_err(e);
                    (st, v, false)
                }
            }
        }
        UdsOpcode::AssertBatch => {
            match run_assert_batch_op(&state.store, &state.caller, Some(&state.metrics), payload) {
                Ok(v) => (STATUS_OK, v, false),
                Err(e) => {
                    let (st, v) = map_service_err(e);
                    (st, v, false)
                }
            }
        }
        UdsOpcode::IngestSessions => {
            match run_ingest_sessions_op(&state.store, &state.caller, Some(&state.metrics), payload)
            {
                Ok(v) => (STATUS_OK, v, false),
                Err(e) => {
                    let (st, v) = map_service_err(e);
                    (st, v, false)
                }
            }
        }
        UdsOpcode::Status => match run_status_op(
            &state.store,
            &state.caller,
            Some(&state.metrics),
            &state.doctor_cache,
            &state.socket_label,
        ) {
            Ok((v, needs_refresh)) => {
                if needs_refresh {
                    spawn_doctor_refresh(state);
                }
                (STATUS_OK, v, false)
            }
            Err(e) => {
                let (st, v) = map_service_err(e);
                (st, v, false)
            }
        },
        UdsOpcode::PrefixHash => {
            match run_prefix_hash_op(&state.store, &state.caller, Some(&state.metrics), payload) {
                Ok(v) => (STATUS_OK, v, false),
                Err(e) => {
                    let (st, v) = map_service_err(e);
                    (st, v, false)
                }
            }
        }
        UdsOpcode::Shutdown => (STATUS_OK, json_obj!({ "status": "shutting_down" }), true),
    }
}
