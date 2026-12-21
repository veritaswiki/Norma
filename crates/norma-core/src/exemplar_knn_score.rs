use std::cell::RefCell;

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::tokenize::{for_each_char_trigram, for_each_doc_token_hash};

use super::{BM25_K1_MILLI, ExemplarKnnIndex, KnnNeighbor, KnnVoteResult, PostingSlice};

const MAX_QUERY_TERMS: usize = 96;
const MAX_QUERY_TRIGRAMS: usize = 192;
const LEXICAL_WEIGHT_MILLI: u64 = 820;
const TRIGRAM_WEIGHT_MILLI: u64 = 180;
const TRIGRAM_NORM_PIVOT: u64 = 16;

#[derive(Default)]
struct ScoreAccum {
    generation: u32,
    stamps: Vec<u32>,
    lex: Vec<u64>,
    tri: Vec<u64>,
    matched_idf: Vec<u64>,
    last_lex: Vec<(u32, u16, u64)>,
    last_tri: Vec<(u32, u16, u8)>,
    touched: Vec<u32>,
}

impl ScoreAccum {
    fn reset(&mut self, n: usize) {
        self.touched.clear();
        if self.stamps.len() < n {
            self.stamps.resize(n, 0);
            self.lex.resize(n, 0);
            self.tri.resize(n, 0);
            self.matched_idf.resize(n, 0);
            self.last_lex.resize(n, (0, 0, 0));
            self.last_tri.resize(n, (0, 0, 0));
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamps.fill(0);
            self.generation = 1;
        }
    }

    #[inline]
    fn touch(&mut self, doc_idx: u32) -> usize {
        let di = doc_idx as usize;
        let epoch = self.generation;
        if let Some(st) = self.stamps.get_mut(di)
            && *st != epoch
        {
            *st = epoch;
            if let Some(l) = self.lex.get_mut(di) {
                *l = 0;
            }
            if let Some(t) = self.tri.get_mut(di) {
                *t = 0;
            }
            if let Some(m) = self.matched_idf.get_mut(di) {
                *m = 0;
            }
            if let Some(ll) = self.last_lex.get_mut(di) {
                *ll = (0, 0, 0);
            }
            if let Some(lt) = self.last_tri.get_mut(di) {
                *lt = (0, 0, 0);
            }
            self.touched.push(doc_idx);
        }
        di
    }

    #[inline]
    fn add_lex_step(
        &mut self,
        doc_idx: u32,
        step: u16,
        idf_milli: u64,
        contrib: u64,
        count_unigram: bool,
    ) {
        if contrib == 0 {
            return;
        }
        let di = self.touch(doc_idx);
        let epoch = self.generation;
        let mut bonus = 0u64;
        if let Some(ll) = self.last_lex.get_mut(di) {
            if ll.0 == epoch && step > 0 && ll.1 + 1 == step {
                let pair_idf = ll.2.min(idf_milli);
                bonus = pair_idf.saturating_mul(450) / 1_000;
            }
            *ll = (epoch, step, idf_milli);
        }
        let base = if count_unigram { contrib } else { 0 };
        if let Some(l) = self.lex.get_mut(di) {
            *l = l.saturating_add(base).saturating_add(bonus);
        }
        if count_unigram && let Some(m) = self.matched_idf.get_mut(di) {
            *m = m.saturating_add(idf_milli);
        }
    }

    #[inline]
    fn add_tri_step(&mut self, doc_idx: u32, step: u16, idf_milli: u64, count_tri: bool) {
        if idf_milli == 0 {
            return;
        }
        let di = self.touch(doc_idx);
        let epoch = self.generation;
        let mut bonus = 0u64;
        if let Some(lt) = self.last_tri.get_mut(di) {
            let run = if lt.0 == epoch && step > 0 && lt.1 + 1 == step {
                lt.2.saturating_add(1)
            } else {
                0
            };
            if run == 1 {
                bonus = idf_milli.saturating_mul(320) / 1_000;
            } else if run >= 2 {
                bonus = idf_milli.saturating_mul(520) / 1_000;
            }
            *lt = (epoch, step, run);
        }
        let base = if count_tri { idf_milli } else { 0 };
        if let Some(t) = self.tri.get_mut(di) {
            *t = t.saturating_add(base).saturating_add(bonus);
        }
    }
}

#[derive(Default)]
struct KnnScratch {
    terms: Vec<(u64, bool)>,
    seen_terms: FxHashSet<u64>,
    trigrams: Vec<(u64, bool)>,
    seen_tris: FxHashSet<u64>,
    accum: ScoreAccum,
    cands: Vec<(u32, u64)>,
}

thread_local! {
    static KNN_SCRATCH: RefCell<KnnScratch> = RefCell::new(KnnScratch::default());
}

#[inline]
fn slice_range(s: PostingSlice) -> std::ops::Range<usize> {
    let st = s.offset as usize;
    st..st.saturating_add(s.len as usize)
}

#[inline]
fn bm25_contrib_fast(idf_milli: u64, tf_u16: u16, k1_norm: u64) -> u64 {
    let tf = u64::from(tf_u16);
    let denom = tf.saturating_mul(1_000).saturating_add(k1_norm).max(1);
    idf_milli.saturating_mul(
        tf.saturating_mul(BM25_K1_MILLI + 1_000)
            .saturating_mul(1_000)
            / denom,
    ) / 1_000
}

fn predict_with_scratch(
    index: &ExemplarKnnIndex,
    query: &str,
    k: usize,
    sc: &mut KnnScratch,
) -> Option<KnnVoteResult> {
    let n = index.doc_ids.len();
    if n == 0 || k == 0 {
        return None;
    }
    sc.terms.clear();
    sc.seen_terms.clear();
    for_each_doc_token_hash(query, |h| {
        if sc.terms.len() < MAX_QUERY_TERMS {
            let is_first = sc.seen_terms.insert(h);
            sc.terms.push((h, is_first));
        }
    });
    sc.trigrams.clear();
    sc.seen_tris.clear();
    for_each_char_trigram(query, |h| {
        if sc.trigrams.len() < MAX_QUERY_TRIGRAMS {
            let is_first = sc.seen_tris.insert(h);
            sc.trigrams.push((h, is_first));
        }
    });
    if sc.terms.is_empty() && sc.trigrams.is_empty() {
        return None;
    }

    sc.accum.reset(n);
    let mut total_q_idf = 0u64;
    for (step, &(h, is_first)) in sc.terms.iter().enumerate() {
        let Some(&sl) = index.lex_index.get(&h) else {
            continue;
        };
        if is_first {
            total_q_idf = total_q_idf.saturating_add(sl.idf_milli);
        }
        let r = slice_range(sl);
        let (Some(docs), Some(tfs)) = (index.lex_doc_ids.get(r.clone()), index.lex_tfs.get(r))
        else {
            continue;
        };
        let step_u16 = u16::try_from(step).unwrap_or(u16::MAX);
        for (&doc_idx, &tf_u16) in docs.iter().zip(tfs.iter()) {
            let Some(&k1_norm) = index.doc_k1_norm.get(doc_idx as usize) else {
                continue;
            };
            let contrib = bm25_contrib_fast(sl.idf_milli, tf_u16, k1_norm);
            sc.accum
                .add_lex_step(doc_idx, step_u16, sl.idf_milli, contrib, is_first);
        }
    }
    for (step, &(h, is_first)) in sc.trigrams.iter().enumerate() {
        let Some(&sl) = index.tri_index.get(&h) else {
            continue;
        };
        let Some(docs) = index.tri_doc_ids.get(slice_range(sl)) else {
            continue;
        };
        let step_u16 = u16::try_from(step).unwrap_or(u16::MAX);
        for &doc_idx in docs {
            sc.accum
                .add_tri_step(doc_idx, step_u16, sl.idf_milli, is_first);
        }
    }

    select_candidates_into(index, &sc.accum, total_q_idf, k, &mut sc.cands);
    aggregate_votes(index, &sc.cands)
}

pub(super) fn predict(index: &ExemplarKnnIndex, query: &str, k: usize) -> Option<KnnVoteResult> {
    KNN_SCRATCH.with(|cell| {
        if let Ok(mut sc) = cell.try_borrow_mut() {
            predict_with_scratch(index, query, k, &mut sc)
        } else {
            let mut fallback = KnnScratch::default();
            predict_with_scratch(index, query, k, &mut fallback)
        }
    })
}

fn select_candidates_into(
    index: &ExemplarKnnIndex,
    accum: &ScoreAccum,
    total_q_idf: u64,
    k: usize,
    cands: &mut Vec<(u32, u64)>,
) {
    cands.clear();
    cands.reserve(accum.touched.len());
    let idf_denom = total_q_idf.max(1);
    for &doc_idx in &accum.touched {
        let di = doc_idx as usize;
        let lex_raw = accum.lex.get(di).copied().unwrap_or(0);
        let matched_idf = accum.matched_idf.get(di).copied().unwrap_or(0);
        let cov_milli = matched_idf.saturating_mul(1_000) / idf_denom;
        let lex = lex_raw.saturating_mul(800_u64.saturating_add(cov_milli / 2)) / 1_000;
        let tri_raw = accum.tri.get(di).copied().unwrap_or(0);
        let tri_cnt = index.doc_trigram_counts.get(di).copied().unwrap_or(0);
        let tri_norm = tri_raw.saturating_mul(TRIGRAM_NORM_PIVOT)
            / u64::from(tri_cnt).saturating_add(TRIGRAM_NORM_PIVOT).max(1);
        let combined = lex
            .saturating_mul(LEXICAL_WEIGHT_MILLI)
            .saturating_add(tri_norm.saturating_mul(TRIGRAM_WEIGHT_MILLI))
            / 1_000;
        let score = if combined == 0 && (lex_raw > 0 || tri_raw > 0) {
            1
        } else {
            combined
        };
        if score > 0 {
            cands.push((doc_idx, score));
        }
    }
    if cands.is_empty() {
        return;
    }
    let take_k = k.min(cands.len());
    let cmp = |a: &(u32, u64), b: &(u32, u64)| {
        b.1.cmp(&a.1).then_with(|| {
            index
                .doc_ids
                .get(a.0 as usize)
                .cmp(&index.doc_ids.get(b.0 as usize))
        })
    };
    if take_k < cands.len() {
        cands.select_nth_unstable_by(take_k.saturating_sub(1), cmp);
        cands.truncate(take_k);
    }
    cands.sort_unstable_by(cmp);
}

fn aggregate_votes(index: &ExemplarKnnIndex, candidates: &[(u32, u64)]) -> Option<KnnVoteResult> {
    if candidates.is_empty() {
        return None;
    }
    let top1_score = candidates.first().map_or(1, |&(_, s)| s).max(1);
    let mut top_neighbors = Vec::with_capacity(candidates.len());
    let mut total_votes = 0u64;
    let mut label_votes: Vec<(String, u64)> = if candidates.len() <= 16 {
        let mut linear: Vec<(&str, u64)> = Vec::with_capacity(candidates.len());
        for &(doc_idx, score_milli) in candidates {
            let di = doc_idx as usize;
            let (Some(id), Some(label)) = (index.doc_ids.get(di), index.doc_labels.get(di)) else {
                continue;
            };
            let calibrated = (score_milli.saturating_mul(score_milli) / top1_score).max(1);
            if let Some((_, sum)) = linear.iter_mut().find(|(l, _)| *l == label.as_str()) {
                *sum = sum.saturating_add(calibrated);
            } else {
                linear.push((label.as_str(), calibrated));
            }
            total_votes = total_votes.saturating_add(calibrated);
            top_neighbors.push(KnnNeighbor {
                id: id.clone(),
                label: label.clone(),
                score_milli,
            });
        }
        linear
            .into_iter()
            .map(|(l, s)| (l.to_string(), s))
            .collect()
    } else {
        let mut vote_map: FxHashMap<&str, u64> = FxHashMap::default();
        for &(doc_idx, score_milli) in candidates {
            let di = doc_idx as usize;
            let (Some(id), Some(label)) = (index.doc_ids.get(di), index.doc_labels.get(di)) else {
                continue;
            };
            let calibrated = (score_milli.saturating_mul(score_milli) / top1_score).max(1);
            let e = vote_map.entry(label.as_str()).or_insert(0u64);
            *e = e.saturating_add(calibrated);
            total_votes = total_votes.saturating_add(calibrated);
            top_neighbors.push(KnnNeighbor {
                id: id.clone(),
                label: label.clone(),
                score_milli,
            });
        }
        vote_map
            .into_iter()
            .map(|(l, s)| (l.to_string(), s))
            .collect()
    };
    label_votes.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let (predicted_label, top_vote) = label_votes.first()?.clone();
    let second_vote = label_votes.get(1).map_or(0, |(_, v)| *v);
    let denom = total_votes.max(1);
    Some(KnnVoteResult {
        predicted_label,
        confidence_milli: u32::try_from(top_vote.saturating_mul(1_000) / denom).unwrap_or(1_000),
        margin_milli: u32::try_from(
            top_vote.saturating_sub(second_vote).saturating_mul(1_000) / denom,
        )
        .unwrap_or(0),
        top_neighbors,
        label_votes,
    })
}
