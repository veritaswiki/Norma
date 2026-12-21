use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::{
    Atom, CelfLegHint, CompiledContext, Frame, PrecompiledPrefixRef, PreformattedAtomRef,
    PreformattedBlobRef, PreformattedCandidate, PreformattedCompileInput, SubqueryMode,
    lemmatize_english_token,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice};
use crate::error::StoreError;

use super::entity_state_table::compute_source_span_key;
use super::multihop_legs::doc_session_hash;
use super::multihop_subengine::{MultiHopAppliedHints, MultiHopPrepared};
use super::score_table::ScoreTable;
use super::turn_role::{TurnRole, query_targets_assistant, resolve_atom_role};
use super::types::{CH_BM25, CH_GRAPH_NEIGHBOR, CompileRequest};

const MAX_PPR_HITS: usize = 18;
const MAX_DISTINCT_SESSION_LEGS: usize = 6;

pub(super) fn apply_multihop_prepared(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    prep: &MultiHopPrepared,
    scores: &mut ScoreTable,
) -> MultiHopAppliedHints {
    let mut hints = MultiHopAppliedHints {
        doc_leg_masks: FxHashMap::default(),
        max_per_session: (prep.plan.mode == SubqueryMode::MultiSessionAllMatch)
            .then_some(prep.plan.max_per_session),
        is_open_consultation: prep.plan.is_open_consultation,
        enable_celf_leg_quota_and_dedup: prep.enable_celf_leg_quota_and_dedup,
    };
    let is_eligible =
        |doc_id: DocId| (soa.flag(doc_id as usize) & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0;

    let is_asst_doc = |doc_id: DocId| {
        soa.atom_id_at(doc_id)
            .and_then(|aid| ep.get_atom(aid))
            .is_some_and(|a| matches!(resolve_atom_role(soa, ep, a), TurnRole::Assistant))
    };
    let prefer_user = prep.plan.is_open_consultation
        || (!query_targets_assistant(&prep.plan.clean_query)
            && matches!(
                prep.plan.mode,
                SubqueryMode::MultiSessionAllMatch
                    | SubqueryMode::ComparativeDiff
                    | SubqueryMode::ConjunctiveSplit
            ));
    let mut max_total = 0u64;
    scores.for_each(|_, sc| {
        max_total = max_total.max(sc.total_score_milli_bonus(0));
    });
    let ref_lex = scores.max_lex().max(1_800);
    let ref_scale = ((max_total / 2) as u32).max(ref_lex).max(1_800);
    let leg_lex_cap = ((u64::from(ref_scale) * 82) / 100).clamp(1_400, 18_000) as u32;
    let leg_sem_top = ((u64::from(ref_scale) * 24) / 100).clamp(480, 4_200) as u32;
    let sess_lex_floor = ((u64::from(ref_scale) * 65) / 100).clamp(1_850, 15_000) as u32;
    let sess_sem_add = ((u64::from(ref_scale) * 22) / 100).clamp(850, 3_600) as u32;
    let multi_leg = prep.leg_hits.len() >= 2;
    let has_strong_coact = prep.coactivated_hits.iter().any(|&(_, b)| b >= 1_400);
    for lh in &prep.leg_hits {
        let bit = 1u8.checked_shl(u32::from(lh.leg_id.min(7))).unwrap_or(1);
        let max_sc = lh.hits.first().map_or(1, |&(_, s)| s).max(1);
        let mut distinct_sess: FxHashSet<u64> = FxHashSet::default();
        let mut next_sess_bit: u8 = 0;

        for (rank, &(doc_id, raw_sc)) in lh.hits.iter().enumerate() {
            if !is_eligible(doc_id) {
                continue;
            }
            let asst = is_asst_doc(doc_id);
            if prefer_user && asst {
                continue;
            }
            if multi_leg {
                let cap = if rank < 2 { leg_lex_cap } else { 1_150 };
                let norm = ((u64::from(raw_sc) * u64::from(cap)) / u64::from(max_sc))
                    .clamp(420, u64::from(cap)) as u32;
                let sem_add = if rank < 2 { leg_sem_top } else { 180 };
                let sc = scores.entry_mut(doc_id);
                sc.lex_milli = sc.lex_milli.max(norm);
                sc.sem_milli = sc.sem_milli.saturating_add(sem_add);
                sc.channels |= CH_BM25 | CH_GRAPH_NEIGHBOR;
                if rank < 3 {
                    *hints.doc_leg_masks.entry(doc_id).or_insert(0) |= bit;
                }
            } else if prep.plan.mode == SubqueryMode::MultiSessionAllMatch
                && !asst
                && !has_strong_coact
                && raw_sc.saturating_mul(4) >= max_sc
                && (next_sess_bit as usize) < MAX_DISTINCT_SESSION_LEGS
            {
                let sid = doc_session_hash(soa, ep, doc_id);
                if distinct_sess.insert(sid) {
                    let sbit = 1u8.checked_shl(u32::from(next_sess_bit)).unwrap_or(0);
                    *hints.doc_leg_masks.entry(doc_id).or_insert(0) |= sbit;
                    next_sess_bit = next_sess_bit.saturating_add(1);
                    let sc = scores.entry_mut(doc_id);
                    sc.lex_milli = sc.lex_milli.max(sess_lex_floor);
                    sc.sem_milli = sc.sem_milli.saturating_add(sess_sem_add);
                    sc.channels |= CH_BM25 | CH_GRAPH_NEIGHBOR;
                }
            }
        }
    }

    if !prep.rm3_hits.is_empty() {
        let max_rm3 = prep.rm3_hits.first().map_or(1, |&(_, s)| s).max(1);
        for &(doc_id, raw_sc) in prep.rm3_hits.iter().take(12) {
            if !is_eligible(doc_id) {
                continue;
            }
            if prefer_user && is_asst_doc(doc_id) {
                continue;
            }
            let boost = ((u64::from(raw_sc) * 620) / u64::from(max_rm3)).clamp(180, 620) as u32;
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.saturating_add(boost);
            sc.channels |= CH_GRAPH_NEIGHBOR;
        }
    }

    if !prep.ppr_hits.is_empty() {
        let max_ppr = prep
            .ppr_hits
            .iter()
            .map(|&(_, m)| m)
            .max()
            .unwrap_or(1)
            .max(1);
        for &(doc_id, mass) in prep.ppr_hits.iter().take(MAX_PPR_HITS) {
            if !is_eligible(doc_id) {
                continue;
            }
            if prefer_user && is_asst_doc(doc_id) {
                continue;
            }
            let norm = ((u64::from(mass) * 850) / u64::from(max_ppr)).clamp(200, 850) as u32;
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(norm);
            sc.channels |= CH_GRAPH_NEIGHBOR;
        }
    }

    for &doc_id in &prep.sheaf_peers {
        if !is_eligible(doc_id) {
            continue;
        }
        let sc = scores.entry_mut(doc_id);
        sc.struct_milli = sc.struct_milli.max(1_200);
        sc.sem_milli = sc.sem_milli.max(900);
        sc.channels |= CH_GRAPH_NEIGHBOR;
    }

    let mut coact_sess: FxHashSet<u64> = FxHashSet::default();
    let mut coact_bit: u8 = 0;
    for &(doc_id, bonus) in prep.coactivated_hits.iter().take(16) {
        if !is_eligible(doc_id) {
            continue;
        }
        let asst = is_asst_doc(doc_id);
        if prefer_user && asst {
            continue;
        }
        let (eff, sem_lift) = if bonus >= 1_400 {
            (
                ((u64::from(ref_scale) * 135) / 100).clamp(2_200, 26_000) as u32,
                ((u64::from(ref_scale) * 40) / 100).clamp(1_200, 7_000) as u32,
            )
        } else {
            (bonus.min(1_250), bonus.min(950))
        };
        let sc = scores.entry_mut(doc_id);
        sc.lex_milli = sc.lex_milli.max(eff);
        sc.sem_milli = sc.sem_milli.saturating_add(sem_lift);
        sc.channels |= CH_BM25 | CH_GRAPH_NEIGHBOR;
        if prep.plan.legs.len() <= 1 && bonus >= 1_400 && (coact_bit as usize) < 4 {
            let sid = doc_session_hash(soa, ep, doc_id);
            if coact_sess.insert(sid) {
                let bit = 1u8.checked_shl(u32::from(coact_bit)).unwrap_or(0);
                *hints.doc_leg_masks.entry(doc_id).or_insert(0) |= bit;
                coact_bit = coact_bit.saturating_add(1);
            }
        }
    }

    if prep.plan.is_open_consultation && !prep.profile_hits.is_empty() {
        for (rank, &(doc_id, prof_sc)) in prep.profile_hits.iter().enumerate() {
            if !is_eligible(doc_id) {
                continue;
            }
            let sc = scores.entry_mut(doc_id);
            sc.lex_milli = sc.lex_milli.max(prof_sc.clamp(1_150, 1_900));
            sc.sem_milli = sc.sem_milli.saturating_add(750);
            sc.channels |= CH_GRAPH_NEIGHBOR;
            if rank < 4 {
                let pbit = 1u8.checked_shl(rank as u32).unwrap_or(0);
                *hints.doc_leg_masks.entry(doc_id).or_insert(0) |= pbit;
            }
        }
    }

    if !prep.plan.negated_terms.is_empty() {
        let neg_lemmas: Vec<String> = prep
            .plan
            .negated_terms
            .iter()
            .map(|t| lemmatize_english_token(t))
            .collect();
        let mut to_damp: Vec<DocId> = Vec::new();
        scores.for_each(|doc_id, _| {
            let body_low = clause_body_slice(soa.clause_str(doc_id)).to_ascii_lowercase();
            let has_neg = prep
                .plan
                .negated_terms
                .iter()
                .zip(neg_lemmas.iter())
                .any(|(n, nl)| body_low.contains(n.as_str()) || body_low.contains(nl.as_str()));
            let has_pos = prep.plan.legs.iter().any(|l| {
                l.focus_terms
                    .iter()
                    .any(|ft| ft.len() >= 4 && body_low.contains(ft.as_str()))
            });
            if has_neg && !has_pos {
                to_damp.push(doc_id);
            }
        });
        for doc_id in to_damp {
            if scores.get(doc_id).is_some() {
                let sc = scores.entry_mut(doc_id);
                sc.lex_milli = (sc.lex_milli * 2) / 3;
            }
        }
    }

    hints
}

pub(super) fn build_cand_leg_hints(
    soa: &SpaceSoaArena,
    cands: &[(&Atom, DocId)],
    hints: &MultiHopAppliedHints,
) -> Vec<CelfLegHint> {
    if !hints.enable_celf_leg_quota_and_dedup || cands.is_empty() {
        return Vec::new();
    }
    cands
        .iter()
        .map(|&(atom, doc_id)| CelfLegHint {
            leg_mask: hints.doc_leg_masks.get(&doc_id).copied().unwrap_or(0),
            source_span_key: compute_source_span_key(soa, doc_id, atom),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_preformatted_with_hints(
    req: &CompileRequest,
    space_id: &str,
    head_seq: u64,
    prefix_ratio_milli: u32,
    prev_frame: Option<&Frame>,
    prefix_eligible: &[PreformattedAtomRef<'_>],
    precompiled_prefix: Option<PrecompiledPrefixRef<'_>>,
    candidates: &[PreformattedCandidate<'_>],
    cand_hints: &[CelfLegHint],
    referenced_blobs: &[PreformattedBlobRef<'_>],
    value_free_conflicts: bool,
) -> Result<CompiledContext, StoreError> {
    Ok(norma_core::compiler::compile_preformatted(
        &PreformattedCompileInput {
            space_id,
            session_id: &req.session_id,
            target_scope: &req.target_scope,
            head_seq,
            budget_tokens: req.budget_tokens,
            prefix_ratio_milli,
            prev_frame,
            known_prefix_hash: req.known_prefix_hash.as_deref(),
            include_quarantine: req.include_quarantine,
            prefix_eligible,
            precompiled_prefix,
            candidates,
            referenced_blobs,
        },
        cand_hints,
        value_free_conflicts,
    )?)
}
