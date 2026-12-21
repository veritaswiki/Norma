mod config;
mod wire;

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use norma_core::{JsonValue, constant_time_eq, json_obj, parse_json_slice};

use crate::auth_policy::{AuthFailure, AuthPolicyTable};
use crate::error::ServerError;
use crate::firewall::scrub_text_unified;
use crate::uds_frame::{
    STATUS_FORBIDDEN, STATUS_INTERNAL, STATUS_OK, STATUS_PAYLOAD_TOO_LARGE, STATUS_SECRET_REJECTED,
    UDS_IO_TIMEOUT, UdsOpcode, read_nrm2_frame, write_nrm2_frame,
};
use crate::{MAX_REQUEST_BODY_BYTES, MCP_PROTOCOL_VERSION};

use self::config::current_unix_ms;
pub use self::config::{ENV_ALLOWED_HOSTS, HttpBridgeConfig};
use self::wire::{
    ParseError, ParsedHttpRequest, read_http_request, write_empty_response, write_json_response,
    write_raw_json_response,
};
pub use self::wire::{
    is_allowed_host, is_allowed_origin, is_loopback_host, is_valid_host_entry, parse_allowed_hosts,
};

pub const HEADER_MCP_SESSION_ID: &str = "mcp-session-id";
pub const HTTP_BRIDGE_AUTH_BOUNDARY: &str = "local-admin-only";
const ERROR_SCOPED_IDENTITY_UNSUPPORTED: &str = "scoped_identity_unsupported";
const REASON_SCOPED_IDENTITY_UNSUPPORTED: &str = "HTTP-UDS bridge forwards requests to local-admin UDS and fails closed for scoped spaces, non-admin permissions, or strict_ingress_reject principals";
const MAX_ACTIVE_SESSIONS: usize = 4_096;
const MAX_TERMINATED_SESSIONS: usize = 8_192;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(30);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);

pub struct HttpBridgeHandle {
    local_addr: SocketAddr,
    shutdown_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<Result<(), ServerError>>>,
}

impl HttpBridgeHandle {
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(mut self) -> Result<(), ServerError> {
        self.trigger_shutdown();
        if let Some(jh) = self.join_handle.take() {
            jh.join()
                .map_err(|_| ServerError::Runtime("HTTP bridge thread panicked".into()))?
        } else {
            Ok(())
        }
    }

    fn trigger_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(50));
    }
}

impl Drop for HttpBridgeHandle {
    fn drop(&mut self) {
        self.trigger_shutdown();
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

struct SessionRegistry {
    active: HashSet<String>,
    terminated: HashSet<String>,
}

impl SessionRegistry {
    fn new() -> Self {
        Self {
            active: HashSet::new(),
            terminated: HashSet::new(),
        }
    }
}

struct BridgeState {
    uds_socket_path: PathBuf,
    allowed_hosts: Vec<String>,
    auth_token: Option<String>,
    auth_policy: Option<Arc<AuthPolicyTable>>,
    max_in_flight: usize,
    in_flight: AtomicUsize,
    req_seq: AtomicU64,
    sessions: Mutex<SessionRegistry>,
}

struct InFlightGuard<'a>(&'a AtomicUsize);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn serve_http_bridge(config: HttpBridgeConfig) -> Result<(), ServerError> {
    let (listener, local_addr, state, shutdown_flag) = prepare_bridge(config)?;
    eprintln!("NORMA_LISTENING http://{local_addr}");
    run_accept_loop(listener, state, shutdown_flag)
}

pub fn spawn_http_bridge(config: HttpBridgeConfig) -> Result<HttpBridgeHandle, ServerError> {
    let (listener, local_addr, state, shutdown_flag) = prepare_bridge(config)?;
    let flag_clone = Arc::clone(&shutdown_flag);
    let join_handle = thread::Builder::new()
        .name("norma-http-bridge".into())
        .spawn(move || run_accept_loop(listener, state, flag_clone))
        .map_err(|e| ServerError::Runtime(format!("failed to spawn HTTP bridge thread: {e}")))?;
    Ok(HttpBridgeHandle {
        local_addr,
        shutdown_flag,
        join_handle: Some(join_handle),
    })
}

fn prepare_bridge(
    config: HttpBridgeConfig,
) -> Result<(TcpListener, SocketAddr, Arc<BridgeState>, Arc<AtomicBool>), ServerError> {
    config.validate()?;
    let listener = TcpListener::bind(config.bind_addr).map_err(|source| ServerError::Bind {
        addr: config.bind_addr.to_string(),
        source,
    })?;
    let local_addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let state = Arc::new(BridgeState {
        uds_socket_path: config.uds_socket_path,
        allowed_hosts: config
            .allowed_hosts
            .into_iter()
            .map(|h| h.to_ascii_lowercase())
            .collect(),
        auth_token: config
            .auth_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
        auth_policy: config.auth_policy,
        max_in_flight: config.max_in_flight.max(1),
        in_flight: AtomicUsize::new(0),
        req_seq: AtomicU64::new(1),
        sessions: Mutex::new(SessionRegistry::new()),
    });
    Ok((
        listener,
        local_addr,
        state,
        Arc::new(AtomicBool::new(false)),
    ))
}

fn run_accept_loop(
    listener: TcpListener,
    state: Arc<BridgeState>,
    shutdown_flag: Arc<AtomicBool>,
) -> Result<(), ServerError> {
    while !shutdown_flag.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shutdown_flag.load(Ordering::Acquire) {
                    break;
                }
                let st = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("norma-http-conn".into())
                    .spawn(move || handle_connection(stream, &st));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                if shutdown_flag.load(Ordering::Acquire) {
                    break;
                }
                return Err(ServerError::Io(e));
            }
        }
    }
    Ok(())
}

fn handle_connection(mut stream: TcpStream, state: &BridgeState) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(HTTP_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_IO_TIMEOUT));

    let cur = state.in_flight.fetch_add(1, Ordering::AcqRel);
    let _guard = InFlightGuard(&state.in_flight);
    if cur >= state.max_in_flight {
        let _ = write_json_response(
            &mut stream,
            503,
            "Service Unavailable",
            &[],
            &json_obj!({ "error": "overloaded" }),
        );
        return;
    }

    let req = match read_http_request(&stream) {
        Ok(r) => r,
        Err(ParseError::PayloadTooLarge) => {
            let _ = write_json_response(
                &mut stream,
                413,
                "Payload Too Large",
                &[],
                &json_obj!({ "error": "payload_too_large" }),
            );
            let _ = stream.shutdown(Shutdown::Write);
            drain_socket(&mut stream);
            return;
        }
        Err(ParseError::BadRequest(msg)) => {
            let _ = write_json_response(
                &mut stream,
                400,
                "Bad Request",
                &[],
                &json_obj!({ "error": "bad_request", "detail": msg }),
            );
            return;
        }
        Err(ParseError::Io) => return,
    };

    if !check_host_and_origin(&mut stream, &req.headers, &state.allowed_hosts) {
        return;
    }

    let route = req.path.split('?').next().unwrap_or(req.path.as_str());
    match (req.method.as_str(), route) {
        ("GET", "/healthz") => handle_healthz(&mut stream, state, &req.headers),
        ("POST", "/v1/ingest/sessions") if check_auth(&mut stream, &req.headers, state) => {
            handle_ingest_sessions_post(&mut stream, &req, state);
        }
        ("POST", "/v1/ingest/sessions") => {}
        ("POST", "/mcp") if check_auth(&mut stream, &req.headers, state) => {
            handle_mcp_post(&mut stream, &req, state);
        }
        ("DELETE", "/mcp") if check_auth(&mut stream, &req.headers, state) => {
            handle_mcp_delete(&mut stream, &req, state);
        }
        ("POST" | "DELETE", "/mcp") => {}
        ("OPTIONS", "/mcp") => {
            let _ = write_empty_response(
                &mut stream,
                204,
                "No Content",
                &[("Allow", "POST, DELETE, OPTIONS")],
            );
        }
        (_, "/healthz" | "/mcp" | "/v1/ingest/sessions") => {
            let _ = write_json_response(
                &mut stream,
                405,
                "Method Not Allowed",
                &[],
                &json_obj!({ "error": "method_not_allowed" }),
            );
        }
        _ => {
            let _ = write_json_response(
                &mut stream,
                404,
                "Not Found",
                &[],
                &json_obj!({ "error": "not_found" }),
            );
        }
    }
}

fn drain_socket(stream: &mut TcpStream) {
    let mut drain = [0u8; 4096];
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    for _ in 0..8 {
        if matches!(stream.read(&mut drain), Ok(0) | Err(_)) {
            break;
        }
    }
}

fn check_host_and_origin(
    stream: &mut TcpStream,
    headers: &HashMap<String, String>,
    allowed_hosts: &[String],
) -> bool {
    let Some(host) = headers.get("host").map(String::as_str) else {
        let _ = write_json_response(
            stream,
            403,
            "Forbidden",
            &[],
            &json_obj!({ "error": "forbidden_host", "reason": "missing Host header" }),
        );
        return false;
    };
    if !is_allowed_host(host, allowed_hosts) {
        let _ = write_json_response(
            stream,
            403,
            "Forbidden",
            &[],
            &json_obj!({ "error": "forbidden_host", "reason": "Host not permitted by policy" }),
        );
        return false;
    }
    if let Some(origin) = headers.get("origin").map(String::as_str)
        && !is_allowed_origin(origin, allowed_hosts)
    {
        let _ = write_json_response(
            stream,
            403,
            "Forbidden",
            &[],
            &json_obj!({ "error": "forbidden_origin", "reason": "Origin not permitted by policy" }),
        );
        return false;
    }
    true
}

enum AuthDecision {
    Authorized,
    Unauthorized,
    ForbiddenScoped,
}

fn check_auth(
    stream: &mut TcpStream,
    headers: &HashMap<String, String>,
    state: &BridgeState,
) -> bool {
    match evaluate_auth(headers, state) {
        AuthDecision::Authorized => true,
        AuthDecision::Unauthorized => {
            let _ = write_json_response(
                stream,
                401,
                "Unauthorized",
                &[("WWW-Authenticate", "Bearer")],
                &json_obj!({ "error": "unauthorized" }),
            );
            false
        }
        AuthDecision::ForbiddenScoped => {
            let _ = write_json_response(
                stream,
                403,
                "Forbidden",
                &[],
                &json_obj!({
                    "error": ERROR_SCOPED_IDENTITY_UNSUPPORTED,
                    "reason": REASON_SCOPED_IDENTITY_UNSUPPORTED,
                    "auth_boundary": HTTP_BRIDGE_AUTH_BOUNDARY
                }),
            );
            false
        }
    }
}

fn extract_bearer_token(headers: &HashMap<String, String>) -> Option<&str> {
    let auth = headers.get("authorization")?;
    let prefix = auth.get(..7)?;
    if !prefix.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = auth.get(7..)?.trim();
    (!token.is_empty()).then_some(token)
}

fn evaluate_auth(headers: &HashMap<String, String>, state: &BridgeState) -> AuthDecision {
    let requires = state
        .auth_policy
        .as_ref()
        .is_some_and(|p| p.requires_auth(state.auth_token.as_deref()))
        || state.auth_token.is_some();
    if !requires {
        return AuthDecision::Authorized;
    }
    let Some(token) = extract_bearer_token(headers) else {
        return AuthDecision::Unauthorized;
    };
    if let Some(pol) = state.auth_policy.as_ref() {
        match pol.authenticate_bearer(token, current_unix_ms()) {
            Ok(caller) => {
                if caller.allow_all_spaces && !caller.strict_ingress_reject {
                    return AuthDecision::Authorized;
                }
                return AuthDecision::ForbiddenScoped;
            }
            Err(AuthFailure::Revoked | AuthFailure::Expired) => {
                return AuthDecision::Unauthorized;
            }
            Err(AuthFailure::MissingOrInvalid) => {}
        }
    }
    if let Some(expected) = state.auth_token.as_deref()
        && constant_time_eq(token.as_bytes(), expected.as_bytes())
    {
        return AuthDecision::Authorized;
    }
    AuthDecision::Unauthorized
}

fn handle_healthz(stream: &mut TcpStream, state: &BridgeState, headers: &HashMap<String, String>) {
    let req_id = state.req_seq.fetch_add(1, Ordering::Relaxed);
    match uds_roundtrip(&state.uds_socket_path, UdsOpcode::Ping, req_id, b"") {
        Ok((STATUS_OK, ping_body)) => {
            let ping_json = parse_json_slice(&ping_body).unwrap_or(JsonValue::Null);
            let status_json = if matches!(evaluate_auth(headers, state), AuthDecision::Authorized) {
                let status_id = state.req_seq.fetch_add(1, Ordering::Relaxed);
                uds_roundtrip(&state.uds_socket_path, UdsOpcode::Status, status_id, b"")
                    .ok()
                    .filter(|(st, _)| *st == STATUS_OK)
                    .and_then(|(_, body)| parse_json_slice(&body).ok())
                    .unwrap_or(JsonValue::Null)
            } else {
                JsonValue::Null
            };
            let payload = json_obj!({
                "status": "ok",
                "transport": "http-uds-bridge",
                "uds_protocol": "NORM/1-BIN",
                "mcp_protocol_version": MCP_PROTOCOL_VERSION,
                "auth_boundary": HTTP_BRIDGE_AUTH_BOUNDARY,
                "version": (env!("CARGO_PKG_VERSION")),
                "ping": ping_json,
                "backend": status_json
            });
            let _ = write_json_response(stream, 200, "OK", &[], &payload);
        }
        Ok((code, _)) => {
            let _ = write_json_response(
                stream,
                503,
                "Service Unavailable",
                &[],
                &json_obj!({ "status": "degraded", "uds_status_code": (u64::from(code)) }),
            );
        }
        Err(_) => {
            let _ = write_json_response(
                stream,
                503,
                "Service Unavailable",
                &[],
                &json_obj!({ "status": "unavailable", "reason": "NMG2 UDS upstream unreachable" }),
            );
        }
    }
}

fn handle_ingest_sessions_post(
    stream: &mut TcpStream,
    req: &ParsedHttpRequest,
    state: &BridgeState,
) {
    let req_id = state.req_seq.fetch_add(1, Ordering::Relaxed);
    let uds_res = uds_roundtrip(
        &state.uds_socket_path,
        UdsOpcode::IngestSessions,
        req_id,
        &req.body,
    );
    let (status_code, resp_bytes) = match uds_res {
        Ok(pair) => pair,
        Err(_) => {
            let _ = write_json_response(
                stream,
                503,
                "Service Unavailable",
                &[],
                &json_obj!({ "error": "uds_upstream_unavailable" }),
            );
            return;
        }
    };
    let raw_text = String::from_utf8_lossy(&resp_bytes);
    let scrubbed = scrub_text_unified(raw_text.as_ref());
    let (http_code, reason) = match status_code {
        STATUS_OK => (200, "OK"),
        STATUS_SECRET_REJECTED => (422, "Unprocessable Entity"),
        STATUS_FORBIDDEN => (403, "Forbidden"),
        STATUS_PAYLOAD_TOO_LARGE => (413, "Payload Too Large"),
        STATUS_INTERNAL => (500, "Internal Server Error"),
        _ => (400, "Bad Request"),
    };
    let _ = write_raw_json_response(stream, http_code, reason, &[], scrubbed.as_bytes());
}

fn handle_mcp_post(stream: &mut TcpStream, req: &ParsedHttpRequest, state: &BridgeState) {
    let raw = match parse_json_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            let detail = format!("Parse error: {e}");
            let body = json_obj!({
                "jsonrpc": "2.0",
                "id": (JsonValue::Null),
                "error": { "code": (-32700i64), "message": detail }
            });
            let _ = write_json_response(stream, 400, "Bad Request", &[], &body);
            return;
        }
    };

    let is_initialize = raw.get("method").and_then(JsonValue::as_str) == Some("initialize");
    let is_notification = raw.is_object() && raw.get("method").is_some() && raw.get("id").is_none();
    let in_sid = req
        .headers
        .get(HEADER_MCP_SESSION_ID)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let resolved_sid = {
        let mut reg = state
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if is_initialize {
            let sid = in_sid.unwrap_or_else(|| {
                let seq = state.req_seq.fetch_add(1, Ordering::Relaxed);
                format!("norma-{}-{seq}", current_unix_ms())
            });
            reg.terminated.remove(&sid);
            if reg.active.len() >= MAX_ACTIVE_SESSIONS {
                reg.active.clear();
            }
            reg.active.insert(sid.clone());
            Some(Some(sid))
        } else if let Some(sid) = in_sid {
            if reg.terminated.contains(&sid) {
                None
            } else if reg.active.contains(&sid) {
                Some(Some(sid))
            } else if sid.starts_with("norma-") && sid.len() <= 96 {
                if reg.active.len() >= MAX_ACTIVE_SESSIONS {
                    reg.active.clear();
                }
                reg.active.insert(sid.clone());
                Some(Some(sid))
            } else {
                None
            }
        } else {
            Some(None)
        }
    };

    let Some(session_hdr) = resolved_sid else {
        let _ = write_json_response(
            stream,
            404,
            "Not Found",
            &[],
            &json_obj!({
                "error": "session_not_found",
                "reason": "unknown or terminated Mcp-Session-Id; call initialize first"
            }),
        );
        return;
    };

    let req_id = state.req_seq.fetch_add(1, Ordering::Relaxed);
    let uds_res = uds_roundtrip(
        &state.uds_socket_path,
        UdsOpcode::ToolCall,
        req_id,
        &req.body,
    );
    let (status_code, resp_bytes) = match uds_res {
        Ok(pair) => pair,
        Err(_) => {
            let _ = write_json_response(
                stream,
                503,
                "Service Unavailable",
                &[],
                &json_obj!({ "error": "uds_upstream_unavailable" }),
            );
            return;
        }
    };

    let mut extra_headers: Vec<(&str, &str)> = Vec::new();
    if let Some(ref sid) = session_hdr {
        extra_headers.push(("Mcp-Session-Id", sid.as_str()));
    }

    if is_notification && status_code == STATUS_OK && resp_bytes.as_slice() == b"{}" {
        let _ = write_empty_response(stream, 202, "Accepted", &extra_headers);
        return;
    }

    let raw_text = String::from_utf8_lossy(&resp_bytes);
    let scrubbed = scrub_text_unified(raw_text.as_ref());
    let _ = write_raw_json_response(stream, 200, "OK", &extra_headers, scrubbed.as_bytes());
}

fn handle_mcp_delete(stream: &mut TcpStream, req: &ParsedHttpRequest, state: &BridgeState) {
    let Some(sid) = req
        .headers
        .get(HEADER_MCP_SESSION_ID)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        let _ = write_json_response(
            stream,
            400,
            "Bad Request",
            &[],
            &json_obj!({ "error": "missing_session_id" }),
        );
        return;
    };
    let mut reg = state
        .sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.active.remove(&sid);
    if reg.terminated.len() >= MAX_TERMINATED_SESSIONS {
        reg.terminated.clear();
    }
    reg.terminated.insert(sid);
    let _ = write_json_response(
        stream,
        200,
        "OK",
        &[],
        &json_obj!({ "status": "terminated" }),
    );
}

#[cfg(unix)]
fn uds_roundtrip(
    socket_path: &Path,
    opcode: UdsOpcode,
    request_id: u64,
    payload: &[u8],
) -> Result<(u16, Vec<u8>), ServerError> {
    let mut stream = UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(UDS_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(UDS_IO_TIMEOUT))?;
    write_nrm2_frame(&mut stream, opcode as u16, 0, 0, request_id, payload)?;
    let Some((hdr, body)) = read_nrm2_frame(&mut stream, MAX_REQUEST_BODY_BYTES * 4)? else {
        return Err(ServerError::Runtime(
            "UDS upstream closed without response".into(),
        ));
    };
    Ok((hdr.status_code, body))
}

#[cfg(not(unix))]
fn uds_roundtrip(
    _socket_path: &Path,
    _opcode: UdsOpcode,
    _request_id: u64,
    _payload: &[u8],
) -> Result<(u16, Vec<u8>), ServerError> {
    Err(ServerError::Runtime(
        "UDS transport is only supported on Unix".into(),
    ))
}
