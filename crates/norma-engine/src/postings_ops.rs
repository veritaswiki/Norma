use std::cmp::Ordering;

use norma_core::fxhash::FxHashMap;

use crate::bm25f::{
    BM25F_DEFAULT_INV_AVG_Q16, FIELD_MASK_ALL_12, FIELD_TRIGRAM, MultiFieldTfSidecar,
    NUM_BM25F_FIELDS, TRIGRAM_TF1_Q8, bm25f_plus_raw_fast, compute_inv_avg_field_lens_q16,
};
use crate::bmp::{bm25_idf_q8, posting_raw_idf_tf};
use crate::error::{EngineError, EngineResult};
use crate::postings::{BMP_BLOCK_SIZE, PostingEntry, PostingsIndex};

pub(super) struct IncrementalOut {
    pub(super) term_ids: Vec<u32>,
    pub(super) term_offsets: Vec<u32>,
    pub(super) entries: Vec<PostingEntry>,
    pub(super) block_offsets: Vec<u32>,
    pub(super) block_max_tf: Vec<u16>,
    pub(super) block_max_score_q16: Vec<u32>,
    pub(super) block_last_doc: Vec<u32>,
    pub(super) sidecar: MultiFieldTfSidecar,
    pub(super) doc_count: u32,
    pub(super) touched_tids: Vec<u32>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_finalize_incremental(
    idx: &PostingsIndex,
    mut pending: Vec<(u32, PostingEntry)>,
    pending_multi: Vec<(u32, u32, [u16; NUM_BM25F_FIELDS])>,
    doc_lengths: &[u32],
    avg_doc_len_q8: u32,
    field_lens: &[[u16; NUM_BM25F_FIELDS]],
    avg_field_len_q8: &[u32; NUM_BM25F_FIELDS],
) -> EngineResult<IncrementalOut> {
    pending.sort_unstable_by_key(|&(tid, entry)| (tid, entry.doc_id));

    let mut max_pending_doc = 0u32;
    for &(_, e) in &pending {
        max_pending_doc = max_pending_doc.max(e.doc_id);
    }
    let new_doc_count = idx.doc_count.max(max_pending_doc.saturating_add(1));

    let est_terms = idx.term_ids.len() + 16;
    let mut new_term_ids = Vec::with_capacity(est_terms);
    let mut new_term_offsets = Vec::with_capacity(est_terms + 1);
    new_term_offsets.push(0u32);
    let mut new_entries = Vec::with_capacity(idx.entries.len() + pending.len());
    let mut new_block_offsets = Vec::with_capacity(est_terms + 1);
    new_block_offsets.push(0u32);
    let mut new_block_max_tf = Vec::with_capacity(idx.block_max_tf.len() + 16);
    let mut new_block_max_score_q16 = Vec::with_capacity(idx.block_max_score_q16.len() + 16);
    let mut new_block_last_doc = Vec::with_capacity(idx.block_last_doc.len() + 16);
    let mut touched_tids = Vec::with_capacity(64);
    let has_old_sidecar = !idx.sidecar.is_empty();
    let has_pending_multi = !pending_multi.is_empty();
    let has_sidecar = has_old_sidecar || has_pending_multi;
    let mut old_idx_for_new: Vec<u32> = if has_old_sidecar {
        Vec::with_capacity(idx.entries.len() + pending.len())
    } else {
        Vec::new()
    };
    let mut pm_map: FxHashMap<(u32, u32), [u16; NUM_BM25F_FIELDS]> = FxHashMap::default();
    for (tid, doc_id, tfs) in pending_multi {
        let slot = pm_map
            .entry((tid, doc_id))
            .or_insert([0u16; NUM_BM25F_FIELDS]);
        for f in 0..NUM_BM25F_FIELDS {
            slot[f] = slot[f].max(tfs[f]);
        }
    }

    let inv_avg = if !field_lens.is_empty() {
        compute_inv_avg_field_lens_q16(avg_field_len_q8)
    } else {
        BM25F_DEFAULT_INV_AVG_Q16
    };
    let n_docs = new_doc_count.max(1);
    let avg_q8 = avg_doc_len_q8.max(256);
    let mut i = 0usize;
    let mut j = 0usize;
    while i < idx.term_ids.len() || j < pending.len() {
        let old_tid = idx.term_ids.get(i).copied();
        let pend_tid = pending.get(j).map(|&(t, _)| t);
        match (old_tid, pend_tid) {
            (Some(ot), Some(pt)) if ot < pt => {
                copy_existing_term(
                    idx,
                    i,
                    ot,
                    n_docs,
                    doc_lengths,
                    avg_q8,
                    field_lens,
                    &inv_avg,
                    has_old_sidecar,
                    &mut old_idx_for_new,
                    &mut new_term_ids,
                    &mut new_entries,
                    &mut new_block_max_tf,
                    &mut new_block_max_score_q16,
                    &mut new_block_last_doc,
                    &mut new_term_offsets,
                    &mut new_block_offsets,
                );
                i += 1;
            }
            (Some(ot), None) => {
                copy_existing_term(
                    idx,
                    i,
                    ot,
                    n_docs,
                    doc_lengths,
                    avg_q8,
                    field_lens,
                    &inv_avg,
                    has_old_sidecar,
                    &mut old_idx_for_new,
                    &mut new_term_ids,
                    &mut new_entries,
                    &mut new_block_max_tf,
                    &mut new_block_max_score_q16,
                    &mut new_block_last_doc,
                    &mut new_term_offsets,
                    &mut new_block_offsets,
                );
                i += 1;
            }
            (Some(ot), Some(pt)) if ot == pt => {
                let s = idx.term_offsets[i] as usize;
                let e = idx.term_offsets[i + 1] as usize;
                let old_list = idx.entries.get(s..e).unwrap_or(&[]);
                let j_start = j;
                while j < pending.len() && pending[j].0 == pt {
                    j += 1;
                }
                let entry_start = new_entries.len();
                merge_sorted_postings(
                    old_list,
                    s,
                    pending.get(j_start..j).unwrap_or(&[]),
                    has_old_sidecar,
                    &mut old_idx_for_new,
                    &mut new_entries,
                );
                push_blocks_for_list(
                    new_entries.get(entry_start..).unwrap_or(&[]),
                    entry_start,
                    &new_entries,
                    None,
                    n_docs,
                    doc_lengths,
                    avg_q8,
                    field_lens,
                    &inv_avg,
                    &mut new_block_max_tf,
                    &mut new_block_max_score_q16,
                    &mut new_block_last_doc,
                );
                new_term_ids.push(ot);
                new_term_offsets.push(new_entries.len() as u32);
                new_block_offsets.push(new_block_last_doc.len() as u32);
                touched_tids.push(ot);
                i += 1;
            }
            (_, Some(pt)) => {
                let j_start = j;
                while j < pending.len() && pending[j].0 == pt {
                    j += 1;
                }
                let entry_start = new_entries.len();
                for &(_, e) in pending.get(j_start..j).unwrap_or(&[]) {
                    if new_entries.len() > entry_start
                        && let Some(last) = new_entries.last_mut()
                        && last.doc_id == e.doc_id
                    {
                        last.tf = last.tf.max(e.tf);
                        last.field_mask |= e.field_mask;
                    } else {
                        new_entries.push(e);
                        if has_old_sidecar {
                            old_idx_for_new.push(u32::MAX);
                        }
                    }
                }
                push_blocks_for_list(
                    new_entries.get(entry_start..).unwrap_or(&[]),
                    entry_start,
                    &new_entries,
                    None,
                    n_docs,
                    doc_lengths,
                    avg_q8,
                    field_lens,
                    &inv_avg,
                    &mut new_block_max_tf,
                    &mut new_block_max_score_q16,
                    &mut new_block_last_doc,
                );
                new_term_ids.push(pt);
                new_term_offsets.push(new_entries.len() as u32);
                new_block_offsets.push(new_block_last_doc.len() as u32);
                touched_tids.push(pt);
            }
            (None, None) => break,
        }
    }

    let _ = u32::try_from(new_term_ids.len())
        .map_err(|_| EngineError::CapacityOverflow("term count"))?;
    let _ = u32::try_from(new_entries.len())
        .map_err(|_| EngineError::CapacityOverflow("posting offset"))?;

    let new_sidecar = if has_sidecar {
        MultiFieldTfSidecar::build_from_entries(&new_entries, |g_idx| {
            let mut merged = [0u16; NUM_BM25F_FIELDS];
            let mut found = false;
            if has_old_sidecar
                && let Some(&old_i) = old_idx_for_new.get(g_idx)
                && old_i != u32::MAX
            {
                let oi = old_i as usize;
                if let Some(oe) = idx.entries.get(oi) {
                    let ones = (oe.field_mask & FIELD_MASK_ALL_12).count_ones() as u16;
                    if ones > 1 && oe.tf > ones {
                        merged = idx.sidecar.unpack_entry_tfs(&idx.entries, oi);
                        found = true;
                    }
                }
            }
            if !pm_map.is_empty()
                && let Some(entry) = new_entries.get(g_idx)
            {
                let t_idx = new_term_offsets
                    .partition_point(|&off| (off as usize) <= g_idx)
                    .saturating_sub(1);
                if let Some(&tid) = new_term_ids.get(t_idx)
                    && let Some(&tfs) = pm_map.get(&(tid, entry.doc_id))
                {
                    for f in 0..NUM_BM25F_FIELDS {
                        merged[f] = merged[f].max(tfs[f]);
                    }
                    found = true;
                }
            }
            found.then_some(merged)
        })
    } else {
        MultiFieldTfSidecar::default()
    };

    Ok(IncrementalOut {
        term_ids: new_term_ids,
        term_offsets: new_term_offsets,
        entries: new_entries,
        block_offsets: new_block_offsets,
        block_max_tf: new_block_max_tf,
        block_max_score_q16: new_block_max_score_q16,
        block_last_doc: new_block_last_doc,
        sidecar: new_sidecar,
        doc_count: new_doc_count,
        touched_tids,
    })
}

#[allow(clippy::too_many_arguments)]
fn copy_existing_term(
    idx: &PostingsIndex,
    i: usize,
    ot: u32,
    n_docs: u32,
    doc_lengths: &[u32],
    avg_q8: u32,
    field_lens: &[[u16; NUM_BM25F_FIELDS]],
    inv_avg: &[u32; NUM_BM25F_FIELDS],
    has_old_sidecar: bool,
    old_idx_for_new: &mut Vec<u32>,
    new_term_ids: &mut Vec<u32>,
    new_entries: &mut Vec<PostingEntry>,
    new_block_max_tf: &mut Vec<u16>,
    new_block_max_score_q16: &mut Vec<u32>,
    new_block_last_doc: &mut Vec<u32>,
    new_term_offsets: &mut Vec<u32>,
    new_block_offsets: &mut Vec<u32>,
) {
    let s = idx.term_offsets[i] as usize;
    let e = idx.term_offsets[i + 1] as usize;
    let old_list = idx.entries.get(s..e).unwrap_or(&[]);
    new_term_ids.push(ot);
    new_entries.extend_from_slice(old_list);
    if has_old_sidecar {
        for oi in s..e {
            old_idx_for_new.push(oi as u32);
        }
    }
    let sidecar_ref = if has_old_sidecar {
        Some(&idx.sidecar)
    } else {
        None
    };
    push_blocks_for_list(
        old_list,
        s,
        &idx.entries,
        sidecar_ref,
        n_docs,
        doc_lengths,
        avg_q8,
        field_lens,
        inv_avg,
        new_block_max_tf,
        new_block_max_score_q16,
        new_block_last_doc,
    );
    new_term_offsets.push(new_entries.len() as u32);
    new_block_offsets.push(new_block_last_doc.len() as u32);
}

fn merge_sorted_postings(
    old_list: &[PostingEntry],
    old_base: usize,
    pend_list: &[(u32, PostingEntry)],
    has_old_sidecar: bool,
    old_idx_for_new: &mut Vec<u32>,
    out: &mut Vec<PostingEntry>,
) {
    let (mut a, mut b) = (0usize, 0usize);
    let base = out.len();
    while a < old_list.len() && b < pend_list.len() {
        let oa = old_list[a];
        let pb = pend_list[b].1;
        let (next, old_i) = match oa.doc_id.cmp(&pb.doc_id) {
            Ordering::Less => {
                let oi = (old_base + a) as u32;
                a += 1;
                (oa, oi)
            }
            Ordering::Greater => {
                b += 1;
                (pb, u32::MAX)
            }
            Ordering::Equal => {
                let oi = (old_base + a) as u32;
                a += 1;
                b += 1;
                (
                    PostingEntry {
                        doc_id: oa.doc_id,
                        tf: oa.tf.max(pb.tf),
                        field_mask: oa.field_mask | pb.field_mask,
                    },
                    oi,
                )
            }
        };
        push_dedup_posting(out, base, next, old_i, has_old_sidecar, old_idx_for_new);
    }
    for (rel, &oa) in old_list.get(a..).unwrap_or(&[]).iter().enumerate() {
        push_dedup_posting(
            out,
            base,
            oa,
            (old_base + a + rel) as u32,
            has_old_sidecar,
            old_idx_for_new,
        );
    }
    for &(_, pb) in pend_list.get(b..).unwrap_or(&[]) {
        push_dedup_posting(out, base, pb, u32::MAX, has_old_sidecar, old_idx_for_new);
    }
}

#[inline]
fn push_dedup_posting(
    out: &mut Vec<PostingEntry>,
    base: usize,
    e: PostingEntry,
    old_i: u32,
    has_old_sidecar: bool,
    old_idx_for_new: &mut Vec<u32>,
) {
    if out.len() > base
        && let Some(last) = out.last_mut()
        && last.doc_id == e.doc_id
    {
        last.tf = last.tf.max(e.tf);
        last.field_mask |= e.field_mask;
    } else {
        out.push(e);
        if has_old_sidecar {
            old_idx_for_new.push(old_i);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_blocks_for_list(
    list: &[PostingEntry],
    list_start: usize,
    all_entries: &[PostingEntry],
    sidecar: Option<&MultiFieldTfSidecar>,
    n_docs: u32,
    doc_lengths: &[u32],
    avg_q8: u32,
    field_lens: &[[u16; NUM_BM25F_FIELDS]],
    inv_avg: &[u32; NUM_BM25F_FIELDS],
    block_max_tf: &mut Vec<u16>,
    block_max_score_q16: &mut Vec<u32>,
    block_last_doc: &mut Vec<u32>,
) {
    let idf_q8 = bm25_idf_q8(n_docs, list.len() as u32);
    let use_bm25f = !field_lens.is_empty();
    let default_fl = [1u16; NUM_BM25F_FIELDS];
    for (blk_idx, blk) in list.chunks(BMP_BLOCK_SIZE).enumerate() {
        let mut max_tf = 0u16;
        let mut max_raw = 0u64;
        let blk_base = list_start + blk_idx * BMP_BLOCK_SIZE;
        for (rel, e) in blk.iter().enumerate() {
            max_tf = max_tf.max(e.tf);
            let raw = if use_bm25f {
                if e.field_mask == FIELD_TRIGRAM && e.tf == 1 {
                    u64::from(idf_q8) * TRIGRAM_TF1_Q8
                } else {
                    let fl = field_lens.get(e.doc_id as usize).unwrap_or(&default_fl);
                    let mask = e.field_mask & FIELD_MASK_ALL_12;
                    let multi_tfs = if e.tf > 1
                        && (mask & (mask - 1)) != 0
                        && e.tf > (mask.count_ones() as u16)
                    {
                        sidecar.and_then(|s| s.tfs_for_entry(all_entries, blk_base + rel))
                    } else {
                        None
                    };
                    bm25f_plus_raw_fast(e, idf_q8, fl, inv_avg, multi_tfs)
                }
            } else {
                let dlen = if doc_lengths.is_empty() {
                    0
                } else {
                    doc_lengths
                        .get(e.doc_id as usize)
                        .copied()
                        .unwrap_or(1)
                        .max(1)
                };
                posting_raw_idf_tf(e, idf_q8, dlen, avg_q8)
            };
            max_raw = max_raw.max(raw);
        }
        let ub_q16 = ((max_raw.saturating_add(255)) >> 8).min(u64::from(u32::MAX)) as u32;
        let last_doc = blk.last().map_or(0, |e| e.doc_id);
        block_max_tf.push(max_tf);
        block_max_score_q16.push(ub_q16);
        block_last_doc.push(last_doc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bmp::{BmpQueryContext, BmpScratch, daat_bmp_top_k, daat_exhaustive_top_k};
    use crate::graphblas::Q16_ONE;
    use crate::sym_table::SymId;

    #[test]
    fn incremental_finalize_with_docs_matches_exhaustive_on_growing_doc_count() -> EngineResult<()>
    {
        let mut inc = PostingsIndex::new();
        let mut doc_lengths = Vec::new();
        for d in 0..80u32 {
            doc_lengths.push(10 + (d % 15));
            inc.add_posting(SymId(0), d, 1 + (d as u16 % 3), 1)?;
            inc.add_posting(SymId(1), d, 1, 2)?;
            if d % 5 == 0 {
                inc.add_posting(SymId(2), d, 2, 1)?;
            }
        }
        let avg1 = ((doc_lengths.iter().map(|&l| u64::from(l)).sum::<u64>() * 256)
            / doc_lengths.len() as u64) as u32;
        let _ = inc.finalize_with_docs(&doc_lengths, avg1)?;

        for round in 1..=3u32 {
            let base_d = doc_lengths.len() as u32;
            for offset in 0..6u32 {
                let d = base_d + offset;
                doc_lengths.push(8 + ((d + round) % 10));
                inc.add_posting(SymId(0), d, 1, 1)?;
                inc.add_posting(SymId(3 + round), d, 3, 1)?;
                if offset % 2 == 0 {
                    inc.add_posting(SymId(2), d, 2, 1)?;
                }
            }
            let avg_now = ((doc_lengths.iter().map(|&l| u64::from(l)).sum::<u64>() * 256)
                / doc_lengths.len() as u64) as u32;
            let touched = inc.finalize_with_docs(&doc_lengths, avg_now)?;
            assert!(
                touched.is_some(),
                "round {round} should exercise incremental finalize path"
            );

            let mut fresh = inc.clone();
            fresh.recompute_block_max_scores(&doc_lengths, avg_now);
            assert_eq!(
                inc.block_max_score_q16, fresh.block_max_score_q16,
                "round {round} block_max_score_q16 must not go stale"
            );

            let ctx = BmpQueryContext {
                doc_lengths: &doc_lengths,
                avg_doc_len_q8: avg_now,
                active_bits: None,
                ..BmpQueryContext::default()
            };
            let mut scratch = BmpScratch::with_capacity(8, 32);
            let mut bmp_out = Vec::new();
            let mut ref_out = Vec::new();
            for q in [
                vec![(SymId(1), 256u16)],
                vec![(SymId(0), 256u16), (SymId(1), 256u16)],
                vec![(SymId(1), 256u16), (SymId(2), 256u16)],
                vec![
                    (SymId(0), 256u16),
                    (SymId(2), 144u16),
                    (SymId(3 + round), 256u16),
                ],
            ] {
                for top_k in [1usize, 5, 12, 32] {
                    daat_bmp_top_k(&inc, &q, &ctx, Q16_ONE, top_k, &mut scratch, &mut bmp_out);
                    daat_exhaustive_top_k(&inc, &q, &ctx, top_k, &mut ref_out);
                    assert_eq!(
                        bmp_out, ref_out,
                        "round {round} top_k={top_k} mismatch on query {q:?}"
                    );
                }
            }
        }
        Ok(())
    }
}
