#[path = "bmp_blocks.rs"]
mod blocks;

use std::cmp::Ordering;

use blocks::{daat_bmp_doc_blocks, taat_bmp_top_k};

use crate::bm25f::{
    BM25F_DEFAULT_AVG_Q8, BM25F_DEFAULT_INV_AVG_Q16, FIELD_MASK_ALL_12, NUM_BM25F_FIELDS,
    best_single_field_weight_q8, bm25f_plus_raw_fast,
};
use crate::graphblas::Q16_ONE;
use crate::postings::{BMP_BLOCK_SIZE, PostingEntry, PostingsIndex, TermBlocks};
use crate::sym_table::SymId;

pub fn bm25_idf_q8(n_docs: u32, df: u32) -> u32 {
    let (n, d) = (f64::from(n_docs.max(1)), f64::from(df.min(n_docs)));
    let s = ((((n - d + 0.5) / (d + 0.5)) + 1.0).ln() * 256.0).round();
    (if s.is_finite() { s as u32 } else { 64 }).clamp(64, 65_535)
}

#[inline]
pub fn len_norm_for(doc_len: u32, avg_doc_len_q8: u32) -> u64 {
    if doc_len == 0 {
        64
    } else {
        64 + (192 * u64::from(doc_len) * 256) / u64::from(avg_doc_len_q8.max(256))
    }
}

#[inline]
pub fn posting_raw_with_len_norm(entry: &PostingEntry, idf_q8: u32, len_norm: u64) -> u64 {
    if entry.tf == 0 {
        return 0;
    }
    let boost = best_single_field_weight_q8(entry.field_mask);
    let tf_eff = ((u64::from(entry.tf) * boost) >> 8).max(1);
    let tf_norm = if tf_eff <= 29_000 && len_norm <= 1_000_000 {
        let te = tf_eff as u32;
        let ln = len_norm as u32;
        let num = te * (563 * 256);
        let den = (te * 256 + ((307 * ln) >> 8)).max(1);
        u64::from(num / den)
    } else {
        (tf_eff * 563 * 256) / (tf_eff * 256 + ((307 * len_norm) >> 8)).max(1)
    };
    u64::from(idf_q8).saturating_mul(tf_norm)
}

pub fn posting_raw_idf_tf(
    entry: &PostingEntry,
    idf_q8: u32,
    doc_len: u32,
    avg_doc_len_q8: u32,
) -> u64 {
    if entry.tf == 0 {
        return 0;
    }
    let len_norm = len_norm_for(doc_len, avg_doc_len_q8);
    posting_raw_with_len_norm(entry, idf_q8, len_norm)
}

pub fn score_posting_q16(
    entry: &PostingEntry,
    idf_q8: u32,
    q_w: u16,
    doc_len: u32,
    avg_doc_len_q8: u32,
) -> u32 {
    if entry.tf == 0 || q_w == 0 {
        return 0;
    }
    let raw = posting_raw_idf_tf(entry, idf_q8, doc_len, avg_doc_len_q8);
    ((raw * u64::from(q_w)) >> 16).min(u64::from(u32::MAX)) as u32
}

#[derive(Clone, Copy, Debug)]
struct BmpCursor {
    tb_idx: usize,
    pos: usize,
    blk: usize,
    cur_doc: u32,
    entries_start: u32,
    q_w: u16,
    idf_q8: u32,
    term_max_ub: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeapItem {
    doc_id: u32,
    score: u32,
}

impl HeapItem {
    fn is_worse_than(self, other: Self) -> bool {
        self.score < other.score || (self.score == other.score && self.doc_id > other.doc_id)
    }
}

#[derive(Clone, Debug, Default)]
pub struct BmpScratch {
    cursors: Vec<BmpCursor>,
    heap: Vec<HeapItem>,
    blk_order: Vec<usize>,
    block_ubs: Vec<u64>,
    doc_block_order: Vec<(u64, u32)>,
    slots: Vec<(u32, u32)>,
    stamp: u32,
    touched: Vec<u32>,
    taat_scores: Vec<u32>,
}

impl BmpScratch {
    pub fn with_capacity(max_terms: usize, max_top_k: usize) -> Self {
        Self {
            cursors: Vec::with_capacity(max_terms.max(16)),
            heap: Vec::with_capacity(max_top_k.max(16)),
            blk_order: Vec::with_capacity(64),
            block_ubs: Vec::with_capacity(256),
            doc_block_order: Vec::with_capacity(256),
            slots: Vec::with_capacity(256),
            stamp: 0,
            touched: Vec::with_capacity(256),
            taat_scores: Vec::with_capacity(256),
        }
    }

    fn next_stamp(&mut self, n_docs: usize) -> u32 {
        if self.slots.len() < n_docs {
            self.slots.resize(n_docs, (0, 0));
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.slots.fill((0, 0));
            self.stamp = 1;
        }
        self.touched.clear();
        self.stamp
    }

    pub fn capacities(&self) -> (usize, usize) {
        (self.cursors.capacity(), self.heap.capacity())
    }

    fn heap_push_top_k(&mut self, item: HeapItem, top_k: usize) -> u32 {
        if top_k == 0 || item.score == 0 {
            return if self.heap.len() >= top_k && top_k > 0 {
                self.heap.first().map_or(0, |h| h.score)
            } else {
                0
            };
        }
        if self.heap.len() < top_k {
            self.heap.push(item);
            let mut idx = self.heap.len() - 1;
            while idx > 0 {
                let parent = (idx - 1) / 2;
                let cur = self.heap.get(idx).copied();
                let par = self.heap.get(parent).copied();
                if let (Some(c), Some(p)) = (cur, par)
                    && p.is_worse_than(c)
                {
                    break;
                }
                self.heap.swap(idx, parent);
                idx = parent;
            }
        } else if let Some(&worst) = self.heap.first()
            && worst.is_worse_than(item)
        {
            if let Some(root) = self.heap.get_mut(0) {
                *root = item;
            }
            let n = self.heap.len();
            let mut idx = 0usize;
            loop {
                let left = idx * 2 + 1;
                let right = left + 1;
                let mut worst_child = idx;
                if let (Some(&w), Some(&l)) = (self.heap.get(worst_child), self.heap.get(left))
                    && l.is_worse_than(w)
                {
                    worst_child = left;
                }
                if let (Some(&w), Some(&r)) = (self.heap.get(worst_child), self.heap.get(right))
                    && r.is_worse_than(w)
                {
                    worst_child = right;
                }
                if worst_child == idx || worst_child >= n {
                    break;
                }
                self.heap.swap(idx, worst_child);
                idx = worst_child;
            }
        }
        if self.heap.len() >= top_k {
            self.heap.first().map_or(0, |h| h.score)
        } else {
            0
        }
    }
}

#[inline]
fn scaled_ub(ub: u64, alpha_q16: u32) -> u64 {
    if alpha_q16 == Q16_ONE {
        ub
    } else {
        (u128::from(ub).saturating_mul(u128::from(alpha_q16)) >> 16).min(u128::from(u64::MAX))
            as u64
    }
}

#[inline]
pub(crate) fn is_doc_active_pub(active_bits: Option<&[u64]>, doc_id: u32) -> bool {
    is_doc_active(active_bits, doc_id)
}

#[inline]
pub(crate) fn doc_len_for_pub(doc_lengths: &[u32], doc_id: u32) -> u32 {
    doc_len_for(doc_lengths, doc_id)
}

#[inline]
fn is_doc_active(active_bits: Option<&[u64]>, doc_id: u32) -> bool {
    let (wi, sh) = ((doc_id as usize) >> 6, doc_id & 63);
    active_bits.is_none_or(|b| b.get(wi).is_some_and(|&w| (w >> sh) & 1 != 0))
}

#[inline]
fn doc_len_for(doc_lengths: &[u32], doc_id: u32) -> u32 {
    if doc_lengths.is_empty() {
        1
    } else {
        doc_lengths
            .get(doc_id as usize)
            .copied()
            .unwrap_or(1)
            .max(1)
    }
}

fn seek_cursor_to(entries: &[PostingEntry], c: &mut BmpCursor, target_doc: u32) -> bool {
    if c.cur_doc >= target_doc {
        return true;
    }
    let slice = entries.get(c.pos..).unwrap_or(&[]);
    let rel = slice.partition_point(|e| e.doc_id < target_doc);
    let next_pos = c.pos.saturating_add(rel);
    if let Some(entry) = entries.get(next_pos) {
        c.pos = next_pos;
        c.blk = next_pos / BMP_BLOCK_SIZE;
        c.cur_doc = entry.doc_id;
        true
    } else {
        false
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BmpQueryContext<'a> {
    pub doc_lengths: &'a [u32],
    pub avg_doc_len_q8: u32,
    pub active_bits: Option<&'a [u64]>,
    pub field_lens: &'a [[u16; NUM_BM25F_FIELDS]],
    pub norm_teb: &'a [[u16; 3]],
    pub avg_field_len_q8: &'a [u32; NUM_BM25F_FIELDS],
    pub inv_avg_field_len_q16: &'a [u32; NUM_BM25F_FIELDS],
}

impl Default for BmpQueryContext<'_> {
    fn default() -> Self {
        Self {
            doc_lengths: &[],
            avg_doc_len_q8: 256,
            active_bits: None,
            field_lens: &[],
            norm_teb: &[],
            avg_field_len_q8: &BM25F_DEFAULT_AVG_Q8,
            inv_avg_field_len_q16: &BM25F_DEFAULT_INV_AVG_Q16,
        }
    }
}

static DEFAULT_FIELD_LENS: [u16; NUM_BM25F_FIELDS] = [1u16; NUM_BM25F_FIELDS];

#[inline(never)]
fn score_tb_entry_bm25f_slow(
    index: &PostingsIndex,
    entries_start: u32,
    rel_idx: usize,
    entry: &PostingEntry,
    idf_q8: u32,
    ctx: &BmpQueryContext<'_>,
) -> u64 {
    let fl = ctx
        .field_lens
        .get(entry.doc_id as usize)
        .unwrap_or(&DEFAULT_FIELD_LENS);
    let mask = entry.field_mask & FIELD_MASK_ALL_12;
    let sidecar = index.sidecar();
    let multi_tfs = if !sidecar.is_empty()
        && entry.tf > 1
        && (mask & (mask - 1)) != 0
        && entry.tf > (mask.count_ones() as u16)
    {
        sidecar.tfs_for_entry(index.all_entries(), (entries_start as usize) + rel_idx)
    } else {
        None
    };
    bm25f_plus_raw_fast(entry, idf_q8, fl, ctx.inv_avg_field_len_q16, multi_tfs)
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn score_tb_entry_bm25f_q16(
    index: &PostingsIndex,
    entries_start: u32,
    rel_idx: usize,
    entry: &PostingEntry,
    idf_q8: u32,
    q_w: u16,
    ctx: &BmpQueryContext<'_>,
) -> u32 {
    if entry.tf == 0 || q_w == 0 {
        return 0;
    }
    let mask = entry.field_mask;
    let raw = if mask == crate::bm25f::FIELD_TRIGRAM && entry.tf == 1 {
        u64::from(idf_q8) * crate::bm25f::TRIGRAM_TF1_Q8
    } else if let Some(&nt) = ctx.norm_teb.get(entry.doc_id as usize) {
        if mask == crate::bm25f::FIELD_BODY && entry.tf <= 8 && nt[2] < u16::MAX {
            crate::bm25f::bm25f_plus_single_norm_q8(
                idf_q8,
                2,
                u32::from(entry.tf),
                u32::from(nt[2]),
            )
        } else if mask == crate::bm25f::FIELD_ENTITY && entry.tf <= 8 && nt[1] < u16::MAX {
            crate::bm25f::bm25f_plus_single_norm_q8(
                idf_q8,
                1,
                u32::from(entry.tf),
                u32::from(nt[1]),
            )
        } else if mask == (crate::bm25f::FIELD_ENTITY | crate::bm25f::FIELD_BODY)
            && entry.tf <= 2
            && nt[1] < u16::MAX
            && nt[2] < u16::MAX
        {
            crate::bm25f::bm25f_plus_pair_norm_q8(idf_q8, 1, u32::from(nt[1]), 2, u32::from(nt[2]))
        } else if mask == crate::bm25f::FIELD_TITLE && entry.tf <= 8 && nt[0] < u16::MAX {
            crate::bm25f::bm25f_plus_single_norm_q8(
                idf_q8,
                0,
                u32::from(entry.tf),
                u32::from(nt[0]),
            )
        } else {
            score_tb_entry_bm25f_slow(index, entries_start, rel_idx, entry, idf_q8, ctx)
        }
    } else {
        score_tb_entry_bm25f_slow(index, entries_start, rel_idx, entry, idf_q8, ctx)
    };
    ((raw * u64::from(q_w)) >> 16).min(u64::from(u32::MAX)) as u32
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn score_tb_entry_q16(
    index: &PostingsIndex,
    entries_start: u32,
    rel_idx: usize,
    entry: &PostingEntry,
    idf_q8: u32,
    q_w: u16,
    ctx: &BmpQueryContext<'_>,
    avg_q8: u32,
) -> u32 {
    if !ctx.field_lens.is_empty() {
        score_tb_entry_bm25f_q16(index, entries_start, rel_idx, entry, idf_q8, q_w, ctx)
    } else {
        let dlen = doc_len_for(ctx.doc_lengths, entry.doc_id);
        score_posting_q16(entry, idf_q8, q_w, dlen, avg_q8)
    }
}

pub fn daat_bmp_top_k(
    index: &PostingsIndex,
    terms: &[(SymId, u16)],
    ctx: &BmpQueryContext<'_>,
    alpha_q16: u32,
    top_k: usize,
    scratch: &mut BmpScratch,
    out: &mut Vec<(u32, u32)>,
) {
    out.clear();
    scratch.cursors.clear();
    scratch.heap.clear();
    if terms.is_empty() || top_k == 0 {
        return;
    }

    let n_docs = index.doc_count().max(1);
    let avg_q8 = ctx.avg_doc_len_q8.max(256);
    let mut tbs = Vec::with_capacity(terms.len());

    for &(tid, q_w) in terms {
        if q_w == 0 {
            continue;
        }
        let Some((tb, entries_start)) = index.term_blocks_with_start(tid) else {
            continue;
        };
        let Some(first) = tb.entries.first() else {
            continue;
        };
        let idf_q8 = bm25_idf_q8(n_docs, tb.entries.len() as u32);
        let max_blk_q16 = tb.block_max_score_q16.iter().copied().max().unwrap_or(0);
        let term_max_ub =
            ((u64::from(max_blk_q16) * u64::from(q_w)) >> 8).min(u64::from(u32::MAX)) as u32;
        if term_max_ub == 0 {
            continue;
        }
        let tb_idx = tbs.len();
        tbs.push(tb);
        scratch.cursors.push(BmpCursor {
            tb_idx,
            pos: 0,
            blk: 0,
            cur_doc: first.doc_id,
            entries_start,
            q_w,
            idf_q8,
            term_max_ub,
        });
    }

    let mut thresh = 0u32;

    if scratch.cursors.len() == 1
        && let Some(c) = scratch.cursors.first().copied()
        && let Some(tb) = tbs.get(c.tb_idx).copied()
    {
        if tb.block_max_score_q16.len() > 2 {
            scratch.blk_order.clear();
            scratch.blk_order.extend(0..tb.block_max_score_q16.len());
            scratch.blk_order.sort_unstable_by(|&a, &b| {
                let sa = tb.block_max_score_q16.get(a).copied().unwrap_or(0);
                let sb = tb.block_max_score_q16.get(b).copied().unwrap_or(0);
                sb.cmp(&sa).then_with(|| a.cmp(&b))
            });
            for idx in 0..scratch.blk_order.len() {
                let Some(&b) = scratch.blk_order.get(idx) else {
                    continue;
                };
                let blk_max = tb.block_max_score_q16.get(b).copied().unwrap_or(0);
                let blk_ub = (u64::from(blk_max) * u64::from(c.q_w)) >> 8;
                let ub_scaled = scaled_ub(blk_ub, alpha_q16);
                if ub_scaled < u64::from(thresh) {
                    break;
                }
                let s = b.saturating_mul(BMP_BLOCK_SIZE);
                let e = s.saturating_add(BMP_BLOCK_SIZE).min(tb.entries.len());
                let use_bm25f = !ctx.field_lens.is_empty();
                for (rel_off, entry) in tb.entries.get(s..e).unwrap_or(&[]).iter().enumerate() {
                    if is_doc_active(ctx.active_bits, entry.doc_id) {
                        let sc = if use_bm25f {
                            score_tb_entry_q16(
                                index,
                                c.entries_start,
                                s + rel_off,
                                entry,
                                c.idf_q8,
                                c.q_w,
                                ctx,
                                avg_q8,
                            )
                        } else {
                            let dlen = doc_len_for(ctx.doc_lengths, entry.doc_id);
                            score_posting_q16(entry, c.idf_q8, c.q_w, dlen, avg_q8)
                        };
                        if sc > 0 {
                            thresh = scratch.heap_push_top_k(
                                HeapItem {
                                    doc_id: entry.doc_id,
                                    score: sc,
                                },
                                top_k,
                            );
                        }
                    }
                }
            }
        } else {
            let use_bm25f = !ctx.field_lens.is_empty();
            for (b, &blk_max) in tb.block_max_score_q16.iter().enumerate() {
                let blk_ub = (u64::from(blk_max) * u64::from(c.q_w)) >> 8;
                let ub_scaled = scaled_ub(blk_ub, alpha_q16);
                let full = scratch.heap.len() >= top_k;
                if if full {
                    ub_scaled <= u64::from(thresh)
                } else {
                    ub_scaled < u64::from(thresh)
                } {
                    continue;
                }
                let s = b.saturating_mul(BMP_BLOCK_SIZE);
                let e = s.saturating_add(BMP_BLOCK_SIZE).min(tb.entries.len());
                for (rel_off, entry) in tb.entries.get(s..e).unwrap_or(&[]).iter().enumerate() {
                    if is_doc_active(ctx.active_bits, entry.doc_id) {
                        let sc = if use_bm25f {
                            score_tb_entry_q16(
                                index,
                                c.entries_start,
                                s + rel_off,
                                entry,
                                c.idf_q8,
                                c.q_w,
                                ctx,
                                avg_q8,
                            )
                        } else {
                            let dlen = doc_len_for(ctx.doc_lengths, entry.doc_id);
                            score_posting_q16(entry, c.idf_q8, c.q_w, dlen, avg_q8)
                        };
                        if sc > 0 {
                            thresh = scratch.heap_push_top_k(
                                HeapItem {
                                    doc_id: entry.doc_id,
                                    score: sc,
                                },
                                top_k,
                            );
                        }
                    }
                }
            }
        }
        for item in &scratch.heap {
            out.push((item.doc_id, item.score));
        }
        out.sort_unstable_by(|a, b| match b.1.cmp(&a.1) {
            Ordering::Equal => a.0.cmp(&b.0),
            other => other,
        });
        return;
    }

    if scratch.cursors.len() >= 2 {
        let min_df = tbs
            .iter()
            .map(|tb| tb.entries.len())
            .min()
            .unwrap_or(usize::MAX);
        let num_doc_blocks = (n_docs as usize).div_ceil(BMP_BLOCK_SIZE);
        if (alpha_q16 < Q16_ONE && min_df <= 128) || num_doc_blocks == 0 || num_doc_blocks > 2048 {
            taat_bmp_top_k(
                index,
                &tbs,
                ctx,
                alpha_q16,
                top_k,
                n_docs as usize,
                avg_q8,
                scratch,
                out,
            );
        } else {
            daat_bmp_doc_blocks(
                index,
                &tbs,
                ctx,
                alpha_q16,
                top_k,
                num_doc_blocks,
                avg_q8,
                scratch,
                out,
            );
        }
        return;
    }

    while !scratch.cursors.is_empty() {
        if !scratch.cursors.is_sorted_by_key(|c| c.cur_doc) {
            if scratch.cursors.len() <= 16 {
                for i in 1..scratch.cursors.len() {
                    let mut j = i;
                    while j > 0 && scratch.cursors[j - 1].cur_doc > scratch.cursors[j].cur_doc {
                        scratch.cursors.swap(j - 1, j);
                        j -= 1;
                    }
                }
            } else {
                scratch.cursors.sort_unstable_by_key(|c| c.cur_doc);
            }
        }

        let heap_full = scratch.heap.len() >= top_k;
        let mut acc_ub = 0u64;
        let mut pivot_idx = None;
        for (i, c) in scratch.cursors.iter().enumerate() {
            acc_ub = acc_ub.saturating_add(u64::from(c.term_max_ub));
            let s_ub = scaled_ub(acc_ub, alpha_q16);
            if if heap_full {
                s_ub > u64::from(thresh)
            } else {
                s_ub >= u64::from(thresh)
            } {
                pivot_idx = Some(i);
                break;
            }
        }
        let Some(p_idx) = pivot_idx else {
            break;
        };
        let Some(pivot_doc) = scratch.cursors.get(p_idx).map(|c| c.cur_doc) else {
            break;
        };
        let mut pivot_end = p_idx + 1;
        while let Some(c) = scratch.cursors.get(pivot_end) {
            if c.cur_doc == pivot_doc {
                pivot_end += 1;
            } else {
                break;
            }
        }

        let mut bmw_ub = 0u64;
        let mut min_blk_end = u32::MAX;
        for c in scratch.cursors.get(..pivot_end).unwrap_or(&[]) {
            if let Some(tb) = tbs.get(c.tb_idx).copied() {
                let b = if tb
                    .block_last_doc
                    .get(c.blk)
                    .is_some_and(|&ld| ld >= pivot_doc)
                {
                    c.blk
                } else {
                    let b_rel = tb
                        .block_last_doc
                        .get(c.blk..)
                        .unwrap_or(&[])
                        .partition_point(|&ld| ld < pivot_doc);
                    c.blk.saturating_add(b_rel)
                };
                if let (Some(&b_score), Some(&b_last)) =
                    (tb.block_max_score_q16.get(b), tb.block_last_doc.get(b))
                {
                    let ub = (u64::from(b_score) * u64::from(c.q_w)) >> 8;
                    bmw_ub = bmw_ub.saturating_add(ub);
                    min_blk_end = min_blk_end.min(b_last);
                }
            }
        }

        let bmw_scaled = scaled_ub(bmw_ub, alpha_q16);
        let can_prune = if heap_full {
            bmw_scaled <= u64::from(thresh)
        } else {
            bmw_scaled < u64::from(thresh)
        };
        if can_prune {
            let next_after = scratch
                .cursors
                .get(pivot_end)
                .map_or(u32::MAX, |c| c.cur_doc);
            let safe_target = min_blk_end
                .saturating_add(1)
                .min(next_after)
                .max(pivot_doc.saturating_add(1));

            let mut idx = 0usize;
            while idx < scratch.cursors.len() {
                let needs_seek = scratch
                    .cursors
                    .get(idx)
                    .is_some_and(|c| c.cur_doc < safe_target);
                if !needs_seek {
                    idx += 1;
                    continue;
                }
                let alive = if let Some(c) = scratch.cursors.get_mut(idx)
                    && let Some(tb) = tbs.get(c.tb_idx).copied()
                {
                    seek_cursor_to(tb.entries, c, safe_target)
                } else {
                    false
                };
                if alive {
                    idx += 1;
                } else {
                    scratch.cursors.swap_remove(idx);
                }
            }
            continue;
        }

        let first_doc = scratch.cursors.first().map_or(u32::MAX, |c| c.cur_doc);
        if first_doc == pivot_doc {
            let active = is_doc_active(ctx.active_bits, pivot_doc);
            let len_norm = if active && ctx.field_lens.is_empty() {
                len_norm_for(doc_len_for(ctx.doc_lengths, pivot_doc), avg_q8)
            } else {
                64
            };
            let mut total_score = 0u32;
            let mut any_exhausted = false;
            for c in scratch.cursors.get_mut(..pivot_end).unwrap_or(&mut []) {
                if let Some(tb) = tbs.get(c.tb_idx).copied() {
                    if active && let Some(e) = tb.entries.get(c.pos) {
                        let delta = if !ctx.field_lens.is_empty() {
                            score_tb_entry_q16(
                                index,
                                c.entries_start,
                                c.pos,
                                e,
                                c.idf_q8,
                                c.q_w,
                                ctx,
                                avg_q8,
                            )
                        } else {
                            let raw = posting_raw_with_len_norm(e, c.idf_q8, len_norm);
                            ((raw * u64::from(c.q_w)) >> 16).min(u64::from(u32::MAX)) as u32
                        };
                        total_score = total_score.saturating_add(delta);
                    }
                    c.pos += 1;
                    if let Some(next_e) = tb.entries.get(c.pos) {
                        c.blk = c.pos / BMP_BLOCK_SIZE;
                        c.cur_doc = next_e.doc_id;
                    } else {
                        c.cur_doc = u32::MAX;
                        any_exhausted = true;
                    }
                } else {
                    c.cur_doc = u32::MAX;
                    any_exhausted = true;
                }
            }
            if any_exhausted {
                scratch.cursors.retain(|c| c.cur_doc != u32::MAX);
            }
            if active && total_score > 0 {
                thresh = scratch.heap_push_top_k(
                    HeapItem {
                        doc_id: pivot_doc,
                        score: total_score,
                    },
                    top_k,
                );
            }
        } else {
            let mut idx = 0usize;
            while idx < scratch.cursors.len() {
                let needs_seek = scratch
                    .cursors
                    .get(idx)
                    .is_some_and(|c| c.cur_doc < pivot_doc);
                if !needs_seek {
                    idx += 1;
                    continue;
                }
                let alive = if let Some(c) = scratch.cursors.get_mut(idx)
                    && let Some(tb) = tbs.get(c.tb_idx).copied()
                {
                    seek_cursor_to(tb.entries, c, pivot_doc)
                } else {
                    false
                };
                if alive {
                    idx += 1;
                } else {
                    scratch.cursors.swap_remove(idx);
                }
            }
        }
    }

    for item in &scratch.heap {
        out.push((item.doc_id, item.score));
    }
    out.sort_unstable_by(|a, b| match b.1.cmp(&a.1) {
        Ordering::Equal => a.0.cmp(&b.0),
        other => other,
    });
}

pub fn daat_exhaustive_top_k(
    index: &PostingsIndex,
    terms: &[(SymId, u16)],
    ctx: &BmpQueryContext<'_>,
    top_k: usize,
    out: &mut Vec<(u32, u32)>,
) {
    out.clear();
    if terms.is_empty() || top_k == 0 {
        return;
    }

    let n_docs = index.doc_count().max(1);
    let avg_q8 = ctx.avg_doc_len_q8.max(256);
    let mut lists: Vec<(u32, TermBlocks<'_>, usize, u16, u32)> = Vec::with_capacity(terms.len());
    for &(tid, q_w) in terms {
        if q_w == 0 {
            continue;
        }
        if let Some((tb, entries_start)) = index.term_blocks_with_start(tid)
            && !tb.entries.is_empty()
        {
            let idf = bm25_idf_q8(n_docs, tb.entries.len() as u32);
            lists.push((entries_start, tb, 0usize, q_w, idf));
        }
    }

    while !lists.is_empty() {
        let mut min_doc = u32::MAX;
        for (_, tb, pos, ..) in &lists {
            if let Some(e) = tb.entries.get(*pos) {
                min_doc = min_doc.min(e.doc_id);
            }
        }
        if min_doc == u32::MAX {
            break;
        }
        let active = is_doc_active(ctx.active_bits, min_doc);
        let mut total_score = 0u32;
        let mut idx = 0usize;
        while idx < lists.len() {
            let mut keep = false;
            if let Some((entries_start, tb, pos, q_w, idf)) = lists.get_mut(idx) {
                if let Some(e) = tb.entries.get(*pos)
                    && e.doc_id == min_doc
                {
                    if active {
                        total_score = total_score.saturating_add(score_tb_entry_q16(
                            index,
                            *entries_start,
                            *pos,
                            e,
                            *idf,
                            *q_w,
                            ctx,
                            avg_q8,
                        ));
                    }
                    *pos += 1;
                }
                keep = *pos < tb.entries.len();
            }
            if keep {
                idx += 1;
            } else {
                lists.swap_remove(idx);
            }
        }
        if active && total_score > 0 {
            out.push((min_doc, total_score));
        }
    }

    out.sort_unstable_by(|a, b| match b.1.cmp(&a.1) {
        Ordering::Equal => a.0.cmp(&b.0),
        other => other,
    });
    out.truncate(top_k);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EngineResult;

    #[test]
    fn daat_bmp_exact_equivalence_at_alpha_one() -> EngineResult<()> {
        let mut index = PostingsIndex::new();
        let num_docs = 640u32;
        let num_terms = 16u32;
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut doc_lengths = vec![10u32; num_docs as usize];

        for doc_id in 0..num_docs {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            if let Some(dl) = doc_lengths.get_mut(doc_id as usize) {
                *dl = 8 + ((state >> 8) as u32 % 40);
            }
            for t in 0..num_terms {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                if (state >> 60) < 5 {
                    let tf = 1 + ((state >> 16) as u16 % 5);
                    let mask = 1u16 << ((state >> 24) as u16 % 4);
                    index.add_posting(SymId(t), doc_id, tf, mask)?;
                }
            }
        }
        index.finalize()?;
        let avg_q8 = 256 * 28;
        index.recompute_block_max_scores(&doc_lengths, avg_q8);

        let mut active_bits = vec![u64::MAX; (num_docs as usize).div_ceil(64)];
        for d in (0..num_docs).step_by(11) {
            let wi = (d as usize) >> 6;
            if let Some(w) = active_bits.get_mut(wi) {
                *w &= !(1u64 << (d & 63));
            }
        }

        let ctx = BmpQueryContext {
            doc_lengths: &doc_lengths,
            avg_doc_len_q8: avg_q8,
            active_bits: Some(&active_bits),
            ..BmpQueryContext::default()
        };
        let mut scratch = BmpScratch::with_capacity(16, 32);
        let mut bmp_out = Vec::with_capacity(32);
        let mut ref_out = Vec::with_capacity(32);

        for trial in 0..80u32 {
            let mut q = Vec::new();
            let q_len = 2 + (trial % 5);
            for j in 0..q_len {
                let tid = SymId((trial.wrapping_mul(5).wrapping_add(j * 3)) % num_terms);
                let w = if j == 0 { 256u16 } else { 144u16 };
                q.push((tid, w));
            }
            let top_k = match trial % 4 {
                0 => 1,
                1 => 5,
                2 => 10,
                _ => 24,
            };
            daat_bmp_top_k(&index, &q, &ctx, Q16_ONE, top_k, &mut scratch, &mut bmp_out);
            daat_exhaustive_top_k(&index, &q, &ctx, top_k, &mut ref_out);
            assert_eq!(bmp_out, ref_out, "BMP mismatch on trial {trial}");
        }

        let caps_before = scratch.capacities();
        let out_cap_before = bmp_out.capacity();
        let q = [(SymId(0), 256u16), (SymId(1), 256u16), (SymId(2), 144u16)];
        for _ in 0..200 {
            daat_bmp_top_k(&index, &q, &ctx, Q16_ONE, 10, &mut scratch, &mut bmp_out);
            assert_eq!(scratch.capacities(), caps_before);
            assert_eq!(bmp_out.capacity(), out_cap_before);
        }

        Ok(())
    }

    #[test]
    fn daat_bmp_12field_bm25f_plus_exact_equivalence() -> EngineResult<()> {
        let mut index = PostingsIndex::new();
        let num_docs = 256u32;
        let num_terms = 12u32;
        let mut state = 0x517c_c1b7_2722_0a95u64;
        let mut doc_lengths = vec![10u32; num_docs as usize];
        let mut field_lens = vec![[0u16; NUM_BM25F_FIELDS]; num_docs as usize];

        for doc_id in 0..num_docs {
            let mut total = 0u32;
            for t in 0..num_terms {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                if (state >> 60) < 6 {
                    let mut ftfs = [0u16; NUM_BM25F_FIELDS];
                    let f1 = ((state >> 16) as usize) % NUM_BM25F_FIELDS;
                    let tf1 = 1 + ((state >> 24) as u16 % 3);
                    ftfs[f1] = tf1;
                    field_lens[doc_id as usize][f1] =
                        field_lens[doc_id as usize][f1].saturating_add(tf1);
                    total += u32::from(tf1);
                    if (state >> 32) & 1 == 1 {
                        let f2 = (f1 + 1 + ((state >> 40) as usize % 5)) % NUM_BM25F_FIELDS;
                        let tf2 = 1 + ((state >> 48) as u16 % 2);
                        ftfs[f2] = tf2;
                        field_lens[doc_id as usize][f2] =
                            field_lens[doc_id as usize][f2].saturating_add(tf2);
                        total += u32::from(tf2);
                    }
                    index.add_posting_fields(SymId(t), doc_id, &ftfs)?;
                }
            }
            doc_lengths[doc_id as usize] = total.max(1);
        }
        let avg_fl = crate::bm25f::compute_avg_field_lens_q8(&field_lens);
        let inv_avg_fl = crate::bm25f::compute_inv_avg_field_lens_q16(&avg_fl);
        let _ = index.finalize_with_field_docs(&doc_lengths, 256 * 12, &field_lens, &avg_fl)?;
        assert!(!index.sidecar().is_empty());

        let norm_teb = crate::bm25f::compute_norm_teb_q8(&field_lens, &inv_avg_fl);
        let ctx = BmpQueryContext {
            doc_lengths: &doc_lengths,
            avg_doc_len_q8: 256 * 12,
            active_bits: None,
            field_lens: &field_lens,
            norm_teb: &norm_teb,
            avg_field_len_q8: &avg_fl,
            inv_avg_field_len_q16: &inv_avg_fl,
        };
        let mut scratch = BmpScratch::with_capacity(12, 32);
        let mut bmp_out = Vec::new();
        let mut ref_out = Vec::new();
        for trial in 0..40u32 {
            let q = [
                (SymId(trial % num_terms), 256u16),
                (SymId((trial + 3) % num_terms), 200u16),
                (SymId((trial + 5) % num_terms), 140u16),
            ];
            let k = 1 + ((trial as usize) % 16);
            daat_bmp_top_k(&index, &q, &ctx, Q16_ONE, k, &mut scratch, &mut bmp_out);
            daat_exhaustive_top_k(&index, &q, &ctx, k, &mut ref_out);
            assert_eq!(
                bmp_out, ref_out,
                "12-field BM25F+ mismatch on trial {trial}"
            );
        }
        Ok(())
    }

    fn build_strong_intersect_fixture() -> EngineResult<(PostingsIndex, Vec<u32>, u32)> {
        // 320 docs so production-like alpha_q16 (45_875 ~= 0.70) triggers TAAT BMP
        // (min_df = 3 <= 128) and term 1 has df = 40 > 24 with touched.len() * 2 < 40.
        let num_docs = 320usize;
        let mut index = PostingsIndex::new();
        let mut doc_lengths = vec![20u32; num_docs];
        // Term 0 (rare, df = 3): doc 0 has high score (>= 800), docs 1 & 2 are long/low-score.
        doc_lengths[0] = 6;
        doc_lengths[1] = 160;
        doc_lengths[2] = 160;
        index.add_posting(SymId(0), 0, 8, 1)?;
        index.add_posting(SymId(0), 1, 1, 1)?;
        index.add_posting(SymId(0), 2, 1, 1)?;

        // Term 1 (broader, df = 40): disjoint docs 10..50; doc 49 is a strong gold match.
        for doc_id in 10..50u32 {
            let tf = if doc_id == 49 { 10 } else { 1 };
            if doc_id == 49 {
                doc_lengths[doc_id as usize] = 6;
            }
            index.add_posting(SymId(1), doc_id, tf, 1)?;
        }
        // Term 2 (low-weight filler term) to ensure multi-doc corpus IDF is realistic.
        for doc_id in 50..300u32 {
            index.add_posting(SymId(2), doc_id, 1, 1)?;
        }
        index.finalize()?;
        let avg_q8 = 256 * 20;
        index.recompute_block_max_scores(&doc_lengths, avg_q8);
        Ok((index, doc_lengths, avg_q8))
    }

    #[test]
    fn taat_bmp_a1_does_not_drop_later_term_under_strong_intersect_trigger() -> EngineResult<()> {
        let (index, doc_lengths, avg_q8) = build_strong_intersect_fixture()?;
        let ctx = BmpQueryContext {
            doc_lengths: &doc_lengths,
            avg_doc_len_q8: avg_q8,
            ..BmpQueryContext::default()
        };
        let q = [(SymId(0), 256u16), (SymId(1), 256u16)];
        let mut scratch = BmpScratch::with_capacity(8, 32);
        let mut bmp_out = Vec::new();
        let mut ref_out = Vec::new();

        // Production approximate alpha_q16 = 45_875 (< Q16_ONE) previously activated
        // `strong_intersect` and skipped all new docs from Term 1.
        daat_bmp_top_k(&index, &q, &ctx, 45_875, 8, &mut scratch, &mut bmp_out);
        daat_exhaustive_top_k(&index, &q, &ctx, 8, &mut ref_out);

        assert!(
            bmp_out.iter().any(|&(doc_id, _)| doc_id == 49),
            "gold doc 49 from later term must not be dropped by premature strong_intersect: bmp={bmp_out:?}, ref={ref_out:?}"
        );
        assert_eq!(
            bmp_out.len(),
            8,
            "top_k=8 must fill all 8 slots: {bmp_out:?}"
        );
        Ok(())
    }

    #[test]
    fn taat_bmp_a1_never_skips_new_docs_when_top_k_unfilled() -> EngineResult<()> {
        let (index, doc_lengths, avg_q8) = build_strong_intersect_fixture()?;
        let ctx = BmpQueryContext {
            doc_lengths: &doc_lengths,
            avg_doc_len_q8: avg_q8,
            ..BmpQueryContext::default()
        };
        let q = [(SymId(0), 256u16), (SymId(1), 256u16)];
        let mut scratch = BmpScratch::with_capacity(8, 32);
        let mut bmp_out = Vec::new();

        // Term 0 only touches 3 docs while top_k = 12. Even with aggressive alpha_q16,
        // no new docs from Term 1 may be skipped before top_k is actually filled.
        daat_bmp_top_k(&index, &q, &ctx, 20_000, 12, &mut scratch, &mut bmp_out);
        assert_eq!(
            bmp_out.len(),
            12,
            "unfilled top_k must admit later-term candidates until top_k is full: {bmp_out:?}"
        );
        assert!(
            bmp_out.iter().any(|&(doc_id, _)| doc_id == 49),
            "gold doc 49 must enter when top_k is unfilled: {bmp_out:?}"
        );
        Ok(())
    }

    #[test]
    fn taat_bmp_a1_top_k_full_admits_beating_candidate_and_preserves_ub_pruning() -> EngineResult<()>
    {
        let (index, doc_lengths, avg_q8) = build_strong_intersect_fixture()?;
        let ctx = BmpQueryContext {
            doc_lengths: &doc_lengths,
            avg_doc_len_q8: avg_q8,
            ..BmpQueryContext::default()
        };
        let q = [(SymId(0), 256u16), (SymId(1), 256u16)];
        let mut scratch = BmpScratch::with_capacity(8, 32);
        let mut bmp_out = Vec::new();
        let mut ref_out = Vec::new();

        // top_k = 3 is filled by Term 0 (docs 0, 1, 2), with weak kth (docs 1, 2).
        // Term 1's gold doc 49 beats docs 1 & 2 even after alpha scaling and must win top-3.
        daat_bmp_top_k(&index, &q, &ctx, 45_875, 3, &mut scratch, &mut bmp_out);
        daat_exhaustive_top_k(&index, &q, &ctx, 3, &mut ref_out);
        assert_eq!(bmp_out.len(), 3);
        assert!(
            bmp_out.iter().any(|&(doc_id, _)| doc_id == 49),
            "top_k full must admit Term 1 doc 49 when upper bound beats kth: bmp={bmp_out:?}, ref={ref_out:?}"
        );
        assert_eq!(
            bmp_out[0].0, 0,
            "doc 0 (highest IDF rare term + tf=8) remains top-1"
        );
        assert_eq!(
            bmp_out[1].0, 49,
            "doc 49 must displace weak Term 0 docs (1, 2) into top-2: {bmp_out:?}"
        );

        // When Term 1's scaled upper bound genuinely cannot beat a high kth (top_k = 1,
        // kth = doc 0's high score, low weight on Term 1), normal UB pruning skips safely.
        let q_low_t1 = [(SymId(0), 256u16), (SymId(1), 16u16)];
        daat_bmp_top_k(
            &index,
            &q_low_t1,
            &ctx,
            Q16_ONE,
            1,
            &mut scratch,
            &mut bmp_out,
        );
        daat_exhaustive_top_k(&index, &q_low_t1, &ctx, 1, &mut ref_out);
        assert_eq!(bmp_out, ref_out);
        assert_eq!(bmp_out[0].0, 0);
        Ok(())
    }
}
