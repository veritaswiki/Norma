#[cfg(test)]
use std::borrow::Cow;

use crate::types::CoreError;

#[path = "compact_codec_deflate.rs"]
mod compact_codec_deflate;
#[path = "compact_codec_huff.rs"]
mod huff;
#[path = "compact_codec_json.rs"]
mod json_codec;
#[path = "compact_codec_lz77.rs"]
mod lz77;

pub use json_codec::{
    COMPACT_JSON_PREFIX, decode_compact_json, deserialize_compact_json, encode_compact_json,
};
#[cfg(test)]
use lz77::FLAG_LZ77;
pub use lz77::{compress_frame, compress_frame_high, decompress_frame};
pub use lz77::{inflate_deflate_bounded, inflate_deflate_bounded_prefix};

pub(super) fn inv(msg: impl Into<String>) -> CoreError {
    CoreError::InvalidInput(msg.into())
}

pub const COMPACT_FRAME_MAGIC: [u8; 4] = *b"NCZ1";
pub const COMPACT_FRAME_V2_MAGIC: [u8; 4] = *b"NCZ2";
pub const CAS_MANIFEST_MAGIC: [u8; 4] = *b"NCC1";
pub const PACK_REF_MAGIC: [u8; 4] = *b"NCP1";
pub const FASTCDC_MIN_CHUNK: usize = 2_048;
pub const FASTCDC_AVG_CHUNK: usize = 4_096;
pub const FASTCDC_MAX_CHUNK: usize = 16_384;
pub const MAX_DECOMPRESS_BYTES: usize = 256 * 1024 * 1024;

const PACK_REF_BYTES: usize = 4 + 32 + 4 + 4;
const MASK_S: u64 = 0x0000_D903_0353_0000;
const MASK_L: u64 = 0x0000_D900_0353_0000;

const fn build_gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state = 0x517C_C1B7_2722_0A95u64;
    let mut i = 0usize;
    while i < 256 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
}

const GEAR_TABLE: [u64; 256] = build_gear_table();

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdcChunk {
    pub offset: usize,
    pub len: usize,
    pub blake3: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CasManifest {
    pub raw_len: u64,
    pub chunks: Vec<([u8; 32], u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackRef {
    pub pack_hash: [u8; 32],
    pub offset: u32,
    pub len: u32,
}

#[inline]
pub fn write_u64_leb128(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

#[inline]
pub fn read_u64_leb128(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut idx = *pos;
    let first = *buf.get(idx)?;
    if (first & 0x80) == 0 {
        *pos = idx + 1;
        return Some(u64::from(first));
    }
    let mut res = u64::from(first & 0x7F);
    idx += 1;
    let mut shift = 7u32;
    for _ in 1..10 {
        let b = *buf.get(idx)?;
        idx += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        res |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            *pos = idx;
            return Some(res);
        }
        shift += 7;
    }
    None
}

#[inline]
pub fn write_u32_leb128(out: &mut Vec<u8>, v: u32) {
    write_u64_leb128(out, u64::from(v));
}

#[inline]
pub fn read_u32_leb128(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let idx = *pos;
    let first = *buf.get(idx)?;
    if (first & 0x80) == 0 {
        *pos = idx + 1;
        return Some(u32::from(first));
    }
    let mut p = idx;
    let v = read_u64_leb128(buf, &mut p)?;
    let u = u32::try_from(v).ok()?;
    *pos = p;
    Some(u)
}

#[inline]
pub const fn zigzag_encode_i64(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
pub const fn zigzag_decode_i64(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

pub fn is_compact_frame(data: &[u8]) -> bool {
    data.starts_with(&COMPACT_FRAME_MAGIC) || data.starts_with(&COMPACT_FRAME_V2_MAGIC)
}

pub fn is_cas_manifest(data: &[u8]) -> bool {
    data.starts_with(&CAS_MANIFEST_MAGIC)
}

pub fn is_pack_ref(data: &[u8]) -> bool {
    data.len() == PACK_REF_BYTES && data.starts_with(&PACK_REF_MAGIC)
}

pub fn is_encoded_blob(data: &[u8]) -> bool {
    is_compact_frame(data) || is_cas_manifest(data) || is_pack_ref(data)
}

pub fn encode_pack_ref(pack_hash: [u8; 32], offset: u32, len: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(PACK_REF_BYTES);
    out.extend_from_slice(&PACK_REF_MAGIC);
    out.extend_from_slice(&pack_hash);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out
}

pub fn decode_pack_ref(data: &[u8]) -> Result<Option<PackRef>, CoreError> {
    if !data.starts_with(&PACK_REF_MAGIC) {
        return Ok(None);
    }
    if data.len() != PACK_REF_BYTES {
        return Err(inv("invalid pack ref length"));
    }
    let hash_slice = data
        .get(4..36)
        .ok_or_else(|| inv("truncated pack ref hash"))?;
    let off_slice = data
        .get(36..40)
        .ok_or_else(|| inv("truncated pack ref offset"))?;
    let len_slice = data
        .get(40..44)
        .ok_or_else(|| inv("truncated pack ref len"))?;
    let pack_hash: [u8; 32] = hash_slice
        .try_into()
        .map_err(|_| inv("invalid pack ref hash"))?;
    let off_bytes: [u8; 4] = off_slice
        .try_into()
        .map_err(|_| inv("invalid pack ref offset"))?;
    let len_bytes: [u8; 4] = len_slice
        .try_into()
        .map_err(|_| inv("invalid pack ref len"))?;
    Ok(Some(PackRef {
        pack_hash,
        offset: u32::from_le_bytes(off_bytes),
        len: u32::from_le_bytes(len_bytes),
    }))
}

fn scan_gear_cut(
    data: &[u8],
    offset: usize,
    i: &mut usize,
    limit: usize,
    fp: &mut u64,
    mask: u64,
) -> Option<usize> {
    while *i < limit {
        let &b = data.get(offset + *i)?;
        let g = GEAR_TABLE.get(usize::from(b)).copied().unwrap_or(0);
        *fp = (*fp << 1).wrapping_add(g);
        *i += 1;
        if (*fp & mask) == 0 {
            return Some(*i);
        }
    }
    None
}

pub fn chunk_fastcdc(data: &[u8]) -> Vec<CdcChunk> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::with_capacity(data.len() / FASTCDC_AVG_CHUNK + 1);
    let mut offset = 0usize;
    while offset < data.len() {
        let remaining = data.len() - offset;
        let cut_len = if remaining <= FASTCDC_MIN_CHUNK {
            remaining
        } else {
            let max_len = remaining.min(FASTCDC_MAX_CHUNK);
            let normal_len = remaining.min(FASTCDC_AVG_CHUNK);
            let mut fp = 0u64;
            let mut i = FASTCDC_MIN_CHUNK;
            scan_gear_cut(data, offset, &mut i, normal_len, &mut fp, MASK_S)
                .or_else(|| scan_gear_cut(data, offset, &mut i, max_len, &mut fp, MASK_L))
                .unwrap_or(max_len)
        };
        let Some(slice) = data.get(offset..offset + cut_len) else {
            break;
        };
        chunks.push(CdcChunk {
            offset,
            len: cut_len,
            blake3: *blake3::hash(slice).as_bytes(),
        });
        offset += cut_len;
    }
    chunks
}

pub fn encode_cas_manifest(raw_len: u64, chunks: &[([u8; 32], u32)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 16 + chunks.len() * 35);
    out.extend_from_slice(&CAS_MANIFEST_MAGIC);
    write_u64_leb128(&mut out, raw_len);
    write_u64_leb128(&mut out, chunks.len() as u64);
    for (hash, chunk_len) in chunks {
        out.extend_from_slice(hash);
        write_u32_leb128(&mut out, *chunk_len);
    }
    out
}

pub fn decode_cas_manifest(data: &[u8]) -> Result<Option<CasManifest>, CoreError> {
    if !is_cas_manifest(data) {
        return Ok(None);
    }
    let mut pos = 4usize;
    let raw_len =
        read_u64_leb128(data, &mut pos).ok_or_else(|| inv("invalid cas manifest raw_len"))?;
    if raw_len > MAX_DECOMPRESS_BYTES as u64 {
        return Err(inv("cas manifest exceeds MAX_DECOMPRESS_BYTES"));
    }
    let count_u64 =
        read_u64_leb128(data, &mut pos).ok_or_else(|| inv("invalid cas manifest chunk count"))?;
    let remaining_bytes = data.len().saturating_sub(pos);
    if count_u64 > (remaining_bytes / 33) as u64 {
        return Err(inv("cas manifest chunk count exceeds payload size"));
    }
    let count = usize::try_from(count_u64).map_err(|_| inv("cas manifest chunk count overflow"))?;
    let mut chunks = Vec::with_capacity(count);
    let mut total_len = 0u64;
    for _ in 0..count {
        let end_h = pos
            .checked_add(32)
            .ok_or_else(|| inv("cas manifest offset overflow"))?;
        let hash_slice = data
            .get(pos..end_h)
            .ok_or_else(|| inv("truncated cas manifest chunk hash"))?;
        let hash: [u8; 32] = hash_slice
            .try_into()
            .map_err(|_| inv("invalid cas manifest hash length"))?;
        pos = end_h;
        let chunk_len = read_u32_leb128(data, &mut pos)
            .ok_or_else(|| inv("invalid cas manifest chunk length"))?;
        total_len = total_len
            .checked_add(u64::from(chunk_len))
            .ok_or_else(|| inv("cas manifest total length overflow"))?;
        chunks.push((hash, chunk_len));
    }
    if pos != data.len() {
        return Err(inv("trailing bytes in cas manifest"));
    }
    if total_len != raw_len {
        return Err(inv("cas manifest chunk length sum does not match raw_len"));
    }
    Ok(Some(CasManifest { raw_len, chunks }))
}

const DEFLATE_FLAG_DEFAULT: u8 = 0x00;
const DEFLATE_LITLEN_ALPHABET: usize = 286;
const DEFLATE_FIXED_LITLEN_ALPHABET: usize = 288;
const DEFLATE_DIST_ALPHABET: usize = 32;
const DEFLATE_CL_ALPHABET: usize = 19;
const DEFLATE_MAX_BITS: usize = 15;
const DEFLATE_MAX_CL_BITS: usize = 7;

const DEFLATE_CL_ORDER: [usize; DEFLATE_CL_ALPHABET] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

const DEFLATE_LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

const DEFLATE_LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const DEFLATE_DIST_BASE: [u32; DEFLATE_DIST_ALPHABET] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1_025, 1_537,
    2_049, 3_073, 4_097, 6_145, 8_193, 12_289, 16_385, 24_577, 32_769, 49_153,
];

const DEFLATE_DIST_EXTRA: [u8; DEFLATE_DIST_ALPHABET] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13, 14, 14,
];

const fn build_fixed_lit_lens() -> [u8; DEFLATE_FIXED_LITLEN_ALPHABET] {
    let mut lens = [0u8; DEFLATE_FIXED_LITLEN_ALPHABET];
    let mut i = 0usize;
    while i <= 143 {
        lens[i] = 8;
        i += 1;
    }
    while i <= 255 {
        lens[i] = 9;
        i += 1;
    }
    while i <= 279 {
        lens[i] = 7;
        i += 1;
    }
    while i < DEFLATE_FIXED_LITLEN_ALPHABET {
        lens[i] = 8;
        i += 1;
    }
    lens
}

const DEFLATE_FIXED_LIT_LENS: [u8; DEFLATE_FIXED_LITLEN_ALPHABET] = build_fixed_lit_lens();
const DEFLATE_FIXED_DIST_LENS: [u8; DEFLATE_DIST_ALPHABET] = [5u8; DEFLATE_DIST_ALPHABET];

struct LsbBitWriter {
    buf: u64,
    bits: u8,
}

impl LsbBitWriter {
    #[inline]
    fn write_bits(&mut self, out: &mut Vec<u8>, val: u32, len: u8) {
        if len == 0 {
            return;
        }
        self.buf |= u64::from(val) << self.bits;
        self.bits += len;
        if self.bits >= 32 {
            let word = self.buf as u32;
            out.extend_from_slice(&word.to_le_bytes());
            self.buf >>= 32;
            self.bits -= 32;
        }
    }

    fn align_byte(&mut self, out: &mut Vec<u8>) {
        while self.bits >= 8 {
            out.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
        if self.bits > 0 {
            out.push((self.buf & ((1u64 << self.bits) - 1)) as u8);
            self.buf = 0;
            self.bits = 0;
        }
    }

    fn finish(mut self, out: &mut Vec<u8>) {
        self.align_byte(out);
    }
}

struct LsbBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u8,
}

impl<'a> LsbBitReader<'a> {
    #[inline]
    fn refill(&mut self) {
        while self.bits <= 32 {
            let Some(chunk) = self.data.get(self.pos..self.pos + 4) else {
                break;
            };
            let Ok(arr) = <[u8; 4]>::try_from(chunk) else {
                break;
            };
            self.buf |= u64::from(u32::from_le_bytes(arr)) << self.bits;
            self.bits += 32;
            self.pos += 4;
        }
        while self.bits <= 56 {
            let Some(&b) = self.data.get(self.pos) else {
                break;
            };
            self.buf |= u64::from(b) << self.bits;
            self.bits += 8;
            self.pos += 1;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Result<u32, CoreError> {
        if n == 0 {
            return Ok(0);
        }
        if self.bits < n {
            self.refill();
            if self.bits < n {
                return Err(inv("truncated ncz2 bitstream"));
            }
        }
        let mask = (1u64 << n) - 1;
        let val = (self.buf & mask) as u32;
        self.buf >>= n;
        self.bits -= n;
        Ok(val)
    }

    fn align_byte_and_read_stored_len(&mut self, check_nlen: bool) -> Result<usize, CoreError> {
        let drop_bits = self.bits & 7;
        if drop_bits > 0 {
            let mask = (1u64 << drop_bits) - 1;
            if !check_nlen && (self.buf & mask) != 0 {
                return Err(inv("non-zero padding before stored ncz2 block"));
            }
            self.buf >>= drop_bits;
            self.bits -= drop_bits;
        }
        let lo = self.read_bits(8)? as usize;
        let hi = self.read_bits(8)? as usize;
        let len = lo | (hi << 8);
        if check_nlen {
            let nlo = self.read_bits(8)? as usize;
            let nhi = self.read_bits(8)? as usize;
            let nlen = nlo | (nhi << 8);
            if (len ^ nlen) != 0xFFFF {
                return Err(inv("invalid deflate stored block nlen"));
            }
        }
        Ok(len)
    }

    fn bytes_consumed(&self) -> usize {
        let aligned_bits = self.bits & !7;
        self.pos.saturating_sub(usize::from(aligned_bits) / 8)
    }

    fn copy_aligned_bytes(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), CoreError> {
        let mut rem = len;
        while rem > 0 && self.bits >= 8 {
            out.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
            rem -= 1;
        }
        if rem > 0 {
            let end = self
                .pos
                .checked_add(rem)
                .ok_or_else(|| inv("ncz2 stored block offset overflow"))?;
            let slice = self
                .data
                .get(self.pos..end)
                .ok_or_else(|| inv("truncated ncz2 stored block"))?;
            out.extend_from_slice(slice);
            self.pos = end;
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), CoreError> {
        if self.pos != self.data.len() || self.bits >= 8 || self.buf != 0 {
            return Err(inv("trailing data in ncz2 bitstream"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct DeflateCfg {
    window: usize,
    max_chain: usize,
    good_match: usize,
    nice_match: usize,
    max_lazy: usize,
    max_insert: usize,
    min_match3_dist: usize,
}

const FAST_DEFLATE_CFG: DeflateCfg = DeflateCfg {
    window: 32_768,
    max_chain: 6,
    good_match: 16,
    nice_match: 64,
    max_lazy: 0,
    max_insert: 6,
    min_match3_dist: 4_096,
};

const HIGH_DEFLATE_CFG: DeflateCfg = DeflateCfg {
    window: 32_768,
    max_chain: 96,
    good_match: 16,
    nice_match: 258,
    max_lazy: 64,
    max_insert: 32,
    min_match3_dist: 32_768,
};

fn decode_ncz2_dynamic_trees(
    reader: &mut LsbBitReader<'_>,
) -> Result<
    (
        huff::LsbHuffDecoder<DEFLATE_FIXED_LITLEN_ALPHABET>,
        huff::LsbHuffDecoder<DEFLATE_DIST_ALPHABET>,
    ),
    CoreError,
> {
    let num_lit = (reader.read_bits(5)? as usize) + 257;
    let num_dist = (reader.read_bits(5)? as usize) + 1;
    let num_cl = (reader.read_bits(4)? as usize) + 4;
    if num_lit > DEFLATE_LITLEN_ALPHABET
        || num_dist > DEFLATE_DIST_ALPHABET
        || num_cl > DEFLATE_CL_ALPHABET
    {
        return Err(inv("invalid ncz2 dynamic header counts"));
    }
    let mut cl_lens = [0u8; DEFLATE_CL_ALPHABET];
    for &cl_idx in DEFLATE_CL_ORDER.iter().take(num_cl) {
        huff::set(&mut cl_lens, cl_idx, reader.read_bits(3)? as u8);
    }
    let cl_dec =
        huff::LsbHuffDecoder::<DEFLATE_CL_ALPHABET>::from_lengths(&cl_lens, DEFLATE_MAX_CL_BITS)?;

    let total_lens = num_lit + num_dist;
    let mut all_lens = [0u8; DEFLATE_LITLEN_ALPHABET + DEFLATE_DIST_ALPHABET];
    let mut i = 0usize;
    while i < total_lens {
        let sym = cl_dec.decode_one(reader)?;
        if sym < 16 {
            huff::set(&mut all_lens, i, sym as u8);
            i += 1;
        } else if sym == 16 {
            if i == 0 {
                return Err(inv("invalid ncz2 code-length repeat at index 0"));
            }
            let prev_len = huff::get_or(&all_lens, i - 1, 0);
            let rep = 3 + (reader.read_bits(2)? as usize);
            if i + rep > total_lens {
                return Err(inv("ncz2 code-length repeat overflow"));
            }
            for _ in 0..rep {
                huff::set(&mut all_lens, i, prev_len);
                i += 1;
            }
        } else if sym == 17 {
            let rep = 3 + (reader.read_bits(3)? as usize);
            if i + rep > total_lens {
                return Err(inv("ncz2 zero-length repeat overflow"));
            }
            i += rep;
        } else if sym == 18 {
            let rep = 11 + (reader.read_bits(7)? as usize);
            if i + rep > total_lens {
                return Err(inv("ncz2 long zero-length repeat overflow"));
            }
            i += rep;
        } else {
            return Err(inv("invalid ncz2 code-length symbol"));
        }
    }

    let lit_slice = all_lens
        .get(..num_lit)
        .ok_or_else(|| inv("ncz2 lit length slice error"))?;
    if lit_slice.get(256).copied().unwrap_or(0) == 0 {
        return Err(inv("missing ncz2 end-of-block symbol"));
    }
    let dist_slice = all_lens
        .get(num_lit..total_lens)
        .ok_or_else(|| inv("ncz2 dist length slice error"))?;
    let lit_dec = huff::LsbHuffDecoder::<DEFLATE_FIXED_LITLEN_ALPHABET>::from_lengths(
        lit_slice,
        DEFLATE_MAX_BITS,
    )?;
    let dist_dec =
        huff::LsbHuffDecoder::<DEFLATE_DIST_ALPHABET>::from_lengths(dist_slice, DEFLATE_MAX_BITS)?;
    Ok((lit_dec, dist_dec))
}

#[cfg(test)]
#[path = "compact_codec_test.rs"]
mod tests;

#[cfg(test)]
#[path = "compact_codec_adv_test.rs"]
mod adv_tests;
