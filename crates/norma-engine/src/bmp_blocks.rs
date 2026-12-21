use std::cmp::Ordering;

use super::{
    BMP_BLOCK_SIZE, BmpQueryContext, BmpScratch, HeapItem, Q16_ONE, doc_len_for, is_doc_active,
    len_norm_for, posting_raw_with_len_norm, scaled_ub, score_posting_q16,
    score_tb_entry_bm25f_q16,
};
use crate::postings::{PostingsIndex, TermBlocks};

#[allow(clippy::too_many_arguments)]
pub(super) fn taat_bmp_top_k(
    index: &PostingsIndex,
    tbs: &[TermBlocks<'_>],
    ctx: &BmpQueryContext<'_>,
    alpha_q16: u32,
    top_k: usize,
    n_docs: usize,
    avg_q8: u32,
    scratch: &mut BmpScratch,
    out: &mut Vec<(u32, u32)>,
) {
    scratch
        .cursors
        .sort_unstable_by_key(|c| tbs.get(c.tb_idx).map_or(usize::MAX, |tb| tb.entries.len()));

    let mut rem_ub = 0u64;
    for c in &scratch.cursors {
        rem_ub = rem_ub.saturating_add(u64::from(c.term_max_ub));
    }

    let stamp = scratch.next_stamp(n_docs);
    let m = scratch.cursors.len();
    let mut thresh = 0u32;
    let mut best_score = 0u32;

    for t_idx in 0..m {
        let Some(c) = scratch.cursors.get(t_idx).copied() else {
            continue;
        };
        let Some(tb) = tbs.get(c.tb_idx).copied() else {
            continue;
        };
        rem_ub = rem_ub.saturating_sub(u64::from(c.term_max_ub));
        let best_thresh = if c.q_w >= 256 { 800 } else { 450 };
        let strong_intersect = alpha_q16 < Q16_ONE
            && t_idx >= 1
            && tb.entries.len() > 24
            && !scratch.touched.is_empty()
            && best_score >= best_thresh
            && scratch.touched.len().saturating_mul(2) < tb.entries.len();
        let skip_new = strong_intersect
            || (thresh > 0
                && scaled_ub(u64::from(c.term_max_ub).saturating_add(rem_ub), alpha_q16)
                    < u64::from(thresh));

        let use_bm25f = !ctx.field_lens.is_empty();
        if skip_new && scratch.touched.len().saturating_mul(12) < tb.entries.len() {
            for i in 0..scratch.touched.len() {
                let Some(&doc_id) = scratch.touched.get(i) else {
                    continue;
                };
                let (slice, slice_base) = if tb.entries.len() <= BMP_BLOCK_SIZE {
                    (tb.entries, 0usize)
                } else {
                    let pb = tb.block_last_doc.partition_point(|&ld| ld < doc_id);
                    if pb >= tb.block_max_score_q16.len() {
                        continue;
                    }
                    let s = pb.saturating_mul(BMP_BLOCK_SIZE);
                    let e = s.saturating_add(BMP_BLOCK_SIZE).min(tb.entries.len());
                    (tb.entries.get(s..e).unwrap_or(&[]), s)
                };
                if let Ok(rel) = slice.binary_search_by_key(&doc_id, |entry| entry.doc_id)
                    && let Some(entry) = slice.get(rel)
                {
                    let sc = if use_bm25f {
                        score_tb_entry_bm25f_q16(
                            index,
                            c.entries_start,
                            slice_base + rel,
                            entry,
                            c.idf_q8,
                            c.q_w,
                            ctx,
                        )
                    } else {
                        let dlen = doc_len_for(ctx.doc_lengths, doc_id);
                        score_posting_q16(entry, c.idf_q8, c.q_w, dlen, avg_q8)
                    };
                    if sc > 0
                        && let Some(slot) = scratch.slots.get_mut(doc_id as usize)
                    {
                        slot.1 = slot.1.saturating_add(sc);
                        best_score = best_score.max(slot.1);
                    }
                }
            }
        } else if skip_new {
            for (rel_idx, entry) in tb.entries.iter().enumerate() {
                let d = entry.doc_id as usize;
                let Some(slot) = scratch.slots.get_mut(d) else {
                    continue;
                };
                if slot.0 != stamp {
                    continue;
                }
                let sc = if use_bm25f {
                    score_tb_entry_bm25f_q16(
                        index,
                        c.entries_start,
                        rel_idx,
                        entry,
                        c.idf_q8,
                        c.q_w,
                        ctx,
                    )
                } else {
                    let dlen = doc_len_for(ctx.doc_lengths, entry.doc_id);
                    score_posting_q16(entry, c.idf_q8, c.q_w, dlen, avg_q8)
                };
                if sc > 0 {
                    slot.1 = slot.1.saturating_add(sc);
                    best_score = best_score.max(slot.1);
                }
            }
        } else {
            let num_blocks: usize = tb.block_max_score_q16.len().max(1);
            for pb in 0..num_blocks {
                let blk_max = tb.block_max_score_q16.get(pb).copied().unwrap_or(0);
                let blk_ub = (u64::from(blk_max) * u64::from(c.q_w)) >> 8;
                let blk_skip_new = thresh > 0
                    && !tb.block_max_score_q16.is_empty()
                    && scaled_ub(blk_ub.saturating_add(rem_ub), alpha_q16) < u64::from(thresh);
                let s = pb.saturating_mul(BMP_BLOCK_SIZE);
                let e = s.saturating_add(BMP_BLOCK_SIZE).min(tb.entries.len());
                if use_bm25f {
                    for (rel_off, entry) in tb.entries.get(s..e).unwrap_or(&[]).iter().enumerate() {
                        let d = entry.doc_id as usize;
                        let seen = scratch.slots.get(d).is_some_and(|slot| slot.0 == stamp);
                        if blk_skip_new && !seen {
                            continue;
                        }
                        if !seen && !is_doc_active(ctx.active_bits, entry.doc_id) {
                            continue;
                        }
                        let sc = score_tb_entry_bm25f_q16(
                            index,
                            c.entries_start,
                            s + rel_off,
                            entry,
                            c.idf_q8,
                            c.q_w,
                            ctx,
                        );
                        if sc == 0 {
                            continue;
                        }
                        if seen {
                            if let Some(slot) = scratch.slots.get_mut(d) {
                                slot.1 = slot.1.saturating_add(sc);
                                best_score = best_score.max(slot.1);
                            }
                        } else if (thresh == 0
                            || scaled_ub(u64::from(sc).saturating_add(rem_ub), alpha_q16)
                                >= u64::from(thresh))
                            && let Some(slot) = scratch.slots.get_mut(d)
                        {
                            *slot = (stamp, sc);
                            best_score = best_score.max(sc);
                            scratch.touched.push(entry.doc_id);
                        }
                    }
                } else {
                    for entry in tb.entries.get(s..e).unwrap_or(&[]) {
                        let d = entry.doc_id as usize;
                        let seen = scratch.slots.get(d).is_some_and(|slot| slot.0 == stamp);
                        if blk_skip_new && !seen {
                            continue;
                        }
                        if !seen && !is_doc_active(ctx.active_bits, entry.doc_id) {
                            continue;
                        }
                        let dlen = doc_len_for(ctx.doc_lengths, entry.doc_id);
                        let ln = len_norm_for(dlen, avg_q8);
                        let raw = posting_raw_with_len_norm(entry, c.idf_q8, ln);
                        let sc = ((raw * u64::from(c.q_w)) >> 16).min(u64::from(u32::MAX)) as u32;
                        if sc == 0 {
                            continue;
                        }
                        if seen {
                            if let Some(slot) = scratch.slots.get_mut(d) {
                                slot.1 = slot.1.saturating_add(sc);
                                best_score = best_score.max(slot.1);
                            }
                        } else if (thresh == 0
                            || scaled_ub(u64::from(sc).saturating_add(rem_ub), alpha_q16)
                                >= u64::from(thresh))
                            && let Some(slot) = scratch.slots.get_mut(d)
                        {
                            *slot = (stamp, sc);
                            best_score = best_score.max(sc);
                            scratch.touched.push(entry.doc_id);
                        }
                    }
                }
            }
        }

        if t_idx + 1 < m && scratch.touched.len() >= top_k {
            scratch.taat_scores.clear();
            for &doc_id in &scratch.touched {
                scratch
                    .taat_scores
                    .push(scratch.slots.get(doc_id as usize).map_or(0, |s| s.1));
            }
            let nth = top_k.saturating_sub(1);
            if nth < scratch.taat_scores.len() {
                let (_, kth, _) = scratch
                    .taat_scores
                    .select_nth_unstable_by(nth, |a, b| b.cmp(a));
                thresh = *kth;
            }
        }
    }

    for &doc_id in &scratch.touched {
        let sc = scratch.slots.get(doc_id as usize).map_or(0, |s| s.1);
        if sc > 0 {
            out.push((doc_id, sc));
        }
    }
    if out.len() > top_k {
        out.select_nth_unstable_by(top_k, |a, b| match b.1.cmp(&a.1) {
            Ordering::Equal => a.0.cmp(&b.0),
            other => other,
        });
        out.truncate(top_k);
    }
    out.sort_unstable_by(|a, b| match b.1.cmp(&a.1) {
        Ordering::Equal => a.0.cmp(&b.0),
        other => other,
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn daat_bmp_doc_blocks(
    index: &PostingsIndex,
    tbs: &[TermBlocks<'_>],
    ctx: &BmpQueryContext<'_>,
    alpha_q16: u32,
    top_k: usize,
    num_doc_blocks: usize,
    avg_q8: u32,
    scratch: &mut BmpScratch,
    out: &mut Vec<(u32, u32)>,
) {
    scratch.block_ubs.clear();
    scratch.block_ubs.resize(num_doc_blocks, 0);
    let max_db = num_doc_blocks - 1;

    for c in &scratch.cursors {
        let Some(tb) = tbs.get(c.tb_idx).copied() else {
            continue;
        };
        let q_w = u64::from(c.q_w);
        let mut prev_db = usize::MAX;
        let mut prev_ub = 0u64;
        for (pb, &b_max_q16) in tb.block_max_score_q16.iter().enumerate() {
            let ub = (u64::from(b_max_q16) * q_w) >> 8;
            if ub == 0 {
                continue;
            }
            let s = pb * BMP_BLOCK_SIZE;
            let e = s.saturating_add(BMP_BLOCK_SIZE).min(tb.entries.len());
            let Some(first_doc) = tb.entries.get(s).map(|entry| entry.doc_id) else {
                continue;
            };
            let last_doc = tb.block_last_doc.get(pb).copied().unwrap_or(first_doc);
            let start_db = ((first_doc as usize) >> 6).min(max_db);
            let end_db = ((last_doc as usize) >> 6).min(max_db);
            if start_db == end_db {
                if start_db != prev_db {
                    if let Some(slot) = scratch.block_ubs.get_mut(start_db) {
                        *slot = slot.saturating_add(ub);
                    }
                    prev_db = start_db;
                    prev_ub = ub;
                } else if ub > prev_ub {
                    if let Some(slot) = scratch.block_ubs.get_mut(start_db) {
                        *slot = slot.saturating_add(ub - prev_ub);
                    }
                    prev_ub = ub;
                }
            } else if end_db - start_db >= 4 {
                for entry in tb.entries.get(s..e).unwrap_or(&[]) {
                    let db = ((entry.doc_id as usize) >> 6).min(max_db);
                    if db != prev_db {
                        if let Some(slot) = scratch.block_ubs.get_mut(db) {
                            *slot = slot.saturating_add(ub);
                        }
                        prev_db = db;
                        prev_ub = ub;
                    } else if ub > prev_ub {
                        if let Some(slot) = scratch.block_ubs.get_mut(db) {
                            *slot = slot.saturating_add(ub - prev_ub);
                        }
                        prev_ub = ub;
                    }
                }
            } else {
                if start_db == prev_db {
                    if ub > prev_ub
                        && let Some(slot) = scratch.block_ubs.get_mut(start_db)
                    {
                        *slot = slot.saturating_add(ub - prev_ub);
                    }
                    for db in (start_db + 1)..=end_db {
                        if let Some(slot) = scratch.block_ubs.get_mut(db) {
                            *slot = slot.saturating_add(ub);
                        }
                    }
                    prev_ub = ub;
                    prev_db = end_db;
                } else {
                    for db in start_db..=end_db {
                        if let Some(slot) = scratch.block_ubs.get_mut(db) {
                            *slot = slot.saturating_add(ub);
                        }
                    }
                    prev_db = end_db;
                    prev_ub = ub;
                }
            }
        }
    }

    scratch.doc_block_order.clear();
    for (db, &ub) in scratch.block_ubs.iter().enumerate() {
        if ub > 0
            && ctx
                .active_bits
                .is_none_or(|bits| bits.get(db).copied().unwrap_or(0) != 0)
        {
            scratch.doc_block_order.push((ub, db as u32));
        }
    }
    scratch
        .doc_block_order
        .sort_unstable_by(|a, b| match b.0.cmp(&a.0) {
            Ordering::Equal => a.1.cmp(&b.1),
            other => other,
        });

    let mut thresh = 0u32;
    let mut len_norms = [0u64; BMP_BLOCK_SIZE];
    for idx in 0..scratch.doc_block_order.len() {
        let Some(&(blk_ub, db_u32)) = scratch.doc_block_order.get(idx) else {
            continue;
        };
        let ub_s = scaled_ub(blk_ub, alpha_q16);
        if scratch.heap.len() >= top_k {
            let worst_doc = scratch.heap.first().map_or(u32::MAX, |h| h.doc_id);
            if ub_s < u64::from(thresh) || (ub_s == u64::from(thresh) && (db_u32 << 6) > worst_doc)
            {
                break;
            }
        }
        let db = db_u32 as usize;
        let doc_start = db_u32 << 6;
        let doc_end = doc_start.saturating_add(63);
        let active_word = ctx
            .active_bits
            .map_or(u64::MAX, |bits| bits.get(db).copied().unwrap_or(0));
        if active_word == 0 {
            continue;
        }
        let mut block_scores = [0u32; BMP_BLOCK_SIZE];
        let mut hit_mask = 0u64;
        for c in &scratch.cursors {
            let Some(tb) = tbs.get(c.tb_idx).copied() else {
                continue;
            };
            if tb.entries.last().is_none_or(|e| e.doc_id < doc_start)
                || tb.entries.first().is_none_or(|e| e.doc_id > doc_end)
            {
                continue;
            }
            let b_start = if tb.entries.len() <= BMP_BLOCK_SIZE {
                0
            } else {
                tb.block_last_doc.partition_point(|&ld| ld < doc_start)
            };
            let e_start = b_start.saturating_mul(BMP_BLOCK_SIZE);
            let slice = tb.entries.get(e_start..).unwrap_or(&[]);
            let rel = slice.partition_point(|e| e.doc_id < doc_start);
            if ctx.field_lens.is_empty() {
                for e in slice.get(rel..).unwrap_or(&[]) {
                    if e.doc_id > doc_end {
                        break;
                    }
                    let off = (e.doc_id - doc_start) as usize;
                    let bit = 1u64 << off;
                    if (active_word & bit) == 0 {
                        continue;
                    }
                    if (hit_mask & bit) == 0 {
                        if let Some(ln) = len_norms.get_mut(off) {
                            *ln = len_norm_for(doc_len_for(ctx.doc_lengths, e.doc_id), avg_q8);
                        }
                        hit_mask |= bit;
                    }
                    let ln = len_norms.get(off).copied().unwrap_or(64);
                    let raw = posting_raw_with_len_norm(e, c.idf_q8, ln);
                    let delta = ((raw * u64::from(c.q_w)) >> 16).min(u64::from(u32::MAX)) as u32;
                    if let Some(sc) = block_scores.get_mut(off) {
                        *sc = sc.saturating_add(delta);
                    }
                }
            } else {
                for (rel_off, e) in slice.get(rel..).unwrap_or(&[]).iter().enumerate() {
                    if e.doc_id > doc_end {
                        break;
                    }
                    let off = (e.doc_id - doc_start) as usize;
                    let bit = 1u64 << off;
                    if (active_word & bit) == 0 {
                        continue;
                    }
                    hit_mask |= bit;
                    let delta = score_tb_entry_bm25f_q16(
                        index,
                        c.entries_start,
                        e_start + rel + rel_off,
                        e,
                        c.idf_q8,
                        c.q_w,
                        ctx,
                    );
                    if let Some(sc) = block_scores.get_mut(off) {
                        *sc = sc.saturating_add(delta);
                    }
                }
            }
        }
        let mut rem = hit_mask;
        while rem != 0 {
            let off = rem.trailing_zeros() as usize;
            rem &= rem - 1;
            let sc = block_scores.get(off).copied().unwrap_or(0);
            if sc > 0 {
                thresh = scratch.heap_push_top_k(
                    HeapItem {
                        doc_id: doc_start + off as u32,
                        score: sc,
                    },
                    top_k,
                );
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
