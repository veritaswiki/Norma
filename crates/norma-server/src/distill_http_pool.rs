use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read};
use std::net::TcpStream;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{DistillHttpError, MAX_HTTP_RESPONSE_BYTES};

const MAX_IDLE_CONNS_PER_HOST: usize = 4;
const MAX_POOLED_HOSTS: usize = 16;
const IDLE_CONN_TTL: Duration = Duration::from_secs(30);

struct PooledConn {
    stream: TcpStream,
    last_used: Instant,
}

type KeepAlivePoolMap = HashMap<(String, u16), VecDeque<PooledConn>>;

fn keepalive_pool() -> &'static Mutex<KeepAlivePoolMap> {
    static POOL: OnceLock<Mutex<KeepAlivePoolMap>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

pub(super) fn take_pooled_stream(host: &str, port: u16) -> Option<TcpStream> {
    let mut guard = keepalive_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (host.to_ascii_lowercase(), port);
    let queue = guard.get_mut(&key)?;
    while let Some(entry) = queue.pop_back() {
        if entry.last_used.elapsed() < IDLE_CONN_TTL {
            return Some(entry.stream);
        }
    }
    if queue.is_empty() {
        guard.remove(&key);
    }
    None
}

pub(super) fn return_pooled_stream(host: &str, port: u16, stream: TcpStream) {
    let mut guard = keepalive_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (host.to_ascii_lowercase(), port);
    if !guard.contains_key(&key) && guard.len() >= MAX_POOLED_HOSTS {
        guard.retain(|_, q| {
            q.retain(|entry| entry.last_used.elapsed() < IDLE_CONN_TTL);
            !q.is_empty()
        });
        if guard.len() >= MAX_POOLED_HOSTS {
            return;
        }
    }
    let queue = guard.entry(key).or_default();
    queue.retain(|entry| entry.last_used.elapsed() < IDLE_CONN_TTL);
    while queue.len() >= MAX_IDLE_CONNS_PER_HOST {
        queue.pop_front();
    }
    queue.push_back(PooledConn {
        stream,
        last_used: Instant::now(),
    });
}

pub(super) fn is_stale_conn_io(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
    )
}

pub(super) fn map_io_error(err: &std::io::Error, started: Instant) -> DistillHttpError {
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
        DistillHttpError::Timeout { latency_ms }
    } else {
        DistillHttpError::Transport {
            detail: err.to_string(),
            latency_ms,
        }
    }
}

pub(super) enum ExchangeError {
    StaleConnection(DistillHttpError),
    Fatal(DistillHttpError),
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

struct ParsedResponseHead {
    status: u16,
    is_chunked: bool,
    content_length: Option<usize>,
    server_wants_close: bool,
}

fn parse_response_head(head_bytes: &[u8]) -> Result<ParsedResponseHead, DistillHttpError> {
    let head_str = std::str::from_utf8(head_bytes)
        .map_err(|_| DistillHttpError::InvalidResponse("non-utf8 status header".into()))?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| DistillHttpError::InvalidResponse("missing status line".into()))?;
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or_default();
    let status = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| DistillHttpError::InvalidResponse("invalid status code".into()))?;
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    let mut saw_close = false;
    let mut saw_keep_alive = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if key.eq_ignore_ascii_case("content-length")
                && let Ok(n) = val.parse::<usize>()
            {
                content_length = Some(n);
            } else if key.eq_ignore_ascii_case("connection") {
                for tok in val.split(',') {
                    let t = tok.trim();
                    if t.eq_ignore_ascii_case("close") {
                        saw_close = true;
                    } else if t.eq_ignore_ascii_case("keep-alive") {
                        saw_keep_alive = true;
                    }
                }
            }
        }
    }
    let is_http_10 = proto.eq_ignore_ascii_case("HTTP/1.0");
    let server_wants_close = saw_close || (is_http_10 && !saw_keep_alive);
    Ok(ParsedResponseHead {
        status,
        is_chunked,
        content_length,
        server_wants_close,
    })
}

enum ChunkedFrameStatus {
    Complete { body: Vec<u8>, consumed: usize },
    Incomplete,
}

fn decode_chunked_framed(raw: &[u8]) -> Result<ChunkedFrameStatus, DistillHttpError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let rest = raw.get(pos..).unwrap_or_default();
        let Some(crlf) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Ok(ChunkedFrameStatus::Incomplete);
        };
        let size_line = std::str::from_utf8(rest.get(..crlf).unwrap_or_default())
            .map_err(|_| DistillHttpError::InvalidResponse("non-utf8 chunk size".into()))?;
        let hex_part = size_line.split(';').next().unwrap_or_default().trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| DistillHttpError::InvalidResponse("invalid chunk size hex".into()))?;
        pos = pos.saturating_add(crlf).saturating_add(2);
        if chunk_len == 0 {
            let trailer = raw.get(pos..).unwrap_or_default();
            if trailer.starts_with(b"\r\n") {
                return Ok(ChunkedFrameStatus::Complete {
                    body: out,
                    consumed: pos.saturating_add(2),
                });
            }
            if let Some(end_rel) = trailer.windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(ChunkedFrameStatus::Complete {
                    body: out,
                    consumed: pos.saturating_add(end_rel).saturating_add(4),
                });
            }
            return Ok(ChunkedFrameStatus::Incomplete);
        }
        let payload_end = pos.saturating_add(chunk_len);
        let frame_end = payload_end.saturating_add(2);
        if frame_end > raw.len() {
            return Ok(ChunkedFrameStatus::Incomplete);
        }
        if raw.get(payload_end..frame_end) != Some(b"\r\n".as_slice()) {
            return Err(DistillHttpError::InvalidResponse(
                "missing chunk terminator crlf".into(),
            ));
        }
        let Some(slice) = raw.get(pos..payload_end) else {
            return Ok(ChunkedFrameStatus::Incomplete);
        };
        if out.len().saturating_add(slice.len()) > MAX_HTTP_RESPONSE_BYTES {
            return Err(DistillHttpError::ResponseTooLarge);
        }
        out.extend_from_slice(slice);
        pos = frame_end;
    }
}

fn read_more_chunk(
    stream: &mut TcpStream,
    raw: &mut Vec<u8>,
    chunk: &mut [u8; 4_096],
    timeout: Duration,
    started: Instant,
) -> Result<usize, ExchangeError> {
    if started.elapsed() >= timeout {
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        return Err(ExchangeError::Fatal(DistillHttpError::Timeout {
            latency_ms,
        }));
    }
    let n = stream
        .read(chunk)
        .map_err(|e| ExchangeError::Fatal(map_io_error(&e, started)))?;
    if n > 0 {
        if raw.len().saturating_add(n) > MAX_HTTP_RESPONSE_BYTES {
            return Err(ExchangeError::Fatal(DistillHttpError::ResponseTooLarge));
        }
        if let Some(slice) = chunk.get(..n) {
            raw.extend_from_slice(slice);
        }
    }
    Ok(n)
}

pub(super) fn read_framed_http_response(
    stream: &mut TcpStream,
    timeout: Duration,
    started: Instant,
    reused: bool,
) -> Result<(u16, String, bool), ExchangeError> {
    let elapsed_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut raw = Vec::with_capacity(4_096);
    let mut chunk = [0u8; 4_096];

    let hdr_end = loop {
        if let Some(pos) = find_header_end(&raw) {
            break pos;
        }
        if started.elapsed() >= timeout {
            return Err(ExchangeError::Fatal(DistillHttpError::Timeout {
                latency_ms: elapsed_ms(),
            }));
        }
        match stream.read(&mut chunk) {
            Ok(0) => {
                let err = DistillHttpError::Transport {
                    detail: "unexpected eof before http response headers".into(),
                    latency_ms: elapsed_ms(),
                };
                if reused && raw.is_empty() {
                    return Err(ExchangeError::StaleConnection(err));
                }
                return Err(ExchangeError::Fatal(if raw.is_empty() {
                    err
                } else {
                    DistillHttpError::InvalidResponse("missing header terminator".into())
                }));
            }
            Ok(n) => {
                if raw.len().saturating_add(n) > MAX_HTTP_RESPONSE_BYTES {
                    return Err(ExchangeError::Fatal(DistillHttpError::ResponseTooLarge));
                }
                if let Some(slice) = chunk.get(..n) {
                    raw.extend_from_slice(slice);
                }
            }
            Err(err) => {
                let mapped = map_io_error(&err, started);
                if reused && raw.is_empty() && is_stale_conn_io(&err) {
                    return Err(ExchangeError::StaleConnection(mapped));
                }
                return Err(ExchangeError::Fatal(mapped));
            }
        }
    };

    let head = parse_response_head(raw.get(..hdr_end).unwrap_or_default())
        .map_err(ExchangeError::Fatal)?;
    let body_start = hdr_end.saturating_add(4);

    if head.status == 204 || head.status == 304 || head.status < 200 {
        let can_reuse = !head.server_wants_close && raw.len() == body_start;
        return Ok((head.status, String::new(), can_reuse));
    }

    if head.is_chunked {
        loop {
            let body_slice = raw.get(body_start..).unwrap_or_default();
            match decode_chunked_framed(body_slice).map_err(ExchangeError::Fatal)? {
                ChunkedFrameStatus::Complete { body, consumed } => {
                    let can_reuse = !head.server_wants_close
                        && body_start.saturating_add(consumed) == raw.len();
                    return Ok((
                        head.status,
                        String::from_utf8_lossy(&body).into_owned(),
                        can_reuse,
                    ));
                }
                ChunkedFrameStatus::Incomplete => {
                    let n = read_more_chunk(stream, &mut raw, &mut chunk, timeout, started)?;
                    if n == 0 {
                        return Err(ExchangeError::Fatal(DistillHttpError::InvalidResponse(
                            "truncated chunked response body".into(),
                        )));
                    }
                }
            }
        }
    }

    if let Some(cl) = head.content_length {
        if cl > MAX_HTTP_RESPONSE_BYTES || body_start.saturating_add(cl) > MAX_HTTP_RESPONSE_BYTES {
            return Err(ExchangeError::Fatal(DistillHttpError::ResponseTooLarge));
        }
        let target_len = body_start.saturating_add(cl);
        while raw.len() < target_len {
            let n = read_more_chunk(stream, &mut raw, &mut chunk, timeout, started)?;
            if n == 0 {
                return Err(ExchangeError::Fatal(DistillHttpError::InvalidResponse(
                    "truncated content-length response body".into(),
                )));
            }
        }
        let body_bytes = raw.get(body_start..target_len).unwrap_or_default();
        let can_reuse = !head.server_wants_close && raw.len() == target_len;
        return Ok((
            head.status,
            String::from_utf8_lossy(body_bytes).into_owned(),
            can_reuse,
        ));
    }

    while read_more_chunk(stream, &mut raw, &mut chunk, timeout, started)? > 0 {}
    let body_bytes = raw.get(body_start..).unwrap_or_default();
    Ok((
        head.status,
        String::from_utf8_lossy(body_bytes).into_owned(),
        false,
    ))
}
