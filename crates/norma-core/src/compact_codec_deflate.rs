use std::cell::RefCell;

use super::huff::{build_lsb_canonical_codes, compute_limited_code_lengths, get_or, inc, set};
use super::{
    COMPACT_FRAME_V2_MAGIC, DEFLATE_CL_ALPHABET, DEFLATE_CL_ORDER, DEFLATE_DIST_ALPHABET,
    DEFLATE_DIST_EXTRA, DEFLATE_FIXED_DIST_LENS, DEFLATE_FIXED_LIT_LENS,
    DEFLATE_FIXED_LITLEN_ALPHABET, DEFLATE_FLAG_DEFAULT, DEFLATE_LEN_BASE, DEFLATE_LEN_EXTRA,
    DEFLATE_LITLEN_ALPHABET, DEFLATE_MAX_BITS, DEFLATE_MAX_CL_BITS, DeflateCfg, LsbBitWriter,
    write_u64_leb128,
};

const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const WINDOW_SIZE: usize = 32_768;
const WINDOW_MASK: usize = WINDOW_SIZE - 1;
const HASH_BITS: usize = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const HASH_SHIFT: u32 = 32 - (HASH_BITS as u32);
const BLOCK_TOKEN_LIMIT: usize = 32_768;
const BLOCK_RAW_LIMIT: usize = 65_000;
const MAX_LAZY_STEPS: usize = 12;

const fn build_len_code_lut() -> [u8; 256] {
    let mut lut = [0u8; 256];
    let mut code = 0usize;
    while code < 29 {
        let base = DEFLATE_LEN_BASE[code] as usize;
        let count = if code == 28 {
            1
        } else {
            1usize << DEFLATE_LEN_EXTRA[code]
        };
        let mut i = 0usize;
        while i < count {
            let idx = base + i - MIN_MATCH;
            if idx < 256 {
                lut[idx] = code as u8;
            }
            i += 1;
        }
        code += 1;
    }
    lut
}

const LEN_CODE_LUT: [u8; 256] = build_len_code_lut();

pub(super) struct DeflateScratch {
    head_gen: Vec<u32>,
    head_pos: Vec<u32>,
    pub(super) cur_gen: u32,
    prev: Vec<u32>,
    tokens: Vec<u32>,
}

impl DeflateScratch {
    pub(super) fn new() -> Self {
        Self {
            head_gen: vec![0u32; HASH_SIZE],
            head_pos: vec![0u32; HASH_SIZE],
            cur_gen: 0,
            prev: vec![0u32; WINDOW_SIZE],
            tokens: Vec::with_capacity(BLOCK_TOKEN_LIMIT),
        }
    }

    #[inline]
    fn next_generation(&mut self) -> u32 {
        if self.cur_gen == u32::MAX {
            self.head_gen.fill(0);
            self.cur_gen = 1;
        } else {
            self.cur_gen += 1;
        }
        self.cur_gen
    }
}

thread_local! {
    static DEFLATE_SCRATCH: RefCell<DeflateScratch> = RefCell::new(DeflateScratch::new());
}

#[inline]
fn hash3(raw: &[u8], pos: usize) -> Option<usize> {
    let b0 = u32::from(*raw.get(pos)?);
    let b1 = u32::from(*raw.get(pos + 1)?);
    let b2 = u32::from(*raw.get(pos + 2)?);
    let v = b0 | (b1 << 8) | (b2 << 16);
    Some((v.wrapping_mul(0x1E35_A7BD) >> HASH_SHIFT) as usize)
}

#[inline]
fn insert_pos(raw: &[u8], pos: usize, scratch: &mut DeflateScratch) {
    let (Some(h), Ok(p32)) = (hash3(raw, pos), u32::try_from(pos + 1)) else {
        return;
    };
    let cur_gen = scratch.cur_gen;
    let prev_head = if get_or(&scratch.head_gen, h, 0) == cur_gen {
        get_or(&scratch.head_pos, h, 0)
    } else {
        0
    };
    set(&mut scratch.prev, pos & WINDOW_MASK, prev_head);
    set(&mut scratch.head_gen, h, cur_gen);
    set(&mut scratch.head_pos, h, p32);
}

#[inline]
fn match_len_bounded(raw: &[u8], cand: usize, pos: usize, max_len: usize) -> usize {
    let (Some(a), Some(b)) = (raw.get(cand..), raw.get(pos..)) else {
        return 0;
    };
    let limit = max_len.min(b.len()).min(a.len());
    let mut m = 0usize;
    while m + 8 <= limit {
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
    while m < limit {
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

fn find_best_match(
    raw: &[u8],
    pos: usize,
    scratch: &DeflateScratch,
    cfg: DeflateCfg,
    prev_best: usize,
) -> (usize, usize) {
    let max_len = raw.len().saturating_sub(pos).min(MAX_MATCH);
    if max_len < MIN_MATCH {
        return (0, 0);
    }
    let Some(h) = hash3(raw, pos) else {
        return (0, 0);
    };
    let nice = cfg.nice_match.min(max_len);
    let mut chain = if prev_best >= cfg.good_match {
        cfg.max_chain >> 2
    } else {
        cfg.max_chain
    };
    let init_head = if get_or(&scratch.head_gen, h, 0) == scratch.cur_gen {
        get_or(&scratch.head_pos, h, 0)
    } else {
        0
    };
    let (mut cur, mut best_len, mut best_dist) = (init_head, prev_best, 0usize);

    while cur != 0 && chain > 0 {
        chain -= 1;
        let cand = (cur - 1) as usize;
        if cand >= pos || pos - cand > cfg.window {
            break;
        }
        let dist = pos - cand;
        if best_len >= MIN_MATCH {
            let check = best_len.min(max_len - 1);
            if raw.get(cand + check) != raw.get(pos + check)
                || raw.get(cand + check - 1) != raw.get(pos + check - 1)
            {
                cur = get_or(&scratch.prev, cand & WINDOW_MASK, 0);
                continue;
            }
        }
        if raw.get(cand..cand + MIN_MATCH) == raw.get(pos..pos + MIN_MATCH) {
            let mlen = match_len_bounded(raw, cand, pos, max_len);
            if mlen > best_len && (mlen > MIN_MATCH || dist <= cfg.min_match3_dist) {
                best_len = mlen;
                best_dist = dist;
                if best_len >= nice {
                    break;
                }
            }
        }
        cur = get_or(&scratch.prev, cand & WINDOW_MASK, 0);
    }
    if best_dist == 0 {
        (0, 0)
    } else {
        (best_len, best_dist)
    }
}

#[inline]
fn dist_to_code(dist: usize) -> (usize, u32, u8) {
    let d = dist - 1;
    if d < 4 {
        return (d, 0, 0);
    }
    let msb = (usize::BITS - 1 - d.leading_zeros()) as usize;
    let extra_bits = msb - 1;
    let code = (msb << 1) + ((d >> extra_bits) & 1);
    let extra_val = (d & ((1usize << extra_bits) - 1)) as u32;
    (code, extra_val, extra_bits as u8)
}

#[inline]
fn pack_match(len: usize, dist: usize) -> u32 {
    (1u32 << 31) | (((len - MIN_MATCH) as u32) << 16) | ((dist - 1) as u32)
}

struct ClRleToken {
    sym: u8,
    extra_val: u32,
    extra_bits: u8,
}

fn rle_encode_lengths(
    lens: &[u8],
    out: &mut Vec<ClRleToken>,
    cl_freqs: &mut [u64; DEFLATE_CL_ALPHABET],
) {
    out.clear();
    cl_freqs.fill(0);
    let (mut i, n) = (0usize, lens.len());
    while i < n {
        let cur = get_or(lens, i, 0);
        let mut run = 1usize;
        while i + run < n && get_or(lens, i + run, 0) == cur {
            run += 1;
        }
        if cur == 0 {
            let mut rem = run;
            while rem >= 11 {
                let take = rem.min(138);
                out.push(ClRleToken {
                    sym: 18,
                    extra_val: (take - 11) as u32,
                    extra_bits: 7,
                });
                inc(cl_freqs, 18, 1);
                rem -= take;
            }
            while rem >= 3 {
                let take = rem.min(10);
                out.push(ClRleToken {
                    sym: 17,
                    extra_val: (take - 3) as u32,
                    extra_bits: 3,
                });
                inc(cl_freqs, 17, 1);
                rem -= take;
            }
            while rem > 0 {
                out.push(ClRleToken {
                    sym: 0,
                    extra_val: 0,
                    extra_bits: 0,
                });
                inc(cl_freqs, 0, 1);
                rem -= 1;
            }
        } else {
            out.push(ClRleToken {
                sym: cur,
                extra_val: 0,
                extra_bits: 0,
            });
            inc(cl_freqs, usize::from(cur), 1);
            let mut rem = run - 1;
            while rem >= 3 {
                let take = rem.min(6);
                out.push(ClRleToken {
                    sym: 16,
                    extra_val: (take - 3) as u32,
                    extra_bits: 2,
                });
                inc(cl_freqs, 16, 1);
                rem -= take;
            }
            while rem > 0 {
                out.push(ClRleToken {
                    sym: cur,
                    extra_val: 0,
                    extra_bits: 0,
                });
                inc(cl_freqs, usize::from(cur), 1);
                rem -= 1;
            }
        }
        i += run;
    }
}

fn write_tokens(
    tokens: &[u32],
    lit_codes: &[u16],
    lit_lens: &[u8],
    dist_codes: &[u16],
    dist_lens: &[u8],
    writer: &mut LsbBitWriter,
    out: &mut Vec<u8>,
) {
    for &tok in tokens {
        if (tok & (1u32 << 31)) == 0 {
            let sym = (tok & 0xFF) as usize;
            writer.write_bits(
                out,
                u32::from(get_or(lit_codes, sym, 0)),
                get_or(lit_lens, sym, 0),
            );
        } else {
            let len_m3 = ((tok >> 16) & 0xFF) as usize;
            let dist = ((tok & 0xFFFF) as usize) + 1;
            let lcode = usize::from(get_or(&LEN_CODE_LUT, len_m3, 0));
            let lsym = 257 + lcode;
            writer.write_bits(
                out,
                u32::from(get_or(lit_codes, lsym, 0)),
                get_or(lit_lens, lsym, 0),
            );
            let lextra_bits = get_or(&DEFLATE_LEN_EXTRA, lcode, 0);
            if lextra_bits > 0 {
                let base = usize::from(get_or(&DEFLATE_LEN_BASE, lcode, 3));
                writer.write_bits(out, (len_m3 + MIN_MATCH - base) as u32, lextra_bits);
            }
            let (dcode, dextra_val, dextra_bits) = dist_to_code(dist);
            writer.write_bits(
                out,
                u32::from(get_or(dist_codes, dcode, 0)),
                get_or(dist_lens, dcode, 0),
            );
            if dextra_bits > 0 {
                writer.write_bits(out, dextra_val, dextra_bits);
            }
        }
    }
    writer.write_bits(
        out,
        u32::from(get_or(lit_codes, 256, 0)),
        get_or(lit_lens, 256, 0),
    );
}

fn flush_block(
    tokens: &[u32],
    lit_freqs: &mut [u64; DEFLATE_LITLEN_ALPHABET],
    dist_freqs: &[u64; DEFLATE_DIST_ALPHABET],
    block_raw: &[u8],
    is_final: bool,
    writer: &mut LsbBitWriter,
    out: &mut Vec<u8>,
) -> bool {
    inc(lit_freqs, 256, 1);

    let mut extra_bits_total = 0usize;
    for (i, &f) in lit_freqs.iter().enumerate().skip(257) {
        if f > 0 {
            extra_bits_total += (f as usize) * usize::from(get_or(&DEFLATE_LEN_EXTRA, i - 257, 0));
        }
    }
    for (i, &f) in dist_freqs.iter().enumerate() {
        if f > 0 {
            extra_bits_total += (f as usize) * usize::from(get_or(&DEFLATE_DIST_EXTRA, i, 0));
        }
    }

    let mut dyn_lit_lens = [0u8; DEFLATE_LITLEN_ALPHABET];
    let mut dyn_dist_lens = [0u8; DEFLATE_DIST_ALPHABET];
    compute_limited_code_lengths(lit_freqs, DEFLATE_MAX_BITS, &mut dyn_lit_lens);
    compute_limited_code_lengths(dist_freqs, DEFLATE_MAX_BITS, &mut dyn_dist_lens);

    let mut num_lit = DEFLATE_LITLEN_ALPHABET;
    while num_lit > 257 && get_or(&dyn_lit_lens, num_lit - 1, 0) == 0 {
        num_lit -= 1;
    }
    let mut num_dist = DEFLATE_DIST_ALPHABET;
    while num_dist > 1 && get_or(&dyn_dist_lens, num_dist - 1, 0) == 0 {
        num_dist -= 1;
    }

    let mut combined_lens = Vec::with_capacity(num_lit + num_dist);
    if let Some(s) = dyn_lit_lens.get(..num_lit) {
        combined_lens.extend_from_slice(s);
    }
    if let Some(s) = dyn_dist_lens.get(..num_dist) {
        combined_lens.extend_from_slice(s);
    }

    let mut cl_rle = Vec::with_capacity(combined_lens.len());
    let mut cl_freqs = [0u64; DEFLATE_CL_ALPHABET];
    rle_encode_lengths(&combined_lens, &mut cl_rle, &mut cl_freqs);
    let mut cl_lens = [0u8; DEFLATE_CL_ALPHABET];
    compute_limited_code_lengths(&cl_freqs, DEFLATE_MAX_CL_BITS, &mut cl_lens);

    let mut num_cl = DEFLATE_CL_ALPHABET;
    while num_cl > 4 && get_or(&cl_lens, get_or(&DEFLATE_CL_ORDER, num_cl - 1, 0), 0) == 0 {
        num_cl -= 1;
    }

    let mut dyn_bits = 3usize + 14usize + num_cl * 3usize + extra_bits_total;
    for tok in &cl_rle {
        dyn_bits +=
            usize::from(get_or(&cl_lens, usize::from(tok.sym), 0)) + usize::from(tok.extra_bits);
    }
    for (s, &f) in lit_freqs.iter().enumerate() {
        if f > 0 {
            dyn_bits += (f as usize) * usize::from(get_or(&dyn_lit_lens, s, 0));
        }
    }
    for (s, &f) in dist_freqs.iter().enumerate() {
        if f > 0 {
            dyn_bits += (f as usize) * usize::from(get_or(&dyn_dist_lens, s, 0));
        }
    }

    let mut fixed_bits = 3usize + extra_bits_total;
    for (s, &f) in lit_freqs.iter().enumerate() {
        if f > 0 {
            fixed_bits += (f as usize) * usize::from(get_or(&DEFLATE_FIXED_LIT_LENS, s, 0));
        }
    }
    for &f in dist_freqs {
        if f > 0 {
            fixed_bits += (f as usize) * 5;
        }
    }

    let stored_pad = (8 - ((writer.bits as usize + 3) & 7)) & 7;
    let stored_bits = if block_raw.len() <= u16::MAX as usize {
        3 + stored_pad + 16 + block_raw.len() * 8
    } else {
        usize::MAX
    };

    let bfinal = u32::from(is_final);
    if stored_bits <= dyn_bits && stored_bits <= fixed_bits {
        writer.write_bits(out, bfinal, 1);
        writer.write_bits(out, 0, 2);
        writer.align_byte(out);
        out.extend_from_slice(&(block_raw.len() as u16).to_le_bytes());
        out.extend_from_slice(block_raw);
        return true;
    }

    if fixed_bits <= dyn_bits {
        let mut fixed_lit_codes = [0u16; DEFLATE_FIXED_LITLEN_ALPHABET];
        let mut fixed_dist_codes = [0u16; DEFLATE_DIST_ALPHABET];
        if build_lsb_canonical_codes(
            &DEFLATE_FIXED_LIT_LENS,
            DEFLATE_MAX_BITS,
            &mut fixed_lit_codes,
        )
        .is_err()
            || build_lsb_canonical_codes(
                &DEFLATE_FIXED_DIST_LENS,
                DEFLATE_MAX_BITS,
                &mut fixed_dist_codes,
            )
            .is_err()
        {
            return false;
        }
        writer.write_bits(out, bfinal, 1);
        writer.write_bits(out, 1, 2);
        write_tokens(
            tokens,
            &fixed_lit_codes,
            &DEFLATE_FIXED_LIT_LENS,
            &fixed_dist_codes,
            &DEFLATE_FIXED_DIST_LENS,
            writer,
            out,
        );
        return true;
    }

    let mut cl_codes = [0u16; DEFLATE_CL_ALPHABET];
    let mut dyn_lit_codes = [0u16; DEFLATE_LITLEN_ALPHABET];
    let mut dyn_dist_codes = [0u16; DEFLATE_DIST_ALPHABET];
    if build_lsb_canonical_codes(&cl_lens, DEFLATE_MAX_CL_BITS, &mut cl_codes).is_err() {
        return false;
    }
    if let (Some(src), Some(dst)) = (
        dyn_lit_lens.get(..num_lit),
        dyn_lit_codes.get_mut(..num_lit),
    ) && build_lsb_canonical_codes(src, DEFLATE_MAX_BITS, dst).is_err()
    {
        return false;
    }
    if let (Some(src), Some(dst)) = (
        dyn_dist_lens.get(..num_dist),
        dyn_dist_codes.get_mut(..num_dist),
    ) && build_lsb_canonical_codes(src, DEFLATE_MAX_BITS, dst).is_err()
    {
        return false;
    }

    writer.write_bits(out, bfinal, 1);
    writer.write_bits(out, 2, 2);
    writer.write_bits(out, (num_lit - 257) as u32, 5);
    writer.write_bits(out, (num_dist - 1) as u32, 5);
    writer.write_bits(out, (num_cl - 4) as u32, 4);
    for &cl_idx in DEFLATE_CL_ORDER.iter().take(num_cl) {
        writer.write_bits(out, u32::from(get_or(&cl_lens, cl_idx, 0)), 3);
    }
    for tok in &cl_rle {
        let sym = usize::from(tok.sym);
        writer.write_bits(
            out,
            u32::from(get_or(&cl_codes, sym, 0)),
            get_or(&cl_lens, sym, 0),
        );
        if tok.extra_bits > 0 {
            writer.write_bits(out, tok.extra_val, tok.extra_bits);
        }
    }
    write_tokens(
        tokens,
        &dyn_lit_codes,
        &dyn_lit_lens,
        &dyn_dist_codes,
        &dyn_dist_lens,
        writer,
        out,
    );
    true
}

pub(super) fn compress_deflate_with(
    raw: &[u8],
    scratch: &mut DeflateScratch,
    cfg: DeflateCfg,
) -> Option<Vec<u8>> {
    let n = raw.len();
    if n < 64 || n > (u32::MAX as usize - 2) {
        return None;
    }
    scratch.next_generation();
    scratch.tokens.clear();

    let mut out = Vec::with_capacity(n / 2 + 64);
    out.extend_from_slice(&COMPACT_FRAME_V2_MAGIC);
    out.push(DEFLATE_FLAG_DEFAULT);
    write_u64_leb128(&mut out, n as u64);

    let mut writer = LsbBitWriter { buf: 0, bits: 0 };
    let mut lit_freqs = [0u64; DEFLATE_LITLEN_ALPHABET];
    let mut dist_freqs = [0u64; DEFLATE_DIST_ALPHABET];
    let (mut block_raw_start, mut pos) = (0usize, 0usize);

    while pos < n {
        let (mut best_len, mut best_dist) = find_best_match(raw, pos, scratch, cfg, 0);
        insert_pos(raw, pos, scratch);

        if best_len >= MIN_MATCH {
            if cfg.max_lazy > 0 {
                let mut lazy_steps = 0usize;
                while best_len < cfg.max_lazy && pos + 1 < n && lazy_steps < MAX_LAZY_STEPS {
                    let next_pos = pos + 1;
                    let (nlen, ndist) = find_best_match(raw, next_pos, scratch, cfg, best_len);
                    if nlen > best_len {
                        let lit = get_or(raw, pos, 0);
                        scratch.tokens.push(u32::from(lit));
                        inc(&mut lit_freqs, usize::from(lit), 1);
                        insert_pos(raw, next_pos, scratch);
                        pos = next_pos;
                        best_len = nlen;
                        best_dist = ndist;
                        lazy_steps += 1;
                        if scratch.tokens.len() >= BLOCK_TOKEN_LIMIT
                            || pos - block_raw_start >= BLOCK_RAW_LIMIT
                        {
                            let blk = raw.get(block_raw_start..pos)?;
                            if !flush_block(
                                &scratch.tokens,
                                &mut lit_freqs,
                                &dist_freqs,
                                blk,
                                false,
                                &mut writer,
                                &mut out,
                            ) {
                                return None;
                            }
                            scratch.tokens.clear();
                            lit_freqs.fill(0);
                            dist_freqs.fill(0);
                            block_raw_start = pos;
                        }
                    } else {
                        break;
                    }
                }
            }

            scratch.tokens.push(pack_match(best_len, best_dist));
            let lsym = 257 + usize::from(get_or(&LEN_CODE_LUT, best_len - MIN_MATCH, 0));
            inc(&mut lit_freqs, lsym, 1);
            let (dcode, _, _) = dist_to_code(best_dist);
            inc(&mut dist_freqs, dcode, 1);

            let skip_end = pos + best_len;
            if best_len <= cfg.max_insert {
                for k in (pos + 1)..skip_end.min(n) {
                    insert_pos(raw, k, scratch);
                }
            } else {
                let cap = (pos + 3).min(skip_end).min(n);
                for k in (pos + 1)..cap {
                    insert_pos(raw, k, scratch);
                }
                if skip_end > 2 && skip_end - 2 < n {
                    insert_pos(raw, skip_end - 2, scratch);
                }
                if skip_end > 1 && skip_end - 1 < n {
                    insert_pos(raw, skip_end - 1, scratch);
                }
            }
            pos = skip_end;
        } else {
            let lit = get_or(raw, pos, 0);
            scratch.tokens.push(u32::from(lit));
            inc(&mut lit_freqs, usize::from(lit), 1);
            pos += 1;
        }

        if pos < n
            && (scratch.tokens.len() >= BLOCK_TOKEN_LIMIT
                || pos - block_raw_start >= BLOCK_RAW_LIMIT)
        {
            let blk = raw.get(block_raw_start..pos)?;
            if !flush_block(
                &scratch.tokens,
                &mut lit_freqs,
                &dist_freqs,
                blk,
                false,
                &mut writer,
                &mut out,
            ) {
                return None;
            }
            scratch.tokens.clear();
            lit_freqs.fill(0);
            dist_freqs.fill(0);
            block_raw_start = pos;
        }
    }

    let final_blk = raw.get(block_raw_start..n)?;
    if !flush_block(
        &scratch.tokens,
        &mut lit_freqs,
        &dist_freqs,
        final_blk,
        true,
        &mut writer,
        &mut out,
    ) {
        return None;
    }
    writer.finish(&mut out);
    Some(out)
}

pub(super) fn compress_ncz2(raw: &[u8], cfg: DeflateCfg) -> Option<Vec<u8>> {
    DEFLATE_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            compress_deflate_with(raw, &mut scratch, cfg)
        } else {
            let mut fallback = DeflateScratch::new();
            compress_deflate_with(raw, &mut fallback, cfg)
        }
    })
}
