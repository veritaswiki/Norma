use norma_core::compact_codec::{read_u64_leb128, write_u64_leb128};

use crate::error::{EngineError, EngineResult};
use crate::postings::PostingEntry;

pub const NUM_BM25F_FIELDS: usize = 12;

pub const FIELD_TITLE: u16 = 1 << 0;
pub const FIELD_ENTITY: u16 = 1 << 1;
pub const FIELD_BODY: u16 = 1 << 2;
pub const FIELD_TRIGRAM: u16 = 1 << 3;
pub const FIELD_INHERITED_ENTITY: u16 = 1 << 4;
pub const FIELD_TEMPORAL_ISO: u16 = 1 << 5;
pub const FIELD_NUMBER_UNIT: u16 = 1 << 6;
pub const FIELD_SLOT_CANONICAL: u16 = 1 << 7;
pub const FIELD_ONTOLOGY_SYN: u16 = 1 << 8;
pub const FIELD_ONTOLOGY_ISA: u16 = 1 << 9;
pub const FIELD_ATTACHMENT_META: u16 = 1 << 10;
pub const FIELD_BLOB_TILE: u16 = 1 << 11;

pub const FIELD_MASK_ALL_12: u16 = (1 << NUM_BM25F_FIELDS) - 1;

pub const BM25F_FIELD_WEIGHTS_Q8: [u32; NUM_BM25F_FIELDS] =
    [512, 460, 256, 160, 340, 420, 384, 448, 192, 154, 300, 240];

pub const BM25F_FIELD_B_Q8: [u32; NUM_BM25F_FIELDS] =
    [64, 77, 166, 0, 77, 38, 51, 51, 128, 128, 115, 166];

pub const BM25F_DEFAULT_AVG_Q8: [u32; NUM_BM25F_FIELDS] = [256; NUM_BM25F_FIELDS];
pub const BM25F_DEFAULT_INV_AVG_Q16: [u32; NUM_BM25F_FIELDS] = [65_536; NUM_BM25F_FIELDS];
const BM25F_K1_Q8: u32 = 307;
const BM25F_K1_PLUS_1_Q8: u32 = 563;
const BM25F_DELTA_Q8: u32 = 16;
const BM25F_TF_SAT_CAP_Q8: u32 = 32_768;
pub const TRIGRAM_TF1_Q8: u64 = ((160 * 563) / (307 + 160) + 16) as u64;

const RECIP_Q16: [u16; 2048] = {
    let mut t = [0u16; 2048];
    t[0] = 65_535;
    t[1] = 65_535;
    let mut i = 2usize;
    while i < 2048 {
        t[i] = (65_536usize / i) as u16;
        i += 1;
    }
    t
};

#[inline(always)]
fn div_q8_by_norm(w_tf: u32, norm_q8: u32) -> u32 {
    if (norm_q8 as usize) < RECIP_Q16.len() {
        ((u64::from(w_tf) * u64::from(RECIP_Q16[norm_q8 as usize])) >> 8) as u32
    } else {
        w_tf.saturating_mul(256) / norm_q8
    }
}

#[inline(always)]
fn div_u32_fast(num: u32, den: u32) -> u32 {
    if (den as usize) < RECIP_Q16.len() {
        ((u64::from(num) * u64::from(RECIP_Q16[den as usize])) >> 16) as u32
    } else {
        num / den
    }
}

#[inline]
pub fn compute_inv_avg_field_lens_q16(
    avg_field_len_q8: &[u32; NUM_BM25F_FIELDS],
) -> [u32; NUM_BM25F_FIELDS] {
    let mut out = BM25F_DEFAULT_INV_AVG_Q16;
    for f in 0..NUM_BM25F_FIELDS {
        let avg = u64::from(avg_field_len_q8[f].max(256));
        out[f] = ((1u64 << 24) / avg).clamp(1, 65_536) as u32;
    }
    out
}

const _: () = assert!(std::mem::size_of::<PostingEntry>() == 8);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiFieldTfSidecar {
    pub block_multi_bits: Vec<u64>,
    pub block_val_offsets: Vec<u32>,
    pub block_fixed_k: Vec<u8>,
    pub multi_field_tfs: Vec<u16>,
}

impl MultiFieldTfSidecar {
    pub fn clear(&mut self) {
        self.block_multi_bits.clear();
        self.block_val_offsets.clear();
        self.block_fixed_k.clear();
        self.multi_field_tfs.clear();
    }

    pub fn shrink_to_fit(&mut self) {
        self.block_multi_bits.shrink_to_fit();
        self.block_val_offsets.shrink_to_fit();
        self.block_fixed_k.shrink_to_fit();
        self.multi_field_tfs.shrink_to_fit();
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.multi_field_tfs.is_empty()
    }

    pub fn encode_into(&self, buf: &mut Vec<u8>) -> EngineResult<()> {
        write_u64_leb128(buf, self.block_multi_bits.len() as u64);
        for &bits in &self.block_multi_bits {
            write_u64_leb128(buf, bits);
        }
        let mut prev_off = 0u32;
        for &off in &self.block_val_offsets {
            let delta = off.checked_sub(prev_off).ok_or_else(|| {
                EngineError::Codec("sidecar block_val_offsets underflow".to_string())
            })?;
            write_u64_leb128(buf, u64::from(delta));
            prev_off = off;
        }
        buf.extend_from_slice(&self.block_fixed_k);
        write_u64_leb128(buf, self.multi_field_tfs.len() as u64);
        for &tf in &self.multi_field_tfs {
            write_u64_leb128(buf, u64::from(tf));
        }
        Ok(())
    }

    pub fn decode_from(
        bytes: &[u8],
        offset: &mut usize,
        expected_blocks: usize,
    ) -> EngineResult<Self> {
        let num_blocks_u64 = read_u64_leb128(bytes, offset)
            .ok_or_else(|| EngineError::Codec("truncated sidecar block count".to_string()))?;
        let num_blocks = usize::try_from(num_blocks_u64)
            .map_err(|_| EngineError::Codec("sidecar block count exceeds usize".to_string()))?;
        if num_blocks != expected_blocks {
            return Err(EngineError::Codec(
                "sidecar block count mismatch".to_string(),
            ));
        }
        let mut block_multi_bits = Vec::with_capacity(num_blocks);
        for _ in 0..num_blocks {
            let bits = read_u64_leb128(bytes, offset)
                .ok_or_else(|| EngineError::Codec("truncated sidecar bits".to_string()))?;
            block_multi_bits.push(bits);
        }
        let mut block_val_offsets = Vec::with_capacity(num_blocks.saturating_add(1));
        let mut acc_off = 0u32;
        for _ in 0..=num_blocks {
            let d_u64 = read_u64_leb128(bytes, offset)
                .ok_or_else(|| EngineError::Codec("truncated sidecar offsets".to_string()))?;
            let d = u32::try_from(d_u64)
                .map_err(|_| EngineError::Codec("sidecar offset delta exceeds u32".to_string()))?;
            acc_off = acc_off
                .checked_add(d)
                .ok_or_else(|| EngineError::Codec("sidecar offset overflow".to_string()))?;
            block_val_offsets.push(acc_off);
        }
        let fk_end = offset
            .checked_add(num_blocks)
            .ok_or_else(|| EngineError::Codec("sidecar fixed_k overflow".to_string()))?;
        let block_fixed_k = bytes
            .get(*offset..fk_end)
            .ok_or_else(|| EngineError::Codec("truncated sidecar fixed_k".to_string()))?
            .to_vec();
        *offset = fk_end;
        let tf_len_u64 = read_u64_leb128(bytes, offset)
            .ok_or_else(|| EngineError::Codec("truncated sidecar tf_len".to_string()))?;
        let tf_len = usize::try_from(tf_len_u64)
            .map_err(|_| EngineError::Codec("sidecar tf_len exceeds usize".to_string()))?;
        if tf_len > bytes.len().saturating_sub(*offset) {
            return Err(EngineError::Codec(
                "sidecar tf_len exceeds remaining bytes".to_string(),
            ));
        }
        let mut multi_field_tfs = Vec::with_capacity(tf_len);
        for _ in 0..tf_len {
            let v_u64 = read_u64_leb128(bytes, offset)
                .ok_or_else(|| EngineError::Codec("truncated sidecar tf".to_string()))?;
            let v = u16::try_from(v_u64)
                .map_err(|_| EngineError::Codec("sidecar tf exceeds u16".to_string()))?;
            multi_field_tfs.push(v);
        }
        if block_val_offsets.last().copied().unwrap_or(0) as usize != multi_field_tfs.len() {
            return Err(EngineError::Codec(
                "sidecar final offset mismatch".to_string(),
            ));
        }
        Ok(Self {
            block_multi_bits,
            block_val_offsets,
            block_fixed_k,
            multi_field_tfs,
        })
    }

    pub fn build_from_entries(
        entries: &[PostingEntry],
        multi_lookup: impl Fn(usize) -> Option<[u16; NUM_BM25F_FIELDS]>,
    ) -> Self {
        let num_blocks = entries.len().div_ceil(64);
        let mut block_multi_bits = vec![0u64; num_blocks];
        let mut block_val_offsets = Vec::with_capacity(num_blocks + 1);
        let mut block_fixed_k = Vec::with_capacity(num_blocks);
        let mut multi_field_tfs = Vec::new();
        for (blk, bits_slot) in block_multi_bits.iter_mut().enumerate() {
            block_val_offsets.push(multi_field_tfs.len() as u32);
            let start = blk * 64;
            let end = (start + 64).min(entries.len());
            let mut bits = 0u64;
            let mut fixed_k: u8 = 0;
            let mut mixed_k = false;
            for (rel, entry) in entries.get(start..end).unwrap_or(&[]).iter().enumerate() {
                let mask = entry.field_mask & FIELD_MASK_ALL_12;
                let ones = mask.count_ones() as u16;
                if ones > 1
                    && entry.tf > ones
                    && let Some(tfs) = multi_lookup(start + rel)
                {
                    bits |= 1u64 << rel;
                    let k = ones as u8;
                    if fixed_k == 0 {
                        fixed_k = k;
                    } else if fixed_k != k {
                        mixed_k = true;
                    }
                    let mut m = mask;
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        m &= m - 1;
                        multi_field_tfs.push(tfs[bit].max(1));
                    }
                }
            }
            *bits_slot = bits;
            block_fixed_k.push(if mixed_k { 0 } else { fixed_k });
        }
        block_val_offsets.push(multi_field_tfs.len() as u32);
        Self {
            block_multi_bits,
            block_val_offsets,
            block_fixed_k,
            multi_field_tfs,
        }
    }

    #[inline]
    pub fn tfs_for_entry(&self, entries: &[PostingEntry], global_idx: usize) -> Option<&[u16]> {
        let blk = global_idx >> 6;
        let rel = global_idx & 63;
        let bits = *self.block_multi_bits.get(blk)?;
        if ((bits >> rel) & 1) == 0 {
            return None;
        }
        let mut val_off = *self.block_val_offsets.get(blk)? as usize;
        let before_mask = if rel == 0 {
            0
        } else {
            bits & ((1u64 << rel) - 1)
        };
        let fk = self.block_fixed_k.get(blk).copied().unwrap_or(0) as usize;
        if fk != 0 {
            val_off += (before_mask.count_ones() as usize) * fk;
            return self.multi_field_tfs.get(val_off..val_off + fk);
        }
        let mut m = before_mask;
        let base = blk << 6;
        while m != 0 {
            let b = m.trailing_zeros() as usize;
            m &= m - 1;
            if let Some(prev) = entries.get(base + b) {
                val_off += (prev.field_mask & FIELD_MASK_ALL_12).count_ones() as usize;
            }
        }
        let k = (entries.get(global_idx)?.field_mask & FIELD_MASK_ALL_12).count_ones() as usize;
        self.multi_field_tfs.get(val_off..val_off + k)
    }

    pub fn unpack_entry_tfs(
        &self,
        entries: &[PostingEntry],
        global_idx: usize,
    ) -> [u16; NUM_BM25F_FIELDS] {
        let mut out = [0u16; NUM_BM25F_FIELDS];
        let Some(entry) = entries.get(global_idx) else {
            return out;
        };
        let mask = entry.field_mask & FIELD_MASK_ALL_12;
        if mask == 0 {
            return out;
        }
        let ones = mask.count_ones() as u16;
        if ones == 1 {
            let bit = mask.trailing_zeros() as usize;
            out[bit] = entry.tf;
            return out;
        }
        if entry.tf <= ones {
            let mut m = mask;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                out[bit] = 1;
            }
            return out;
        }
        if let Some(slice) = self.tfs_for_entry(entries, global_idx) {
            let mut m = mask;
            let mut si = 0usize;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                out[bit] = slice.get(si).copied().unwrap_or(entry.tf.max(1));
                si += 1;
            }
            return out;
        }
        let mut m = mask;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            m &= m - 1;
            out[bit] = entry.tf.max(1);
        }
        out
    }
}

#[inline(always)]
pub fn best_single_field_weight_q8(field_mask: u16) -> u64 {
    let m = field_mask & FIELD_MASK_ALL_12;
    if (m & !0x000F) == 0 {
        return if (m & FIELD_TITLE) != 0 {
            512
        } else if (m & FIELD_ENTITY) != 0 {
            460
        } else if (m & FIELD_BODY) != 0 {
            256
        } else {
            160
        };
    }
    let mut rem = m;
    let mut best = 0u32;
    while rem != 0 {
        let bit = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        best = best.max(BM25F_FIELD_WEIGHTS_Q8[bit]);
    }
    u64::from(best.max(160))
}

#[inline]
pub fn bm25f_plus_raw(
    entry: &PostingEntry,
    idf_q8: u32,
    doc_field_lens: &[u16; NUM_BM25F_FIELDS],
    avg_field_len_q8: &[u32; NUM_BM25F_FIELDS],
    multi_tfs: Option<&[u16]>,
) -> u64 {
    let inv_avg = compute_inv_avg_field_lens_q16(avg_field_len_q8);
    bm25f_plus_raw_fast(entry, idf_q8, doc_field_lens, &inv_avg, multi_tfs)
}

#[inline(always)]
pub fn bm25f_plus_raw_fast(
    entry: &PostingEntry,
    idf_q8: u32,
    doc_field_lens: &[u16; NUM_BM25F_FIELDS],
    inv_avg_field_len_q16: &[u32; NUM_BM25F_FIELDS],
    multi_tfs: Option<&[u16]>,
) -> u64 {
    let tf = u32::from(entry.tf);
    let mask = entry.field_mask & FIELD_MASK_ALL_12;
    if tf == 0 || mask == 0 {
        return 0;
    }
    if mask == FIELD_TRIGRAM {
        if tf == 1 {
            return u64::from(idf_q8) * TRIGRAM_TF1_Q8;
        }
        let w_tf = 160 * tf;
        let tf_norm_q8 = div_u32_fast(w_tf * BM25F_K1_PLUS_1_Q8, BM25F_K1_Q8 + w_tf);
        return u64::from(idf_q8) * u64::from(tf_norm_q8 + BM25F_DELTA_Q8);
    }
    if (mask & (mask - 1)) == 0 {
        let f = mask.trailing_zeros() as usize;
        let b = BM25F_FIELD_B_Q8[f];
        let len_f = u32::from(doc_field_lens[f].max(1));
        let len_ratio_q8 =
            ((u64::from(b * len_f) * u64::from(inv_avg_field_len_q16[f])) >> 16) as u32;
        let norm_q8 = (256 - b) + len_ratio_q8;
        let w_tf = BM25F_FIELD_WEIGHTS_Q8[f] * tf;
        let tf_norm_q8 = if w_tf <= 6_000_000 && norm_q8 <= 65_535 {
            let k1_norm = ((BM25F_K1_Q8 * norm_q8) >> 8).max(1);
            div_u32_fast(w_tf * BM25F_K1_PLUS_1_Q8, k1_norm + w_tf)
        } else {
            let k1_norm = ((u64::from(BM25F_K1_Q8) * u64::from(norm_q8)) >> 8).max(1);
            ((u64::from(w_tf) * u64::from(BM25F_K1_PLUS_1_Q8)) / (k1_norm + u64::from(w_tf))) as u32
        };
        return u64::from(idf_q8) * u64::from(tf_norm_q8 + BM25F_DELTA_Q8);
    }
    bm25f_plus_raw_multi(
        mask,
        entry.tf,
        idf_q8,
        doc_field_lens,
        inv_avg_field_len_q16,
        multi_tfs,
    )
}

#[inline(never)]
fn bm25f_plus_raw_multi(
    mask: u16,
    entry_tf: u16,
    idf_q8: u32,
    doc_field_lens: &[u16; NUM_BM25F_FIELDS],
    inv_avg_field_len_q16: &[u32; NUM_BM25F_FIELDS],
    multi_tfs: Option<&[u16]>,
) -> u64 {
    let tf = u32::from(entry_tf);
    let mut tf_tilde_q8 = 0u32;
    let all_ones = tf <= mask.count_ones();
    let mut m = mask;
    let mut si = 0usize;
    while m != 0 {
        let f = m.trailing_zeros() as usize;
        m &= m - 1;
        let tf_f = if all_ones {
            1u32
        } else {
            u32::from(
                multi_tfs
                    .and_then(|s| s.get(si).copied())
                    .unwrap_or(entry_tf)
                    .max(1),
            )
        };
        si += 1;
        let b = BM25F_FIELD_B_Q8[f];
        let len_f = u32::from(doc_field_lens[f].max(1));
        let len_ratio_q8 =
            ((u64::from(b * len_f) * u64::from(inv_avg_field_len_q16[f])) >> 16) as u32;
        let norm_q8 = (256 - b).saturating_add(len_ratio_q8).max(1);
        let w_tf = BM25F_FIELD_WEIGHTS_Q8[f].saturating_mul(tf_f);
        tf_tilde_q8 = tf_tilde_q8.saturating_add(div_q8_by_norm(w_tf, norm_q8));
    }
    let tf_sat = tf_tilde_q8.min(BM25F_TF_SAT_CAP_Q8);
    let tf_norm_q8 = div_u32_fast(tf_sat * BM25F_K1_PLUS_1_Q8, BM25F_K1_Q8 + tf_sat);
    u64::from(idf_q8) * u64::from(tf_norm_q8 + BM25F_DELTA_Q8)
}

pub fn compute_norm_teb_q8(
    field_lens: &[[u16; NUM_BM25F_FIELDS]],
    inv_avg_field_len_q16: &[u32; NUM_BM25F_FIELDS],
) -> Vec<[u16; 3]> {
    let mut out = Vec::with_capacity(field_lens.len());
    for fl in field_lens {
        let mut row = [0u16; 3];
        for f in 0..3 {
            let b = BM25F_FIELD_B_Q8[f];
            let len_f = u32::from(fl[f].max(1));
            let len_ratio_q8 =
                ((u64::from(b * len_f) * u64::from(inv_avg_field_len_q16[f])) >> 16) as u32;
            let norm_q8 = (256 - b) + len_ratio_q8;
            row[f] = norm_q8.min(u32::from(u16::MAX)) as u16;
        }
        out.push(row);
    }
    out
}

#[inline(always)]
pub fn bm25f_plus_single_norm_q8(idf_q8: u32, f: usize, tf: u32, norm_q8: u32) -> u64 {
    let w_tf = BM25F_FIELD_WEIGHTS_Q8[f] * tf;
    let k1_norm = ((BM25F_K1_Q8 * norm_q8) >> 8).max(1);
    let tf_norm_q8 = div_u32_fast(w_tf * BM25F_K1_PLUS_1_Q8, k1_norm + w_tf);
    u64::from(idf_q8) * u64::from(tf_norm_q8 + BM25F_DELTA_Q8)
}

#[inline(always)]
pub fn bm25f_plus_pair_norm_q8(idf_q8: u32, f1: usize, norm1: u32, f2: usize, norm2: u32) -> u64 {
    let tf_tilde_q8 = div_q8_by_norm(BM25F_FIELD_WEIGHTS_Q8[f1], norm1)
        + div_q8_by_norm(BM25F_FIELD_WEIGHTS_Q8[f2], norm2);
    let tf_sat = tf_tilde_q8.min(BM25F_TF_SAT_CAP_Q8);
    let tf_norm_q8 = div_u32_fast(tf_sat * BM25F_K1_PLUS_1_Q8, BM25F_K1_Q8 + tf_sat);
    u64::from(idf_q8) * u64::from(tf_norm_q8 + BM25F_DELTA_Q8)
}

pub fn compute_avg_field_lens_q8(
    field_lens: &[[u16; NUM_BM25F_FIELDS]],
) -> [u32; NUM_BM25F_FIELDS] {
    let mut sums = [0u64; NUM_BM25F_FIELDS];
    let mut counts = [0u64; NUM_BM25F_FIELDS];
    for lens in field_lens {
        for f in 0..NUM_BM25F_FIELDS {
            if lens[f] > 0 {
                sums[f] += u64::from(lens[f]);
                counts[f] += 1;
            }
        }
    }
    let mut out = BM25F_DEFAULT_AVG_Q8;
    for f in 0..NUM_BM25F_FIELDS {
        if let Some(q) = (sums[f] * 256).checked_div(counts[f]) {
            out[f] = q.clamp(256, u64::from(u32::MAX)) as u32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_single_and_multi_field_exact_tf_and_bm25f_plus() {
        let entries = vec![
            PostingEntry {
                doc_id: 0,
                tf: 3,
                field_mask: FIELD_BODY,
            },
            PostingEntry {
                doc_id: 1,
                tf: 5,
                field_mask: FIELD_TITLE | FIELD_ENTITY | FIELD_BODY,
            },
            PostingEntry {
                doc_id: 2,
                tf: 2,
                field_mask: FIELD_ONTOLOGY_ISA,
            },
            PostingEntry {
                doc_id: 3,
                tf: 4,
                field_mask: FIELD_ENTITY | FIELD_SLOT_CANONICAL,
            },
        ];
        let sidecar = MultiFieldTfSidecar::build_from_entries(&entries, |idx| match idx {
            1 => {
                let mut a = [0u16; NUM_BM25F_FIELDS];
                a[0] = 2;
                a[1] = 1;
                a[2] = 5;
                Some(a)
            }
            3 => {
                let mut a = [0u16; NUM_BM25F_FIELDS];
                a[1] = 3;
                a[7] = 1;
                Some(a)
            }
            _ => None,
        });
        assert!(sidecar.tfs_for_entry(&entries, 0).is_none());
        assert_eq!(sidecar.tfs_for_entry(&entries, 1), Some(&[2, 1, 5][..]));
        assert!(sidecar.tfs_for_entry(&entries, 2).is_none());
        assert_eq!(sidecar.tfs_for_entry(&entries, 3), Some(&[3, 1][..]));

        let lens = [4u16, 4, 30, 10, 0, 0, 0, 2, 0, 4, 0, 0];
        let avgs = [
            4 * 256,
            4 * 256,
            30 * 256,
            10 * 256,
            256,
            256,
            256,
            2 * 256,
            256,
            4 * 256,
            256,
            256,
        ];
        let s_multi = bm25f_plus_raw(
            &entries[1],
            512,
            &lens,
            &avgs,
            sidecar.tfs_for_entry(&entries, 1),
        );
        let s_body = bm25f_plus_raw(&entries[0], 512, &lens, &avgs, None);
        let s_isa = bm25f_plus_raw(&entries[2], 512, &lens, &avgs, None);
        assert!(s_multi > s_body);
        assert!(s_body > s_isa);

        let mut encoded = Vec::new();
        sidecar.encode_into(&mut encoded).expect("encode sidecar");
        let mut off = 0usize;
        let decoded =
            MultiFieldTfSidecar::decode_from(&encoded, &mut off, entries.len().div_ceil(64))
                .expect("decode sidecar");
        assert_eq!(off, encoded.len());
        assert_eq!(decoded, sidecar);
    }

    #[test]
    fn recall_codec_roundtrip_preserves_field_lens_sidecar_and_active_flag() {
        let mut recall = crate::graph_recall::NativeGraphRecall::new();
        recall.set_doc_active(0, true);
        recall
            .index_doc_fields(
                0,
                &[
                    ("scheduler quorum", FIELD_TITLE),
                    ("scheduler quorum value", FIELD_ENTITY),
                    ("scheduler quorum quorum setting", FIELD_BODY),
                ],
            )
            .expect("index active doc");
        recall.set_doc_active(1, false);
        recall
            .index_doc_fields(1, &[("inactive slot", FIELD_TITLE), ("stale", FIELD_BODY)])
            .expect("index inactive doc");
        assert!(!recall.is_doc_active(1));
        recall.finalize_postings().expect("finalize");

        let bytes = recall.encode().expect("encode recall");
        let decoded = crate::graph_recall::NativeGraphRecall::decode(&bytes).expect("decode");
        assert_eq!(decoded.field_lens(), recall.field_lens());
        assert_eq!(decoded.avg_field_len_q8(), recall.avg_field_len_q8());
        assert_eq!(
            decoded.inv_avg_field_len_q16(),
            recall.inv_avg_field_len_q16()
        );
        assert_eq!(decoded.norm_teb(), recall.norm_teb());
        assert_eq!(decoded.postings.sidecar(), recall.postings.sidecar());
        assert!(!decoded.is_doc_active(1));
    }
}
