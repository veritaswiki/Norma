use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const MASK_48: u64 = 0x0000_FFFF_FFFF_FFFF;
const MASK_80: u128 = (1u128 << 80) - 1;

static MONO_COUNTER: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static LAST_ULID_STATE: Cell<(u64, u128)> = const { Cell::new((0, 0)) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ulid(pub u128);

impl Ulid {
    #[must_use]
    pub const fn from_parts(timestamp_ms: u64, rand_low80: u128) -> Self {
        let ts = ((timestamp_ms & MASK_48) as u128) << 80;
        let rand = rand_low80 & MASK_80;
        Self(ts | rand)
    }

    #[must_use]
    pub const fn timestamp_ms(self) -> u64 {
        ((self.0 >> 80) as u64) & MASK_48
    }

    #[must_use]
    pub const fn random_bits(self) -> u128 {
        self.0 & MASK_80
    }

    #[must_use]
    pub fn encode(self) -> String {
        encode_u128(self.0)
    }
}

impl fmt::Display for Ulid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

fn encode_u128(value: u128) -> String {
    let mut chars = [b'0'; 26];
    let mut v = value;
    for idx in (0..26).rev() {
        let digit = (v & 0x1F) as usize;
        chars[idx] = CROCKFORD_ALPHABET[digit];
        v >>= 5;
    }
    String::from_utf8(chars.to_vec()).unwrap_or_default()
}

#[must_use]
pub fn format_ulid(timestamp_ms: u64, rand_low80: u128) -> String {
    Ulid::from_parts(timestamp_ms, rand_low80).encode()
}

#[must_use]
pub fn parse_ulid(s: &str) -> Option<Ulid> {
    let bytes = s.as_bytes();
    if bytes.len() != 26 {
        return None;
    }
    let first = decode_crockford_byte(*bytes.first()?)?;
    if first > 7 {
        return None;
    }
    let mut acc: u128 = u128::from(first);
    for &b in bytes.get(1..)? {
        let d = decode_crockford_byte(b)?;
        acc = (acc << 5) | u128::from(d);
    }
    Some(Ulid(acc))
}

const fn decode_crockford_byte(b: u8) -> Option<u8> {
    match b {
        b'0' | b'O' | b'o' => Some(0),
        b'1' | b'I' | b'i' | b'L' | b'l' => Some(1),
        b'2' => Some(2),
        b'3' => Some(3),
        b'4' => Some(4),
        b'5' => Some(5),
        b'6' => Some(6),
        b'7' => Some(7),
        b'8' => Some(8),
        b'9' => Some(9),
        b'A' | b'a' => Some(10),
        b'B' | b'b' => Some(11),
        b'C' | b'c' => Some(12),
        b'D' | b'd' => Some(13),
        b'E' | b'e' => Some(14),
        b'F' | b'f' => Some(15),
        b'G' | b'g' => Some(16),
        b'H' | b'h' => Some(17),
        b'J' | b'j' => Some(18),
        b'K' | b'k' => Some(19),
        b'M' | b'm' => Some(20),
        b'N' | b'n' => Some(21),
        b'P' | b'p' => Some(22),
        b'Q' | b'q' => Some(23),
        b'R' | b'r' => Some(24),
        b'S' | b's' => Some(25),
        b'T' | b't' => Some(26),
        b'V' | b'v' => Some(27),
        b'W' | b'w' => Some(28),
        b'X' | b'x' => Some(29),
        b'Y' | b'y' => Some(30),
        b'Z' | b'z' => Some(31),
        _ => None,
    }
}

fn fresh_rand80(ts_ms: u64) -> u128 {
    let seq = MONO_COUNTER.fetch_add(1, Ordering::Relaxed);
    let r1 = RandomState::new().build_hasher().finish();
    let r2 = RandomState::new().build_hasher().finish();
    let stack_addr = (&seq as *const u64) as usize as u64;
    let mut h = blake3::Hasher::new();
    h.update(b"norma:ulid:v1\0");
    h.update(&ts_ms.to_le_bytes());
    h.update(&seq.to_le_bytes());
    h.update(&r1.to_le_bytes());
    h.update(&r2.to_le_bytes());
    h.update(&stack_addr.to_le_bytes());
    let digest = h.finalize();
    let bytes = digest.as_bytes();
    let mut lo_arr = [0u8; 16];
    if let Some(src) = bytes.get(..10)
        && let Some(dst) = lo_arr.get_mut(..10)
    {
        dst.copy_from_slice(src);
    }
    u128::from_le_bytes(lo_arr) & MASK_80
}

#[must_use]
pub fn mint_ulid() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u64, |d| {
            u64::try_from(d.as_millis()).unwrap_or(MASK_48) & MASK_48
        });
    let (ts, rand) = LAST_ULID_STATE.with(|cell| {
        let (mut last_ts, mut last_rand) = cell.get();
        if now_ms > last_ts {
            last_ts = now_ms;
            last_rand = fresh_rand80(now_ms);
        } else if last_rand < MASK_80 {
            last_rand += 1;
        } else {
            last_ts = last_ts.saturating_add(1) & MASK_48;
            last_rand = fresh_rand80(last_ts);
        }
        cell.set((last_ts, last_rand));
        (last_ts, last_rand)
    });
    format_ulid(ts, rand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_format_and_parse_roundtrip() {
        let ts = 1_734_000_123_456u64;
        let rand = 0x1234_5678_9ABC_DEF0_1357u128;
        let encoded = format_ulid(ts, rand);
        assert_eq!(encoded.len(), 26);
        let parsed = parse_ulid(&encoded).expect("valid ulid");
        assert_eq!(parsed.timestamp_ms(), ts);
        assert_eq!(parsed.random_bits(), rand);
        assert_eq!(parsed.to_string(), encoded);

        let lower = encoded.to_ascii_lowercase();
        assert_eq!(parse_ulid(&lower), Some(parsed));
    }

    #[test]
    fn ulid_rejects_invalid_inputs() {
        assert!(parse_ulid("").is_none());
        assert!(parse_ulid("01ARZ3NDEKTSV4RRFFQ69G5FA").is_none());
        assert!(parse_ulid("81ARZ3NDEKTSV4RRFFQ69G5FAV").is_none());
        assert!(parse_ulid("01ARZ3NDEKTSV4RRFFQ69G5FAU").is_none());
    }

    #[test]
    fn mint_ulid_is_strictly_monotonic() {
        let mut prev = mint_ulid();
        for _ in 0..256 {
            let next = mint_ulid();
            assert_eq!(next.len(), 26);
            assert!(next > prev, "expected {next} > {prev}");
            let parsed_prev = parse_ulid(&prev).expect("valid prev");
            let parsed_next = parse_ulid(&next).expect("valid next");
            assert!(parsed_next > parsed_prev);
            prev = next;
        }
    }
}
