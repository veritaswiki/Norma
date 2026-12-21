use std::collections::BTreeSet;

use norma_core::{
    AtomKind, AtomValue, DeclarativeTriple, MultiScaleSymbolicClassifier, RelationPolarity,
    canonicalize_relation, extract_declarative_triples, extract_labeled_exemplars_from_texts,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

pub(crate) use crate::derived_cache_ops::build_blob_token_cache_for_space;
use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, append_value_text, atom_looks_like_exemplar,
    extract_atom_anchor_iso, normalize_exemplar_text,
};

pub(crate) fn build_declarative_triples_from_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
) -> Vec<DeclarativeTriple> {
    let mut out = Vec::new();
    for idx in 0..soa.len() {
        let doc_id = idx as DocId;
        let f = soa.flag(idx);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            continue;
        };
        let anchor_iso = extract_atom_anchor_iso(atom);
        if let AtomKind::State {
            subject,
            slot,
            value,
            ..
        } = &atom.kind
        {
            let rel = canonicalize_relation(slot);
            if !rel.is_empty() {
                let mut obj_buf = String::new();
                append_value_text(value, &mut obj_buf);
                let obj = obj_buf.trim();
                if !subject.trim().is_empty() && !obj.is_empty() {
                    out.push(DeclarativeTriple {
                        subject: subject.trim().to_owned(),
                        relation: rel,
                        object: obj.to_owned(),
                        polarity: RelationPolarity::Assert,
                        temporal_marker: anchor_iso.clone(),
                        source_id: atom.atom_id.clone(),
                        tx_seq: atom.origin_seq,
                    });
                }
            }
            if let AtomValue::Literal(text) = value {
                out.extend(extract_declarative_triples(
                    text,
                    &atom.atom_id,
                    atom.origin_seq,
                    anchor_iso.as_deref(),
                ));
            }
        }
    }
    out.shrink_to_fit();
    out
}

pub(crate) fn build_classifier_from_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
) -> Option<MultiScaleSymbolicClassifier> {
    let mut texts: Vec<(String, String)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for idx in 0..soa.len() {
        let doc_id = idx as DocId;
        let f = soa.flag(idx);
        if (f & SOA_FLAG_ACTIVE) == 0 {
            continue;
        }
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            continue;
        };
        if atom_looks_like_exemplar(atom)
            && let AtomKind::State {
                value: AtomValue::Literal(raw),
                ..
            } = &atom.kind
        {
            let norm = normalize_exemplar_text(raw);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                texts.push((atom.atom_id.clone(), norm));
            }
        }
    }
    if texts.is_empty() {
        return None;
    }
    let exs = extract_labeled_exemplars_from_texts(&texts);
    if exs.is_empty() {
        None
    } else {
        Some(MultiScaleSymbolicClassifier::build(&exs))
    }
}
