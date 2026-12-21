#[path = "postings_ops.rs"]
mod ops;

use std::cmp::Ordering;

use ops::{push_blocks_for_list, run_finalize_incremental};

use norma_core::compact_codec::{read_u64_leb128, write_u64_leb128};
use norma_core::fxhash::FxHashMap;

use crate::bm25f::{
    BM25F_DEFAULT_AVG_Q8, FIELD_MASK_ALL_12, MultiFieldTfSidecar, NUM_BM25F_FIELDS,
};
use crate::error::{EngineError, EngineResult};
use crate::format::{RECORD_ALIGN, pad_to_align, read_u32_le};
use crate::sym_table::SymId;

const HEADER_BYTES: usize = 16;
const POSTINGS_FLAG_SIDECAR: u32 = 1;
pub const BMP_BLOCK_SIZE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostingEntry {
    pub doc_id: u32,
    pub tf: u16,
    pub field_mask: u16,
}

#[derive(Clone, Copy, Debug)]
pub struct TermBlocks<'a> {
    pub entries: &'a [PostingEntry],
    pub block_max_tf: &'a [u16],
    pub block_max_score_q16: &'a [u32],
    pub block_last_doc: &'a [u32],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PostingsIndex {
    pub(super) term_ids: Vec<u32>,
    pub(super) term_offsets: Vec<u32>,
    pub(super) entries: Vec<PostingEntry>,
    pub(super) block_offsets: Vec<u32>,
    pub(super) block_max_tf: Vec<u16>,
    pub(super) block_max_score_q16: Vec<u32>,
    pub(super) block_last_doc: Vec<u32>,
    pub(super) sidecar: MultiFieldTfSidecar,
    pub(super) doc_count: u32,
    pending: Vec<(u32, PostingEntry)>,
    pending_multi: Vec<(u32, u32, [u16; NUM_BM25F_FIELDS])>,
}

impl PostingsIndex {
    pub fn new() -> Self {
        Self {
            term_ids: Vec::new(),
            term_offsets: vec![0],
            entries: Vec::new(),
            block_offsets: vec![0],
            block_max_tf: Vec::new(),
            block_max_score_q16: Vec::new(),
            block_last_doc: Vec::new(),
            sidecar: MultiFieldTfSidecar::default(),
            doc_count: 0,
            pending: Vec::new(),
            pending_multi: Vec::new(),
        }
    }

    pub fn add_posting(
        &mut self,
        term_id: SymId,
        doc_id: u32,
        tf: u16,
        field_mask: u16,
    ) -> EngineResult<()> {
        if doc_id.checked_add(1).is_none() {
            return Err(EngineError::CapacityOverflow("doc_id"));
        }
        self.pending.push((
            term_id.0,
            PostingEntry {
                doc_id,
                tf,
                field_mask,
            },
        ));
        Ok(())
    }

    pub fn add_posting_fields(
        &mut self,
        term_id: SymId,
        doc_id: u32,
        field_tfs: &[u16; NUM_BM25F_FIELDS],
    ) -> EngineResult<()> {
        if doc_id.checked_add(1).is_none() {
            return Err(EngineError::CapacityOverflow("doc_id"));
        }
        let mut mask = 0u16;
        let mut sum_tf = 0u16;
        for (f, &cnt) in field_tfs.iter().enumerate() {
            if cnt > 0 {
                mask |= 1u16 << f;
                sum_tf = sum_tf.saturating_add(cnt);
            }
        }
        if mask == 0 {
            return Ok(());
        }
        self.pending.push((
            term_id.0,
            PostingEntry {
                doc_id,
                tf: sum_tf.max(1),
                field_mask: mask,
            },
        ));
        let ones = mask.count_ones() as u16;
        if ones > 1 && sum_tf > ones {
            self.pending_multi.push((term_id.0, doc_id, *field_tfs));
        }
        Ok(())
    }

    pub fn sidecar(&self) -> &MultiFieldTfSidecar {
        &self.sidecar
    }

    pub fn all_entries(&self) -> &[PostingEntry] {
        &self.entries
    }

    pub fn finalize(&mut self) -> EngineResult<()> {
        self.finalize_with_docs(&[], 256).map(|_| ())
    }

    pub fn shrink_to_fit(&mut self) {
        self.term_ids.shrink_to_fit();
        self.term_offsets.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.block_offsets.shrink_to_fit();
        self.block_max_tf.shrink_to_fit();
        self.block_max_score_q16.shrink_to_fit();
        self.block_last_doc.shrink_to_fit();
        self.sidecar.shrink_to_fit();
        self.pending.shrink_to_fit();
        self.pending_multi.shrink_to_fit();
    }

    pub fn finalize_with_docs(
        &mut self,
        doc_lengths: &[u32],
        avg_doc_len_q8: u32,
    ) -> EngineResult<Option<Vec<u32>>> {
        self.finalize_with_field_docs(doc_lengths, avg_doc_len_q8, &[], &BM25F_DEFAULT_AVG_Q8)
    }

    pub fn finalize_with_field_docs(
        &mut self,
        doc_lengths: &[u32],
        avg_doc_len_q8: u32,
        field_lens: &[[u16; NUM_BM25F_FIELDS]],
        avg_field_len_q8: &[u32; NUM_BM25F_FIELDS],
    ) -> EngineResult<Option<Vec<u32>>> {
        if self.pending.is_empty() {
            if self.term_ids.is_empty() && self.term_offsets.is_empty() {
                self.term_offsets.push(0);
            }
            if self.block_offsets.is_empty() {
                self.block_offsets.push(0);
            }
            return Ok(Some(Vec::new()));
        }

        if !self.term_ids.is_empty()
            && self.block_offsets.len() == self.term_ids.len() + 1
            && self.pending.len().saturating_mul(4) < self.entries.len()
        {
            return self
                .finalize_incremental(doc_lengths, avg_doc_len_q8, field_lens, avg_field_len_q8)
                .map(Some);
        }

        let mut multi_map: FxHashMap<(u32, u32), [u16; NUM_BM25F_FIELDS]> = FxHashMap::default();
        if !self.sidecar.is_empty() {
            for (idx, &tid) in self.term_ids.iter().enumerate() {
                let start = self.term_offsets.get(idx).copied().unwrap_or(0) as usize;
                let end = self.term_offsets.get(idx + 1).copied().unwrap_or(0) as usize;
                for g_idx in start..end {
                    let entry = self.entries[g_idx];
                    let ones = (entry.field_mask & FIELD_MASK_ALL_12).count_ones() as u16;
                    if ones > 1 && entry.tf > ones {
                        let unpacked = self.sidecar.unpack_entry_tfs(&self.entries, g_idx);
                        multi_map.insert((tid, entry.doc_id), unpacked);
                    }
                }
            }
        }
        for &(tid, doc_id, tfs) in &self.pending_multi {
            let slot = multi_map
                .entry((tid, doc_id))
                .or_insert([0u16; NUM_BM25F_FIELDS]);
            for f in 0..NUM_BM25F_FIELDS {
                slot[f] = slot[f].max(tfs[f]);
            }
        }

        let mut merged = Vec::with_capacity(self.entries.len().saturating_add(self.pending.len()));

        for (idx, &tid) in self.term_ids.iter().enumerate() {
            let start = self.term_offsets.get(idx).copied().unwrap_or(0) as usize;
            let end = self.term_offsets.get(idx + 1).copied().unwrap_or(0) as usize;
            for &entry in self.entries.get(start..end).unwrap_or(&[]) {
                merged.push((tid, entry));
            }
        }

        merged.extend(self.pending.iter().copied());
        merged.sort_unstable_by_key(|&(tid, entry)| (tid, entry.doc_id));

        let mut new_term_ids: Vec<u32> = Vec::new();
        let mut new_term_offsets: Vec<u32> = Vec::new();
        new_term_offsets.push(0);
        let mut new_entries: Vec<PostingEntry> = Vec::with_capacity(merged.len());
        let mut new_entry_tids: Vec<u32> = if multi_map.is_empty() {
            Vec::new()
        } else {
            Vec::with_capacity(merged.len())
        };
        let mut max_doc_id: Option<u32> = None;
        let mut current_tid: Option<u32> = None;

        for (tid, entry) in merged {
            max_doc_id = Some(max_doc_id.map_or(entry.doc_id, |m| m.max(entry.doc_id)));

            if current_tid == Some(tid) {
                if let Some(last) = new_entries.last_mut()
                    && last.doc_id == entry.doc_id
                {
                    last.tf = last.tf.max(entry.tf);
                    last.field_mask |= entry.field_mask;
                    continue;
                }
                new_entries.push(entry);
                if !multi_map.is_empty() {
                    new_entry_tids.push(tid);
                }
            } else {
                if current_tid.is_some() {
                    let offset = u32::try_from(new_entries.len())
                        .map_err(|_| EngineError::CapacityOverflow("posting offset"))?;
                    new_term_offsets.push(offset);
                }
                new_term_ids.push(tid);
                new_entries.push(entry);
                if !multi_map.is_empty() {
                    new_entry_tids.push(tid);
                }
                current_tid = Some(tid);
            }
        }

        if current_tid.is_some() {
            let offset = u32::try_from(new_entries.len())
                .map_err(|_| EngineError::CapacityOverflow("posting offset"))?;
            new_term_offsets.push(offset);
        }

        let _ = u32::try_from(new_term_ids.len())
            .map_err(|_| EngineError::CapacityOverflow("term count"))?;

        let new_doc_count = match max_doc_id {
            Some(max_id) => max_id
                .checked_add(1)
                .ok_or(EngineError::CapacityOverflow("doc_count"))?,
            None => 0,
        };

        let new_sidecar = if multi_map.is_empty() {
            MultiFieldTfSidecar::default()
        } else {
            MultiFieldTfSidecar::build_from_entries(&new_entries, |g_idx| {
                let tid = *new_entry_tids.get(g_idx)?;
                let doc_id = new_entries.get(g_idx)?.doc_id;
                multi_map.get(&(tid, doc_id)).copied()
            })
        };

        self.term_ids = new_term_ids;
        self.term_offsets = new_term_offsets;
        self.entries = new_entries;
        self.sidecar = new_sidecar;
        self.doc_count = new_doc_count;
        self.pending.clear();
        self.pending.shrink_to_fit();
        self.pending_multi.clear();
        self.pending_multi.shrink_to_fit();
        self.recompute_block_max_scores_with_fields(
            doc_lengths,
            avg_doc_len_q8,
            field_lens,
            avg_field_len_q8,
        );

        Ok(None)
    }

    fn finalize_incremental(
        &mut self,
        doc_lengths: &[u32],
        avg_doc_len_q8: u32,
        field_lens: &[[u16; NUM_BM25F_FIELDS]],
        avg_field_len_q8: &[u32; NUM_BM25F_FIELDS],
    ) -> EngineResult<Vec<u32>> {
        let pending = std::mem::take(&mut self.pending);
        let pending_multi = std::mem::take(&mut self.pending_multi);
        let res = run_finalize_incremental(
            self,
            pending,
            pending_multi,
            doc_lengths,
            avg_doc_len_q8,
            field_lens,
            avg_field_len_q8,
        )?;
        self.term_ids = res.term_ids;
        self.term_offsets = res.term_offsets;
        self.entries = res.entries;
        self.block_offsets = res.block_offsets;
        self.block_max_tf = res.block_max_tf;
        self.block_max_score_q16 = res.block_max_score_q16;
        self.block_last_doc = res.block_last_doc;
        self.sidecar = res.sidecar;
        self.doc_count = res.doc_count;
        Ok(res.touched_tids)
    }

    pub fn recompute_block_max_scores(&mut self, doc_lengths: &[u32], avg_doc_len_q8: u32) {
        self.recompute_block_max_scores_with_fields(
            doc_lengths,
            avg_doc_len_q8,
            &[],
            &BM25F_DEFAULT_AVG_Q8,
        );
    }

    pub fn recompute_block_max_scores_with_fields(
        &mut self,
        doc_lengths: &[u32],
        avg_doc_len_q8: u32,
        field_lens: &[[u16; NUM_BM25F_FIELDS]],
        avg_field_len_q8: &[u32; NUM_BM25F_FIELDS],
    ) {
        self.block_offsets.clear();
        self.block_max_tf.clear();
        self.block_max_score_q16.clear();
        self.block_last_doc.clear();
        self.block_offsets.push(0);

        let n_docs = self.doc_count.max(1);
        let avg_q8 = avg_doc_len_q8.max(256);
        let inv_avg = if !field_lens.is_empty() {
            crate::bm25f::compute_inv_avg_field_lens_q16(avg_field_len_q8)
        } else {
            crate::bm25f::BM25F_DEFAULT_INV_AVG_Q16
        };
        let sidecar = if self.sidecar.is_empty() {
            None
        } else {
            Some(&self.sidecar)
        };
        for idx in 0..self.term_ids.len() {
            let start = self.term_offsets.get(idx).copied().unwrap_or(0) as usize;
            let end = self.term_offsets.get(idx + 1).copied().unwrap_or(0) as usize;
            let list = self.entries.get(start..end).unwrap_or(&[]);
            push_blocks_for_list(
                list,
                start,
                &self.entries,
                sidecar,
                n_docs,
                doc_lengths,
                avg_q8,
                field_lens,
                &inv_avg,
                &mut self.block_max_tf,
                &mut self.block_max_score_q16,
                &mut self.block_last_doc,
            );
            self.block_offsets.push(self.block_last_doc.len() as u32);
        }
    }

    pub fn term_blocks(&self, term_id: SymId) -> Option<TermBlocks<'_>> {
        let idx = self.term_ids.binary_search(&term_id.0).ok()?;
        let start = *self.term_offsets.get(idx)? as usize;
        let end = *self.term_offsets.get(idx + 1)? as usize;
        let b_start = *self.block_offsets.get(idx)? as usize;
        let b_end = *self.block_offsets.get(idx + 1)? as usize;
        Some(TermBlocks {
            entries: self.entries.get(start..end)?,
            block_max_tf: self.block_max_tf.get(b_start..b_end)?,
            block_max_score_q16: self.block_max_score_q16.get(b_start..b_end)?,
            block_last_doc: self.block_last_doc.get(b_start..b_end)?,
        })
    }

    pub(crate) fn term_blocks_with_start(&self, term_id: SymId) -> Option<(TermBlocks<'_>, u32)> {
        let idx = self.term_ids.binary_search(&term_id.0).ok()?;
        let start_u32 = *self.term_offsets.get(idx)?;
        let start = start_u32 as usize;
        let end = *self.term_offsets.get(idx + 1)? as usize;
        let b_start = *self.block_offsets.get(idx)? as usize;
        let b_end = *self.block_offsets.get(idx + 1)? as usize;
        Some((
            TermBlocks {
                entries: self.entries.get(start..end)?,
                block_max_tf: self.block_max_tf.get(b_start..b_end)?,
                block_max_score_q16: self.block_max_score_q16.get(b_start..b_end)?,
                block_last_doc: self.block_last_doc.get(b_start..b_end)?,
            },
            start_u32,
        ))
    }

    pub fn block_count(&self) -> usize {
        self.block_last_doc.len()
    }

    pub fn remap_terms(&self, remap: &[SymId]) -> EngineResult<Self> {
        let mut remapped = Self::new();
        remapped
            .pending
            .reserve(self.entries.len().saturating_add(self.pending.len()));

        for (idx, &tid) in self.term_ids.iter().enumerate() {
            let new_tid = *remap.get(tid as usize).ok_or(EngineError::OutOfBounds {
                index: tid as usize,
                len: remap.len(),
            })?;
            let start = self.term_offsets.get(idx).copied().unwrap_or(0) as usize;
            let end = self.term_offsets.get(idx + 1).copied().unwrap_or(0) as usize;
            for &entry in self.entries.get(start..end).unwrap_or(&[]) {
                remapped.pending.push((new_tid.0, entry));
            }
        }

        for &(tid, entry) in &self.pending {
            let new_tid = *remap.get(tid as usize).ok_or(EngineError::OutOfBounds {
                index: tid as usize,
                len: remap.len(),
            })?;
            remapped.pending.push((new_tid.0, entry));
        }

        remapped.finalize()?;
        Ok(remapped)
    }

    pub fn lookup(&self, term_id: SymId) -> &[PostingEntry] {
        let Ok(idx) = self.term_ids.binary_search(&term_id.0) else {
            return &[];
        };
        let Some(&start) = self.term_offsets.get(idx) else {
            return &[];
        };
        let Some(&end) = self.term_offsets.get(idx + 1) else {
            return &[];
        };
        self.entries
            .get(start as usize..end as usize)
            .unwrap_or(&[])
    }

    pub fn intersect_into(&self, terms: &[SymId], out: &mut Vec<u32>) {
        out.clear();
        if terms.is_empty() {
            return;
        }

        if terms.len() == 1 {
            if let Some(&term) = terms.first() {
                for entry in self.lookup(term) {
                    out.push(entry.doc_id);
                }
            }
            return;
        }

        let mut shortest_idx: usize = 0;
        let mut shortest_len: usize = usize::MAX;
        for (idx, &term) in terms.iter().enumerate() {
            let len = self.lookup(term).len();
            if len == 0 {
                return;
            }
            if len < shortest_len {
                shortest_len = len;
                shortest_idx = idx;
            }
        }

        let Some(&seed_term) = terms.get(shortest_idx) else {
            return;
        };
        for entry in self.lookup(seed_term) {
            out.push(entry.doc_id);
        }

        for (idx, &term) in terms.iter().enumerate() {
            if idx == shortest_idx {
                continue;
            }
            let list = self.lookup(term);
            let mut read_idx = 0usize;
            let mut write_idx = 0usize;
            let mut list_idx = 0usize;

            while let Some(&doc_id) = out.get(read_idx) {
                let Some(entry) = list.get(list_idx) else {
                    break;
                };
                match doc_id.cmp(&entry.doc_id) {
                    Ordering::Less => {
                        read_idx += 1;
                    }
                    Ordering::Greater => {
                        list_idx += 1;
                    }
                    Ordering::Equal => {
                        if let Some(slot) = out.get_mut(write_idx) {
                            *slot = doc_id;
                        }
                        write_idx += 1;
                        read_idx += 1;
                        list_idx += 1;
                    }
                }
            }

            out.truncate(write_idx);
            if out.is_empty() {
                return;
            }
        }
    }

    pub fn term_count(&self) -> usize {
        self.term_ids.len()
    }

    pub fn total_postings(&self) -> usize {
        self.entries.len()
    }

    pub fn doc_count(&self) -> u32 {
        self.doc_count
    }

    pub fn raw_bytes_len(&self) -> usize {
        self.total_postings()
            .saturating_mul(8)
            .saturating_add(self.term_count().saturating_mul(8))
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        if !self.pending.is_empty() {
            let mut finalized = self.clone();
            finalized.finalize()?;
            return finalized.encode();
        }

        if !self.term_ids.is_empty() && self.term_offsets.len() != self.term_ids.len() + 1 {
            return Err(EngineError::Codec(
                "term_offsets length mismatch".to_string(),
            ));
        }

        let term_count = u32::try_from(self.term_ids.len())
            .map_err(|_| EngineError::CapacityOverflow("term count"))?;
        let total_postings = u32::try_from(self.entries.len())
            .map_err(|_| EngineError::CapacityOverflow("posting count"))?;
        let doc_count = self.doc_count;
        let has_sidecar = !self.sidecar.is_empty();
        let flags: u32 = if has_sidecar {
            POSTINGS_FLAG_SIDECAR
        } else {
            0
        };

        let estimated_cap = HEADER_BYTES
            .saturating_add(self.term_ids.len().saturating_mul(4))
            .saturating_add(self.entries.len().saturating_mul(4))
            .saturating_add(RECORD_ALIGN);
        let mut buf = Vec::with_capacity(estimated_cap);

        buf.extend_from_slice(&term_count.to_le_bytes());
        buf.extend_from_slice(&total_postings.to_le_bytes());
        buf.extend_from_slice(&doc_count.to_le_bytes());
        buf.extend_from_slice(&flags.to_le_bytes());

        let mut prev_tid: u32 = 0;
        for (idx, &tid) in self.term_ids.iter().enumerate() {
            if idx > 0 && tid <= prev_tid {
                return Err(EngineError::Codec(
                    "term_ids are not strictly ascending".to_string(),
                ));
            }
            let delta = tid
                .checked_sub(prev_tid)
                .ok_or_else(|| EngineError::Codec("term_id delta underflow".to_string()))?;
            write_u64_leb128(&mut buf, u64::from(delta));
            prev_tid = tid;
        }

        for idx in 0..self.term_ids.len() {
            let start = *self
                .term_offsets
                .get(idx)
                .ok_or_else(|| EngineError::Codec("missing term start offset".to_string()))?
                as usize;
            let end = *self
                .term_offsets
                .get(idx + 1)
                .ok_or_else(|| EngineError::Codec("missing term end offset".to_string()))?
                as usize;
            let slice = self
                .entries
                .get(start..end)
                .ok_or_else(|| EngineError::Codec("invalid term offset range".to_string()))?;

            write_u64_leb128(&mut buf, slice.len() as u64);

            let mut prev_doc_id: u32 = 0;
            for (j, entry) in slice.iter().enumerate() {
                if j > 0 && entry.doc_id <= prev_doc_id {
                    return Err(EngineError::Codec(
                        "posting doc_ids are not strictly ascending".to_string(),
                    ));
                }
                let doc_delta = entry
                    .doc_id
                    .checked_sub(prev_doc_id)
                    .ok_or_else(|| EngineError::Codec("doc_id delta underflow".to_string()))?;
                write_u64_leb128(&mut buf, u64::from(doc_delta));
                write_u64_leb128(&mut buf, u64::from(entry.tf));
                write_u64_leb128(&mut buf, u64::from(entry.field_mask));
                prev_doc_id = entry.doc_id;
            }
        }

        if has_sidecar {
            self.sidecar.encode_into(&mut buf)?;
        }

        pad_to_align(&mut buf, RECORD_ALIGN)?;
        Ok(buf)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < HEADER_BYTES {
            return Err(EngineError::TruncatedInput {
                expected: HEADER_BYTES,
                actual: bytes.len(),
            });
        }

        let term_count = read_u32_le(bytes, 0)?;
        let total_postings = read_u32_le(bytes, 4)?;
        let doc_count = read_u32_le(bytes, 8)?;
        let flags = read_u32_le(bytes, 12)?;

        if (flags & !POSTINGS_FLAG_SIDECAR) != 0 {
            return Err(EngineError::Codec(
                "non-zero reserved header field".to_string(),
            ));
        }
        let has_sidecar = (flags & POSTINGS_FLAG_SIDECAR) != 0;

        let term_count_usize = term_count as usize;
        let total_postings_usize = total_postings as usize;
        let payload_len = bytes.len().saturating_sub(HEADER_BYTES);
        let min_required = term_count_usize
            .saturating_mul(2)
            .saturating_add(total_postings_usize.saturating_mul(3));
        if min_required > payload_len {
            return Err(EngineError::Codec(
                "postings header counts exceed payload length".to_string(),
            ));
        }

        let mut offset = HEADER_BYTES;
        let mut term_ids = Vec::with_capacity(term_count_usize);
        let mut prev_tid: u32 = 0;

        for idx in 0..term_count_usize {
            let delta_u64 = read_u64_leb128(bytes, &mut offset)
                .ok_or_else(|| EngineError::Codec("truncated term_id stream".to_string()))?;
            let delta = u32::try_from(delta_u64)
                .map_err(|_| EngineError::Codec("term_id delta exceeds u32".to_string()))?;
            if idx > 0 && delta == 0 {
                return Err(EngineError::Codec(
                    "duplicate or non-increasing term_id".to_string(),
                ));
            }
            let tid = prev_tid
                .checked_add(delta)
                .ok_or_else(|| EngineError::Codec("term_id overflow".to_string()))?;
            term_ids.push(tid);
            prev_tid = tid;
        }

        let mut term_offsets = Vec::with_capacity(term_count_usize.saturating_add(1));
        term_offsets.push(0);
        let mut entries = Vec::with_capacity(total_postings_usize);

        for _ in 0..term_count_usize {
            let list_len_u64 = read_u64_leb128(bytes, &mut offset)
                .ok_or_else(|| EngineError::Codec("truncated posting list_len".to_string()))?;
            let list_len = usize::try_from(list_len_u64)
                .map_err(|_| EngineError::Codec("posting list_len exceeds usize".to_string()))?;
            if entries.len().saturating_add(list_len) > total_postings_usize {
                return Err(EngineError::Codec(
                    "decoded postings exceed header total_postings".to_string(),
                ));
            }

            let mut prev_doc_id: u32 = 0;
            for j in 0..list_len {
                let doc_delta_u64 = read_u64_leb128(bytes, &mut offset)
                    .ok_or_else(|| EngineError::Codec("truncated posting doc_id".to_string()))?;
                let doc_delta = u32::try_from(doc_delta_u64)
                    .map_err(|_| EngineError::Codec("doc_id delta exceeds u32".to_string()))?;
                if j > 0 && doc_delta == 0 {
                    return Err(EngineError::Codec(
                        "duplicate or non-increasing doc_id".to_string(),
                    ));
                }
                let doc_id = prev_doc_id
                    .checked_add(doc_delta)
                    .ok_or_else(|| EngineError::Codec("doc_id overflow".to_string()))?;
                if doc_id >= doc_count {
                    return Err(EngineError::Codec(
                        "decoded doc_id exceeds header doc_count".to_string(),
                    ));
                }

                let tf_u64 = read_u64_leb128(bytes, &mut offset)
                    .ok_or_else(|| EngineError::Codec("truncated posting tf".to_string()))?;
                let tf = u16::try_from(tf_u64)
                    .map_err(|_| EngineError::Codec("posting tf exceeds u16".to_string()))?;

                let mask_u64 = read_u64_leb128(bytes, &mut offset).ok_or_else(|| {
                    EngineError::Codec("truncated posting field_mask".to_string())
                })?;
                let field_mask = u16::try_from(mask_u64).map_err(|_| {
                    EngineError::Codec("posting field_mask exceeds u16".to_string())
                })?;

                entries.push(PostingEntry {
                    doc_id,
                    tf,
                    field_mask,
                });
                prev_doc_id = doc_id;
            }

            let end_offset = u32::try_from(entries.len())
                .map_err(|_| EngineError::Codec("term_offset exceeds u32".to_string()))?;
            term_offsets.push(end_offset);
        }

        if entries.len() != total_postings_usize {
            return Err(EngineError::Codec(
                "decoded total_postings does not match header".to_string(),
            ));
        }

        let sidecar = if has_sidecar {
            MultiFieldTfSidecar::decode_from(bytes, &mut offset, total_postings_usize.div_ceil(64))?
        } else {
            MultiFieldTfSidecar::default()
        };

        let rem = offset % RECORD_ALIGN;
        let pad = if rem == 0 { 0 } else { RECORD_ALIGN - rem };
        let expected_len = offset
            .checked_add(pad)
            .ok_or_else(|| EngineError::Codec("aligned length overflow".to_string()))?;
        if bytes.len() != expected_len {
            return Err(EngineError::Codec(
                "postings buffer length does not match aligned payload".to_string(),
            ));
        }
        if let Some(padding) = bytes.get(offset..expected_len) {
            if padding.iter().any(|&b| b != 0) {
                return Err(EngineError::Codec(
                    "non-zero trailing alignment padding".to_string(),
                ));
            }
        } else {
            return Err(EngineError::Codec(
                "invalid trailing alignment range".to_string(),
            ));
        }

        let mut index = Self {
            term_ids,
            term_offsets,
            entries,
            block_offsets: vec![0],
            block_max_tf: Vec::new(),
            block_max_score_q16: Vec::new(),
            block_last_doc: Vec::new(),
            sidecar,
            doc_count,
            pending: Vec::new(),
            pending_multi: Vec::new(),
        };
        index.recompute_block_max_scores(&[], 256);
        Ok(index)
    }
}
