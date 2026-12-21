use std::fmt;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HexError {
    message: String,
}

impl HexError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for HexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HexError {}

#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    encode_into(bytes, &mut out);
    out
}

pub fn encode_into(bytes: &[u8], out: &mut String) {
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX_LOWER[(b >> 4) as usize]));
        out.push(char::from(HEX_LOWER[(b & 0x0F) as usize]));
    }
}

const fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode(s: &str) -> Result<Vec<u8>, HexError> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(HexError::new(format!("odd hex length: {}", bytes.len())));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for (idx, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = nibble(pair[0])
            .ok_or_else(|| HexError::new(format!("invalid hex byte at {}", idx * 2)))?;
        let lo = nibble(pair[1])
            .ok_or_else(|| HexError::new(format!("invalid hex byte at {}", idx * 2 + 1)))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

pub fn decode_to_array<const N: usize>(s: &str) -> Result<[u8; N], HexError> {
    let bytes = s.as_bytes();
    if bytes.len() != N * 2 {
        return Err(HexError::new(format!(
            "expected {} hex chars, got {}",
            N * 2,
            bytes.len()
        )));
    }
    let mut out = [0u8; N];
    for (idx, (dst, pair)) in out
        .iter_mut()
        .zip(bytes.as_chunks::<2>().0.iter())
        .enumerate()
    {
        let hi = nibble(pair[0])
            .ok_or_else(|| HexError::new(format!("invalid hex byte at {}", idx * 2)))?;
        let lo = nibble(pair[1])
            .ok_or_else(|| HexError::new(format!("invalid hex byte at {}", idx * 2 + 1)))?;
        *dst = (hi << 4) | lo;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip_and_errors() {
        let data = [0x00u8, 0x0f, 0xa5, 0xff, 0x42];
        let enc = encode(&data);
        assert_eq!(enc, "000fa5ff42");
        assert_eq!(decode(&enc), Ok(data.to_vec()));
        assert_eq!(decode("000FA5FF42"), Ok(data.to_vec()));
        assert_eq!(decode_to_array::<5>(&enc), Ok(data));

        let mut buf = String::from("0x");
        encode_into(&data, &mut buf);
        assert_eq!(buf, "0x000fa5ff42");

        assert!(decode("abc").is_err());
        assert!(decode("zz").is_err());
        assert!(decode_to_array::<4>(&enc).is_err());
    }
}
