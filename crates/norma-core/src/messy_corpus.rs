use crate::fxhash::{FxHashMap, FxHashSet};

use crate::g26_budget::EvidenceCandidate;
use crate::tokenize::{for_each_char_trigram, tokenize_document, tokenize_query};

#[path = "messy_corpus_data.rs"]
mod messy_corpus_data;
#[cfg(test)]
#[path = "messy_corpus_test.rs"]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessySourceKind {
    SlackThread,
    PrDiff,
    IncidentLog,
    MeetingNote,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessyDocument {
    pub id: String,
    pub session_id: String,
    pub group_id: String,
    pub kind: MessySourceKind,
    pub timestamp_iso: String,
    pub author: String,
    pub body: String,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessyQueryCase {
    pub id: String,
    pub group_id: String,
    pub query: String,
    pub expected_evidence_ids: Vec<String>,
    pub expected_min_sessions: usize,
    pub expected_day_diff: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessyCorpusSuite {
    pub documents: Vec<MessyDocument>,
    pub queries: Vec<MessyQueryCase>,
}

pub(crate) struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub(crate) fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn shuffle<T>(&mut self, items: &mut [T]) {
        let mut i = items.len();
        while i > 1 {
            i -= 1;
            let j = (self.next_u64() as usize) % (i + 1);
            items.swap(i, j);
        }
    }
}

fn kind_label(kind: MessySourceKind) -> &'static str {
    match kind {
        MessySourceKind::SlackThread => "slack",
        MessySourceKind::PrDiff => "pr_diff",
        MessySourceKind::IncidentLog => "incident_log",
        MessySourceKind::MeetingNote => "meeting_note",
    }
}

#[must_use]
pub fn build_messy_bilingual_corpus(seed: u64) -> MessyCorpusSuite {
    let mut documents = messy_corpus_data::signal_documents();
    documents.extend(messy_corpus_data::distractor_documents(seed));
    let mut rng = SplitMix64::new(seed);
    rng.shuffle(&mut documents);
    MessyCorpusSuite {
        documents,
        queries: messy_corpus_data::query_cases(),
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

pub(crate) fn has_cjk(text: &str) -> bool {
    text.chars().any(is_cjk)
}

fn extract_cjk_bigrams(text: &str) -> FxHashSet<(char, char)> {
    let mut out = FxHashSet::default();
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if is_cjk(ch) {
            if let Some(p) = prev {
                out.insert((p, ch));
            }
            prev = Some(ch);
        } else {
            prev = None;
        }
    }
    out
}

#[must_use]
pub fn score_messy_candidates(query: &str, docs: &[MessyDocument]) -> Vec<EvidenceCandidate> {
    if docs.is_empty() {
        return Vec::new();
    }
    let query_terms = tokenize_query(query);
    let mut q_unique: FxHashMap<u64, bool> = FxHashMap::default();
    for term in query_terms {
        q_unique.insert(term.hash, has_cjk(&term.text));
    }
    let mut q_trigrams: FxHashSet<u64> = FxHashSet::default();
    for_each_char_trigram(query, |tri| {
        q_trigrams.insert(tri);
    });
    let q_cjk_bigrams = extract_cjk_bigrams(query);

    let mut doc_texts = Vec::with_capacity(docs.len());
    let mut doc_tfs: Vec<FxHashMap<u64, usize>> = Vec::with_capacity(docs.len());
    let mut doc_lens = Vec::with_capacity(docs.len());
    let mut df: FxHashMap<u64, usize> = FxHashMap::default();
    let mut total_len: usize = 0;

    for doc in docs {
        let tags_joined = doc.tags.join(" ");
        let combined = format!(
            "[{}] ({}) {} {} {}",
            doc.timestamp_iso,
            kind_label(doc.kind),
            doc.author,
            doc.body,
            tags_joined
        );
        let tokens = tokenize_document(&combined);
        let dl = tokens.len().max(1);
        total_len = total_len.saturating_add(dl);
        let mut tf: FxHashMap<u64, usize> = FxHashMap::default();
        for tok in tokens {
            *tf.entry(tok.hash).or_insert(0) += usize::from(tok.tf.max(1));
        }
        for &h in tf.keys() {
            *df.entry(h).or_insert(0) += 1;
        }
        doc_texts.push(combined);
        doc_tfs.push(tf);
        doc_lens.push(dl);
    }

    let n = docs.len() as f64;
    let avgdl = (total_len as f64 / n).max(1.0);
    let k1 = 1.5_f64;
    let b = 0.75_f64;

    let mut q_idfs: Vec<(u64, f64, bool)> = Vec::with_capacity(q_unique.len());
    let mut total_q_idf = 0.0_f64;
    for (qh, cjk_tok) in q_unique {
        let df_t = df.get(&qh).copied().unwrap_or(0) as f64;
        let idf = ((n - df_t + 0.5) / (df_t + 0.5) + 1.0).ln();
        total_q_idf += idf;
        q_idfs.push((qh, idf, cjk_tok));
    }

    let mut candidates = Vec::with_capacity(docs.len());
    for (idx, doc) in docs.iter().enumerate() {
        let tf = &doc_tfs[idx];
        let dl = doc_lens[idx] as f64;
        let mut bm25 = 0.0_f64;
        let mut matched_idf = 0.0_f64;
        let mut cjk_bonus = 0.0_f64;

        for &(qh, idf, cjk_tok) in &q_idfs {
            let count = tf.get(&qh).copied().unwrap_or(0) as f64;
            if count > 0.0 {
                let denom = count + k1 * (1.0 - b + b * (dl / avgdl));
                bm25 += idf * ((count * (k1 + 1.0)) / denom);
                matched_idf += idf;
                if cjk_tok {
                    cjk_bonus += idf * 0.45;
                }
            }
        }

        let coverage = if total_q_idf > 0.0 {
            matched_idf / total_q_idf
        } else {
            0.0
        };

        let mut doc_trigrams: FxHashSet<u64> = FxHashSet::default();
        for_each_char_trigram(&doc_texts[idx], |tri| {
            doc_trigrams.insert(tri);
        });
        let tri_overlap = if q_trigrams.is_empty() {
            0.0
        } else {
            let hits = q_trigrams
                .iter()
                .filter(|t| doc_trigrams.contains(*t))
                .count();
            hits as f64 / q_trigrams.len() as f64
        };

        let cjk_bi_overlap = if q_cjk_bigrams.is_empty() {
            0.0
        } else {
            let doc_bi = extract_cjk_bigrams(&doc_texts[idx]);
            let hits = q_cjk_bigrams
                .iter()
                .filter(|bg| doc_bi.contains(*bg))
                .count();
            hits as f64 / q_cjk_bigrams.len() as f64
        };

        let score = bm25 * 450.0
            + coverage * 2_500.0
            + cjk_bonus * 250.0
            + tri_overlap * 800.0
            + cjk_bi_overlap * 1_200.0;
        let relevance_milli = score.round().clamp(0.0, 1_000_000_000.0) as u64;

        candidates.push(EvidenceCandidate {
            id: doc.id.clone(),
            session_id: doc.session_id.clone(),
            timestamp_iso: Some(doc.timestamp_iso.clone()),
            text: doc_texts[idx].clone(),
            relevance_milli,
            pinned: false,
        });
    }

    candidates.sort_by(|a, b| {
        b.relevance_milli
            .cmp(&a.relevance_milli)
            .then_with(|| a.id.cmp(&b.id))
    });
    candidates
}
