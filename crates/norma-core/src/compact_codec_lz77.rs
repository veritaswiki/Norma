use std::borrow::Cow;
use std::cell::RefCell;

use crate::types::CoreError;

use super::compact_codec_deflate::compress_ncz2;
use super::huff::{LsbHuffDecoder, huff_compress, huff_decompress};
use super::{
    COMPACT_FRAME_MAGIC, COMPACT_FRAME_V2_MAGIC, DEFLATE_DIST_ALPHABET, DEFLATE_DIST_BASE,
    DEFLATE_DIST_EXTRA, DEFLATE_FIXED_DIST_LENS, DEFLATE_FIXED_LIT_LENS,
    DEFLATE_FIXED_LITLEN_ALPHABET, DEFLATE_FLAG_DEFAULT, DEFLATE_LEN_BASE, DEFLATE_LEN_EXTRA,
    DEFLATE_LITLEN_ALPHABET, DEFLATE_MAX_BITS, FAST_DEFLATE_CFG, HIGH_DEFLATE_CFG, LsbBitReader,
    MAX_DECOMPRESS_BYTES, decode_ncz2_dynamic_trees, inv, read_u64_leb128, write_u64_leb128,
};

const FLAG_RAW: u8 = 0x00;
pub(super) const FLAG_LZ77: u8 = 0x01;
const FLAG_LZ77_HUFF: u8 = 0x02;
const FLAG_HUFF_ONLY: u8 = 0x03;

const FAST_WINDOW_SIZE: usize = 65_536;
const FAST_HASH_ENTRIES: usize = 2_048;
const FAST_HASH_SLOTS: usize = 2;
const FAST_HASH_SHIFT: u32 = 21;

const MIN_MATCH: usize = 4;
const SHORT_DIST_LIMIT: usize = 7 * 256;
const LAZY_GOOD_ENOUGH: usize = 64;
const MAX_LAZY_STEPS: usize = 4;
const NCZ2_MIN_BYTES: usize = 64;
const NCZ2_COMPARE_NCZ1_MAX: usize = 512;

#[derive(Clone, Copy)]
struct Lz77Cfg {
    window: usize,
    slots: usize,
    shift: u32,
    lazy: bool,
}

const FAST_CFG: Lz77Cfg = Lz77Cfg {
    window: FAST_WINDOW_SIZE,
    slots: FAST_HASH_SLOTS,
    shift: FAST_HASH_SHIFT,
    lazy: false,
};

fn hash4(raw: &[u8], pos: usize, shift: u32) -> Option<usize> {
    let s = raw.get(pos..pos.checked_add(4)?)?;
    let v = u32::from_le_bytes([*s.first()?, *s.get(1)?, *s.get(2)?, *s.get(3)?]);
    Some((v.wrapping_mul(0x1E35_A7BD) >> shift) as usize)
}

fn match_len_at(raw: &[u8], cand: usize, pos: usize) -> usize {
    let (Some(a), Some(b)) = (raw.get(cand..), raw.get(pos..)) else {
        return 0;
    };
    let max_len = b.len();
    let mut m = 0usize;
    while m + 8 <= max_len {
        let (Some(sa), Some(sb)) = (a.get(m..m + 8), b.get(m..m + 8)) else {
            break;
        };
        let (Ok(aa), Ok(bb)) = (<[u8; 8]>::try_from(sa), <[u8; 8]>::try_from(sb)) else {
            break;
        };
        let diff = u64::from_le_bytes(aa) ^ u64::from_le_bytes(bb);
        if diff != 0 {
            return m + ((diff.trailing_zeros() as usize) >> 3);
        }
        m += 8;
    }
    while m < max_len {
        let (Some(&ba), Some(&bb)) = (a.get(m), b.get(m)) else {
            break;
        };
        if ba != bb {
            break;
        }
        m += 1;
    }
    m
}

fn emit_literals(out: &mut Vec<u8>, lits: &[u8]) {
    let len = lits.len();
    if len == 0 {
        return;
    }
    if len <= 127 {
        out.push((len - 1) as u8);
    } else {
        out.push(0x7F);
        write_u64_leb128(out, (len - 128) as u64);
    }
    out.extend_from_slice(lits);
}

fn emit_match(out: &mut Vec<u8>, match_len: usize, dist: usize) {
    let len_base = match_len - MIN_MATCH;
    let len_code = if len_base < 15 { len_base as u8 } else { 15 };
    let dist_m1 = dist - 1;
    let dist_hi = if dist_m1 < SHORT_DIST_LIMIT {
        (dist_m1 >> 8) as u8
    } else {
        7
    };
    out.push(0x80 | (dist_hi << 4) | len_code);
    if len_code == 15 {
        write_u64_leb128(out, (len_base - 15) as u64);
    }
    if dist_hi < 7 {
        out.push((dist_m1 & 0xFF) as u8);
    } else {
        write_u64_leb128(out, dist_m1 as u64);
    }
}

struct Lz77Scratch {
    epoch: u32,
    slots: Vec<(u32, u32)>,
}

impl Lz77Scratch {
    fn new(entries: usize, width: usize) -> Self {
        Self {
            epoch: 0,
            slots: vec![(0, 0); entries * width],
        }
    }

    fn next_epoch(&mut self) -> u32 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.slots.fill((0, 0));
            self.epoch = 1;
        }
        self.epoch
    }
}

thread_local! {
    static FAST_SCRATCH: RefCell<Lz77Scratch> =
        RefCell::new(Lz77Scratch::new(FAST_HASH_ENTRIES, FAST_HASH_SLOTS));
}

fn insert_hash(table: &mut [(u32, u32)], epoch: u32, raw: &[u8], pos: usize, cfg: Lz77Cfg) {
    let (Some(h), Ok(p32)) = (hash4(raw, pos, cfg.shift), u32::try_from(pos)) else {
        return;
    };
    let base = h * cfg.slots;
    let Some(bucket) = table.get_mut(base..base + cfg.slots) else {
        return;
    };
    if bucket.first().is_some_and(|s0| s0.0 == epoch) && cfg.slots > 1 {
        bucket.copy_within(0..cfg.slots - 1, 1);
    }
    if let Some(s0) = bucket.first_mut() {
        *s0 = (epoch, p32);
    }
}

fn find_best(
    raw: &[u8],
    table: &[(u32, u32)],
    epoch: u32,
    h: usize,
    pos: usize,
    cfg: Lz77Cfg,
) -> (usize, usize) {
    let base = h * cfg.slots;
    let Some(bucket) = table.get(base..base + cfg.slots) else {
        return (0, 0);
    };
    let mut best_len = 0usize;
    let mut best_dist = 0usize;
    for &(cand_epoch, cand_u32) in bucket {
        if cand_epoch != epoch {
            break;
        }
        let cand = cand_u32 as usize;
        if cand >= pos {
            continue;
        }
        let dist = pos - cand;
        if dist > cfg.window {
            break;
        }
        if best_len >= MIN_MATCH && raw.get(cand + best_len - 1) != raw.get(pos + best_len - 1) {
            continue;
        }
        if raw.get(cand..cand + MIN_MATCH) != raw.get(pos..pos + MIN_MATCH) {
            continue;
        }
        let mlen = match_len_at(raw, cand, pos);
        if mlen > best_len || (mlen == best_len && mlen >= MIN_MATCH && dist < best_dist) {
            best_len = mlen;
            best_dist = dist;
            if best_len >= LAZY_GOOD_ENOUGH {
                break;
            }
        }
    }
    (best_len, best_dist)
}

fn lz77_compress_with(raw: &[u8], table: &mut [(u32, u32)], epoch: u32, cfg: Lz77Cfg) -> Vec<u8> {
    let n = raw.len();
    let mut out = Vec::with_capacity(n / 2 + 16);
    if n < MIN_MATCH {
        emit_literals(&mut out, raw);
        return out;
    }
    let mut pos = 0usize;
    let mut lit_start = 0usize;
    let limit = n.saturating_sub(MIN_MATCH);

    while pos <= limit {
        let Some(h) = hash4(raw, pos, cfg.shift) else {
            break;
        };
        let (mut best_len, mut best_dist) = find_best(raw, table, epoch, h, pos, cfg);
        insert_hash(table, epoch, raw, pos, cfg);

        if best_len >= MIN_MATCH {
            if cfg.lazy {
                let mut lazy_steps = 0usize;
                while best_len < LAZY_GOOD_ENOUGH && pos < limit && lazy_steps < MAX_LAZY_STEPS {
                    let next_pos = pos + 1;
                    let Some(nh) = hash4(raw, next_pos, cfg.shift) else {
                        break;
                    };
                    let (nlen, ndist) = find_best(raw, table, epoch, nh, next_pos, cfg);
                    if nlen >= best_len + 2 {
                        insert_hash(table, epoch, raw, next_pos, cfg);
                        pos = next_pos;
                        best_len = nlen;
                        best_dist = ndist;
                        lazy_steps += 1;
                    } else {
                        break;
                    }
                }
            }
            if let Some(lits) = raw.get(lit_start..pos) {
                emit_literals(&mut out, lits);
            }
            emit_match(&mut out, best_len, best_dist);
            let skip_end = pos.saturating_add(best_len);
            let insert_cap = pos.saturating_add(best_len.min(4)).min(limit + 1);
            for k in (pos + 1)..insert_cap {
                insert_hash(table, epoch, raw, k, cfg);
            }
            if best_len > 4 && skip_end > 1 && skip_end - 1 <= limit {
                insert_hash(table, epoch, raw, skip_end - 1, cfg);
            }
            pos = skip_end;
            lit_start = pos;
        } else {
            pos += 1;
        }
    }

    if let Some(tail) = raw.get(lit_start..n) {
        emit_literals(&mut out, tail);
    }
    out
}

fn lz77_compress_fast(raw: &[u8]) -> Vec<u8> {
    FAST_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            let epoch = scratch.next_epoch();
            lz77_compress_with(raw, &mut scratch.slots, epoch, FAST_CFG)
        } else {
            let mut fallback = vec![(0u32, 0u32); FAST_HASH_ENTRIES * FAST_HASH_SLOTS];
            lz77_compress_with(raw, &mut fallback, 1, FAST_CFG)
        }
    })
}

fn read_checked_extra(
    payload: &[u8],
    pos: &mut usize,
    base: usize,
    label: &str,
) -> Result<usize, CoreError> {
    let extra =
        read_u64_leb128(payload, pos).ok_or_else(|| inv(format!("invalid lz77 {label}")))?;
    let extra_usize = usize::try_from(extra).map_err(|_| inv(format!("lz77 {label} overflow")))?;
    base.checked_add(extra_usize)
        .ok_or_else(|| inv(format!("lz77 {label} overflow")))
}

fn leb128_len(mut v: u64) -> usize {
    let mut n = 1usize;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

fn pack_frame(flag: u8, raw_len: usize, inner_len: Option<usize>, payload: &[u8]) -> Vec<u8> {
    let extra = inner_len.map_or(0, |n| leb128_len(n as u64));
    let mut out = Vec::with_capacity(5 + leb128_len(raw_len as u64) + extra + payload.len());
    out.extend_from_slice(&COMPACT_FRAME_MAGIC);
    out.push(flag);
    write_u64_leb128(&mut out, raw_len as u64);
    if let Some(n) = inner_len {
        write_u64_leb128(&mut out, n as u64);
    }
    out.extend_from_slice(payload);
    out
}

fn select_frame(raw: &[u8], lz: Option<Vec<u8>>, huff_min: usize, try_huff_only: bool) -> Vec<u8> {
    let mut best_flag = FLAG_RAW;
    let mut best_size = raw.len();
    let mut best_inner: Option<usize> = None;
    let mut best_buf: Cow<'_, [u8]> = Cow::Borrowed(raw);

    if let Some(ref lz_bytes) = lz {
        if lz_bytes.len() < best_size {
            best_flag = FLAG_LZ77;
            best_size = lz_bytes.len();
            best_inner = None;
            best_buf = Cow::Borrowed(lz_bytes.as_slice());
        }
        if lz_bytes.len() >= huff_min
            && let Some(huff_lz) = huff_compress(lz_bytes)
        {
            let total = leb128_len(lz_bytes.len() as u64).saturating_add(huff_lz.len());
            if total < best_size {
                best_flag = FLAG_LZ77_HUFF;
                best_size = total;
                best_inner = Some(lz_bytes.len());
                best_buf = Cow::Owned(huff_lz);
            }
        }
    }

    if try_huff_only
        && raw.len() >= 64
        && best_size.saturating_mul(2) > raw.len()
        && let Some(huff_raw) = huff_compress(raw)
        && huff_raw.len() < best_size
    {
        best_flag = FLAG_HUFF_ONLY;
        best_inner = None;
        best_buf = Cow::Owned(huff_raw);
    }

    pack_frame(best_flag, raw.len(), best_inner, best_buf.as_ref())
}

pub fn compress_frame(raw: &[u8]) -> Vec<u8> {
    if raw.len() < NCZ2_MIN_BYTES {
        let lz = (raw.len() >= MIN_MATCH).then(|| lz77_compress_fast(raw));
        return select_frame(raw, lz, usize::MAX, false);
    }
    let raw_frame_len = 5 + leb128_len(raw.len() as u64) + raw.len();
    let ncz2 = compress_ncz2(raw, FAST_DEFLATE_CFG).filter(|b| b.len() < raw_frame_len);
    if raw.len() <= NCZ2_COMPARE_NCZ1_MAX {
        let lz = Some(lz77_compress_fast(raw));
        let ncz1 = select_frame(raw, lz, usize::MAX, false);
        return match ncz2 {
            Some(v2) if v2.len() < ncz1.len() => v2,
            _ => ncz1,
        };
    }
    ncz2.unwrap_or_else(|| pack_frame(FLAG_RAW, raw.len(), None, raw))
}

pub fn compress_frame_high(raw: &[u8]) -> Vec<u8> {
    if raw.len() < NCZ2_MIN_BYTES {
        let lz = (raw.len() >= MIN_MATCH).then(|| lz77_compress_fast(raw));
        return select_frame(raw, lz, 64, true);
    }
    let raw_frame_len = 5 + leb128_len(raw.len() as u64) + raw.len();
    let ncz2 = compress_ncz2(raw, HIGH_DEFLATE_CFG).filter(|b| b.len() < raw_frame_len);
    if raw.len() <= NCZ2_COMPARE_NCZ1_MAX {
        let lz = Some(lz77_compress_fast(raw));
        let ncz1 = select_frame(raw, lz, 64, true);
        return match ncz2 {
            Some(v2) if v2.len() < ncz1.len() => v2,
            _ => ncz1,
        };
    }
    ncz2.unwrap_or_else(|| pack_frame(FLAG_RAW, raw.len(), None, raw))
}

fn decode_lz77_payload(payload: &[u8], raw_len: usize) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::with_capacity(raw_len.min(1024 * 1024));
    let mut p = 0usize;
    while p < payload.len() {
        let tag = *payload.get(p).ok_or_else(|| inv("truncated lz77 token"))?;
        p += 1;
        if (tag & 0x80) == 0 {
            let lit_len = if tag < 0x7F {
                usize::from(tag) + 1
            } else {
                read_checked_extra(payload, &mut p, 128, "literal length")?
            };
            let end_p = p
                .checked_add(lit_len)
                .ok_or_else(|| inv("lz77 literal offset overflow"))?;
            let slice = payload
                .get(p..end_p)
                .ok_or_else(|| inv("truncated lz77 literals"))?;
            if out.len().saturating_add(lit_len) > raw_len {
                return Err(inv("lz77 literals exceed declared raw_len"));
            }
            out.extend_from_slice(slice);
            p = end_p;
        } else {
            let len_code = tag & 0x0F;
            let match_len = if len_code < 15 {
                usize::from(len_code) + MIN_MATCH
            } else {
                read_checked_extra(payload, &mut p, 19, "match length")?
            };
            let dist_hi = (tag >> 4) & 0x07;
            let dist = if dist_hi < 7 {
                let dist_lo = *payload
                    .get(p)
                    .ok_or_else(|| inv("truncated lz77 short distance"))?;
                p += 1;
                (((usize::from(dist_hi)) << 8) | usize::from(dist_lo)) + 1
            } else {
                read_checked_extra(payload, &mut p, 1, "long distance")?
            };
            if dist == 0 || dist > out.len() {
                return Err(inv("lz77 back-reference distance out of bounds"));
            }
            if out.len().saturating_add(match_len) > raw_len {
                return Err(inv("lz77 match exceeds declared raw_len"));
            }
            let start = out.len() - dist;
            if dist >= match_len {
                out.extend_from_within(start..start + match_len);
            } else if dist == 1 {
                let b = *out
                    .get(start)
                    .ok_or_else(|| inv("lz77 back-reference read error"))?;
                out.resize(out.len() + match_len, b);
            } else {
                let mut copied = 0usize;
                while copied < match_len {
                    let avail = dist + copied;
                    let step = (match_len - copied).min(avail);
                    out.extend_from_within(start..start + step);
                    copied += step;
                }
            }
        }
    }
    if out.len() != raw_len {
        return Err(inv("lz77 decoded length does not match raw_len"));
    }
    Ok(out)
}

pub fn decompress_frame(data: &[u8]) -> Result<Cow<'_, [u8]>, CoreError> {
    if data.starts_with(&COMPACT_FRAME_V2_MAGIC) {
        return Ok(Cow::Owned(decompress_ncz2(data)?));
    }
    if !data.starts_with(&COMPACT_FRAME_MAGIC) {
        return Ok(Cow::Borrowed(data));
    }
    let flags = *data
        .get(4)
        .ok_or_else(|| inv("truncated compact frame header"))?;
    let mut pos = 5usize;
    let raw_len_u64 =
        read_u64_leb128(data, &mut pos).ok_or_else(|| inv("invalid compact frame raw_len"))?;
    if raw_len_u64 > MAX_DECOMPRESS_BYTES as u64 {
        return Err(inv("compact frame exceeds MAX_DECOMPRESS_BYTES"));
    }
    let raw_len =
        usize::try_from(raw_len_u64).map_err(|_| inv("compact frame raw_len overflow"))?;
    let payload = data
        .get(pos..)
        .ok_or_else(|| inv("truncated compact frame payload"))?;

    match flags {
        FLAG_RAW => {
            if payload.len() != raw_len {
                return Err(inv("raw compact frame length mismatch"));
            }
            Ok(Cow::Borrowed(payload))
        }
        FLAG_LZ77 => Ok(Cow::Owned(decode_lz77_payload(payload, raw_len)?)),
        FLAG_LZ77_HUFF => {
            let mut inner_pos = 0usize;
            let lz_len_u64 = read_u64_leb128(payload, &mut inner_pos)
                .ok_or_else(|| inv("invalid huffman lz77_len"))?;
            if lz_len_u64 > MAX_DECOMPRESS_BYTES as u64 {
                return Err(inv("huffman lz77_len exceeds MAX_DECOMPRESS_BYTES"));
            }
            let lz_len =
                usize::try_from(lz_len_u64).map_err(|_| inv("huffman lz77_len overflow"))?;
            let huff_payload = payload
                .get(inner_pos..)
                .ok_or_else(|| inv("truncated huffman payload"))?;
            let lz_bytes = huff_decompress(huff_payload, lz_len)?;
            Ok(Cow::Owned(decode_lz77_payload(&lz_bytes, raw_len)?))
        }
        FLAG_HUFF_ONLY => Ok(Cow::Owned(huff_decompress(payload, raw_len)?)),
        _ => Err(inv("unknown compact frame flags")),
    }
}

fn decode_ncz2_huff_block(
    reader: &mut LsbBitReader<'_>,
    lit_dec: &LsbHuffDecoder<DEFLATE_FIXED_LITLEN_ALPHABET>,
    dist_dec: &LsbHuffDecoder<DEFLATE_DIST_ALPHABET>,
    out: &mut Vec<u8>,
    max_out: usize,
) -> Result<(), CoreError> {
    loop {
        let sym = lit_dec.decode_one(reader)?;
        if sym < 256 {
            if out.len() >= max_out {
                return Err(inv("deflate literal exceeds max_out"));
            }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else if usize::from(sym) < DEFLATE_LITLEN_ALPHABET {
            let lidx = usize::from(sym) - 257;
            let lbase = usize::from(
                DEFLATE_LEN_BASE
                    .get(lidx)
                    .copied()
                    .ok_or_else(|| inv("invalid deflate length symbol"))?,
            );
            let lextra_bits = DEFLATE_LEN_EXTRA.get(lidx).copied().unwrap_or(0);
            let match_len = lbase + (reader.read_bits(lextra_bits)? as usize);

            let dsym = usize::from(dist_dec.decode_one(reader)?);
            let dbase = DEFLATE_DIST_BASE
                .get(dsym)
                .copied()
                .ok_or_else(|| inv("invalid deflate distance symbol"))?
                as usize;
            let dextra_bits = DEFLATE_DIST_EXTRA.get(dsym).copied().unwrap_or(0);
            let dist = dbase + (reader.read_bits(dextra_bits)? as usize);

            if dist == 0 || dist > out.len() {
                return Err(inv("deflate distance out of bounds"));
            }
            if out.len().saturating_add(match_len) > max_out {
                return Err(inv("deflate match exceeds max_out"));
            }
            let start = out.len() - dist;
            if dist >= match_len {
                out.extend_from_within(start..start + match_len);
            } else if dist == 1 {
                let b = *out
                    .get(start)
                    .ok_or_else(|| inv("deflate back-reference read error"))?;
                out.resize(out.len() + match_len, b);
            } else {
                let mut copied = 0usize;
                while copied < match_len {
                    let avail = dist + copied;
                    let step = (match_len - copied).min(avail);
                    out.extend_from_within(start..start + step);
                    copied += step;
                }
            }
        } else {
            return Err(inv("invalid deflate literal/length symbol"));
        }
    }
}

fn inflate_deflate_impl(
    src: &[u8],
    max_out: usize,
    rfc1951_stored_nlen: bool,
    require_exact_eof: bool,
    allow_trailing: bool,
    initial_cap: usize,
) -> Result<(Vec<u8>, usize), CoreError> {
    let mut out = Vec::with_capacity(initial_cap.min(1024 * 1024));
    let mut reader = LsbBitReader {
        data: src,
        pos: 0,
        buf: 0,
        bits: 0,
    };

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                let len = reader.align_byte_and_read_stored_len(rfc1951_stored_nlen)?;
                if out.len().saturating_add(len) > max_out {
                    return Err(inv("deflate stored block exceeds max_out"));
                }
                reader.copy_aligned_bytes(len, &mut out)?;
            }
            1 => {
                let lit_dec = LsbHuffDecoder::<DEFLATE_FIXED_LITLEN_ALPHABET>::from_lengths(
                    &DEFLATE_FIXED_LIT_LENS,
                    DEFLATE_MAX_BITS,
                )?;
                let dist_dec = LsbHuffDecoder::<DEFLATE_DIST_ALPHABET>::from_lengths(
                    &DEFLATE_FIXED_DIST_LENS,
                    DEFLATE_MAX_BITS,
                )?;
                decode_ncz2_huff_block(&mut reader, &lit_dec, &dist_dec, &mut out, max_out)?;
            }
            2 => {
                let (lit_dec, dist_dec) = decode_ncz2_dynamic_trees(&mut reader)?;
                decode_ncz2_huff_block(&mut reader, &lit_dec, &dist_dec, &mut out, max_out)?;
            }
            _ => return Err(inv("reserved deflate block type")),
        }
        if bfinal == 1 {
            break;
        }
    }

    let consumed = reader.bytes_consumed();
    if require_exact_eof {
        reader.finish()?;
    } else if !allow_trailing && consumed != src.len() {
        return Err(inv("trailing data in deflate stream"));
    }
    Ok((out, consumed))
}

pub fn inflate_deflate_bounded(src: &[u8], max_out: usize) -> Result<Vec<u8>, CoreError> {
    inflate_deflate_impl(src, max_out, true, false, false, 4096).map(|(out, _)| out)
}

pub fn inflate_deflate_bounded_prefix(
    src: &[u8],
    max_out: usize,
) -> Result<(Vec<u8>, usize), CoreError> {
    inflate_deflate_impl(src, max_out, true, false, true, 4096)
}

fn decompress_ncz2(data: &[u8]) -> Result<Vec<u8>, CoreError> {
    let flags = *data
        .get(4)
        .ok_or_else(|| inv("truncated ncz2 frame header"))?;
    if flags != DEFLATE_FLAG_DEFAULT {
        return Err(inv("unknown ncz2 frame flags"));
    }
    let mut pos = 5usize;
    let raw_len_u64 =
        read_u64_leb128(data, &mut pos).ok_or_else(|| inv("invalid ncz2 frame raw_len"))?;
    if raw_len_u64 > MAX_DECOMPRESS_BYTES as u64 {
        return Err(inv("ncz2 frame exceeds MAX_DECOMPRESS_BYTES"));
    }
    let raw_len = usize::try_from(raw_len_u64).map_err(|_| inv("ncz2 frame raw_len overflow"))?;
    let payload = data
        .get(pos..)
        .ok_or_else(|| inv("truncated ncz2 frame payload"))?;
    let (out, _) = inflate_deflate_impl(payload, raw_len, false, true, false, raw_len)?;
    if out.len() != raw_len {
        return Err(inv("ncz2 decoded length does not match raw_len"));
    }
    Ok(out)
}
