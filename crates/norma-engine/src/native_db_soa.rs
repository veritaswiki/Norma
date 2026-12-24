use std::sync::Arc;

use norma_core::fxhash::FxHashMap;
use norma_core::{Atom, format_atom_clause, hash_term_u64};
use norma_sys::simd::SimdKernels;

use crate::bm25f::{BM25F_DEFAULT_AVG_Q8, NUM_BM25F_FIELDS};
use crate::epistemic::EpistemicState;
use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::tier_to_u8;
use crate::native_db::soa_helpers::{
    collect_subject_hashes, compute_atom_flags, compute_doc_len, extract_anchor_days,
    primary_subject_text,
};
use crate::native_db::soa_meta::{SoaMetaIndex, build_csr_from_map, csr_get};
use crate::native_db::soa_meta_codec::atom_looks_like_exemplar_core;
use crate::native_db::soa_slab::{
    COL_ANCHOR_DATES, COL_ATOM_ID_ARENA, COL_ATOM_ID_SPANS, COL_CLAUSE_SPANS, COL_DOC_LENS,
    COL_FLAGS, COL_ORIGIN_SEQS, COL_SCOPE_HASHES, COL_SESSION_IDS, COL_SUBJ_DOCS, COL_SUBJ_KEYS,
    COL_SUBJ_PTR, COL_SUBJECT_SPANS, COL_TEXT_ARENA, COL_TIERS, COL_UPDATED_AT_MS, SealedSoaSlab,
};

pub use crate::native_db::soa_helpers::compute_scope_hash;

pub const SOA_MAGIC: [u8; 4] = *b"NSOA";
pub const SOA_VERSION: u16 = 1;

pub const SOA_FLAG_ACTIVE: u16 = 1 << 0;
pub const SOA_FLAG_CONTESTED: u16 = 1 << 1;
pub const SOA_FLAG_QUARANTINE: u16 = 1 << 2;
pub const SOA_FLAG_HARD_PIN: u16 = 1 << 3;
pub const SOA_FLAG_GUARD: u16 = 1 << 4;
pub const SOA_FLAG_OPERATOR: u16 = 1 << 5;
pub const SOA_FLAG_PREFIX_ELIGIBLE: u16 = 1 << 6;
pub const SOA_FLAG_HAS_BLOBS: u16 = 1 << 7;
pub const SOA_FLAG_HAS_LEASE: u16 = 1 << 8;
pub const SOA_FLAG_HAS_FILE_ANCHOR: u16 = 1 << 9;
pub const SOA_FLAG_PREF_PARTITION: u16 = 1 << 10;
pub const SOA_FLAG_RULE_PARTITION: u16 = 1 << 11;
pub const SOA_FLAG_GLOBAL_SCOPE: u16 = 1 << 12;
pub const SOA_FLAG_E0: u16 = 1 << 13;

#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoaBlockHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub flags: u16,
    pub doc_count: u32,
    pub active_count: u32,
    pub text_bytes: u32,
    pub subject_entries: u32,
    pub avg_doc_len_q8: u32,
    pub head_seq: u64,
    pub updated_at_ms: i64,
    pub reserved: [u64; 2],
}

impl Default for SoaBlockHeader {
    fn default() -> Self {
        Self {
            magic: SOA_MAGIC,
            version: SOA_VERSION,
            flags: 0,
            doc_count: 0,
            active_count: 0,
            text_bytes: 0,
            subject_entries: 0,
            avg_doc_len_q8: 256,
            head_seq: 0,
            updated_at_ms: 0,
            reserved: [0; 2],
        }
    }
}

fn push_str_into(buf: &mut String, text: &str) -> EngineResult<(u32, u32)> {
    let start =
        u32::try_from(buf.len()).map_err(|_| EngineError::CapacityOverflow("soa arena offset"))?;
    let len =
        u32::try_from(text.len()).map_err(|_| EngineError::CapacityOverflow("soa slice len"))?;
    buf.push_str(text);
    Ok((start, len))
}

#[derive(Clone, Debug, Default)]
pub struct SpaceSoaArena {
    pub header: SoaBlockHeader,
    pub(crate) flags: Vec<u16>,
    pub(crate) tiers: Vec<u8>,
    pub(crate) doc_lens: Vec<u16>,
    pub field_lens: Vec<[u16; NUM_BM25F_FIELDS]>,
    pub avg_field_len_q8: [u32; NUM_BM25F_FIELDS],
    pub(crate) origin_seqs: Vec<u64>,
    pub(crate) updated_at_ms: Vec<i64>,
    pub(crate) scope_hashes: Vec<u64>,
    pub(crate) session_ids: Vec<u32>,
    pub(crate) subject_spans: Vec<(u32, u32)>,
    pub(crate) clause_spans: Vec<(u32, u32)>,
    pub(crate) text_arena: String,
    pub active_bitset: Vec<u64>,
    pub(crate) anchor_dates: Vec<Option<i32>>,
    pub sessions: Vec<Box<str>>,
    pub subj_keys: Vec<u64>,
    pub subj_ptr: Vec<u32>,
    pub subj_docs: Vec<u32>,
    pub meta: SoaMetaIndex,
    pub prefix_epoch: u64,
    sealed: Option<Arc<SealedSoaSlab>>,
    session_to_id: FxHashMap<Box<str>, u32>,
    pub(crate) doc_subj_spans: Vec<(u32, u32)>,
    pub(crate) doc_subj_buf: Vec<u64>,
    subj_delta: FxHashMap<u64, Vec<u32>>,
    subj_csr_dirty: bool,
    pub(crate) atom_id_spans: Vec<(u32, u32)>,
    pub(crate) atom_id_arena: String,
    atom_id_hashes: FxHashMap<u64, u32>,
    atom_id_collisions: Vec<(u64, u32)>,
}

impl SpaceSoaArena {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync_field_lens(
        &mut self,
        field_lens: &[[u16; NUM_BM25F_FIELDS]],
        avg_field_len_q8: [u32; NUM_BM25F_FIELDS],
    ) {
        self.field_lens.clear();
        self.field_lens.extend_from_slice(field_lens);
        self.avg_field_len_q8 = avg_field_len_q8;
    }

    pub fn clear(&mut self) {
        self.header = SoaBlockHeader::default();
        self.flags.clear();
        self.tiers.clear();
        self.doc_lens.clear();
        self.field_lens.clear();
        self.avg_field_len_q8 = BM25F_DEFAULT_AVG_Q8;
        self.origin_seqs.clear();
        self.updated_at_ms.clear();
        self.scope_hashes.clear();
        self.session_ids.clear();
        self.subject_spans.clear();
        self.clause_spans.clear();
        self.text_arena.clear();
        self.active_bitset.clear();
        self.anchor_dates.clear();
        self.sessions.clear();
        self.subj_keys.clear();
        self.subj_ptr.clear();
        self.subj_docs.clear();
        self.meta.clear();
        self.prefix_epoch = 0;
        self.sealed = None;
        self.session_to_id.clear();
        self.doc_subj_spans.clear();
        self.doc_subj_buf.clear();
        self.subj_delta.clear();
        self.subj_csr_dirty = false;
        self.atom_id_spans.clear();
        self.atom_id_arena.clear();
        self.atom_id_hashes.clear();
        self.atom_id_collisions.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        if let Some(ref s) = self.sealed {
            s.doc_count()
        } else {
            self.flags.len()
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn is_huge_slab(&self) -> bool {
        self.sealed.as_ref().is_some_and(|s| s.is_huge())
    }

    #[must_use]
    pub fn slab_byte_len(&self) -> usize {
        self.sealed.as_ref().map_or(0, |s| s.byte_len())
    }

    #[must_use]
    pub fn flag(&self, idx: usize) -> u16 {
        if let Some(ref s) = self.sealed {
            s.get_u16(COL_FLAGS, idx).unwrap_or(0)
        } else {
            self.flags.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn tier(&self, idx: usize) -> u8 {
        if let Some(ref s) = self.sealed {
            s.get_u8(COL_TIERS, idx).unwrap_or(0)
        } else {
            self.tiers.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn doc_len(&self, idx: usize) -> u16 {
        if let Some(ref s) = self.sealed {
            s.get_u16(COL_DOC_LENS, idx).unwrap_or(0)
        } else {
            self.doc_lens.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn origin_seq(&self, idx: usize) -> u64 {
        if let Some(ref s) = self.sealed {
            s.get_u64(COL_ORIGIN_SEQS, idx).unwrap_or(0)
        } else {
            self.origin_seqs.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn updated_at_ms(&self, idx: usize) -> i64 {
        if let Some(ref s) = self.sealed {
            s.get_i64(COL_UPDATED_AT_MS, idx).unwrap_or(0)
        } else {
            self.updated_at_ms.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn scope_hash(&self, idx: usize) -> u64 {
        if let Some(ref s) = self.sealed {
            s.get_u64(COL_SCOPE_HASHES, idx).unwrap_or(0)
        } else {
            self.scope_hashes.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn session_id(&self, idx: usize) -> u32 {
        if let Some(ref s) = self.sealed {
            s.get_u32(COL_SESSION_IDS, idx).unwrap_or(0)
        } else {
            self.session_ids.get(idx).copied().unwrap_or(0)
        }
    }

    #[must_use]
    pub fn anchor_date(&self, idx: usize) -> Option<i32> {
        if let Some(ref s) = self.sealed {
            s.get_i32(COL_ANCHOR_DATES, idx).filter(|&d| d != i32::MIN)
        } else {
            self.anchor_dates.get(idx).copied().flatten()
        }
    }

    #[must_use]
    pub fn is_active(&self, doc_id: u32) -> bool {
        let idx = doc_id as usize;
        let word = idx >> 6;
        let bit = idx & 63;
        self.active_bitset
            .get(word)
            .is_some_and(|w| (w & (1u64 << bit)) != 0)
    }

    #[must_use]
    pub fn avg_doc_len_q8(&self) -> u32 {
        self.header.avg_doc_len_q8.max(1)
    }

    #[must_use]
    pub fn session_str(&self, doc_id: u32) -> &str {
        self.sessions
            .get(self.session_id(doc_id as usize) as usize)
            .map_or("default", Box::as_ref)
    }

    #[must_use]
    pub fn clause_str(&self, doc_id: u32) -> &str {
        if let Some(ref s) = self.sealed {
            let Some((start, len)) = s.get_span(COL_CLAUSE_SPANS, doc_id as usize) else {
                return "";
            };
            let end = start.saturating_add(len) as usize;
            let bytes = s
                .col_bytes(COL_TEXT_ARENA)
                .get(start as usize..end)
                .unwrap_or(&[]);
            return std::str::from_utf8(bytes).unwrap_or_default();
        }
        let Some(&(start, len)) = self.clause_spans.get(doc_id as usize) else {
            return "";
        };
        let end = start.saturating_add(len) as usize;
        self.text_arena.get(start as usize..end).unwrap_or_default()
    }

    #[must_use]
    pub fn subject_str(&self, doc_id: u32) -> &str {
        if let Some(ref s) = self.sealed {
            let Some((start, len)) = s.get_span(COL_SUBJECT_SPANS, doc_id as usize) else {
                return "";
            };
            let end = start.saturating_add(len) as usize;
            let bytes = s
                .col_bytes(COL_TEXT_ARENA)
                .get(start as usize..end)
                .unwrap_or(&[]);
            return std::str::from_utf8(bytes).unwrap_or_default();
        }
        let Some(&(start, len)) = self.subject_spans.get(doc_id as usize) else {
            return "";
        };
        let end = start.saturating_add(len) as usize;
        self.text_arena.get(start as usize..end).unwrap_or_default()
    }

    #[must_use]
    pub fn atom_id_at(&self, doc_id: u32) -> Option<&str> {
        if let Some(ref s) = self.sealed {
            let (start, len) = s.get_span(COL_ATOM_ID_SPANS, doc_id as usize)?;
            let end = start.saturating_add(len) as usize;
            let bytes = s.col_bytes(COL_ATOM_ID_ARENA).get(start as usize..end)?;
            return std::str::from_utf8(bytes).ok();
        }
        let &(start, len) = self.atom_id_spans.get(doc_id as usize)?;
        let end = start.saturating_add(len) as usize;
        self.atom_id_arena.get(start as usize..end)
    }

    #[must_use]
    pub fn doc_id_of(&self, atom_id: &str) -> Option<u32> {
        let h = hash_term_u64(atom_id);
        if let Some(&d) = self.atom_id_hashes.get(&h)
            && self.atom_id_at(d) == Some(atom_id)
        {
            return Some(d);
        }
        for &(ch, d) in &self.atom_id_collisions {
            if ch == h && self.atom_id_at(d) == Some(atom_id) {
                return Some(d);
            }
        }
        None
    }

    #[inline]
    #[must_use]
    pub fn has_subject_docs(&self) -> bool {
        if let Some(ref s) = self.sealed {
            !s.col_bytes(COL_SUBJ_KEYS).is_empty()
        } else {
            !self.subj_keys.is_empty() || !self.subj_delta.is_empty()
        }
    }

    #[inline]
    #[must_use]
    pub fn contains_subject(&self, h: u64) -> bool {
        if let Some(ref s) = self.sealed {
            return !s
                .csr_slice_u64(COL_SUBJ_KEYS, COL_SUBJ_PTR, COL_SUBJ_DOCS, h)
                .is_empty();
        }
        self.subj_keys.binary_search(&h).is_ok()
            || self.subj_delta.get(&h).is_some_and(|v| !v.is_empty())
    }

    #[inline]
    #[must_use]
    pub fn flags_slice(&self) -> &[u16] {
        if let Some(ref s) = self.sealed {
            s.flags_slice()
        } else {
            &self.flags
        }
    }

    #[inline]
    #[must_use]
    pub fn doc_lens_slice(&self) -> &[u16] {
        if let Some(ref s) = self.sealed {
            s.doc_lens_slice()
        } else {
            &self.doc_lens
        }
    }

    #[inline]
    #[must_use]
    pub fn subject_docs_slice(&self, h: u64) -> &[u32] {
        if let Some(ref s) = self.sealed {
            s.csr_slice_u64(COL_SUBJ_KEYS, COL_SUBJ_PTR, COL_SUBJ_DOCS, h)
        } else {
            csr_get(&self.subj_keys, &self.subj_ptr, &self.subj_docs, h)
        }
    }

    #[inline]
    pub fn intersect_subject_docs(&self, key_a: u64, key_b: u64, out: &mut Vec<u32>) {
        if let Some(ref s) = self.sealed {
            s.csr_two_hop_intersect(key_a, key_b, out);
            return;
        }
        if self.subj_delta.is_empty() {
            let a = csr_get(&self.subj_keys, &self.subj_ptr, &self.subj_docs, key_a);
            let b = csr_get(&self.subj_keys, &self.subj_ptr, &self.subj_docs, key_b);
            SimdKernels::intersect_sorted_u32(a, b, out);
            return;
        }
        let mut a = Vec::new();
        self.visit_subject_docs(key_a, |d| a.push(d));
        a.sort_unstable();
        a.dedup();
        let mut b = Vec::new();
        self.visit_subject_docs(key_b, |d| b.push(d));
        b.sort_unstable();
        b.dedup();
        SimdKernels::intersect_sorted_u32(&a, &b, out);
    }

    #[inline]
    pub fn visit_subject_docs(&self, h: u64, mut f: impl FnMut(u32)) {
        if let Some(ref s) = self.sealed {
            for &d in s.csr_slice_u64(COL_SUBJ_KEYS, COL_SUBJ_PTR, COL_SUBJ_DOCS, h) {
                f(d);
            }
            return;
        }
        for &d in csr_get(&self.subj_keys, &self.subj_ptr, &self.subj_docs, h) {
            f(d);
        }
        if let Some(extra) = self.subj_delta.get(&h) {
            for &d in extra {
                f(d);
            }
        }
    }

    pub fn intern_session(&mut self, session: &str) -> EngineResult<u32> {
        let key = if session.is_empty() {
            "default"
        } else {
            session
        };
        if let Some(&id) = self.session_to_id.get(key) {
            return Ok(id);
        }
        let id = u32::try_from(self.sessions.len())
            .map_err(|_| EngineError::CapacityOverflow("soa session_id"))?;
        self.insert_session_raw(key.to_owned(), id);
        Ok(id)
    }

    pub(crate) fn insert_session_raw(&mut self, key: String, id: u32) {
        let boxed: Box<str> = key.into();
        self.sessions.push(boxed.clone());
        self.session_to_id.insert(boxed, id);
    }

    pub(crate) fn reserve_for_decode(&mut self, doc_count: usize) {
        self.flags.reserve(doc_count);
        self.tiers.reserve(doc_count);
        self.doc_lens.reserve(doc_count);
        self.origin_seqs.reserve(doc_count);
        self.updated_at_ms.reserve(doc_count);
        self.scope_hashes.reserve(doc_count);
        self.session_ids.reserve(doc_count);
        self.subject_spans.reserve(doc_count);
        self.clause_spans.reserve(doc_count);
        self.anchor_dates.reserve(doc_count);
        self.doc_subj_spans.reserve(doc_count);
        self.atom_id_spans.reserve(doc_count);
        self.atom_id_hashes.reserve(doc_count);
        self.text_arena.reserve(doc_count.saturating_mul(96));
        self.atom_id_arena.reserve(doc_count.saturating_mul(32));
        self.doc_subj_buf.reserve(doc_count.saturating_mul(2));
        self.active_bitset.resize(doc_count.div_ceil(64), 0);
    }

    pub(crate) fn take_sealed_slab(&mut self) -> Option<Arc<SealedSoaSlab>> {
        self.sealed.take()
    }

    pub(crate) fn install_sealed_slab(&mut self, slab: Arc<SealedSoaSlab>) {
        self.sealed = Some(slab);
        self.flags = Vec::new();
        self.tiers = Vec::new();
        self.doc_lens = Vec::new();
        self.origin_seqs = Vec::new();
        self.updated_at_ms = Vec::new();
        self.scope_hashes = Vec::new();
        self.session_ids = Vec::new();
        self.subject_spans = Vec::new();
        self.clause_spans = Vec::new();
        self.text_arena = String::new();
        self.anchor_dates = Vec::new();
        self.doc_subj_spans = Vec::new();
        self.doc_subj_buf = Vec::new();
        self.atom_id_spans = Vec::new();
        self.atom_id_arena = String::new();
        self.subj_keys = Vec::new();
        self.subj_ptr = Vec::new();
        self.subj_docs = Vec::new();
        self.subj_delta.clear();
    }

    pub(crate) fn reset_active_and_id_map(&mut self, doc_count: usize) {
        self.active_bitset.clear();
        self.active_bitset.resize(doc_count.div_ceil(64), 0);
        self.atom_id_hashes.clear();
        self.atom_id_hashes.reserve(doc_count);
        self.atom_id_collisions.clear();
    }

    pub fn sealed_slab(&self) -> Option<&Arc<SealedSoaSlab>> {
        self.sealed.as_ref()
    }

    pub fn sync_atom(&mut self, doc_id: u32, atom: &Atom, head_seq: u64) -> EngineResult<()> {
        self.ensure_mutable()?;
        let idx = doc_id as usize;
        if idx > self.flags.len() {
            return Err(EngineError::OutOfBounds {
                index: idx,
                len: self.flags.len(),
            });
        }
        let flags = compute_atom_flags(atom);
        let tier = tier_to_u8(atom.tier);
        let clause = format_atom_clause(atom);
        let doc_len = compute_doc_len(atom, &clause);
        let scope_hash = compute_scope_hash(&atom.scope);
        let session_id = self.intern_session(atom.scope.session.as_deref().unwrap_or("default"))?;
        let anchor_date = extract_anchor_days(atom);
        let subj_text = primary_subject_text(atom);
        let subj_hashes = collect_subject_hashes(atom);

        let subj_span = self.push_arena_slice(subj_text)?;
        let clause_span = self.push_arena_slice(&clause)?;
        let old_flags = self.flags.get(idx).copied();
        let mut subj_changed = true;

        if idx == self.flags.len() {
            let aid_span = self.push_atom_id_slice(&atom.atom_id)?;
            let subjs_span = self.push_subj_slice(&subj_hashes)?;
            self.flags.push(flags);
            self.tiers.push(tier);
            self.doc_lens.push(doc_len);
            self.origin_seqs.push(atom.origin_seq);
            self.updated_at_ms.push(atom.updated_at_ms);
            self.scope_hashes.push(scope_hash);
            self.session_ids.push(session_id);
            self.subject_spans.push(subj_span);
            self.clause_spans.push(clause_span);
            self.anchor_dates.push(anchor_date);
            self.doc_subj_spans.push(subjs_span);
            self.atom_id_spans.push(aid_span);
            self.insert_atom_id_map(&atom.atom_id, doc_id);
        } else {
            self.flags[idx] = flags;
            self.tiers[idx] = tier;
            self.doc_lens[idx] = doc_len;
            self.origin_seqs[idx] = atom.origin_seq;
            self.updated_at_ms[idx] = atom.updated_at_ms;
            self.scope_hashes[idx] = scope_hash;
            self.session_ids[idx] = session_id;
            self.subject_spans[idx] = subj_span;
            self.clause_spans[idx] = clause_span;
            self.anchor_dates[idx] = anchor_date;
            if self.atom_id_at(doc_id) != Some(atom.atom_id.as_str()) {
                self.atom_id_spans[idx] = self.push_atom_id_slice(&atom.atom_id)?;
                self.insert_atom_id_map(&atom.atom_id, doc_id);
            }
            let (old_s, old_l) = self.doc_subj_spans[idx];
            let old_end = old_s.saturating_add(old_l) as usize;
            let same_subjs = self
                .doc_subj_buf
                .get(old_s as usize..old_end)
                .is_some_and(|prev| prev == subj_hashes.as_slice());
            if same_subjs {
                subj_changed = false;
            } else {
                if subj_hashes.len() <= old_l as usize {
                    for (k, &h) in subj_hashes.iter().enumerate() {
                        if let Some(slot) = self.doc_subj_buf.get_mut(old_s as usize + k) {
                            *slot = h;
                        }
                    }
                    self.doc_subj_spans[idx] = (old_s, subj_hashes.len() as u32);
                } else {
                    self.doc_subj_spans[idx] = self.push_subj_slice(&subj_hashes)?;
                }
                self.subj_csr_dirty = true;
            }
        }

        if subj_changed {
            for &h in &subj_hashes {
                let docs = self.subj_delta.entry(h).or_default();
                if docs.last().is_none_or(|&last| doc_id > last) || !docs.contains(&doc_id) {
                    docs.push(doc_id);
                }
            }
            if self.subj_csr_dirty || self.subj_delta.len() > self.subj_keys.len().max(256) {
                self.finalize_subj_csr();
            }
        }
        const PREFIX_AFFECTING: u16 =
            SOA_FLAG_PREFIX_ELIGIBLE | SOA_FLAG_HARD_PIN | SOA_FLAG_GUARD | SOA_FLAG_OPERATOR;
        if ((old_flags.unwrap_or(0) | flags) & PREFIX_AFFECTING) != 0
            || (old_flags.is_none() && idx == 0)
        {
            self.prefix_epoch = self.prefix_epoch.wrapping_add(1);
        }
        if !self.meta.apply_incremental_sync(
            doc_id,
            old_flags,
            flags,
            atom,
            atom_looks_like_exemplar_core(atom),
        ) {
            self.meta.dirty = true;
        }
        self.set_active_bit(idx, (flags & SOA_FLAG_ACTIVE) != 0);
        self.refresh_header(head_seq, atom.updated_at_ms);
        Ok(())
    }

    pub fn finalize_subj_csr(&mut self) {
        if self.sealed.is_some() {
            return;
        }
        let mut map: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
        map.reserve(self.doc_subj_spans.len());
        for (idx, &(s, l)) in self.doc_subj_spans.iter().enumerate() {
            let doc_id = idx as u32;
            let end = s.saturating_add(l) as usize;
            for &h in self.doc_subj_buf.get(s as usize..end).unwrap_or(&[]) {
                map.entry(h).or_default().push(doc_id);
            }
        }
        let (k, p, d) = build_csr_from_map(map);
        self.subj_keys = k;
        self.subj_ptr = p;
        self.subj_docs = d;
        self.subj_delta.clear();
        self.subj_csr_dirty = false;
    }

    pub fn ensure_meta_fresh(&mut self, ep: &EpistemicState) {
        if !self.meta.dirty {
            return;
        }
        let n = self.len();
        let mut meta = std::mem::take(&mut self.meta);
        meta.rebuild_from_arena(
            n,
            |i| self.flag(i),
            |d| self.atom_id_at(d),
            ep,
            atom_looks_like_exemplar_core,
        );
        self.meta = meta;
    }

    pub(crate) fn insert_atom_id_map(&mut self, aid: &str, doc_id: u32) {
        let h = hash_term_u64(aid);
        if let Some(&prev) = self.atom_id_hashes.get(&h) {
            if prev != doc_id && self.atom_id_at(prev) != Some(aid) {
                self.atom_id_collisions.push((h, doc_id));
            } else {
                self.atom_id_hashes.insert(h, doc_id);
            }
        } else {
            self.atom_id_hashes.insert(h, doc_id);
        }
    }

    pub(crate) fn push_arena_slice(&mut self, text: &str) -> EngineResult<(u32, u32)> {
        push_str_into(&mut self.text_arena, text)
    }

    pub(crate) fn push_atom_id_slice(&mut self, text: &str) -> EngineResult<(u32, u32)> {
        push_str_into(&mut self.atom_id_arena, text)
    }

    pub(crate) fn push_subj_slice(&mut self, hashes: &[u64]) -> EngineResult<(u32, u32)> {
        let start = u32::try_from(self.doc_subj_buf.len())
            .map_err(|_| EngineError::CapacityOverflow("soa subj_buf offset"))?;
        let len = u32::try_from(hashes.len())
            .map_err(|_| EngineError::CapacityOverflow("soa subj len"))?;
        self.doc_subj_buf.extend_from_slice(hashes);
        Ok((start, len))
    }

    pub(crate) fn shrink_arenas(&mut self) {
        self.flags.shrink_to_fit();
        self.tiers.shrink_to_fit();
        self.doc_lens.shrink_to_fit();
        self.origin_seqs.shrink_to_fit();
        self.updated_at_ms.shrink_to_fit();
        self.scope_hashes.shrink_to_fit();
        self.session_ids.shrink_to_fit();
        self.subject_spans.shrink_to_fit();
        self.clause_spans.shrink_to_fit();
        self.anchor_dates.shrink_to_fit();
        self.active_bitset.shrink_to_fit();
        self.sessions.shrink_to_fit();
        self.text_arena.shrink_to_fit();
        self.doc_subj_buf.shrink_to_fit();
        self.atom_id_arena.shrink_to_fit();
        self.doc_subj_spans.shrink_to_fit();
        self.atom_id_spans.shrink_to_fit();
        self.atom_id_hashes.shrink_to_fit();
        self.subj_keys.shrink_to_fit();
        self.subj_ptr.shrink_to_fit();
        self.subj_docs.shrink_to_fit();
    }

    pub(crate) fn set_active_bit(&mut self, idx: usize, active: bool) {
        let word = idx >> 6;
        let bit = idx & 63;
        if word >= self.active_bitset.len() {
            self.active_bitset.resize(word + 1, 0);
        }
        if active {
            self.active_bitset[word] |= 1u64 << bit;
        } else {
            self.active_bitset[word] &= !(1u64 << bit);
        }
    }

    pub(crate) fn refresh_header(&mut self, head_seq: u64, ts_ms: i64) {
        let n = self.len();
        let doc_count = u32::try_from(n).unwrap_or(u32::MAX);
        let active_count = SimdKernels::bitset_popcount(&self.active_bitset);
        let total_dl: u64 = self.doc_lens_slice().iter().map(|&d| u64::from(d)).sum();
        let avg_doc_len_q8 = if n == 0 {
            256
        } else {
            let avg = ((total_dl.saturating_mul(256)) / (n as u64)).max(1);
            u32::try_from(avg).unwrap_or(u32::MAX)
        };
        let text_bytes = if let Some(ref s) = self.sealed {
            u32::try_from(s.col_bytes(COL_TEXT_ARENA).len()).unwrap_or(u32::MAX)
        } else {
            u32::try_from(self.text_arena.len()).unwrap_or(u32::MAX)
        };
        let subject_entries = if let Some(ref s) = self.sealed {
            u32::try_from(s.col_bytes(COL_SUBJ_KEYS).len() / 8).unwrap_or(u32::MAX)
        } else {
            u32::try_from(self.subj_keys.len()).unwrap_or(u32::MAX)
        };
        self.header = SoaBlockHeader {
            magic: SOA_MAGIC,
            version: SOA_VERSION,
            flags: 0,
            doc_count,
            active_count,
            text_bytes,
            subject_entries,
            avg_doc_len_q8,
            head_seq,
            updated_at_ms: self.header.updated_at_ms.max(ts_ms),
            reserved: [0; 2],
        };
    }
}
