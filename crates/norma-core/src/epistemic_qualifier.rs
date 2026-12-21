#[path = "epistemic_qualifier_extract.rs"]
mod extract;

use crate::fxhash::FxHashSet;

use crate::canonical::format_atom_clause;
use crate::types::{Atom, LifecycleState};
use extract::{
    MUTUALLY_EXCLUSIVE_ROLES, collect_normalized_words, contains_qualifier_bounded,
    extract_query_entities, extract_query_qualifiers,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualifierMismatchReport {
    pub has_mismatch: bool,
    pub unmatched_qualifiers: Vec<String>,
    pub role_conflicts: Vec<String>,
    pub entity_mismatch: bool,
}

#[must_use]
pub fn verify_query_evidence_alignment(query: &str, atoms: &[&Atom]) -> QualifierMismatchReport {
    let evidence_texts: Vec<String> = atoms
        .iter()
        .filter(|a| matches!(a.status, LifecycleState::Active | LifecycleState::Contested))
        .map(|a| format_atom_clause(a))
        .collect();
    verify_query_text_evidence_alignment(query, &evidence_texts)
}

#[must_use]
pub fn verify_query_text_evidence_alignment(
    query: &str,
    evidence_texts: &[String],
) -> QualifierMismatchReport {
    let mut evidence_words = FxHashSet::default();
    let mut evidence_lower_chunks = Vec::with_capacity(evidence_texts.len());
    for text in evidence_texts {
        let lower = text.to_ascii_lowercase();
        collect_normalized_words(&lower, &mut evidence_words);
        evidence_lower_chunks.push(lower);
    }

    let query_lower = query.to_ascii_lowercase();
    let mut query_words = FxHashSet::default();
    collect_normalized_words(&query_lower, &mut query_words);

    let mut role_conflicts = Vec::new();
    for &(a, b) in MUTUALLY_EXCLUSIVE_ROLES {
        check_role_pair(a, b, &query_words, &evidence_words, &mut role_conflicts);
        check_role_pair(b, a, &query_words, &evidence_words, &mut role_conflicts);
    }

    let unmatched_qualifiers: Vec<String> = extract_query_qualifiers(query)
        .into_iter()
        .filter(|q| {
            !evidence_lower_chunks
                .iter()
                .any(|chunk| contains_qualifier_bounded(chunk, q))
        })
        .collect();

    let entity_mismatch = extract_query_entities(query)
        .iter()
        .any(|entity| !entity_present_in_evidence(entity, &evidence_words, &evidence_lower_chunks));

    let has_mismatch =
        !role_conflicts.is_empty() || entity_mismatch || !unmatched_qualifiers.is_empty();

    QualifierMismatchReport {
        has_mismatch,
        unmatched_qualifiers,
        role_conflicts,
        entity_mismatch,
    }
}

fn check_role_pair(
    role_q: &str,
    role_other: &str,
    query_words: &FxHashSet<String>,
    evidence_words: &FxHashSet<String>,
    conflicts: &mut Vec<String>,
) {
    if query_words.contains(role_q)
        && !query_words.contains(role_other)
        && !evidence_words.contains(role_q)
        && evidence_words.contains(role_other)
    {
        conflicts.push(format!("{role_q}!= {role_other}"));
    }
}

fn entity_present_in_evidence(
    entity: &str,
    evidence_words: &FxHashSet<String>,
    evidence_lower_chunks: &[String],
) -> bool {
    if evidence_words.contains(entity) {
        return true;
    }
    if let Some((_, suffix)) = entity.split_once(':')
        && evidence_words.contains(suffix)
    {
        return true;
    }
    evidence_lower_chunks
        .iter()
        .any(|chunk| contains_qualifier_bounded(chunk, entity))
}

#[cfg(test)]
#[path = "epistemic_qualifier_test.rs"]
mod tests;
