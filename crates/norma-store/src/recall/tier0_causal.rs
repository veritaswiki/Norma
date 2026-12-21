use norma_core::causal_state::{
    CausalEvent, CausalSlotLedger, classify_causal_op_from_text, parse_effective_day,
};
use norma_core::geo_hierarchy::{
    ascend_to_level, is_geo_or_causal_query, resolve_geo_hierarchy_query,
};
use norma_core::tier0_solver::ActiveStateGraph;
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, LifecycleState, solve_causal_chain_query,
};

use norma_engine::native_db::space::ResolvedRelationChain;

use crate::derived_cache_types::extract_atom_anchor_iso;

use super::tier0_active_facts::collect_active_fact_lines_and_ids;

pub(super) struct RelationalTier0Result {
    pub(super) direct_answer: Option<String>,
    pub(super) boost_atom_ids: Vec<String>,
    pub(super) active_fact_lines: Vec<String>,
}

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    !nb.is_empty()
        && nb.len() <= hb.len()
        && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

fn format_tier0_value(value: &AtomValue) -> String {
    match value {
        AtomValue::Literal(s) | AtomValue::Sym(s) => s.trim().to_owned(),
        AtomValue::Int(n) => n.to_string(),
        AtomValue::Bool(b) => b.to_string(),
        AtomValue::BlobRef(_) | AtomValue::Tuple(_) => String::new(),
    }
}

pub(super) fn solve_relational_tier0(
    pre_chain: Option<&ResolvedRelationChain>,
    triples: Option<&[norma_core::DeclarativeTriple]>,
    query: &str,
    cand_atoms: &[&Atom],
    use_triples: bool,
) -> RelationalTier0Result {
    let (active_fact_lines, mut boost_ids) = if use_triples {
        if let Some(triples) = triples {
            let (lines, mut ids) = collect_active_fact_lines_and_ids(triples, query);
            if !triples.is_empty()
                && let Some(ans) = solve_causal_chain_query(triples, query)
            {
                let trimmed = ans.answer.trim();
                if !trimmed.is_empty() {
                    ids.extend(ans.supporting_atom_ids);
                    ids.sort();
                    ids.dedup();
                    return RelationalTier0Result {
                        direct_answer: Some(trimmed.to_owned()),
                        boost_atom_ids: ids,
                        active_fact_lines: lines,
                    };
                }
            }
            (lines, ids)
        } else {
            (Vec::new(), Vec::new())
        }
    } else {
        (Vec::new(), Vec::new())
    };

    if use_triples && let Some(chain) = pre_chain {
        for h in &chain.hops {
            if let Some(aid) = &h.atom_id {
                boost_ids.push(aid.clone());
            }
        }
        boost_ids.sort();
        boost_ids.dedup();
        let final_val = if let Some(parsed) =
            super::tier0_active_facts::parse_compositional_query_normalized(query)
            && let Some(level) = parsed.geo_target
        {
            ascend_to_level(&chain.final_object, level, 4)
                .map(|g| g.answer)
                .unwrap_or_else(|| chain.final_object.clone())
        } else {
            chain.final_object.clone()
        };
        let trimmed = final_val.trim();
        return RelationalTier0Result {
            direct_answer: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
            boost_atom_ids: boost_ids,
            active_fact_lines,
        };
    }

    let geo_or_causal = is_geo_or_causal_query(query);
    let has_seed = cand_atoms.iter().any(|atom| {
        if atom.status != LifecycleState::Active {
            return false;
        }
        let AtomKind::State { subject, slot, .. } = &atom.kind else {
            return false;
        };
        let s = subject.trim();
        let r = slot.trim();
        !s.is_empty()
            && contains_ignore_ascii_case(query, s)
            && (geo_or_causal || (!r.is_empty() && contains_ignore_ascii_case(query, r)))
    });
    if !has_seed {
        return RelationalTier0Result {
            direct_answer: None,
            boost_atom_ids: boost_ids,
            active_fact_lines,
        };
    }

    let mut events = Vec::new();
    for atom in cand_atoms {
        if atom.status != LifecycleState::Active {
            continue;
        }
        let AtomKind::State {
            subject,
            slot,
            cardinality,
            value,
        } = &atom.kind
        else {
            continue;
        };
        let subj = subject.trim();
        let rel = slot.trim();
        let obj = format_tier0_value(value);
        if subj.is_empty() || rel.is_empty() || obj.is_empty() {
            continue;
        }
        let fallback_ms = if atom.updated_at_ms > 0 {
            atom.updated_at_ms
        } else {
            atom.created_at_ms
        };
        let anchor_iso = extract_atom_anchor_iso(atom);
        let effective_day = parse_effective_day(anchor_iso.as_deref(), fallback_ms);
        let op = classify_causal_op_from_text(&obj);
        events.push(CausalEvent {
            subject: subj.to_owned(),
            slot: rel.to_owned(),
            value: obj,
            op,
            effective_day,
            anchor_iso,
            seq: atom.origin_seq,
            source_id: atom.atom_id.clone(),
            is_set: matches!(cardinality, Cardinality::Set),
        });
    }
    if events.is_empty() {
        return RelationalTier0Result {
            direct_answer: None,
            boost_atom_ids: boost_ids,
            active_fact_lines,
        };
    }
    let ledger = CausalSlotLedger::from_events(&events);
    let facts = ledger.to_active_svo_facts();
    if !facts.is_empty() {
        let graph = ActiveStateGraph::from_facts(&facts);
        let res = graph.resolve_query(query, 4);
        if !res.hops.is_empty()
            && let Some(answer) = res.answer
        {
            let trimmed = answer.trim();
            if !trimmed.is_empty() {
                return RelationalTier0Result {
                    direct_answer: Some(trimmed.to_owned()),
                    boost_atom_ids: boost_ids,
                    active_fact_lines,
                };
            }
        }
    }
    if geo_or_causal && let Some(geo) = resolve_geo_hierarchy_query(&ledger, query, 4) {
        let trimmed = geo.answer.trim();
        if !trimmed.is_empty() {
            return RelationalTier0Result {
                direct_answer: Some(trimmed.to_owned()),
                boost_atom_ids: boost_ids,
                active_fact_lines,
            };
        }
    }
    RelationalTier0Result {
        direct_answer: None,
        boost_atom_ids: boost_ids,
        active_fact_lines,
    }
}
