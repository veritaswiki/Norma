use std::cmp::Ordering;

use norma_core::fxhash::FxHashMap;

use super::{
    FIELD_BODY, FIELD_ENTITY, FIELD_ONTOLOGY_ISA, FIELD_ONTOLOGY_SYN, FIELD_SLOT_CANONICAL,
    FIELD_TRIGRAM, NUM_BM25F_FIELDS, NativeGraphRecall, for_each_token_with_case,
};
use crate::bmp::{bm25_idf_q8, doc_len_for_pub, is_doc_active_pub, score_posting_q16};
use crate::error::EngineResult;
use crate::postings::PostingEntry;
use crate::sym_table::SymId;

const LEX_CACHE_UNSET: u32 = u32::MAX;
const LEX_CACHE_NONE: u32 = u32::MAX - 1;

impl NativeGraphRecall {
    #[inline]
    pub(super) fn resolve_lex_canonical(
        &mut self,
        tid: SymId,
        tok: &str,
        lex: &norma_lexicon::Nlx1Lexicon,
    ) -> EngineResult<Option<(SymId, usize)>> {
        let idx = tid.0 as usize;
        if let Some(&cached) = self.lex_canon_cache.get(idx)
            && cached != LEX_CACHE_UNSET
        {
            if cached == LEX_CACHE_NONE {
                return Ok(None);
            }
            let tf_idx = if (cached & 1) != 0 { 8usize } else { 9usize };
            return Ok(Some((SymId(cached >> 1), tf_idx)));
        }
        if idx >= self.lex_canon_cache.len() {
            self.lex_canon_cache.resize(idx + 1, LEX_CACHE_UNSET);
        }
        if let Some((canon, is_syn)) = lex.index_time_canonical_only(tok) {
            let t_tid = self.sym.intern(canon)?;
            let encoded = (t_tid.0 << 1) | u32::from(is_syn);
            self.lex_canon_cache[idx] = encoded;
            let tf_idx = if is_syn { 8usize } else { 9usize };
            Ok(Some((t_tid, tf_idx)))
        } else {
            self.lex_canon_cache[idx] = LEX_CACHE_NONE;
            Ok(None)
        }
    }

    #[inline]
    pub fn has_delta(&self) -> bool {
        !self.delta_docs.is_empty()
    }

    #[inline]
    pub fn delta_doc_count(&self) -> usize {
        self.delta_docs.len()
    }

    #[inline]
    pub fn delta_override_docs(&self) -> &[u32] {
        &self.delta_override_docs
    }

    pub fn index_doc_fields_delta(
        &mut self,
        doc_id: u32,
        fields: &[(&str, u16)],
    ) -> EngineResult<()> {
        let mut tf_map: FxHashMap<SymId, (u16, u16)> = FxHashMap::default();
        let mut doc_fl = [0u16; NUM_BM25F_FIELDS];
        let mut total = 0u32;
        let mut lex_tags = Vec::new();
        for &(txt, mask) in fields {
            let field_bit = if mask == 0 {
                2usize
            } else {
                (mask.trailing_zeros() as usize).min(NUM_BM25F_FIELDS - 1)
            };
            let run_lex = mask == FIELD_BODY || mask == FIELD_ENTITY;
            for_each_token_with_case(txt, |tok, tri, capitalized| {
                let tid = self.sym.intern(tok)?;
                let target_f = if tri { 3usize } else { field_bit };
                let is_new_tok = !tri && !tf_map.contains_key(&tid);
                let e = tf_map.entry(tid).or_insert((0, 0));
                e.0 = e.0.saturating_add(1);
                e.1 |= if tri { FIELD_TRIGRAM } else { mask };
                doc_fl[target_f] = doc_fl[target_f].saturating_add(1);
                total = total.saturating_add(u32::from(!tri));
                if is_new_tok
                    && run_lex
                    && (3..=24).contains(&tok.len())
                    && tok.bytes().all(|b| b.is_ascii_alphabetic())
                    && let Some(l) = norma_lexicon::default_lexicon()
                {
                    if capitalized {
                        lex_tags.clear();
                        l.index_time_tags(tok, true, &mut lex_tags);
                        for tag in &lex_tags {
                            let t_tid = self.sym.intern(&tag.term)?;
                            let (t_mask, tf_idx) = if tag.is_slot_canonical {
                                (FIELD_SLOT_CANONICAL, 7usize)
                            } else if tag.is_synonym {
                                (FIELD_ONTOLOGY_SYN, 8usize)
                            } else {
                                (FIELD_ONTOLOGY_ISA, 9usize)
                            };
                            let te = tf_map.entry(t_tid).or_insert((0, 0));
                            if (te.1 & t_mask) == 0 {
                                te.0 = te.0.saturating_add(1);
                                te.1 |= t_mask;
                                doc_fl[tf_idx] = doc_fl[tf_idx].saturating_add(1);
                            }
                        }
                    } else if let Some((t_tid, tf_idx)) = self.resolve_lex_canonical(tid, tok, l)? {
                        let t_mask = if tf_idx == 8 {
                            FIELD_ONTOLOGY_SYN
                        } else {
                            FIELD_ONTOLOGY_ISA
                        };
                        let te = tf_map.entry(t_tid).or_insert((0, 0));
                        if (te.1 & t_mask) == 0 {
                            te.0 = te.0.saturating_add(1);
                            te.1 |= t_mask;
                            doc_fl[tf_idx] = doc_fl[tf_idx].saturating_add(1);
                        }
                    }
                }
                Ok(())
            })?;
        }
        let already_in_delta = self.delta_docs.contains(&doc_id);
        if already_in_delta {
            for list in self.delta_postings.values_mut() {
                list.retain(|e| e.doc_id != doc_id);
            }
        } else {
            self.delta_docs.push(doc_id);
        }
        if doc_id < self.postings.doc_count() && !self.delta_override_docs.contains(&doc_id) {
            self.delta_override_docs.push(doc_id);
        }
        for (tid, (tf, mask)) in tf_map {
            let list = self.delta_postings.entry(tid.0).or_default();
            let entry = PostingEntry {
                doc_id,
                tf,
                field_mask: mask,
            };
            if list.last().is_none_or(|e| e.doc_id < doc_id) {
                list.push(entry);
            } else {
                let pos = list.partition_point(|e| e.doc_id < doc_id);
                list.insert(pos, entry);
            }
            self.indexed_terms.push(tid);
        }
        let idx = doc_id as usize;
        self.doc_lengths
            .resize(self.doc_lengths.len().max(idx + 1), 0);
        if let Some(s) = self.doc_lengths.get_mut(idx) {
            *s = total.max(1);
        }
        self.field_lens
            .resize(self.field_lens.len().max(idx + 1), [0u16; NUM_BM25F_FIELDS]);
        if let Some(slot) = self.field_lens.get_mut(idx) {
            *slot = doc_fl;
        }
        if self.avg_doc_len_q8 < 256 {
            self.avg_doc_len_q8 = 256;
        }
        Ok(())
    }

    pub fn flush_delta_to_postings(&mut self) -> EngineResult<()> {
        if self.delta_docs.is_empty() {
            return Ok(());
        }
        for (tid_raw, entries) in self.delta_postings.drain() {
            let tid = SymId(tid_raw);
            for e in entries {
                self.postings
                    .add_posting(tid, e.doc_id, e.tf, e.field_mask)?;
            }
        }
        self.delta_docs.clear();
        self.delta_override_docs.clear();
        self.finalize_postings()
    }

    pub fn merge_delta_scores(
        &self,
        terms: &[(SymId, u16)],
        active_bits: Option<&[u64]>,
        top_k: usize,
        out: &mut Vec<(u32, u32)>,
    ) {
        if self.delta_postings.is_empty() || terms.is_empty() || top_k == 0 {
            return;
        }
        let n_docs = (self.doc_lengths.len() as u32)
            .max(self.postings.doc_count())
            .max(1);
        let avg_q8 = self.avg_doc_len_q8.max(256);
        let mut delta_hits: Vec<(u32, u32)> = Vec::new();
        for &(tid, q_w) in terms {
            if q_w == 0 {
                continue;
            }
            let Some(dlist) = self.delta_postings.get(&tid.0) else {
                continue;
            };
            if dlist.is_empty() {
                continue;
            }
            let df = self.postings.lookup(tid).len().saturating_add(dlist.len()) as u32;
            let idf_q8 = bm25_idf_q8(n_docs, df);
            for e in dlist {
                if !is_doc_active_pub(active_bits, e.doc_id) {
                    continue;
                }
                let dlen = doc_len_for_pub(&self.doc_lengths, e.doc_id);
                let sc = score_posting_q16(e, idf_q8, q_w, dlen, avg_q8);
                if sc > 0 {
                    if let Some(slot) = delta_hits.iter_mut().find(|(d, _)| *d == e.doc_id) {
                        slot.1 = slot.1.saturating_add(sc);
                    } else {
                        delta_hits.push((e.doc_id, sc));
                    }
                }
            }
        }
        if delta_hits.is_empty() {
            return;
        }
        for (doc_id, sc) in delta_hits {
            if let Some(existing) = out.iter_mut().find(|(d, _)| *d == doc_id) {
                existing.1 = sc;
            } else {
                out.push((doc_id, sc));
            }
        }
        out.sort_unstable_by(|a, b| match b.1.cmp(&a.1) {
            Ordering::Equal => a.0.cmp(&b.0),
            other => other,
        });
        out.truncate(top_k);
    }
}

pub(crate) fn mask_override_bits<'a>(
    base: Option<&'a [u64]>,
    overrides: &[u32],
    doc_count: usize,
    buf: &'a mut Vec<u64>,
) -> Option<&'a [u64]> {
    if overrides.is_empty() {
        return base;
    }
    let words = base.map_or_else(|| doc_count.div_ceil(64), |b| b.len());
    buf.clear();
    if let Some(b) = base {
        buf.extend_from_slice(b);
    } else {
        buf.resize(words, u64::MAX);
    }
    for &d in overrides {
        let wi = (d as usize) >> 6;
        if let Some(w) = buf.get_mut(wi) {
            *w &= !(1u64 << (d & 63));
        }
    }
    Some(buf.as_slice())
}
