use norma_core::fxhash::FxHashMap;
use norma_core::{hash_term_u64, normalize_entity_alias};

use super::{RECALL_BUF, SpaceState, TRI_W_Q8, ThreadLocalRecallBuf, WORD_W_Q8};
use crate::bmp::{BmpQueryContext, daat_bmp_top_k};
use crate::graph_recall::{NativeGraphRecall, mask_override_bits};
use crate::graphblas::Q16_ONE;
use crate::sym_table::SymId;

impl SpaceState {
    pub(crate) fn intern_query_terms(&self, tokens: &[&str]) -> Vec<(SymId, u16)> {
        if let [single] = tokens {
            let trimmed = single.trim();
            if trimmed.is_empty() {
                return Vec::new();
            }
            return RECALL_BUF.with(|cell| {
                let mut buf = cell.borrow_mut();
                tokenize_query_fast(&self.recall, trimmed, &mut buf.terms);
                buf.terms.clone()
            });
        }
        let mut out = Vec::with_capacity(tokens.len() * 2);
        for &tok in tokens {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            RECALL_BUF.with(|cell| {
                let mut buf = cell.borrow_mut();
                tokenize_query_fast(&self.recall, trimmed, &mut buf.terms);
                for &(tid, w) in &buf.terms {
                    if !out.iter().any(|&(id, _)| id == tid) {
                        out.push((tid, w));
                    }
                }
            });
        }
        out
    }

    pub(crate) fn query_bmp(
        &self,
        terms: &[(SymId, u16)],
        top_k: usize,
        active_only: bool,
    ) -> Vec<(u32, u32)> {
        if terms.is_empty() || top_k == 0 || self.doc_to_atom.is_empty() {
            return Vec::new();
        }
        let base_bits = if active_only {
            Some(self.soa.active_bitset.as_slice())
        } else {
            self.recall.active_bits()
        };
        let mut out = Vec::with_capacity(top_k.min(64));
        RECALL_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let ThreadLocalRecallBuf {
                bmp_scratch,
                masked_bits,
                ..
            } = &mut *buf;
            let active_bits = mask_override_bits(
                base_bits,
                self.recall.delta_override_docs(),
                self.doc_to_atom.len(),
                masked_bits,
            );
            let ctx = BmpQueryContext {
                doc_lengths: self.recall.doc_lengths(),
                avg_doc_len_q8: self.recall.avg_doc_len_q8().max(self.soa.avg_doc_len_q8()),
                active_bits,
                field_lens: self.recall.field_lens(),
                norm_teb: self.recall.norm_teb(),
                avg_field_len_q8: self.recall.avg_field_len_q8(),
                inv_avg_field_len_q16: self.recall.inv_avg_field_len_q16(),
            };
            daat_bmp_top_k(
                &self.recall.postings,
                terms,
                &ctx,
                Q16_ONE,
                top_k,
                bmp_scratch,
                &mut out,
            );
            if self.recall.has_delta() {
                self.recall
                    .merge_delta_scores(terms, base_bits, top_k, &mut out);
            }
        });
        out
    }

    pub(crate) fn score_doc_ids(
        &self,
        query_terms: &[(SymId, u16)],
        active_symbols: &[&str],
        top_k: usize,
        out_scores: &mut Vec<(u32, u32)>,
    ) {
        self.score_doc_ids_with_opts(query_terms, active_symbols, top_k, false, out_scores);
    }

    pub(crate) fn score_doc_ids_with_opts(
        &self,
        query_terms: &[(SymId, u16)],
        active_symbols: &[&str],
        top_k: usize,
        skip_trigram_fallback: bool,
        out_scores: &mut Vec<(u32, u32)>,
    ) {
        out_scores.clear();
        if top_k == 0 || self.doc_to_atom.is_empty() {
            return;
        }
        let base_bits = Some(self.soa.active_bitset.as_slice());
        RECALL_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let ThreadLocalRecallBuf {
                bmp_scratch,
                word_terms,
                masked_bits,
                ..
            } = &mut *buf;
            if query_terms.is_empty() {
                return;
            }
            let active_bits = mask_override_bits(
                base_bits,
                self.recall.delta_override_docs(),
                self.doc_to_atom.len(),
                masked_bits,
            );
            let ctx = BmpQueryContext {
                doc_lengths: self.recall.doc_lengths(),
                avg_doc_len_q8: self.recall.avg_doc_len_q8().max(self.soa.avg_doc_len_q8()),
                active_bits,
                field_lens: self.recall.field_lens(),
                norm_teb: self.recall.norm_teb(),
                avg_field_len_q8: self.recall.avg_field_len_q8(),
                inv_avg_field_len_q16: self.recall.inv_avg_field_len_q16(),
            };
            word_terms.clear();
            word_terms.extend(query_terms.iter().copied().filter(|&(_, w)| w >= WORD_W_Q8));
            let has_cjk_tri = query_terms.iter().any(|&(tid, w)| {
                w < WORD_W_Q8
                    && self
                        .recall
                        .sym
                        .get_str(tid)
                        .is_some_and(|s| s.chars().any(norma_core::is_cjk_char))
            });
            let bmp_k = top_k.max(16);
            let alpha_q16 = Q16_ONE;
            if !word_terms.is_empty() && !has_cjk_tri {
                daat_bmp_top_k(
                    &self.recall.postings,
                    word_terms,
                    &ctx,
                    alpha_q16,
                    bmp_k,
                    bmp_scratch,
                    out_scores,
                );
                if self.recall.has_delta() {
                    self.recall
                        .merge_delta_scores(word_terms, base_bits, bmp_k, out_scores);
                }
                let exact_short_circuit = skip_trigram_fallback && !out_scores.is_empty();
                let strong_word_hit =
                    word_terms.len() >= 2 && out_scores.first().is_some_and(|&(_, s)| s >= 1_200);
                let trigram_min = if word_terms.len() >= 3 {
                    4
                } else {
                    (top_k / 2).max(4)
                };
                if !exact_short_circuit
                    && !strong_word_hit
                    && out_scores.len() < trigram_min
                    && word_terms.len() < query_terms.len()
                {
                    daat_bmp_top_k(
                        &self.recall.postings,
                        query_terms,
                        &ctx,
                        Q16_ONE,
                        bmp_k,
                        bmp_scratch,
                        out_scores,
                    );
                    if self.recall.has_delta() {
                        self.recall
                            .merge_delta_scores(query_terms, base_bits, bmp_k, out_scores);
                    }
                }
            } else {
                daat_bmp_top_k(
                    &self.recall.postings,
                    query_terms,
                    &ctx,
                    Q16_ONE,
                    bmp_k,
                    bmp_scratch,
                    out_scores,
                );
                if self.recall.has_delta() {
                    self.recall
                        .merge_delta_scores(query_terms, base_bits, bmp_k, out_scores);
                }
            }
        });
        if !active_symbols.is_empty() {
            let mut sym_boost: FxHashMap<u32, u32> = FxHashMap::default();
            for &sym in active_symbols {
                let norm = normalize_entity_alias(sym);
                let key = if norm.is_empty() { sym.trim() } else { &norm };
                if key.is_empty() {
                    continue;
                }
                let h = hash_term_u64(key);
                self.soa.visit_subject_docs(h, |doc_id| {
                    if self.soa.is_active(doc_id) {
                        *sym_boost.entry(doc_id).or_insert(0) += 512;
                    }
                });
            }
            for (doc_id, sc) in out_scores.iter_mut() {
                if let Some(b) = sym_boost.remove(doc_id) {
                    *sc = sc.saturating_add(b);
                }
            }
            for (doc_id, b) in sym_boost {
                out_scores.push((doc_id, b));
            }
            out_scores.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        }
        out_scores.truncate(top_k);
    }

    pub(crate) fn fuzzy_sym_candidates(&self, missing: &[&str], scores_empty: bool) -> Vec<String> {
        if missing.is_empty() || self.word_bucket.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::new();
        for &q_word in missing {
            let qb = q_word.as_bytes();
            let qlen = qb.len();
            if !(3..=64).contains(&qlen) {
                continue;
            }
            let min_len = qlen.saturating_sub(1) as u8;
            let max_len = qlen.saturating_add(1).min(64) as u8;
            let start = self
                .word_bucket
                .partition_point(|&(l, _, _, _)| l < min_len);
            let qfirst = qb[0];
            let qlast = qb[qlen - 1];
            for &(len, first, last, sid) in self.word_bucket.get(start..).unwrap_or(&[]) {
                if len > max_len {
                    break;
                }
                if first != qfirst && last != qlast {
                    continue;
                }
                let Some(word) = self.recall.sym.get_str(sid) else {
                    continue;
                };
                if norma_core::damerau_levenshtein_within(q_word, word, 1).is_some()
                    && !out.iter().any(|x| x == word)
                {
                    out.push(word.to_owned());
                    if out.len() >= 16 {
                        return out;
                    }
                }
            }
        }
        if out.is_empty() && scores_empty {
            for &(_, _, _, sid) in &self.word_bucket {
                let Some(word) = self.recall.sym.get_str(sid) else {
                    continue;
                };
                let wb = word.as_bytes();
                for &q_word in missing {
                    let qb = q_word.as_bytes();
                    if q_word.len() >= 4 && wb.len() >= 4 {
                        let mut ovlp = 0usize;
                        let mut q_tris = 0usize;
                        for qw in qb.windows(3) {
                            q_tris += 1;
                            if wb.windows(3).any(|w| w == qw) {
                                ovlp += 1;
                            }
                        }
                        if ovlp >= 3 {
                            let w_tris = wb.len().saturating_sub(2).max(1);
                            let union = q_tris.saturating_add(w_tris).saturating_sub(ovlp).max(1);
                            let jacc_pct = (ovlp * 100) / union;
                            let pfx = wb.iter().zip(qb.iter()).take_while(|(a, b)| a == b).count();
                            if (jacc_pct >= 25 || pfx >= 5) && !out.iter().any(|x| x == word) {
                                out.push(word.to_owned());
                                if out.len() >= 16 {
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
        }
        out.truncate(16);
        out
    }
}

pub(super) fn tokenize_query_fast(
    recall: &NativeGraphRecall,
    query: &str,
    out: &mut Vec<(SymId, u16)>,
) {
    out.clear();
    if !query.is_ascii() {
        recall.tokenize_query_into(query, out);
        return;
    }
    let bytes = query.as_bytes();
    let (mut i, mut word_buf, mut tri_buf) = (0usize, [0u8; 64], [b'3', b'g', b':', 0, 0, 0]);
    while i < bytes.len() {
        while bytes.get(i).is_some_and(|b| !b.is_ascii_alphanumeric()) {
            i += 1;
        }
        let start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_alphanumeric) {
            i += 1;
        }
        let len = i.saturating_sub(start);
        if len < 2 {
            continue;
        }
        if len > word_buf.len() {
            recall.tokenize_query_into(query, out);
            return;
        }
        for (k, &b) in bytes.get(start..i).unwrap_or_default().iter().enumerate() {
            if let Some(slot) = word_buf.get_mut(k) {
                *slot = b.to_ascii_lowercase();
            }
        }
        let word = std::str::from_utf8(word_buf.get(..len).unwrap_or_default()).unwrap_or("");
        if let Some(tid) = recall.sym.get_id(word) {
            if !out.iter().any(|&(id, _)| id == tid) {
                out.push((tid, WORD_W_Q8));
            }
        } else if len >= 3 {
            for w in word_buf.get(..len).unwrap_or_default().windows(3) {
                if let [a, b, c] = *w {
                    tri_buf[3] = a;
                    tri_buf[4] = b;
                    tri_buf[5] = c;
                    if let Ok(tri) = std::str::from_utf8(&tri_buf)
                        && let Some(tid) = recall.sym.get_id(tri)
                        && !out.iter().any(|&(id, _)| id == tid)
                    {
                        out.push((tid, TRI_W_Q8));
                    }
                }
            }
        }
    }
}
