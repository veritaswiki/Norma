use norma_core::bitemporal_engine::{
    BitemporalAblationConfig, BitemporalFactEngine, CounterfactualDecision,
    DefaultBitemporalEngine, SUPERSEDED_CLAUSE_PLACEHOLDER,
};
use norma_core::fxhash::FxHashMap;
use norma_core::{AtomKind, AtomValue, CompiledContext, TokenCounter};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::DocId;

use super::super::compile_delta_rewrite::{
    append_delta_tail_budgeted, rewrite_delta_block_budgeted,
};
use super::super::compile_evidence::{
    PreparedClause, escape_single_line_inner, format_state_clause_with_literal,
};
use super::super::score_table::CandScore;
use super::BitemporalCompileOutcome;

fn clamp_utf8(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn mask_raw_spans(
    engine: &DefaultBitemporalEngine,
    raw_val: &str,
    spans: &[(u16, u16)],
) -> Option<String> {
    let mut normalized: Vec<(usize, usize)> = spans
        .iter()
        .map(|&(s, e)| {
            (
                clamp_utf8(raw_val, usize::from(s)),
                clamp_utf8(raw_val, usize::from(e)),
            )
        })
        .filter(|&(s, e)| s < e)
        .collect();
    if normalized.is_empty() {
        return None;
    }
    normalized.sort_unstable_by_key(|&(s, e)| (s, e));
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(normalized.len());
    for (s, e) in normalized {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }
    let mut working = raw_val.to_owned();
    for (s, e) in merged.into_iter().rev() {
        let dec = CounterfactualDecision::MaskSpan {
            byte_start: u16::try_from(s).unwrap_or(u16::MAX),
            byte_end: u16::try_from(e).unwrap_or(u16::MAX),
        };
        if let Some(next) = engine.render_with_mask(&working, dec) {
            working = next;
        }
    }
    Some(working)
}

pub(in crate::recall) fn apply_counterfactual_masks(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    active_scored: &[(DocId, CandScore)],
    masks: &FxHashMap<DocId, Vec<(u16, u16)>>,
    cfg: BitemporalAblationConfig,
    prepared_clauses: &mut Vec<Option<PreparedClause>>,
) {
    if masks.is_empty() || !cfg.enabled || !cfg.counterfactual_suppress {
        return;
    }
    if prepared_clauses.len() < active_scored.len() {
        prepared_clauses.resize_with(active_scored.len(), || None);
    }
    let engine = DefaultBitemporalEngine::new(cfg);
    for (idx, &(doc_id, _)) in active_scored.iter().enumerate() {
        let Some(spans) = masks.get(&doc_id) else {
            continue;
        };
        let Some(slot_ref) = prepared_clauses.get_mut(idx) else {
            continue;
        };
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            continue;
        };
        let AtomKind::State {
            subject,
            slot,
            cardinality,
            value: AtomValue::Literal(raw_lit),
        } = &atom.kind
        else {
            continue;
        };
        let raw_val = raw_lit.trim();
        let Some(masked_raw) = mask_raw_spans(&engine, raw_val, spans) else {
            continue;
        };

        let final_clause = if let Some(existing) = slot_ref.as_ref() {
            let mut patched = existing.clause.clone();
            let mut all_replaced = true;
            for &(bs, be) in spans {
                let s = clamp_utf8(raw_val, usize::from(bs));
                let e = clamp_utf8(raw_val, usize::from(be));
                if s >= e {
                    continue;
                }
                let Some(slice) = raw_val.get(s..e) else {
                    all_replaced = false;
                    break;
                };
                let esc = escape_single_line_inner(slice);
                if !esc.is_empty() && patched.contains(&esc) {
                    patched = patched.replacen(&esc, SUPERSEDED_CLAUSE_PLACEHOLDER, 1);
                } else {
                    all_replaced = false;
                    break;
                }
            }
            if all_replaced && patched.contains(SUPERSEDED_CLAUSE_PLACEHOLDER) {
                patched
            } else {
                format_state_clause_with_literal(atom, subject, slot, *cardinality, &masked_raw)
            }
        } else {
            format_state_clause_with_literal(atom, subject, slot, *cardinality, &masked_raw)
        };
        let counter = TokenCounter::of(&final_clause);
        *slot_ref = Some(PreparedClause {
            clause: final_clause,
            counter,
        });
    }
}

fn profile_line_already_covered(delta_block: &str, line: &str) -> bool {
    if !line.starts_with("[USER_PROFILE_STATE]")
        || !delta_block.contains("[VERIFIED_USER_BACKGROUND]")
    {
        return false;
    }
    let body_lower = delta_block.to_ascii_lowercase();
    let mut checked = 0usize;
    for part in line
        .trim_start_matches("[USER_PROFILE_STATE]")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some((_, val)) = part.split_once('=') else {
            continue;
        };
        let val_lower = val.trim().to_ascii_lowercase();
        if val_lower.is_empty() {
            continue;
        }
        checked += 1;
        if !body_lower.contains(&val_lower) {
            return false;
        }
    }
    checked > 0
}

pub(in crate::recall) fn apply_bitemporal_delta_rewrites(
    compiled: &mut CompiledContext,
    tier0_extra: &[String],
    outcome: BitemporalCompileOutcome,
    primary_delta_replace: bool,
    budget_tokens: u32,
) {
    let filtered_headers: Vec<String> = if primary_delta_replace {
        Vec::new()
    } else {
        outcome
            .delta_header_lines
            .into_iter()
            .filter(|line| !profile_line_already_covered(&compiled.delta_block, line))
            .collect()
    };
    if primary_delta_replace || !tier0_extra.is_empty() || !filtered_headers.is_empty() {
        let mut combined = tier0_extra.to_vec();
        if !primary_delta_replace {
            combined.extend(filtered_headers);
        }
        rewrite_delta_block_budgeted(compiled, &combined, primary_delta_replace, budget_tokens);
    }
    if !primary_delta_replace && !outcome.authoritative_tail_lines.is_empty() {
        append_delta_tail_budgeted(compiled, &outcome.authoritative_tail_lines, budget_tokens);
    }
}
