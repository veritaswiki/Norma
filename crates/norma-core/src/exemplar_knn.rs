use crate::fxhash::{FxHashMap, FxHashSet};

use crate::tokenize::{for_each_char_trigram, for_each_doc_token_hash};

#[path = "exemplar_ensemble.rs"]
mod exemplar_ensemble;
#[path = "exemplar_knn_score.rs"]
mod exemplar_knn_score;
#[cfg(test)]
#[path = "exemplar_knn_test.rs"]
mod exemplar_knn_test;

pub use exemplar_ensemble::{
    BoundaryExemplar, MultiScaleClassification, MultiScaleSymbolicClassifier,
    SymbolicEnsembleDecision, extract_labeled_exemplars_from_texts,
};

const MAX_TRIGRAMS_PER_DOC: usize = 192;
const BM25_K1_MILLI: u64 = 1_200;
const BM25_B_MILLI: u64 = 750;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabeledExemplar {
    pub id: String,
    pub text: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnnNeighbor {
    pub id: String,
    pub label: String,
    pub score_milli: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnnVoteResult {
    pub predicted_label: String,
    pub confidence_milli: u32,
    pub margin_milli: u32,
    pub top_neighbors: Vec<KnnNeighbor>,
    pub label_votes: Vec<(String, u64)>,
}

#[derive(Clone, Copy, Debug)]
struct PostingSlice {
    offset: u32,
    len: u32,
    idf_milli: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ExemplarKnnIndex {
    doc_ids: Vec<String>,
    doc_labels: Vec<String>,
    doc_k1_norm: Vec<u64>,
    doc_trigram_counts: Vec<u16>,
    lex_index: FxHashMap<u64, PostingSlice>,
    lex_doc_ids: Vec<u32>,
    lex_tfs: Vec<u16>,
    tri_index: FxHashMap<u64, PostingSlice>,
    tri_doc_ids: Vec<u32>,
}

impl ExemplarKnnIndex {
    #[must_use]
    pub fn build(exemplars: &[LabeledExemplar]) -> Self {
        let n = exemplars.len();
        if n == 0 {
            return Self::default();
        }
        let (mut doc_ids, mut doc_labels) = (Vec::with_capacity(n), Vec::with_capacity(n));
        let (mut doc_lengths, mut doc_trigram_counts) =
            (Vec::with_capacity(n), Vec::with_capacity(n));
        let mut lex_buckets: FxHashMap<u64, Vec<(u32, u16)>> = FxHashMap::default();
        let mut tri_buckets: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
        let (mut term_counts, mut seen_tris) = (FxHashMap::default(), FxHashSet::default());
        let mut total_len = 0u64;

        for (idx, ex) in exemplars.iter().enumerate() {
            let doc_idx = u32::try_from(idx).unwrap_or(u32::MAX);
            doc_ids.push(ex.id.clone());
            doc_labels.push(ex.label.clone());
            term_counts.clear();
            let mut tok_count = 0usize;
            for_each_doc_token_hash(&ex.text, |h| {
                tok_count += 1;
                let e = term_counts.entry(h).or_insert(0u16);
                *e = e.saturating_add(1);
            });
            let doc_len = u32::try_from(tok_count).unwrap_or(u32::MAX);
            doc_lengths.push(doc_len);
            total_len = total_len.saturating_add(u64::from(doc_len));
            for (&h, &tf) in &term_counts {
                lex_buckets.entry(h).or_default().push((doc_idx, tf));
            }
            seen_tris.clear();
            for_each_char_trigram(&ex.text, |h| {
                if seen_tris.len() < MAX_TRIGRAMS_PER_DOC {
                    seen_tris.insert(h);
                }
            });
            doc_trigram_counts.push(u16::try_from(seen_tris.len()).unwrap_or(u16::MAX));
            for &h in &seen_tris {
                tri_buckets.entry(h).or_default().push(doc_idx);
            }
        }

        let avg_doc_len_milli = total_len
            .saturating_mul(1_000)
            .checked_div(n as u64)
            .unwrap_or(1_000)
            .max(1);
        let doc_k1_norm: Vec<u64> = doc_lengths
            .into_iter()
            .map(|dl| {
                let len_norm = (1_000 - BM25_B_MILLI).saturating_add(
                    BM25_B_MILLI
                        .saturating_mul(u64::from(dl).saturating_mul(1_000))
                        .checked_div(avg_doc_len_milli)
                        .unwrap_or(1_000),
                );
                BM25_K1_MILLI.saturating_mul(len_norm) / 1_000
            })
            .collect();
        let total_lex: usize = lex_buckets.values().map(Vec::len).sum();
        let (mut lex_doc_ids, mut lex_tfs) =
            (Vec::with_capacity(total_lex), Vec::with_capacity(total_lex));
        let lex_index = pack_postings(lex_buckets, n, |(d, tf)| {
            lex_doc_ids.push(d);
            lex_tfs.push(tf);
        });
        let mut tri_doc_ids = Vec::with_capacity(tri_buckets.values().map(Vec::len).sum());
        let tri_index = pack_postings(tri_buckets, n, |d| tri_doc_ids.push(d));
        Self {
            doc_ids,
            doc_labels,
            doc_k1_norm,
            doc_trigram_counts,
            lex_index,
            lex_doc_ids,
            lex_tfs,
            tri_index,
            tri_doc_ids,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.doc_ids.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.doc_ids.is_empty()
    }

    #[must_use]
    pub fn predict(&self, query: &str, k: usize) -> Option<KnnVoteResult> {
        exemplar_knn_score::predict(self, query, k)
    }
}

fn pack_postings<T>(
    buckets: FxHashMap<u64, Vec<T>>,
    doc_count: usize,
    mut push: impl FnMut(T),
) -> FxHashMap<u64, PostingSlice> {
    let mut index = FxHashMap::with_capacity_and_hasher(buckets.len(), Default::default());
    let mut offset = 0usize;
    for (hash, postings) in buckets {
        let len = postings.len();
        let (n, d) = (doc_count as f64, len as f64);
        let scaled = ((((n - d + 0.5) / (d + 0.5) + 1.0).ln()) * 1_000.0).round();
        let idf_milli = if !scaled.is_finite() || scaled <= 1.0 {
            1
        } else {
            scaled as u64
        };
        postings.into_iter().for_each(&mut push);
        index.insert(
            hash,
            PostingSlice {
                offset: u32::try_from(offset).unwrap_or(u32::MAX),
                len: u32::try_from(len).unwrap_or(u32::MAX),
                idf_milli,
            },
        );
        offset = offset.saturating_add(len);
    }
    index
}
