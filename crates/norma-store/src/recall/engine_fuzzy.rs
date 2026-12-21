use norma_core::{
    Atom, AtomKind, Cardinality, QueryTerm, Redactor, format_pre_redacted_atom, hash_term_u64,
};
use norma_engine::SpaceRecallView;
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;
use norma_engine::native_db::soa_meta::SoaAliasGraph;

use crate::NormaStore;
use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_HAS_BLOBS, clause_body_slice,
    matches_bounded_alias_parts, normalize_alias_phrase,
};
use crate::projection::egress_redact_atom;

use super::channels_sem_intent::detect_query_intents_full;
use super::score_table::{CandScore, ScoreTable};
use super::types::{CH_ALIAS, CH_CONCEPT, CH_TYPO};

const TYPO_STOPWORDS: &[&str] = &[
    "about", "after", "again", "against", "because", "before", "being", "below", "between",
    "could", "during", "every", "first", "found", "great", "having", "house", "large", "might",
    "never", "other", "place", "please", "point", "right", "should", "since", "small", "sound",
    "still", "study", "their", "there", "these", "thing", "think", "those", "three", "through",
    "under", "water", "where", "which", "while", "world", "would", "write", "years",
];

#[inline]
fn contains_phrase_icase(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return false;
    }
    if needle_lower.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle_lower.as_bytes();
        return hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
    }
    if haystack.contains(needle_lower) {
        return true;
    }
    if !needle_lower.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

pub(super) fn collect_alias_expansion_targets(
    store: &NormaStore,
    space_id: &str,
    graph: &SoaAliasGraph,
    q_norm: &str,
    terms: &[QueryTerm],
) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    if q_norm.is_empty() {
        return targets;
    }
    if !graph.is_empty() {
        let mut fired: Vec<u32> = Vec::new();
        for qt in terms {
            for &idx in graph.anchor_entries(qt.hash) {
                if !fired.contains(&idx)
                    && let Some(ent) = graph.entries.get(idx as usize)
                    && matches_bounded_alias_parts(
                        q_norm,
                        &ent.phrase,
                        ent.ascii_start,
                        ent.ascii_end,
                    )
                {
                    fired.push(idx);
                }
            }
        }
        let full_h = hash_term_u64(q_norm);
        for &idx in graph.anchor_entries(full_h) {
            if !fired.contains(&idx)
                && let Some(ent) = graph.entries.get(idx as usize)
                && matches_bounded_alias_parts(q_norm, &ent.phrase, ent.ascii_start, ent.ascii_end)
            {
                fired.push(idx);
            }
        }
        for idx in fired {
            if let Some(ent) = graph.entries.get(idx as usize) {
                for t in ent.targets.iter() {
                    if !targets.iter().any(|x| x == t.as_ref()) {
                        targets.push(t.to_string());
                    }
                }
            }
        }
    }
    if let Some(evo) = store.evolution.get(space_id) {
        for (_, alias, target, _) in &evo.promoted_aliases {
            let al = normalize_alias_phrase(alias);
            let ascii_start = alias
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric());
            let ascii_end = alias
                .bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphanumeric());
            if matches_bounded_alias_parts(q_norm, &al, ascii_start, ascii_end) {
                let tgt = normalize_alias_phrase(target);
                if !tgt.is_empty() && !targets.iter().any(|x| x == &tgt) {
                    targets.push(tgt);
                }
            }
        }
    }
    targets
}

pub(super) fn apply_alias_bmp_hits(
    soa: &SpaceSoaArena,
    alias_targets: &[String],
    alias_bmp_hits: &[(u32, u32)],
    scores: &mut ScoreTable,
) {
    if alias_targets.is_empty() {
        return;
    }
    for &(doc_id, raw_sc) in alias_bmp_hits {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let body = clause_body_slice(soa.clause_str(doc_id));
        let full_match = alias_targets.iter().any(|t| contains_phrase_icase(body, t));
        let boost = if full_match {
            raw_sc.clamp(2_200, 3_600)
        } else {
            raw_sc.clamp(400, 950)
        };
        scores.add_lex(doc_id, boost, CH_ALIAS);
    }
}

pub(super) fn find_typo_corrections_in_view(
    view: &SpaceRecallView<'_>,
    terms: &[QueryTerm],
    arena: &str,
    scores_empty: bool,
    _max_lex: u32,
) -> Vec<String> {
    let mut candidates: Vec<&str> = Vec::new();
    for qt in terms {
        if qt.parent_exact_idx != norma_core::NO_PARENT_IDX {
            continue;
        }
        let txt = qt.text(arena);
        if !(5..=40).contains(&txt.len())
            || !txt.is_ascii()
            || !txt.bytes().all(|b| b.is_ascii_alphanumeric())
            || !txt.bytes().any(|b| b.is_ascii_alphabetic())
            || (txt.len() == 8
                && txt.bytes().all(|b| b.is_ascii_hexdigit())
                && txt.bytes().any(|b| b.is_ascii_digit()))
        {
            continue;
        }
        if TYPO_STOPWORDS.binary_search(&txt).is_ok() {
            continue;
        }
        if !candidates.contains(&txt) {
            candidates.push(txt);
            if candidates.len() >= 6 {
                break;
            }
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let syms = view.intern_terms(&candidates);
    if syms.iter().filter(|&&(_, w)| w >= 256).count() >= candidates.len() {
        return Vec::new();
    }
    let missing: Vec<&str> = if candidates.len() == 1 {
        candidates
    } else {
        candidates
            .into_iter()
            .filter(|&txt| !view.intern_terms(&[txt]).iter().any(|&(_, w)| w >= 256))
            .collect()
    };
    if missing.is_empty() {
        return Vec::new();
    }
    view.fuzzy_candidates(&missing, scores_empty)
}

pub(super) fn apply_typo_bmp_hits(
    soa: &SpaceSoaArena,
    typo_bmp_hits: &[(u32, u32)],
    scores: &mut ScoreTable,
) {
    for &(doc_id, raw_sc) in typo_bmp_hits {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0 {
            scores.add_lex(doc_id, raw_sc.clamp(1_600, 3_200), CH_TYPO);
        }
    }
}

fn allow_partition_fallback(soa: &SpaceSoaArena, ep: &EpistemicState, doc_id: DocId) -> bool {
    let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
        return false;
    };
    match &atom.kind {
        AtomKind::State {
            subject,
            cardinality: Cardinality::Single,
            ..
        } => {
            subject.contains(':')
                || matches!(
                    subject.to_ascii_lowercase().as_str(),
                    "user" | "profile" | "persona" | "assistant" | "rule" | "policy" | "schema"
                )
        }
        _ => true,
    }
}

pub(super) fn score_concept_and_partitions(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    terms: &[QueryTerm],
    arena: &str,
    scores: &mut ScoreTable,
) {
    if !scores.is_empty() && scores.max_lex() >= 1_800 {
        return;
    }
    let sparse = scores.len() < 3 || scores.max_lex() < 600;
    if !sparse && scores.len() >= 8 {
        return;
    }
    let q_intents = detect_query_intents_full(query, terms, arena);
    if q_intents.pref && (sparse || scores.len() < 8) {
        let mut added = 0usize;
        for &doc_id in &soa.meta.pref_docs {
            if !allow_partition_fallback(soa, ep, doc_id) {
                continue;
            }
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(650);
            sc.channels |= CH_CONCEPT;
            added += 1;
            if added >= 16 {
                break;
            }
        }
    }
    if q_intents.rule && (sparse || scores.len() < 8) {
        let mut added = 0usize;
        for &doc_id in &soa.meta.rule_docs {
            if !allow_partition_fallback(soa, ep, doc_id) {
                continue;
            }
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(650);
            sc.channels |= CH_CONCEPT;
            added += 1;
            if added >= 16 {
                break;
            }
        }
    }
}

pub(super) fn materialize_soa_docs(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    deduped: &[(DocId, CandScore)],
    limit: usize,
) -> Vec<(Atom, String, CandScore, bool)> {
    let take_n = deduped.len().min(limit);
    let mut out = Vec::with_capacity(take_n);
    let redactor = Redactor::global();
    for &(doc_id, sc) in deduped.iter().take(take_n) {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            let f = soa.flag(doc_id as usize);
            let redacted = egress_redact_atom(atom, redactor);
            let pre = format_pre_redacted_atom(atom, redactor);
            out.push((redacted, pre.clause, sc, (f & SOA_FLAG_HAS_BLOBS) != 0));
        }
    }
    out
}

#[inline]
pub(super) fn query_has_iso_date(query: &str) -> bool {
    let b = query.as_bytes();
    b.len() >= 10
        && b.windows(10).any(|w| {
            w.get(4) == Some(&b'-')
                && w.get(7) == Some(&b'-')
                && w.get(0..4)
                    .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
                && w.get(5..7)
                    .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
                && w.get(8..10)
                    .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
        })
}
