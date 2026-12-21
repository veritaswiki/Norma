use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use norma_core::json::{JsonValue, parse_json_slice};

use crate::error::StoreError;
use crate::importers::agents::{Res, jopt};

pub(super) const MAX_HTTP_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
pub(super) const WIKI_ACCEPT: &str = "text/markdown, application/json;q=0.9, */*;q=0.8";

pub(super) fn extract_wiki_page_markdown(ct: &str, body: &[u8]) -> Option<String> {
    let raw = std::str::from_utf8(body).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let ct_lc = ct.to_ascii_lowercase();
    let is_json = ct_lc.contains("application/json") || ct_lc.contains("+json");
    if is_json || raw.starts_with('{') {
        if let Ok(val) = parse_json_slice(body) {
            return jopt(&val, "markdown|content");
        }
        if is_json {
            return None;
        }
    }
    Some(raw.into())
}

pub(super) fn url_encode_query_val(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn loopback_http_get_json(base: &str, path: &str, timeout: Duration) -> Res<JsonValue> {
    let (_, body) = loopback_http_get_raw(base, path, "application/json", timeout)?;
    Ok(parse_json_slice(&body)?)
}

fn has_ctl_cr_lf(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
}

pub(super) fn loopback_http_get_raw(
    base: &str,
    path_q: &str,
    accept: &str,
    timeout: Duration,
) -> Res<(String, Vec<u8>)> {
    let bad = |msg: &str| StoreError::InvalidInput(msg.into());
    if has_ctl_cr_lf(path_q) || has_ctl_cr_lf(accept) {
        return Err(bad("invalid control character in HTTP request header"));
    }
    let stripped = base
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| bad("loopback HTTP URL must start with http://"))?;
    let hp = stripped.split(['/', '?', '#']).next().unwrap_or(stripped);
    if hp.is_empty() || has_ctl_cr_lf(hp) || hp.contains('@') {
        return Err(bad("invalid loopback HTTP host"));
    }
    let addr = hp
        .to_socket_addrs()
        .map_err(|e| StoreError::InvalidInput(format!("invalid loopback addr '{hp}': {e}")))?
        .find(|a| a.ip().is_loopback())
        .ok_or_else(|| {
            let msg =
                format!("refusing non-loopback HTTP target '{hp}' (strict loopback-only guard)");
            StoreError::InvalidInput(msg)
        })?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let req = format!(
        "GET {path_q} HTTP/1.1\r\nHost: {hp}\r\nAccept: {accept}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut buf = Vec::with_capacity(8192);
    let read_limit = u64::try_from(MAX_HTTP_RESPONSE_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    stream.take(read_limit).read_to_end(&mut buf)?;
    if buf.len() > MAX_HTTP_RESPONSE_BYTES {
        return Err(StoreError::PayloadTooLarge {
            bytes: buf.len(),
            max_bytes: MAX_HTTP_RESPONSE_BYTES,
        });
    }
    let he = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| bad("malformed HTTP response"))?;
    let hdr_bytes = buf
        .get(..he)
        .ok_or_else(|| bad("malformed HTTP response"))?;
    let hdrs = std::str::from_utf8(hdr_bytes).map_err(|_| bad("non-UTF8 HTTP response headers"))?;
    let status = hdrs
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(StoreError::InvalidInput(format!(
            "HTTP GET {path_q} returned status {status}"
        )));
    }
    let (mut chunked, mut ct) = (false, String::new());
    for (k, v) in hdrs.lines().filter_map(|l| l.split_once(':')) {
        if k.trim().eq_ignore_ascii_case("transfer-encoding")
            && v.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        } else if k.trim().eq_ignore_ascii_case("content-type") && ct.is_empty() {
            ct = v.trim().to_ascii_lowercase();
        }
    }
    let body_start = he
        .checked_add(4)
        .ok_or_else(|| bad("malformed HTTP response"))?;
    let raw = buf
        .get(body_start..)
        .ok_or_else(|| bad("malformed HTTP response"))?;
    Ok((
        ct,
        if chunked {
            decode_chunked_body(raw)?
        } else {
            raw.to_vec()
        },
    ))
}

pub(super) fn decode_chunked_body(raw: &[u8]) -> Res<Vec<u8>> {
    let bad = |msg: &str| StoreError::InvalidInput(msg.into());
    let (mut out, mut pos) = (Vec::with_capacity(raw.len()), 0_usize);
    loop {
        let rest = raw
            .get(pos..)
            .ok_or_else(|| bad("truncated HTTP chunked body"))?;
        let crlf = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| bad("missing HTTP chunk size CRLF"))?;
        let size_bytes = rest
            .get(..crlf)
            .ok_or_else(|| bad("invalid HTTP chunk size"))?;
        let size_str =
            std::str::from_utf8(size_bytes).map_err(|_| bad("non-UTF8 HTTP chunk size"))?;
        let hex = size_str.split(';').next().unwrap_or("").trim();
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("invalid HTTP chunk size"));
        }
        let sz = usize::from_str_radix(hex, 16).map_err(|_| bad("invalid HTTP chunk size"))?;
        pos = pos
            .checked_add(crlf)
            .and_then(|p| p.checked_add(2))
            .ok_or_else(|| bad("HTTP chunk offset overflow"))?;
        if sz == 0 {
            return Ok(out);
        }
        let end = pos
            .checked_add(sz)
            .ok_or_else(|| bad("HTTP chunk size overflow"))?;
        let chunk = raw
            .get(pos..end)
            .ok_or_else(|| bad("truncated HTTP chunk body"))?;
        let next = end
            .checked_add(2)
            .ok_or_else(|| bad("HTTP chunk offset overflow"))?;
        if raw.get(end..next) != Some(b"\r\n") {
            return Err(bad("missing trailing CRLF after HTTP chunk"));
        }
        out.extend_from_slice(chunk);
        pos = next;
    }
}
