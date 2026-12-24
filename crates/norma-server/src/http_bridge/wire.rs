use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpStream};

use norma_core::{JsonValue, to_json_string};

use crate::MAX_REQUEST_BODY_BYTES;
use crate::error::ServerError;

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_HEADERS: usize = 64;

pub(crate) struct ParsedHttpRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: Vec<u8>,
}

pub(crate) enum ParseError {
    BadRequest(&'static str),
    PayloadTooLarge,
    Io,
}

pub(crate) fn read_http_request(stream: &TcpStream) -> Result<ParsedHttpRequest, ParseError> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    let n = read_bounded_line(&mut reader, &mut req_line, 4096)?;
    if n == 0 {
        return Err(ParseError::Io);
    }
    let trimmed = req_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split_whitespace();
    let method = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ParseError::BadRequest("missing HTTP method"))?
        .to_ascii_uppercase();
    let path = parts
        .next()
        .filter(|s| s.starts_with('/'))
        .ok_or(ParseError::BadRequest("invalid request target"))?
        .to_string();
    let version = parts
        .next()
        .ok_or(ParseError::BadRequest("missing HTTP version"))?;
    if !version.starts_with("HTTP/1.") {
        return Err(ParseError::BadRequest("unsupported HTTP version"));
    }

    let mut headers = HashMap::new();
    let mut header_bytes = req_line.len();
    let mut saw_header_end = false;
    for _ in 0..=MAX_HTTP_HEADERS {
        let mut line = String::new();
        let read = read_bounded_line(&mut reader, &mut line, 4096)?;
        if read == 0 {
            return Err(ParseError::BadRequest("unexpected EOF in headers"));
        }
        header_bytes = header_bytes.saturating_add(read);
        if header_bytes > MAX_HTTP_HEADER_BYTES {
            return Err(ParseError::BadRequest("headers exceed limit"));
        }
        let line_trimmed = line.trim_end_matches(['\r', '\n']);
        if line_trimmed.is_empty() {
            saw_header_end = true;
            break;
        }
        let Some((name, val)) = line_trimmed.split_once(':') else {
            return Err(ParseError::BadRequest("malformed header line"));
        };
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Err(ParseError::BadRequest("empty header name"));
        }
        if matches!(key.as_str(), "host" | "origin" | "authorization") && headers.contains_key(&key)
        {
            return Err(ParseError::BadRequest("duplicate security header"));
        }
        headers.insert(key, val.trim().to_string());
    }
    if !saw_header_end {
        return Err(ParseError::BadRequest("too many headers"));
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(cl_raw) = headers.get("content-length") {
        let cl = cl_raw
            .parse::<usize>()
            .map_err(|_| ParseError::BadRequest("invalid Content-Length"))?;
        if cl > MAX_REQUEST_BODY_BYTES {
            return Err(ParseError::PayloadTooLarge);
        }
        let mut buf = vec![0u8; cl];
        reader.read_exact(&mut buf).map_err(|_| ParseError::Io)?;
        buf
    } else {
        Vec::new()
    };

    Ok(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut String,
    max_bytes: usize,
) -> Result<usize, ParseError> {
    let mut total = 0usize;
    let mut buf = Vec::new();
    loop {
        let avail = reader.fill_buf().map_err(|_| ParseError::Io)?;
        if avail.is_empty() {
            break;
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total.saturating_add(take) > max_bytes {
                return Err(ParseError::BadRequest("header line too long"));
            }
            let Some(chunk) = avail.get(..take) else {
                return Err(ParseError::Io);
            };
            buf.extend_from_slice(chunk);
            reader.consume(take);
            total = total.saturating_add(take);
            break;
        }
        let take = avail.len();
        if total.saturating_add(take) > max_bytes {
            return Err(ParseError::BadRequest("header line too long"));
        }
        buf.extend_from_slice(avail);
        reader.consume(take);
        total = total.saturating_add(take);
    }
    let s = String::from_utf8(buf).map_err(|_| ParseError::BadRequest("non-UTF8 header"))?;
    out.push_str(&s);
    Ok(total)
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, ParseError> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        if read_bounded_line(reader, &mut size_line, 128)? == 0 {
            return Err(ParseError::BadRequest("unexpected EOF in chunked body"));
        }
        let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| ParseError::BadRequest("invalid chunk size"))?;
        if chunk_len == 0 {
            let mut trailer = String::new();
            let _ = read_bounded_line(reader, &mut trailer, 128)?;
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_REQUEST_BODY_BYTES {
            return Err(ParseError::PayloadTooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        let Some(dest) = out.get_mut(start..) else {
            return Err(ParseError::Io);
        };
        reader.read_exact(dest).map_err(|_| ParseError::Io)?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|_| ParseError::Io)?;
        if crlf != *b"\r\n" {
            return Err(ParseError::BadRequest("invalid chunk terminator"));
        }
    }
    Ok(out)
}

pub(crate) fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    value: &JsonValue,
) -> std::io::Result<()> {
    let body = to_json_string(value);
    write_raw_json_response(stream, status, reason, extra_headers, body.as_bytes())
}

pub(crate) fn write_raw_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

pub(crate) fn write_empty_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn is_valid_dns_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 253
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
    {
        return false;
    }
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

#[must_use]
pub fn is_valid_host_entry(host: &str) -> bool {
    if host.is_empty()
        || host
            .bytes()
            .any(|b| !b.is_ascii_graphic() || matches!(b, b'/' | b'@' | b'?' | b'#' | b'*' | b'\\'))
    {
        return false;
    }
    if let Some(after_open) = host.strip_prefix('[') {
        let Some((ip_part, rest)) = after_open.split_once(']') else {
            return false;
        };
        if ip_part.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
    }
    if host.contains('[') || host.contains(']') {
        return false;
    }
    let (name, port) = match host.split_once(':') {
        Some((n, p)) => {
            if p.contains(':') {
                return false;
            }
            (n, Some(p))
        }
        None => (host, None),
    };
    if !port.is_none_or(is_valid_port) {
        return false;
    }
    name.parse::<Ipv4Addr>().is_ok() || is_valid_dns_name(name)
}

pub fn parse_allowed_hosts(raw: &str) -> Result<Vec<String>, ServerError> {
    let mut hosts = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !is_valid_host_entry(trimmed) {
            return Err(ServerError::InvalidAllowedHost {
                host: trimmed.to_string(),
            });
        }
        let canonical = trimmed.to_ascii_lowercase();
        if !hosts.contains(&canonical) {
            hosts.push(canonical);
        }
    }
    Ok(hosts)
}

#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    if host.is_empty()
        || host
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'@' | b'?' | b'#'))
    {
        return false;
    }
    if let Some(rest) = host.strip_prefix("[::1]") {
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
    }
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(n, p)| (n, Some(p)));
    (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost"))
        && port.is_none_or(is_valid_port)
}

#[must_use]
pub fn is_allowed_host(host: &str, allowed_hosts: &[String]) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    if allowed_hosts.is_empty() || !is_valid_host_entry(host) {
        return false;
    }
    allowed_hosts
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

#[must_use]
pub fn is_allowed_origin(origin: &str, allowed_hosts: &[String]) -> bool {
    ["http://", "https://"]
        .into_iter()
        .find_map(|pfx| {
            origin
                .get(..pfx.len())
                .filter(|s| s.eq_ignore_ascii_case(pfx))
                .and_then(|_| origin.get(pfx.len()..))
        })
        .is_some_and(|authority| is_allowed_host(authority, allowed_hosts))
}
