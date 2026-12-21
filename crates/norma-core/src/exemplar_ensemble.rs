use crate::fxhash::{FxHashMap, FxHashSet};

use crate::causal_state::Tier0DirectAnswer;
use crate::exemplar_knn::{ExemplarKnnIndex, KnnNeighbor, LabeledExemplar};
use crate::ncd::{ncd_similarity_milli_precomputed, ncz2_compressed_len};

const MAX_NCD_PROTO_BYTES: usize = 4_096;

#[path = "exemplar_parse.rs"]
mod exemplar_parse;

pub use exemplar_parse::extract_labeled_exemplars_from_texts;
use exemplar_parse::{
    SHAPE_HAS_ACRONYM, baseline_l1_normalize, cmp_f64_desc, extract_char_ngrams,
    extract_word_features, format_tiebreak_hint, softmax, to_milli,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundaryExemplar {
    pub id: String,
    pub label: String,
    pub text: String,
    pub score_milli: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SymbolicEnsembleDecision {
    DirectAnswer(Tier0DirectAnswer),
    TieBreak {
        boundary_exemplars: Vec<BoundaryExemplar>,
        formatted_hint: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiScaleClassification {
    pub predicted_label: String,
    pub confidence_milli: u32,
    pub margin_milli: u32,
    pub class_votes: Vec<(String, u64)>,
    pub decision: SymbolicEnsembleDecision,
}

#[derive(Clone, Debug)]
struct IndexedExemplar {
    id: String,
    class_idx: usize,
    text: String,
    word_tf: FxHashMap<u64, u32>,
    word_len: f64,
    char_vec: FxHashMap<u64, f64>,
}

#[derive(Clone, Debug, Default)]
pub struct MultiScaleSymbolicClassifier {
    classes: Vec<String>,
    class_index: FxHashMap<String, usize>,
    exemplars: Vec<IndexedExemplar>,
    word_idf: FxHashMap<u64, f64>,
    avg_word_len: f64,
    char_idf: FxHashMap<u64, f64>,
    char_centroids: Vec<FxHashMap<u64, f64>>,
    class_term_counts: Vec<FxHashMap<u64, u32>>,
    class_total_terms: Vec<f64>,
    class_exemplar_counts: Vec<f64>,
    class_acronym_rates: Vec<f64>,
    class_word_idf: FxHashMap<u64, f64>,
    avg_class_word_len: f64,
    bg_term_counts: FxHashMap<u64, u32>,
    bg_total_terms: f64,
    pmi_vocab_size: f64,
    class_prototypes: Vec<String>,
    class_proto_clens: Vec<usize>,
    knn_index: ExemplarKnnIndex,
}

impl MultiScaleSymbolicClassifier {
    #[must_use]
    pub fn build(exemplars: &[LabeledExemplar]) -> Self {
        if exemplars.is_empty() {
            return Self::default();
        }
        let mut classes: Vec<String> = exemplars
            .iter()
            .map(|e| e.label.clone())
            .collect::<FxHashSet<_>>()
            .into_iter()
            .collect();
        classes.sort();
        let class_index: FxHashMap<String, usize> = classes
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), i))
            .collect();
        let (num_classes, n_docs) = (classes.len(), exemplars.len() as f64);
        let (mut word_df, mut char_df) = (FxHashMap::default(), FxHashMap::default());
        let mut class_term_counts = vec![FxHashMap::default(); num_classes];
        let mut class_total_terms = vec![0.0; num_classes];
        let mut class_exemplar_counts = vec![0.0_f64; num_classes];
        let mut bg_term_counts: FxHashMap<u64, u32> = FxHashMap::default();
        let (mut bg_total_terms, mut total_word_len) = (0.0, 0.0);
        let mut raw_docs = Vec::with_capacity(exemplars.len());

        for ex in exemplars {
            let c_idx = class_index.get(&ex.label).copied().unwrap_or(0);
            if let Some(cnt) = class_exemplar_counts.get_mut(c_idx) {
                *cnt += 1.0;
            }
            let (word_tf, word_len) = extract_word_features(&ex.text);
            let char_tf = extract_char_ngrams(&ex.text);
            total_word_len += word_len;
            for (&h, &cnt) in &word_tf {
                *word_df.entry(h).or_insert(0_u32) += 1;
                if let Some(m) = class_term_counts.get_mut(c_idx) {
                    *m.entry(h).or_insert(0_u32) += cnt;
                }
                if let Some(t) = class_total_terms.get_mut(c_idx) {
                    *t += f64::from(cnt);
                }
                *bg_term_counts.entry(h).or_insert(0) += cnt;
                bg_total_terms += f64::from(cnt);
            }
            for &h in char_tf.keys() {
                *char_df.entry(h).or_insert(0_u32) += 1;
            }
            raw_docs.push((ex, c_idx, word_tf, word_len, char_tf));
        }

        let word_idf: FxHashMap<u64, f64> = word_df
            .into_iter()
            .map(|(h, df)| {
                (
                    h,
                    (((n_docs - f64::from(df) + 0.5) / (f64::from(df) + 0.5)) + 1.0).ln(),
                )
            })
            .collect();
        let char_idf: FxHashMap<u64, f64> = char_df
            .into_iter()
            .map(|(h, df)| (h, ((n_docs + 1.0) / (f64::from(df) + 1.0)).ln() + 1.0))
            .collect();
        let mut char_centroids = vec![FxHashMap::default(); num_classes];
        let mut class_prototypes = vec![String::new(); num_classes];
        let mut indexed = Vec::with_capacity(raw_docs.len());
        for (ex, c_idx, word_tf, word_len, char_tf) in raw_docs {
            let char_vec = build_tfidf_unit_vec(&char_tf, &char_idf);
            if let Some(cent) = char_centroids.get_mut(c_idx) {
                for (&h, &w) in &char_vec {
                    *cent.entry(h).or_insert(0.0) += w;
                }
            }
            if let Some(proto) = class_prototypes.get_mut(c_idx) {
                let text = ex.text.trim();
                if !text.is_empty() && proto.len() < MAX_NCD_PROTO_BYTES {
                    if !proto.is_empty() {
                        proto.push('\n');
                    }
                    let rem = MAX_NCD_PROTO_BYTES.saturating_sub(proto.len());
                    let clipped = text.get(..rem).unwrap_or_else(|| {
                        let mut end = rem.min(text.len());
                        while end > 0 && !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        text.get(..end).unwrap_or("")
                    });
                    proto.push_str(clipped);
                }
            }
            indexed.push(IndexedExemplar {
                id: ex.id.clone(),
                class_idx: c_idx,
                text: ex.text.clone(),
                word_tf,
                word_len,
                char_vec,
            });
        }
        char_centroids.iter_mut().for_each(l2_normalize_map);
        let class_proto_clens: Vec<usize> = class_prototypes
            .iter()
            .map(|p| ncz2_compressed_len(p.as_bytes()))
            .collect();
        let mut class_df: FxHashMap<u64, u32> = FxHashMap::default();
        for cmap in &class_term_counts {
            for &h in cmap.keys() {
                *class_df.entry(h).or_insert(0) += 1;
            }
        }
        let c_f = (num_classes as f64).max(1.0);
        let class_word_idf: FxHashMap<u64, f64> = class_df
            .into_iter()
            .map(|(h, df)| {
                let d = f64::from(df);
                (h, (((c_f - d + 0.5) / (d + 0.5)) + 1.0).ln().max(0.05))
            })
            .collect();
        let avg_class_word_len = (class_total_terms
            .iter()
            .zip(class_exemplar_counts.iter())
            .map(|(&tot, &cnt)| tot / cnt.max(1.0))
            .sum::<f64>()
            / c_f)
            .max(1.0);

        let class_acronym_rates: Vec<f64> = class_term_counts
            .iter()
            .zip(class_exemplar_counts.iter())
            .map(|(cmap, &cnt)| {
                let raw = f64::from(cmap.get(&SHAPE_HAS_ACRONYM).copied().unwrap_or(0)) / 2.0;
                (raw / cnt.max(1.0)).clamp(0.0, 1.0)
            })
            .collect();

        Self {
            classes,
            class_index,
            exemplars: indexed,
            word_idf,
            avg_word_len: (total_word_len / n_docs).max(1.0),
            char_idf,
            char_centroids,
            class_term_counts,
            class_total_terms,
            class_exemplar_counts,
            class_acronym_rates,
            class_word_idf,
            avg_class_word_len,
            pmi_vocab_size: (bg_term_counts.len() as f64).max(1.0),
            bg_term_counts,
            bg_total_terms,
            class_prototypes,
            class_proto_clens,
            knn_index: ExemplarKnnIndex::build(exemplars),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.exemplars.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.exemplars.is_empty()
    }

    #[must_use]
    pub fn num_classes(&self) -> usize {
        self.classes.len()
    }

    #[must_use]
    pub fn classify(
        &self,
        query: &str,
        k: usize,
        margin_threshold_milli: u32,
    ) -> Option<MultiScaleClassification> {
        if self.exemplars.is_empty() || self.classes.is_empty() || query.trim().is_empty() {
            return None;
        }
        let (num_classes, k_eff) = (self.classes.len(), k.clamp(1, self.exemplars.len()));
        let (q_word, _) = extract_word_features(query);
        let q_char_vec = build_tfidf_unit_vec(&extract_char_ngrams(query), &self.char_idf);
        let bm25_ex = self.score_exemplars_bm25(&q_word);
        let char_ex: Vec<f64> = self
            .exemplars
            .iter()
            .map(|e| dot_sparse(&q_char_vec, &e.char_vec))
            .collect();
        let p_bm25 = baseline_l1_normalize(&self.aggregate_topk_votes(&bm25_ex, k_eff));
        let char_knn = self.aggregate_topk_votes(&char_ex, k_eff);
        let max_cknn = char_knn.iter().copied().fold(0.0_f64, f64::max);
        let raw_char: Vec<f64> = self
            .char_centroids
            .iter()
            .zip(char_knn.iter())
            .map(|(cent, &ks)| {
                0.65 * dot_sparse(&q_char_vec, cent)
                    + 0.35 * if max_cknn > 1e-12 { ks / max_cknn } else { 0.0 }
            })
            .collect();
        let p_char = baseline_l1_normalize(&raw_char);
        let p_pmi = self.score_classes_pmi(&q_word);
        let p_proto = self.score_classes_bm25_prototype(&q_word);
        let max_bm25 = bm25_ex.iter().copied().fold(0.0_f64, f64::max);
        let multi_ex: Vec<f64> = bm25_ex
            .iter()
            .zip(char_ex.iter())
            .map(|(&b, &c)| 0.65 * if max_bm25 > 1e-12 { b / max_bm25 } else { 0.0 } + 0.35 * c)
            .collect();
        let p_knn = self.score_classes_knn(query, k_eff, &multi_ex);
        let q_bytes = query.trim().as_bytes();
        let q_clen = ncz2_compressed_len(q_bytes);
        let raw_ncd: Vec<f64> = self
            .class_prototypes
            .iter()
            .zip(self.class_proto_clens.iter())
            .map(|(proto, &p_clen)| {
                f64::from(ncd_similarity_milli_precomputed(
                    q_bytes,
                    q_clen,
                    proto.as_bytes(),
                    p_clen,
                ))
            })
            .collect();
        let p_ncd = baseline_l1_normalize(&raw_ncd);

        let q_has_acronym = q_word.contains_key(&SHAPE_HAS_ACRONYM);
        let mut raw_combined: Vec<f64> = (0..num_classes)
            .map(|c| {
                let bm25_m = to_milli(p_bm25.get(c).copied().unwrap_or(0.0));
                let proto_m = to_milli(p_proto.get(c).copied().unwrap_or(0.0));
                let char_m = to_milli(p_char.get(c).copied().unwrap_or(0.0));
                let pmi_m = to_milli(p_pmi.get(c).copied().unwrap_or(0.0));
                let knn_m = to_milli(p_knn.get(c).copied().unwrap_or(0.0));
                let ncd_m = to_milli(p_ncd.get(c).copied().unwrap_or(0.0));
                let score_micro = 240 * bm25_m
                    + 260 * proto_m
                    + 120 * char_m
                    + 190 * pmi_m
                    + 110 * knn_m
                    + 80 * ncd_m;
                let base = (score_micro as f64) / 1_000_000.0;
                let rate = self.class_acronym_rates.get(c).copied().unwrap_or(0.0);
                let mult = if rate < 0.25 {
                    1.0
                } else if q_has_acronym {
                    1.0 + 0.85 * rate
                } else {
                    (1.0 - 0.90 * rate).max(0.10)
                };
                base * mult
            })
            .collect();
        let comb_sum: f64 = raw_combined.iter().sum();
        if comb_sum > 1e-12 {
            for v in &mut raw_combined {
                *v /= comb_sum;
            }
        }
        let mut ranked: Vec<(usize, f64)> = raw_combined.into_iter().enumerate().collect();
        ranked.sort_by(|&(ia, sa), &(ib, sb)| {
            cmp_f64_desc(sa, sb).then_with(|| self.classes.get(ia).cmp(&self.classes.get(ib)))
        });

        let (top1_idx, top1_score) = ranked.first().copied()?;
        let top2_score = ranked.get(1).map_or(0.0, |&(_, s)| s);
        let predicted_label = self.classes.get(top1_idx)?.clone();
        let confidence_milli = to_milli(top1_score) as u32;
        let margin_milli = if num_classes == 1 {
            1000
        } else {
            to_milli((top1_score - top2_score).max(0.0)) as u32
        };
        let class_votes: Vec<(String, u64)> = ranked
            .iter()
            .filter_map(|&(i, s)| self.classes.get(i).map(|l| (l.clone(), to_milli(s))))
            .collect();
        let proto_top1 = ranked_indices(&p_proto).first().map(|&(i, _)| i);
        let bm25_top1 = ranked_indices(&p_bm25).first().map(|&(i, _)| i);
        let consensus_ok = proto_top1 == Some(top1_idx) && bm25_top1 == Some(top1_idx);
        let allow_direct = num_classes == 1
            || (margin_milli >= margin_threshold_milli
                && (consensus_ok || margin_milli >= margin_threshold_milli.saturating_add(120)));

        let decision = if allow_direct {
            let supporting_atom_ids: Vec<String> = ranked_indices(&multi_ex)
                .into_iter()
                .filter_map(|(i, _)| {
                    self.exemplars
                        .get(i)
                        .filter(|e| e.class_idx == top1_idx)
                        .map(|e| e.id.clone())
                })
                .take(3)
                .collect();
            let audit_trail = vec![
                format!(
                    "predicted={predicted_label} confidence_milli={confidence_milli} margin_milli={margin_milli}"
                ),
                format!(
                    "signals bm25={} proto={} char={} pmi={} knn={} ncd={}",
                    to_milli(p_bm25.get(top1_idx).copied().unwrap_or(0.0)),
                    to_milli(p_proto.get(top1_idx).copied().unwrap_or(0.0)),
                    to_milli(p_char.get(top1_idx).copied().unwrap_or(0.0)),
                    to_milli(p_pmi.get(top1_idx).copied().unwrap_or(0.0)),
                    to_milli(p_knn.get(top1_idx).copied().unwrap_or(0.0)),
                    to_milli(p_ncd.get(top1_idx).copied().unwrap_or(0.0)),
                ),
            ];
            SymbolicEnsembleDecision::DirectAnswer(Tier0DirectAnswer {
                answer: predicted_label.clone(),
                confidence_milli,
                supporting_atom_ids,
                audit_trail,
            })
        } else {
            let boundary_exemplars = self.select_boundary_exemplars(&ranked, &multi_ex);
            let formatted_hint = format_tiebreak_hint(&class_votes, &boundary_exemplars);
            SymbolicEnsembleDecision::TieBreak {
                boundary_exemplars,
                formatted_hint,
            }
        };

        Some(MultiScaleClassification {
            predicted_label,
            confidence_milli,
            margin_milli,
            class_votes,
            decision,
        })
    }

    fn score_exemplars_bm25(&self, q_word: &FxHashMap<u64, u32>) -> Vec<f64> {
        let (k1, b) = (1.2_f64, 0.70_f64);
        self.exemplars
            .iter()
            .map(|ex| {
                let norm = k1 * (1.0 - b + b * (ex.word_len / self.avg_word_len));
                q_word
                    .keys()
                    .filter_map(|&h| {
                        let tf = f64::from(*ex.word_tf.get(&h)?);
                        let idf = *self.word_idf.get(&h)?;
                        Some(
                            (if h & 1 == 1 { 1.6 } else { 1.0 }) * idf * (tf * (k1 + 1.0))
                                / (tf + norm).max(1e-12),
                        )
                    })
                    .sum()
            })
            .collect()
    }

    fn aggregate_topk_votes(&self, ex_scores: &[f64], k_eff: usize) -> Vec<f64> {
        let mut votes = vec![0.0; self.classes.len()];
        for (rank, (idx, score)) in ranked_indices(ex_scores)
            .into_iter()
            .take(k_eff)
            .enumerate()
        {
            if score <= 0.0 {
                break;
            }
            if let Some(slot) = self
                .exemplars
                .get(idx)
                .and_then(|e| votes.get_mut(e.class_idx))
            {
                *slot += score / (1.0 + 0.08 * (rank as f64));
            }
        }
        votes
    }

    fn score_classes_pmi(&self, q_word: &FxHashMap<u64, u32>) -> Vec<f64> {
        let num_classes = self.classes.len();
        if num_classes <= 1 {
            return vec![1.0; num_classes];
        }
        let (alpha, denom_v) = (0.5_f64, 0.5 * self.pmi_vocab_size);
        let (mut raw, mut q_wsum) = (vec![0.0; num_classes], 0.0);
        for (&h, &cnt) in q_word {
            if let Some(&bg_u32) = self.bg_term_counts.get(&h) {
                let bg_cnt = f64::from(bg_u32);
                let w = (if h & 1 == 1 { 1.5 } else { 1.0 }) * (1.0 + f64::from(cnt).ln());
                q_wsum += w;
                for (c, slot) in raw.iter_mut().enumerate() {
                    let c_cnt = f64::from(
                        self.class_term_counts
                            .get(c)
                            .and_then(|m| m.get(&h))
                            .copied()
                            .unwrap_or(0),
                    );
                    let c_tot = self.class_total_terms.get(c).copied().unwrap_or(0.0);
                    let p_c = (c_cnt + alpha) / (c_tot + denom_v);
                    let p_o = ((bg_cnt - c_cnt).max(0.0) + alpha)
                        / ((self.bg_total_terms - c_tot).max(0.0) + denom_v);
                    *slot += w * (p_c / p_o).ln();
                }
            }
        }
        let q_has_acronym = q_word.contains_key(&SHAPE_HAS_ACRONYM);
        for (c, slot) in raw.iter_mut().enumerate() {
            let rate = self.class_acronym_rates.get(c).copied().unwrap_or(0.0);
            if !q_has_acronym && rate > 0.35 {
                *slot -= 2.2 * rate;
            }
        }
        if q_wsum <= 1e-12 {
            return vec![1.0 / (num_classes as f64); num_classes];
        }
        let scale = q_wsum.sqrt().max(1.0);
        softmax(&raw.into_iter().map(|v| v / scale).collect::<Vec<_>>())
    }

    fn score_classes_knn(&self, query: &str, k_eff: usize, multi_ex: &[f64]) -> Vec<f64> {
        let num_classes = self.classes.len();
        let neighbors: Vec<KnnNeighbor> = self
            .knn_index
            .predict(query, k_eff)
            .map(|r| r.top_neighbors)
            .unwrap_or_default();
        let mut idx_votes = vec![0.0; num_classes];
        if let Some(first) = neighbors.first() {
            let (s1, s2) = (
                first.score_milli as f64,
                neighbors.get(1).map_or(0.0, |n| n.score_milli as f64),
            );
            let boost = if s1 > 0.0 {
                1.0 + (s1 - s2).max(0.0) / s1
            } else {
                1.0
            };
            for (rank, nb) in neighbors.iter().enumerate() {
                if let Some(slot) = self
                    .class_index
                    .get(&nb.label)
                    .and_then(|&c| idx_votes.get_mut(c))
                {
                    *slot += (nb.score_milli as f64) * if rank == 0 { boost } else { 1.0 };
                }
            }
        }
        let order = ranked_indices(multi_ex);
        let top_len = k_eff.min(order.len());
        let min_top = order
            .get(top_len.saturating_sub(1))
            .map_or(0.0, |&(_, s)| s);
        let mut multi_votes = vec![0.0; num_classes];
        for &(idx, score) in order.iter().take(top_len) {
            if score <= 0.0 {
                break;
            }
            if let Some(slot) = self
                .exemplars
                .get(idx)
                .and_then(|e| multi_votes.get_mut(e.class_idx))
            {
                *slot += (score - min_top).max(0.0) + 0.05 * score;
            }
        }
        let (p_idx, p_multi) = (
            baseline_l1_normalize(&idx_votes),
            baseline_l1_normalize(&multi_votes),
        );
        (0..num_classes)
            .map(|c| {
                0.45 * p_idx.get(c).copied().unwrap_or(0.0)
                    + 0.55 * p_multi.get(c).copied().unwrap_or(0.0)
            })
            .collect()
    }

    fn score_classes_bm25_prototype(&self, q_word: &FxHashMap<u64, u32>) -> Vec<f64> {
        let num_classes = self.classes.len();
        if num_classes <= 1 {
            return vec![1.0; num_classes];
        }
        let (k1, b) = (0.6_f64, 0.50_f64);
        let q_has_acronym = q_word.contains_key(&SHAPE_HAS_ACRONYM);
        let mut scores = vec![0.0_f64; num_classes];
        for (c, slot) in scores.iter_mut().enumerate() {
            let Some(cmap) = self.class_term_counts.get(c) else {
                continue;
            };
            let c_cnt = self
                .class_exemplar_counts
                .get(c)
                .copied()
                .unwrap_or(1.0)
                .max(1.0);
            let avg_len_c = self.class_total_terms.get(c).copied().unwrap_or(1.0) / c_cnt;
            let norm = k1 * (1.0 - b + b * (avg_len_c / self.avg_class_word_len));
            let mut sum = 0.0_f64;
            for (&h, &q_cnt) in q_word {
                let Some(&tf_u32) = cmap.get(&h) else {
                    continue;
                };
                let cidf = self.class_word_idf.get(&h).copied().unwrap_or(0.05);
                let widf = self.word_idf.get(&h).copied().unwrap_or(0.5);
                let tf_rate = f64::from(tf_u32) / c_cnt;
                let q_w = (if h & 1 == 1 { 1.6 } else { 1.0 }) * (1.0 + f64::from(q_cnt).ln());
                let sat = (tf_rate * (k1 + 1.0)) / (tf_rate + norm).max(1e-12);
                sum += q_w * (0.60 * cidf + 0.40 * widf) * sat;
            }
            let rate = self.class_acronym_rates.get(c).copied().unwrap_or(0.0);
            let shape_mult = if q_has_acronym {
                1.0 + 0.75 * rate
            } else {
                (1.0 - 0.80 * rate).max(0.15)
            };
            *slot = sum * shape_mult;
        }
        baseline_l1_normalize(&scores)
    }

    fn select_boundary_exemplars(
        &self,
        ranked_classes: &[(usize, f64)],
        multi_ex: &[f64],
    ) -> Vec<BoundaryExemplar> {
        let order = ranked_indices(multi_ex);
        let top_cls: Vec<usize> = ranked_classes.iter().take(3).map(|&(c, _)| c).collect();
        let mut chosen = Vec::with_capacity(8);
        for &target in top_cls.iter().take(2) {
            let mut added = 0usize;
            for &(i, _) in &order {
                if added >= 3 {
                    break;
                }
                if !chosen.contains(&i)
                    && self.exemplars.get(i).is_some_and(|e| e.class_idx == target)
                {
                    chosen.push(i);
                    added += 1;
                }
            }
        }
        if let Some(&third) = top_cls.get(2)
            && let Some(&(i, _)) = order.iter().find(|&&(i, _)| {
                !chosen.contains(&i) && self.exemplars.get(i).is_some_and(|e| e.class_idx == third)
            })
        {
            chosen.push(i);
        }
        chosen
            .into_iter()
            .filter_map(|i| {
                let ex = self.exemplars.get(i)?;
                let label = self.classes.get(ex.class_idx)?.clone();
                Some(BoundaryExemplar {
                    id: ex.id.clone(),
                    label,
                    text: ex.text.clone(),
                    score_milli: to_milli(multi_ex.get(i).copied().unwrap_or(0.0)),
                })
            })
            .collect()
    }
}

fn ranked_indices(scores: &[f64]) -> Vec<(usize, f64)> {
    let mut order: Vec<(usize, f64)> = scores.iter().copied().enumerate().collect();
    order.sort_by(|&(ia, sa), &(ib, sb)| cmp_f64_desc(sa, sb).then_with(|| ia.cmp(&ib)));
    order
}

fn build_tfidf_unit_vec(
    tf: &FxHashMap<u64, u32>,
    idf: &FxHashMap<u64, f64>,
) -> FxHashMap<u64, f64> {
    let mut vec: FxHashMap<u64, f64> = tf
        .iter()
        .filter_map(|(&h, &c)| Some((h, (1.0 + f64::from(c).ln()) * (*idf.get(&h)?))))
        .collect();
    l2_normalize_map(&mut vec);
    vec
}

fn l2_normalize_map(vec: &mut FxHashMap<u64, f64>) {
    let norm = vec.values().map(|v| v * v).sum::<f64>().sqrt();
    if norm > 1e-12 {
        vec.values_mut().for_each(|v| *v /= norm);
    }
}

fn dot_sparse(a: &FxHashMap<u64, f64>, b: &FxHashMap<u64, f64>) -> f64 {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    small
        .iter()
        .filter_map(|(k, &v)| large.get(k).map(|&lv| v * lv))
        .sum()
}
