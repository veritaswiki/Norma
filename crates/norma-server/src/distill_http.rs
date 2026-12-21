use std::fmt;
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use norma_core::{JsonValue, Redactor, to_json_string};

#[path = "distill_http_pool.rs"]
mod pool;

use pool::{
    ExchangeError, is_loopback_host, is_stale_conn_io, map_io_error, read_framed_http_response,
    return_pooled_stream, take_pooled_stream,
};

const MAX_HTTP_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_RETRY_CAP: u8 = 3;
const MAX_BACKOFF_MS: u64 = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedHttpEndpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) host_header: String,
    pub(crate) path_and_query: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpJsonResponse {
    pub(crate) status: u16,
    pub(crate) body: String,
    pub(crate) latency_ms: u64,
    pub(crate) attempts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HttpRetryPolicy {
    pub(crate) timeout: Duration,
    pub(crate) max_retries: u8,
    pub(crate) retry_base_delay: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DistillHttpError {
    InvalidUrl(String),
    UnsupportedScheme(String),
    Timeout { latency_ms: u64 },
    Transport { detail: String, latency_ms: u64 },
    ResponseTooLarge,
    InvalidResponse(String),
}

impl fmt::Display for DistillHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid endpoint url: {msg}"),
            Self::UnsupportedScheme(sch) => {
                write!(f, "unsupported url scheme '{sch}' (expected http://)")
            }
            Self::Timeout { latency_ms } => {
                write!(f, "http request timed out after {latency_ms}ms")
            }
            Self::Transport { detail, latency_ms } => {
                write!(f, "http transport error after {latency_ms}ms: {detail}")
            }
            Self::ResponseTooLarge => write!(f, "http response exceeded maximum byte budget"),
            Self::InvalidResponse(msg) => write!(f, "invalid http response: {msg}"),
        }
    }
}

impl std::error::Error for DistillHttpError {}

fn contains_ctl_line_break(s: &str) -> bool {
    s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

pub(crate) fn parse_http_endpoint(raw_url: &str) -> Result<ParsedHttpEndpoint, DistillHttpError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || contains_ctl_line_break(trimmed) {
        return Err(DistillHttpError::InvalidUrl(
            "empty or malformed endpoint url".into(),
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(DistillHttpError::InvalidUrl("missing scheme".into()));
    };
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(DistillHttpError::UnsupportedScheme(scheme.to_string()));
    }
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => {
            let auth = rest.get(..idx).unwrap_or_default();
            let path = rest.get(idx..).unwrap_or("/");
            (auth, path)
        }
        None => match rest.find('?') {
            Some(idx) => {
                let auth = rest.get(..idx).unwrap_or_default();
                let q = rest.get(idx..).unwrap_or_default();
                (auth, q)
            }
            None => (rest, "/"),
        },
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(DistillHttpError::InvalidUrl("invalid authority".into()));
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err(DistillHttpError::InvalidUrl("unclosed ipv6 literal".into()));
        };
        if ipv6.is_empty() {
            return Err(DistillHttpError::InvalidUrl("empty ipv6 host".into()));
        }
        let port = if tail.is_empty() {
            80u16
        } else if let Some(p_str) = tail.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| DistillHttpError::InvalidUrl("invalid port".into()))?
        } else {
            return Err(DistillHttpError::InvalidUrl(
                "unexpected ipv6 authority suffix".into(),
            ));
        };
        (format!("[{ipv6}]"), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err(DistillHttpError::InvalidUrl("empty host".into()));
        }
        let port = p_str
            .parse::<u16>()
            .map_err(|_| DistillHttpError::InvalidUrl("invalid port".into()))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80u16)
    };
    let path_and_query = if path_part.starts_with('?') {
        format!("/{path_part}")
    } else if path_part.is_empty() {
        "/".to_string()
    } else {
        path_part.to_string()
    };
    let host_header = if port == 80 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let dial_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host)
        .to_string();
    Ok(ParsedHttpEndpoint {
        host: dial_host,
        port,
        host_header,
        path_and_query,
    })
}

fn dial_endpoint(
    endpoint: &ParsedHttpEndpoint,
    timeout: Duration,
    started: Instant,
) -> Result<TcpStream, DistillHttpError> {
    let addrs: Vec<_> = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|e| map_io_error(&e, started))?
        .collect();
    let Some(first_addr) = addrs.first().copied() else {
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        return Err(DistillHttpError::Transport {
            detail: "no resolved socket address".into(),
            latency_ms,
        });
    };
    let stream =
        TcpStream::connect_timeout(&first_addr, timeout).map_err(|e| map_io_error(&e, started))?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

fn exchange_on_stream(
    stream: &mut TcpStream,
    req_head: &[u8],
    payload_bytes: &[u8],
    timeout: Duration,
    started: Instant,
    reused: bool,
) -> Result<(u16, String, bool), ExchangeError> {
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let write_res = stream
        .write_all(req_head)
        .and_then(|()| stream.write_all(payload_bytes))
        .and_then(|()| stream.flush());
    if let Err(err) = write_res {
        let mapped = map_io_error(&err, started);
        if reused && is_stale_conn_io(&err) {
            return Err(ExchangeError::StaleConnection(mapped));
        }
        return Err(ExchangeError::Fatal(mapped));
    }
    read_framed_http_response(stream, timeout, started, reused)
}

fn build_post_request_head(
    endpoint: &ParsedHttpEndpoint,
    payload_len: usize,
    bearer: Option<&str>,
    keep_alive: bool,
) -> Vec<u8> {
    let conn_val = if keep_alive { "keep-alive" } else { "close" };
    let mut req_head = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json\r\nConnection: {}\r\nContent-Length: {}\r\n",
        endpoint.path_and_query, endpoint.host_header, conn_val, payload_len
    );
    if let Some(tok) = bearer.map(str::trim).filter(|s| !s.is_empty())
        && !contains_ctl_line_break(tok)
    {
        req_head.push_str("Authorization: Bearer ");
        req_head.push_str(tok);
        req_head.push_str("\r\n");
    }
    req_head.push_str("\r\n");
    req_head.into_bytes()
}

fn post_json_once(
    endpoint: &ParsedHttpEndpoint,
    payload_bytes: &[u8],
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String, u64), DistillHttpError> {
    let started = Instant::now();
    let elapsed_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let loopback = is_loopback_host(&endpoint.host);
    let req_head = build_post_request_head(endpoint, payload_bytes.len(), bearer, loopback);

    if loopback && let Some(mut pooled) = take_pooled_stream(&endpoint.host, endpoint.port) {
        match exchange_on_stream(
            &mut pooled,
            &req_head,
            payload_bytes,
            timeout,
            started,
            true,
        ) {
            Ok((status, body, can_reuse)) => {
                if can_reuse {
                    return_pooled_stream(&endpoint.host, endpoint.port, pooled);
                }
                return Ok((status, body, elapsed_ms()));
            }
            Err(ExchangeError::StaleConnection(_)) => {}
            Err(ExchangeError::Fatal(err)) => return Err(err),
        }
    }

    let mut fresh = dial_endpoint(endpoint, timeout, started)?;
    match exchange_on_stream(
        &mut fresh,
        &req_head,
        payload_bytes,
        timeout,
        started,
        false,
    ) {
        Ok((status, body, can_reuse)) => {
            if loopback && can_reuse {
                return_pooled_stream(&endpoint.host, endpoint.port, fresh);
            }
            Ok((status, body, elapsed_ms()))
        }
        Err(ExchangeError::StaleConnection(err)) | Err(ExchangeError::Fatal(err)) => Err(err),
    }
}

fn is_retryable_status(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

fn backoff_for_attempt(base: Duration, attempt: u8) -> Duration {
    let shift = u32::from(attempt.min(4));
    let ms = u64::try_from(base.as_millis())
        .unwrap_or(50)
        .saturating_mul(1u64 << shift)
        .min(MAX_BACKOFF_MS);
    Duration::from_millis(ms)
}

pub(crate) fn post_json_with_retry(
    op_label: &'static str,
    raw_url: &str,
    payload: &JsonValue,
    bearer: Option<&str>,
    policy: HttpRetryPolicy,
) -> Result<HttpJsonResponse, DistillHttpError> {
    let endpoint = parse_http_endpoint(raw_url)?;
    let payload_bytes = to_json_string(payload).into_bytes();
    let max_attempts = policy.max_retries.min(MAX_RETRY_CAP).saturating_add(1);
    let mut last_err: Option<DistillHttpError> = None;

    for attempt in 1..=max_attempts {
        match post_json_once(&endpoint, &payload_bytes, bearer, policy.timeout) {
            Ok((status, body, latency_ms)) => {
                if (200..300).contains(&status) {
                    return Ok(HttpJsonResponse {
                        status,
                        body,
                        latency_ms,
                        attempts: attempt,
                    });
                }
                eprintln!(
                    "WARN distill_http op={op_label} http_status={status} latency_ms={latency_ms} attempt={attempt} max_attempts={max_attempts} msg=\"non-2xx status\""
                );
                if attempt < max_attempts && is_retryable_status(status) {
                    std::thread::sleep(backoff_for_attempt(
                        policy.retry_base_delay,
                        attempt.saturating_sub(1),
                    ));
                    continue;
                }
                return Ok(HttpJsonResponse {
                    status,
                    body,
                    latency_ms,
                    attempts: attempt,
                });
            }
            Err(err) => {
                let safe_err = Redactor::global().redact_cow(&err.to_string()).into_owned();
                eprintln!(
                    "WARN distill_http op={op_label} attempt={attempt} max_attempts={max_attempts} error={safe_err} msg=\"request failed\""
                );
                let retryable = matches!(
                    err,
                    DistillHttpError::Timeout { .. } | DistillHttpError::Transport { .. }
                );
                last_err = Some(err);
                if attempt < max_attempts && retryable {
                    std::thread::sleep(backoff_for_attempt(
                        policy.retry_base_delay,
                        attempt.saturating_sub(1),
                    ));
                    continue;
                }
                break;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DistillHttpError::Transport {
        detail: "exhausted retry budget".into(),
        latency_ms: 0,
    }))
}
