use std::cell::RefCell;
use std::collections::BTreeSet;

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::compiler::{days_between_iso, extract_all_dates_with_anchor};
use crate::tokenize::{
    QueryTokenScratch, for_each_doc_token_hash, for_each_query_token_hash, tokenize_query_into,
};

#[cfg(test)]
#[path = "tier0_solver_test.rs"]
mod tests;
#[path = "tier0_classifier.rs"]
mod tier0_classifier;

pub use tier0_classifier::{
    SymbolicClassification, SymbolicEnsembleClassifier, SymbolicSample, Tier0Decision,
};

const MAX_GRAPH_HOPS: usize = 4;
const STACK_NORM_CAP: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvoFact {
    pub subject: String,
    pub relation: String,
    pub object: String,
    pub timestamp_ms: i64,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphHopStep {
    pub subject: String,
    pub relation: String,
    pub object: String,
    pub timestamp_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphResolveResult {
    pub answer: Option<String>,
    pub hops: Vec<GraphHopStep>,
    pub visited_nodes: usize,
}

#[derive(Clone, Debug)]
struct ActiveEdge {
    subject: String,
    relation: String,
    object: String,
    object_id: u32,
    timestamp_ms: i64,
}

#[derive(Clone, Debug, Default)]
pub struct ActiveStateGraph {
    node_to_id: FxHashMap<String, u32>,
    rel_to_id: FxHashMap<String, u32>,
    edges: FxHashMap<u64, ActiveEdge>,
    subjects: Vec<String>,
    relations: Vec<String>,
    subject_word_index: FxHashMap<String, Vec<u32>>,
    rel_first_word_index: FxHashMap<String, Vec<u32>>,
}

#[allow(clippy::large_enum_variant)]
enum StackNorm {
    Inline([u8; STACK_NORM_CAP], usize),
    Heap(String),
}

impl StackNorm {
    fn from_str(input: &str) -> Self {
        if !(input.is_ascii() && input.len() <= STACK_NORM_CAP) {
            return Self::Heap(norm_key(input));
        }
        let (mut buf, mut len, mut prev_space) = ([0u8; STACK_NORM_CAP], 0usize, true);
        for &b in input.as_bytes() {
            if b.is_ascii_alphanumeric() {
                if let Some(slot) = buf.get_mut(len) {
                    *slot = b.to_ascii_lowercase();
                    len += 1;
                }
                prev_space = false;
            } else if !prev_space {
                if let Some(slot) = buf.get_mut(len) {
                    *slot = b' ';
                    len += 1;
                }
                prev_space = true;
            }
        }
        if len > 0 && buf.get(len - 1) == Some(&b' ') {
            len -= 1;
        }
        Self::Inline(buf, len)
    }

    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Heap(s) => s.as_str(),
            Self::Inline(buf, len) => buf
                .get(..*len)
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or(""),
        }
    }
}

#[inline]
fn pack_edge_key(s_id: u32, r_id: u32) -> u64 {
    (u64::from(s_id) << 32) | u64::from(r_id)
}

#[inline]
fn find_whole_phrase_pos(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let hb = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0usize;
    while let Some(rel) = haystack.get(start..).and_then(|s| s.find(needle)) {
        let pos = start + rel;
        let left_ok = pos == 0 || hb.get(pos - 1) == Some(&b' ');
        let end = pos + nlen;
        let right_ok = end == hb.len() || hb.get(end) == Some(&b' ');
        if left_ok && right_ok {
            return Some(pos);
        }
        start = pos + 1;
        while start < hb.len() && !haystack.is_char_boundary(start) {
            start += 1;
        }
    }
    None
}

pub(crate) fn norm_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[derive(Default)]
struct GraphQueryScratch {
    tok: QueryTokenScratch,
    cand_subjs: Vec<u32>,
    cand_rels: Vec<u32>,
}

thread_local! {
    static GRAPH_QUERY_SCRATCH: RefCell<GraphQueryScratch> =
        RefCell::new(GraphQueryScratch::default());
}

impl ActiveStateGraph {
    #[must_use]
    pub fn from_facts(facts: &[SvoFact]) -> Self {
        let mut latest: FxHashMap<(String, String), &SvoFact> = FxHashMap::default();
        for fact in facts {
            let s_norm = norm_key(&fact.subject);
            let r_norm = norm_key(&fact.relation);
            if s_norm.is_empty() || r_norm.is_empty() {
                continue;
            }
            let key = (s_norm, r_norm);
            match latest.get(&key) {
                Some(prev) if prev.timestamp_ms > fact.timestamp_ms => {}
                _ => {
                    latest.insert(key, fact);
                }
            }
        }

        let mut node_to_id: FxHashMap<String, u32> = FxHashMap::default();
        let mut rel_to_id: FxHashMap<String, u32> = FxHashMap::default();
        let mut edges: FxHashMap<u64, ActiveEdge> =
            FxHashMap::with_capacity_and_hasher(latest.len(), Default::default());
        let mut subject_set: FxHashSet<String> = FxHashSet::default();
        let mut relation_set: FxHashSet<String> = FxHashSet::default();

        let intern = |map: &mut FxHashMap<String, u32>, key: &str| -> u32 {
            if let Some(&id) = map.get(key) {
                id
            } else {
                let id = u32::try_from(map.len()).unwrap_or(u32::MAX);
                map.insert(key.to_owned(), id);
                id
            }
        };

        for ((s_norm, r_norm), fact) in latest {
            if !fact.active {
                continue;
            }
            let object_norm = norm_key(&fact.object);
            if object_norm.is_empty() {
                continue;
            }
            let s_id = intern(&mut node_to_id, &s_norm);
            let o_id = intern(&mut node_to_id, &object_norm);
            let r_id = intern(&mut rel_to_id, &r_norm);
            subject_set.insert(s_norm);
            relation_set.insert(r_norm);
            edges.insert(
                pack_edge_key(s_id, r_id),
                ActiveEdge {
                    subject: fact.subject.clone(),
                    relation: fact.relation.clone(),
                    object: fact.object.clone(),
                    object_id: o_id,
                    timestamp_ms: fact.timestamp_ms,
                },
            );
        }

        let mut subjects: Vec<String> = subject_set.into_iter().collect();
        subjects.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        let mut relations: Vec<String> = relation_set.into_iter().collect();
        relations.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        let mut subject_word_index: FxHashMap<String, Vec<u32>> = FxHashMap::default();
        for (idx, subj) in subjects.iter().enumerate() {
            let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
            for w in subj.split_whitespace() {
                let list = subject_word_index.entry(w.to_owned()).or_default();
                if list.last().copied() != Some(idx_u32) {
                    list.push(idx_u32);
                }
            }
        }

        let mut rel_first_word_index: FxHashMap<String, Vec<u32>> = FxHashMap::default();
        for (idx, rel) in relations.iter().enumerate() {
            let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
            if let Some(first_w) = rel.split_whitespace().next() {
                rel_first_word_index
                    .entry(first_w.to_owned())
                    .or_default()
                    .push(idx_u32);
            }
        }

        Self {
            node_to_id,
            rel_to_id,
            edges,
            subjects,
            relations,
            subject_word_index,
            rel_first_word_index,
        }
    }

    #[must_use]
    pub fn resolve_hops(
        &self,
        start_subject: &str,
        relation_path: &[&str],
        max_hops: usize,
    ) -> GraphResolveResult {
        let limit = max_hops.min(MAX_GRAPH_HOPS).min(relation_path.len());
        let start_norm = StackNorm::from_str(start_subject);
        let start_str = start_norm.as_str();
        if start_str.is_empty() || limit == 0 {
            return GraphResolveResult {
                answer: None,
                hops: Vec::new(),
                visited_nodes: 0,
            };
        }
        let Some(&mut_cur) = self.node_to_id.get(start_str) else {
            return GraphResolveResult {
                answer: None,
                hops: Vec::new(),
                visited_nodes: 1,
            };
        };

        let mut cur_id = mut_cur;
        let mut visited = [0u32; MAX_GRAPH_HOPS + 1];
        visited[0] = cur_id;
        let mut visited_len = 1usize;
        let mut hops = Vec::with_capacity(limit);
        let mut answer = None;

        for rel in relation_path.iter().take(limit) {
            let r_norm = StackNorm::from_str(rel);
            let Some(&r_id) = self.rel_to_id.get(r_norm.as_str()) else {
                return GraphResolveResult {
                    answer: None,
                    hops,
                    visited_nodes: visited_len,
                };
            };
            let Some(edge) = self.edges.get(&pack_edge_key(cur_id, r_id)) else {
                return GraphResolveResult {
                    answer: None,
                    hops,
                    visited_nodes: visited_len,
                };
            };
            if visited
                .get(..visited_len)
                .is_some_and(|v| v.contains(&edge.object_id))
            {
                return GraphResolveResult {
                    answer: None,
                    hops,
                    visited_nodes: visited_len,
                };
            }
            hops.push(GraphHopStep {
                subject: edge.subject.clone(),
                relation: edge.relation.clone(),
                object: edge.object.clone(),
                timestamp_ms: edge.timestamp_ms,
            });
            if let Some(slot) = visited.get_mut(visited_len) {
                *slot = edge.object_id;
                visited_len += 1;
            }
            cur_id = edge.object_id;
            answer = Some(edge.object.clone());
        }

        GraphResolveResult {
            answer,
            hops,
            visited_nodes: visited_len,
        }
    }

    #[must_use]
    pub fn resolve_query(&self, query: &str, max_hops: usize) -> GraphResolveResult {
        GRAPH_QUERY_SCRATCH.with(|cell| {
            if let Ok(mut sc) = cell.try_borrow_mut() {
                self.resolve_query_with_scratch(query, max_hops, &mut sc)
            } else {
                let mut fallback = GraphQueryScratch::default();
                self.resolve_query_with_scratch(query, max_hops, &mut fallback)
            }
        })
    }

    fn resolve_query_with_scratch(
        &self,
        query: &str,
        max_hops: usize,
        sc: &mut GraphQueryScratch,
    ) -> GraphResolveResult {
        let limit = max_hops.min(MAX_GRAPH_HOPS);
        let q_norm_buf = StackNorm::from_str(query);
        let q_norm = q_norm_buf.as_str();
        if q_norm.is_empty() || limit == 0 {
            return GraphResolveResult {
                answer: None,
                hops: Vec::new(),
                visited_nodes: 0,
            };
        }

        tokenize_query_into(query, &mut sc.tok);
        let arena = sc.tok.arena();
        let terms = sc.tok.terms();

        sc.cand_subjs.clear();
        for w in q_norm.split_whitespace() {
            if let Some(list) = self.subject_word_index.get(w) {
                sc.cand_subjs.extend_from_slice(list);
            }
        }
        for t in terms {
            if let Some(list) = self.subject_word_index.get(t.text(arena)) {
                sc.cand_subjs.extend_from_slice(list);
            }
        }
        sc.cand_subjs.sort_unstable();
        sc.cand_subjs.dedup();

        let mut best_subject: Option<&str> = None;
        let mut best_score: usize = 0;
        for &idx in &sc.cand_subjs {
            let Some(subj) = self.subjects.get(idx as usize) else {
                continue;
            };
            let max_whole = 1_000 + subj.len();
            let max_overlap = (subj.len() / 2 + 1).saturating_mul(100);
            if max_whole <= best_score && max_overlap <= best_score {
                break;
            }
            let score = if max_whole > best_score && find_whole_phrase_pos(q_norm, subj).is_some() {
                max_whole
            } else if max_overlap > best_score {
                subj.split_whitespace()
                    .filter(|tok| terms.iter().any(|t| t.text(arena) == *tok))
                    .count()
                    .saturating_mul(100)
            } else {
                0
            };
            if score > best_score {
                best_score = score;
                best_subject = Some(subj.as_str());
            }
        }

        let Some(start_subject) = best_subject else {
            return GraphResolveResult {
                answer: None,
                hops: Vec::new(),
                visited_nodes: 0,
            };
        };

        sc.cand_rels.clear();
        for w in q_norm.split_whitespace() {
            if let Some(list) = self.rel_first_word_index.get(w) {
                sc.cand_rels.extend_from_slice(list);
            }
        }
        sc.cand_rels.sort_unstable();
        sc.cand_rels.dedup();

        let mut rel_matches: Vec<(usize, usize, &str)> = Vec::with_capacity(sc.cand_rels.len());
        for &idx in &sc.cand_rels {
            let Some(rel) = self.relations.get(idx as usize) else {
                continue;
            };
            if let Some(pos) = find_whole_phrase_pos(q_norm, rel) {
                rel_matches.push((pos, rel.len(), rel.as_str()));
            }
        }
        rel_matches.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));

        let mut rel_path: Vec<&str> = Vec::new();
        let mut last_end: usize = 0;
        for (pos, len, rel) in rel_matches {
            if pos >= last_end {
                rel_path.push(rel);
                last_end = pos + len;
            }
        }

        if rel_path.is_empty() {
            return GraphResolveResult {
                answer: None,
                hops: Vec::new(),
                visited_nodes: 0,
            };
        }

        let fwd = self.resolve_hops(start_subject, &rel_path, limit);
        if fwd.answer.is_some() || rel_path.len() < 2 {
            return fwd;
        }
        let mut rev_path = rel_path;
        rev_path.reverse();
        let rev = self.resolve_hops(start_subject, &rev_path, limit);
        if rev.answer.is_some() || rev.hops.len() > fwd.hops.len() {
            rev
        } else {
            fwd
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatedEvidence {
    pub id: String,
    pub text: String,
    pub anchor_iso: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactDateDiffAnswer {
    pub from_iso: String,
    pub to_iso: String,
    pub abs_days: i64,
    pub matched_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeduplicatedCountAnswer {
    pub count: usize,
    pub canonical_items: Vec<String>,
}

#[must_use]
pub fn compute_idf_filtered_date_diff(
    query: &str,
    evidence: &[DatedEvidence],
) -> Option<ExactDateDiffAnswer> {
    if evidence.is_empty() {
        return None;
    }

    let mut q_map: FxHashMap<u64, usize> = FxHashMap::default();
    for_each_query_token_hash(query, |h| {
        let next = q_map.len();
        q_map.entry(h).or_insert(next);
    });
    let q_len = q_map.len();
    if q_len == 0 {
        return None;
    }

    let extract_dates = |ev: &DatedEvidence| -> Vec<String> {
        let mut dates = extract_all_dates_with_anchor(&ev.text, ev.anchor_iso.as_deref());
        if dates.is_empty()
            && let Some(anchor) = ev.anchor_iso.as_deref()
            && let Some(prefix) = anchor.get(..10)
        {
            dates.push(prefix.to_owned());
        }
        dates
    };
    let to_milli =
        |score: f64| -> u64 { (score * 1_000.0).round().clamp(0.0, 1_000_000_000.0) as u64 };
    let mut df: Vec<u32> = vec![0; q_len];
    let n_docs = evidence.len() as f64;
    let mut scored: Vec<(usize, u64, Vec<String>)> = Vec::new();
    let compute_idfs = |df: &[u32]| -> Vec<f64> {
        df.iter()
            .map(|&d| ((n_docs + 1.0) / (f64::from(d) + 1.0)).ln() + 1.0)
            .collect()
    };

    if q_len <= 64 {
        let mut doc_masks: Vec<u64> = Vec::with_capacity(evidence.len());
        for ev in evidence {
            let mut mask = 0u64;
            for_each_doc_token_hash(&ev.text, |h| {
                if let Some(&qidx) = q_map.get(&h) {
                    let bit = 1u64 << qidx;
                    if (mask & bit) == 0 {
                        mask |= bit;
                        if let Some(slot) = df.get_mut(qidx) {
                            *slot += 1;
                        }
                    }
                }
            });
            doc_masks.push(mask);
        }
        let idfs = compute_idfs(&df);
        for (idx, (ev, &mask)) in evidence.iter().zip(doc_masks.iter()).enumerate() {
            if mask == 0 {
                continue;
            }
            let dates = extract_dates(ev);
            if dates.is_empty() {
                continue;
            }
            let (mut score, mut rem) = (0.0_f64, mask);
            while rem != 0 {
                if let Some(&w) = idfs.get(rem.trailing_zeros() as usize) {
                    score += w;
                }
                rem &= rem - 1;
            }
            let score_milli = to_milli(score);
            if score_milli > 0 {
                scored.push((idx, score_milli, dates));
            }
        }
    } else {
        let mut doc_hits: Vec<Vec<usize>> = Vec::with_capacity(evidence.len());
        let (mut seen_buf, mut epoch) = (vec![0u32; q_len], 0u32);
        for ev in evidence {
            epoch = epoch.wrapping_add(1);
            if epoch == 0 {
                seen_buf.fill(0);
                epoch = 1;
            }
            let mut hits = Vec::new();
            for_each_doc_token_hash(&ev.text, |h| {
                if let Some(&qidx) = q_map.get(&h)
                    && let Some(s) = seen_buf.get_mut(qidx)
                    && *s != epoch
                {
                    *s = epoch;
                    hits.push(qidx);
                    if let Some(slot) = df.get_mut(qidx) {
                        *slot += 1;
                    }
                }
            });
            doc_hits.push(hits);
        }
        let idfs = compute_idfs(&df);
        for (idx, (ev, hits)) in evidence.iter().zip(doc_hits.iter()).enumerate() {
            if hits.is_empty() {
                continue;
            }
            let dates = extract_dates(ev);
            if dates.is_empty() {
                continue;
            }
            let score: f64 = hits
                .iter()
                .filter_map(|&qidx| idfs.get(qidx).copied())
                .sum();
            let score_milli = to_milli(score);
            if score_milli > 0 {
                scored.push((idx, score_milli, dates));
            }
        }
    }

    scored.sort_unstable_by(|a, b| {
        b.1.cmp(&a.1).then_with(|| {
            evidence
                .get(a.0)
                .map(|e| e.id.as_str())
                .cmp(&evidence.get(b.0).map(|e| e.id.as_str()))
        })
    });

    let top_score = scored.first().map_or(0, |s| s.1);
    let min_score = top_score / 2;
    let mut unique_dates: BTreeSet<String> = BTreeSet::new();
    let mut matched_ids: Vec<String> = Vec::new();
    for (rank, (idx, score, dates)) in scored.into_iter().take(4).enumerate() {
        if rank >= 2 && score < min_score {
            break;
        }
        if let Some(ev) = evidence.get(idx) {
            matched_ids.push(ev.id.clone());
        }
        for d in dates {
            unique_dates.insert(d);
        }
        if rank >= 1 && unique_dates.len() >= 2 {
            break;
        }
    }

    let from_iso = unique_dates.first()?.clone();
    let to_iso = unique_dates.last()?.clone();
    if from_iso == to_iso {
        return None;
    }
    let abs_days = days_between_iso(&from_iso, &to_iso)?.abs();
    Some(ExactDateDiffAnswer {
        from_iso,
        to_iso,
        abs_days,
        matched_ids,
    })
}

#[must_use]
pub fn compute_deduplicated_count(items: &[&str]) -> DeduplicatedCountAnswer {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for &raw in items {
        let mut norm = norm_key(raw);
        if norm.is_empty() {
            continue;
        }
        if norm.len() > 3 && norm.ends_with('s') && !norm.ends_with("ss") {
            norm.pop();
        }
        set.insert(norm);
    }
    let canonical_items: Vec<String> = set.into_iter().collect();
    DeduplicatedCountAnswer {
        count: canonical_items.len(),
        canonical_items,
    }
}
