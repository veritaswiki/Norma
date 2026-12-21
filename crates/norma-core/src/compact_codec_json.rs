use std::borrow::Cow;

use crate::json::{FromJson, from_json_str};
use crate::types::CoreError;

use super::{compress_frame_high, decompress_frame, inv};

pub const COMPACT_JSON_PREFIX: &str = "NCZ1:";
const COMPACT_JSON_MIN_BYTES: usize = 96;

pub fn encode_compact_json(json: &str) -> String {
    if json.len() < COMPACT_JSON_MIN_BYTES {
        return json.to_owned();
    }
    let compressed = compress_frame_high(json.as_bytes());
    let encoded_len = COMPACT_JSON_PREFIX.len() + base64_encoded_len(compressed.len());
    if encoded_len >= json.len() {
        return json.to_owned();
    }
    let mut out = String::with_capacity(encoded_len);
    out.push_str(COMPACT_JSON_PREFIX);
    encode_base64_into(&compressed, &mut out);
    out
}

pub fn decode_compact_json(s: &str) -> Result<Cow<'_, str>, CoreError> {
    let Some(encoded) = s.strip_prefix(COMPACT_JSON_PREFIX) else {
        return Ok(Cow::Borrowed(s));
    };
    let compressed = decode_base64(encoded)?;
    let raw = decompress_frame(&compressed)?;
    let json = String::from_utf8(raw.into_owned())
        .map_err(|_| inv("compact json payload is not valid utf-8"))?;
    Ok(Cow::Owned(json))
}

pub fn deserialize_compact_json<T: FromJson>(s: &str) -> Result<T, CoreError> {
    let decoded = decode_compact_json(s)?;
    from_json_str(decoded.as_ref()).map_err(|e| inv(format!("invalid compact json payload: {e}")))
}

const fn base64_encoded_len(byte_len: usize) -> usize {
    let full = byte_len / 3;
    let tail = match byte_len % 3 {
        0 => 0,
        1 => 2,
        _ => 3,
    };
    full * 4 + tail
}

const fn encode_sextet(v: u8) -> u8 {
    match v {
        0..=25 => b'A' + v,
        26..=51 => b'a' + (v - 26),
        52..=61 => b'0' + (v - 52),
        62 => b'+',
        _ => b'/',
    }
}

const fn decode_sextet(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn encode_base64_into(input: &[u8], out: &mut String) {
    let (chunks, rem) = input.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(char::from(encode_sextet(((n >> 18) & 0x3f) as u8)));
        out.push(char::from(encode_sextet(((n >> 12) & 0x3f) as u8)));
        out.push(char::from(encode_sextet(((n >> 6) & 0x3f) as u8)));
        out.push(char::from(encode_sextet((n & 0x3f) as u8)));
    }
    match *rem {
        [b0] => {
            let n = u32::from(b0) << 16;
            out.push(char::from(encode_sextet(((n >> 18) & 0x3f) as u8)));
            out.push(char::from(encode_sextet(((n >> 12) & 0x3f) as u8)));
        }
        [b0, b1] => {
            let n = (u32::from(b0) << 16) | (u32::from(b1) << 8);
            out.push(char::from(encode_sextet(((n >> 18) & 0x3f) as u8)));
            out.push(char::from(encode_sextet(((n >> 12) & 0x3f) as u8)));
            out.push(char::from(encode_sextet(((n >> 6) & 0x3f) as u8)));
        }
        _ => {}
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, CoreError> {
    let bytes = input.as_bytes();
    let rem_len = bytes.len() % 4;
    if rem_len == 1 {
        return Err(inv("invalid compact base64 length"));
    }
    let out_len = (bytes.len() / 4) * 3 + rem_len.saturating_sub(1);
    let mut out = Vec::with_capacity(out_len);
    let (chunks, rem) = bytes.as_chunks::<4>();
    for &[c0, c1, c2, c3] in chunks {
        let v0 = decode_sextet(c0).ok_or_else(|| inv("invalid compact base64 byte"))?;
        let v1 = decode_sextet(c1).ok_or_else(|| inv("invalid compact base64 byte"))?;
        let v2 = decode_sextet(c2).ok_or_else(|| inv("invalid compact base64 byte"))?;
        let v3 = decode_sextet(c3).ok_or_else(|| inv("invalid compact base64 byte"))?;
        let n =
            (u32::from(v0) << 18) | (u32::from(v1) << 12) | (u32::from(v2) << 6) | u32::from(v3);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    match *rem {
        [] => {}
        [c0, c1] => {
            let v0 = decode_sextet(c0).ok_or_else(|| inv("invalid compact base64 byte"))?;
            let v1 = decode_sextet(c1).ok_or_else(|| inv("invalid compact base64 byte"))?;
            if (v1 & 0x0f) != 0 {
                return Err(inv("non-canonical compact base64 tail"));
            }
            let n = (u32::from(v0) << 18) | (u32::from(v1) << 12);
            out.push(((n >> 16) & 0xff) as u8);
        }
        [c0, c1, c2] => {
            let v0 = decode_sextet(c0).ok_or_else(|| inv("invalid compact base64 byte"))?;
            let v1 = decode_sextet(c1).ok_or_else(|| inv("invalid compact base64 byte"))?;
            let v2 = decode_sextet(c2).ok_or_else(|| inv("invalid compact base64 byte"))?;
            if (v2 & 0x03) != 0 {
                return Err(inv("non-canonical compact base64 tail"));
            }
            let n = (u32::from(v0) << 18) | (u32::from(v1) << 12) | (u32::from(v2) << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        _ => {
            return Err(inv("invalid compact base64 tail"));
        }
    }
    Ok(out)
}
