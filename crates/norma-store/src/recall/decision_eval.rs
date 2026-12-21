#[path = "decision_eval_features.rs"]
mod features;

use norma_core::decision_engine::{
    DecisionContext, DecisionEngineConfig, DecisionFeatureRow, QueryRoutingSignals, WhTarget,
    score_abstention_guard, score_act_salience_5, score_completion_aspect_match_fast,
    score_evidence_rubric_5_fast, score_inject_user_profile, score_is_superseded_or_stale_fast,
    score_tile_answers_query, score_wh_target_fast,
};
use norma_core::{AtomKind, AtomValue, LifecycleState, QueryIntent, ScopeKey, estimate_tokens};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::NormaStore;
use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_HARD_PIN, clause_body_slice,
    extract_atom_anchor_iso,
};

pub(super) use self::features::has_preference_cue_fast;
use self::features::{
    AspectPolar, build_feature_row, contains_icase, detect_query_aspect, detect_wh_isa_hits,
    extract_content_facets_buf, has_abstention_cue_fast, has_any_decision2_nl_cue,
    has_preference_statement, precompute_facet_stems,
};
use super::compile_evidence::PreparedClause;
use super::entity_state_table::{EntityStateTable, query_entity_state_table};
use super::multihop_subengine::MultiHopAppliedHints;
use super::score_table::CandScore;
use super::turn_role::query_targets_assistant;
use super::types::CH_REDIRECT;

const MAX_DECISION2_RERANK_DOCS: usize = 24;
const MAX_DECISION2_COMPILE_DOCS: usize = 32;
const PROFILE_INJECT_SPREAD_MIN: u16 = 620;

impl NormaStore {
    #[must_use]
    pub const fn decision_engine_config(&self) -> DecisionEngineConfig {
        self.config.decision_engine
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Decision2CompileAnchors {
    pub(crate) header_lines: Vec<String>,
    pub(crate) tail_lines: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_decision2_candidate_rerank(
    cfg: DecisionEngineConfig,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    intent: QueryIntent,
    query_entities: &[String],
    multihop_hints: &MultiHopAppliedHints,
    ranked_buf: &mut [(u64, u64, DocId, CandScore)],
) -> usize {
    if !cfg.enabled || !cfg.enable_candidate_rubric_rerank || ranked_buf.len() <= 1 {
        return 0;
    }
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return 0;
    }
    let has_leg_hints = !multihop_hints.doc_leg_masks.is_empty();
    let r0_r1 = if !has_leg_hints
        && let (Some(r0), Some(r1)) = (ranked_buf.first(), ranked_buf.get(1))
        && (soa.flag(r0.2 as usize) & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == SOA_FLAG_ACTIVE
        && (soa.flag(r1.2 as usize) & SOA_FLAG_CONTESTED) == 0
    {
        Some((r0.0, r1.0, r0.3.lex_milli >= r1.3.lex_milli))
    } else {
        None
    };
    if let Some((s0, s1, _)) = r0_r1
        && s0 >= s1.saturating_add(16_500)
    {
        return 0;
    }
    let single_ascii_tok = !q_trimmed.as_bytes().contains(&b' ') && q_trimmed.is_ascii();
    let check_nl = intent != QueryIntent::SingleFact
        || (!single_ascii_tok && has_any_decision2_nl_cue(q_trimmed));
    if intent == QueryIntent::SingleFact && !check_nl && !has_leg_hints && r0_r1.is_some() {
        return 0;
    }
    let signals = if check_nl {
        QueryRoutingSignals::from_query(q_trimmed, false)
    } else {
        QueryRoutingSignals::default()
    };
    if let Some((s0, s1, lex_ge)) = r0_r1
        && !signals.has_temporal_cue
        && !signals.has_multi_session_cue
        && !signals.has_relational_cue
        && !signals.has_preference_cue
    {
        let margin_req = if signals.wh_target != WhTarget::Other {
            15_000
        } else if lex_ge {
            6_000
        } else {
            8_500
        };
        if s0 >= s1.saturating_add(margin_req) {
            return 0;
        }
    }

    let pref_cue = signals.has_preference_cue;
    let wh_target = signals.wh_target;
    let (wh_active, q_aspect, q_targets_asst) = if !check_nl {
        (false, AspectPolar::None, false)
    } else {
        let wh_verdict = score_wh_target_fast(&signals);
        let active = wh_verdict.winning_index != WhTarget::Other as u8
            && wh_verdict.spread_confidence_milli >= 500;
        (
            active,
            detect_query_aspect(q_trimmed),
            query_targets_assistant(q_trimmed),
        )
    };
    let check_aspect = q_aspect != AspectPolar::None;
    let n = if has_leg_hints
        || signals.has_temporal_cue
        || matches!(
            intent,
            QueryIntent::TemporalReasoning
                | QueryIntent::MultiSessionEnumeration
                | QueryIntent::MultiHopRelational
        ) {
        ranked_buf.len().min(MAX_DECISION2_RERANK_DOCS)
    } else if wh_active || check_aspect || pref_cue {
        ranked_buf.len().min(16)
    } else {
        ranked_buf.len().min(6)
    };
    let top_score = ranked_buf.first().map_or(0, |r| r.0);
    let mut facet_buf = [""; 12];
    let facet_len = extract_content_facets_buf(q_trimmed, &mut facet_buf);
    let facets = &facet_buf[..facet_len];
    let mut facet_stems = [None; 12];
    precompute_facet_stems(facets, &mut facet_stems);
    let mut leg_masks = [0u8; MAX_DECISION2_RERANK_DOCS];
    let mut touched = 0usize;
    let mut min_touched_score = u64::MAX;

    for (pos, slot) in ranked_buf.iter_mut().take(n).enumerate() {
        if !has_leg_hints
            && pos >= 2
            && !wh_active
            && !check_aspect
            && !pref_cue
            && slot.0.saturating_add(8_500) < top_score
        {
            break;
        }
        touched = pos + 1;
        let doc_id = slot.2;
        let leg_mask = if has_leg_hints {
            multihop_hints
                .doc_leg_masks
                .get(&doc_id)
                .copied()
                .unwrap_or(0)
        } else {
            0
        };
        if let Some(lm) = leg_masks.get_mut(pos) {
            *lm = leg_mask;
        }
        let row = build_feature_row(
            soa,
            ep,
            doc_id,
            slot.3,
            facets,
            &facet_stems,
            query_entities,
            wh_target,
            q_aspect,
            q_targets_asst,
            pref_cue,
            leg_mask,
        );
        let flags = soa.flag(doc_id as usize);
        let is_pinned_or_redirect =
            (flags & SOA_FLAG_HARD_PIN) != 0 || (slot.3.channels & CH_REDIRECT) != 0;

        let rv = score_evidence_rubric_5_fast(&row);
        let rubric_bonus = u64::from(
            (rv.expected_score_milli
                .saturating_mul(u32::from(rv.spread_confidence_milli)))
                / 350,
        );
        slot.0 = slot.0.saturating_add(rubric_bonus);

        if pref_cue && row.is_user_profile && !row.is_assistant_turn && row.query_facet_hits > 0 {
            slot.0 = slot.0.saturating_add(3_500);
        }
        if !is_pinned_or_redirect
            && (row.is_superseded_span || row.is_contested || !row.is_active_latest_slot)
        {
            let sv = score_is_superseded_or_stale_fast(&row);
            if sv.prob_milli >= 700 && sv.spread_confidence_milli >= 500 {
                slot.0 = slot.0.saturating_sub(12_000);
            }
        }
        if wh_active {
            if row.ontology_isa_hits > 0 || row.coref_inherited_hits > 0 {
                slot.0 = slot.0.saturating_add(4_500);
            } else if row.ontology_syn_hits > 0 {
                slot.0 = slot.0.saturating_add(1_500);
            }
        }
        if check_aspect {
            let av = score_completion_aspect_match_fast(&row);
            if av.prob_milli < 400
                && av.spread_confidence_milli >= 500
                && !is_pinned_or_redirect
                && row.query_facet_hits <= 1
            {
                slot.0 = slot.0.saturating_sub(4_500);
            } else if av.prob_milli >= 700 && av.spread_confidence_milli >= 500 {
                slot.0 = slot.0.saturating_add(3_500);
            }
        }
        min_touched_score = min_touched_score.min(slot.0);
    }

    if has_leg_hints && touched > 0 {
        let mut order: [usize; MAX_DECISION2_RERANK_DOCS] = std::array::from_fn(|i| i);
        order[..touched].sort_unstable_by(|&a, &b| ranked_buf[b].0.cmp(&ranked_buf[a].0));
        let mut covered_legs = 0u8;
        for &idx in order.iter().take(touched) {
            let lm = leg_masks.get(idx).copied().unwrap_or(0);
            if lm != 0 && (lm & !covered_legs) != 0 {
                if let Some(slot) = ranked_buf.get_mut(idx) {
                    slot.0 = slot.0.saturating_add(8_000);
                }
                covered_legs |= lm;
            }
        }
    }
    if touched == 0 {
        0
    } else if ranked_buf
        .get(touched)
        .is_none_or(|after| min_touched_score >= after.0)
    {
        touched
    } else {
        ranked_buf.len()
    }
}

fn format_compact_profile_clause(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    doc_id: DocId,
) -> Option<String> {
    let atom = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))?;
    if atom.status != LifecycleState::Active || !atom.scope.subsumes(target_scope) {
        return None;
    }
    let body = match &atom.kind {
        AtomKind::State {
            subject,
            slot,
            value: AtomValue::Literal(v) | AtomValue::Sym(v),
            ..
        } => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return None;
            }
            let end = trimmed.floor_char_boundary(96);
            let capped = trimmed.get(..end).unwrap_or(trimmed).trim_end();
            format!("{subject}.{slot}={capped}")
        }
        _ => clause_body_slice(soa.clause_str(doc_id)).trim().to_owned(),
    };
    if body.is_empty() {
        return None;
    }
    Some(format!(
        "[DECISION2_USER_PROFILE @atom:{}] \"{}\"",
        atom.short_id(),
        body.replace('"', "'").replace('\n', " ")
    ))
}

fn extract_clause_iso_date(clause: &str) -> Option<&str> {
    for tag in ["[RESOLVED_DATE: ", "[date:"] {
        if let Some(pos) = clause.find(tag) {
            let rest = clause.get(pos + tag.len()..)?;
            let candidate = rest.get(..10)?;
            let b = candidate.as_bytes();
            if b.get(0..4)
                .is_some_and(|y| y.iter().all(u8::is_ascii_digit))
                && b.get(4) == Some(&b'-')
                && b.get(5..7)
                    .is_some_and(|m| m.iter().all(u8::is_ascii_digit))
                && b.get(7) == Some(&b'-')
                && b.get(8..10)
                    .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
            {
                return Some(candidate);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_compile_decision2_anchors(
    cfg: DecisionEngineConfig,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    query: &str,
    intent: QueryIntent,
    scored_docs: &[(DocId, CandScore)],
    prepared_clauses: &[Option<PreparedClause>],
    subquery_plan: Option<&norma_core::SubqueryPlan>,
    multihop_hints: &MultiHopAppliedHints,
    profile_table: Option<&EntityStateTable>,
    compiled_prefix: &str,
    compiled_delta: &str,
    bitemp_headers: &[String],
    primary_delta_replace: bool,
) -> Decision2CompileAnchors {
    let mut out = Decision2CompileAnchors::default();
    if !cfg.enabled || primary_delta_replace {
        return out;
    }
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return out;
    }

    let has_profile_tbl = profile_table.is_some_and(|t| !t.is_empty());
    let has_pref_cue = has_preference_cue_fast(q_trimmed);
    let need_profile = has_profile_tbl && has_pref_cue;
    let has_abst_cue = intent == QueryIntent::AbstentionCheck || has_abstention_cue_fast(q_trimmed);
    let is_temporal = matches!(intent, QueryIntent::TemporalReasoning);
    let has_multi_leg = subquery_plan.is_some_and(|p| p.legs.len() >= 2);
    if !need_profile && !has_abst_cue && !is_temporal && !has_multi_leg {
        return out;
    }

    if need_profile || has_abst_cue {
        let mut facet_buf = [""; 12];
        let facet_len = extract_content_facets_buf(q_trimmed, &mut facet_buf);
        let facets = &facet_buf[..facet_len];
        let q_aspect = detect_query_aspect(q_trimmed);
        let q_targets_asst = query_targets_assistant(q_trimmed);
        let scoped_profile_lines: Vec<String> = if need_profile {
            profile_table
                .map(|tbl| {
                    query_entity_state_table(tbl, q_trimmed, 6)
                        .into_iter()
                        .filter_map(|(doc_id, _)| {
                            format_compact_profile_clause(soa, ep, target_scope, doc_id)
                        })
                        .take(3)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let has_profile_facts = !scoped_profile_lines.is_empty();
        let signals = QueryRoutingSignals::from_query(q_trimmed, has_profile_facts);

        let delta_has_pref = if need_profile && has_profile_facts {
            contains_icase(compiled_delta, "[user_profile_state]")
                || contains_icase(compiled_delta, "user:self")
                || has_preference_statement(compiled_delta)
        } else {
            true
        };
        if cfg.enable_intent_and_profile_gate && !delta_has_pref && has_profile_facts {
            let pv = score_inject_user_profile(&signals, has_profile_facts);
            if pv.prob_milli >= 500 && pv.spread_confidence_milli >= PROFILE_INJECT_SPREAD_MIN {
                for line in scoped_profile_lines {
                    let has_new_facet = facets
                        .iter()
                        .any(|f| contains_icase(&line, f) && !contains_icase(compiled_delta, f));
                    if !has_new_facet {
                        continue;
                    }
                    let short_tag = line.split_whitespace().nth(1).unwrap_or("");
                    let already_present = (!short_tag.is_empty()
                        && (compiled_prefix.contains(short_tag)
                            || compiled_delta.contains(short_tag)))
                        || compiled_delta.contains(&line)
                        || bitemp_headers.iter().any(|h| h == &line);
                    if already_present {
                        continue;
                    }
                    let tok = estimate_tokens(&line);
                    if tok <= 48 {
                        out.header_lines.push(line);
                        break;
                    }
                }
            }
        }

        if cfg.enable_abstention_guard
            && (signals.has_abstention_cue || intent == QueryIntent::AbstentionCheck)
            && !scored_docs.is_empty()
        {
            let mut rows = Vec::with_capacity(scored_docs.len().min(MAX_DECISION2_COMPILE_DOCS));
            let mut facet_stems = [None; 12];
            precompute_facet_stems(facets, &mut facet_stems);
            for &(doc_id, sc) in scored_docs.iter().take(MAX_DECISION2_COMPILE_DOCS) {
                let leg_mask = multihop_hints
                    .doc_leg_masks
                    .get(&doc_id)
                    .copied()
                    .unwrap_or(0);
                rows.push(build_feature_row(
                    soa,
                    ep,
                    doc_id,
                    sc,
                    facets,
                    &facet_stems,
                    &[],
                    signals.wh_target,
                    q_aspect,
                    q_targets_asst,
                    has_pref_cue,
                    leg_mask,
                ));
            }
            let ctx = DecisionContext::from_rows(rows).with_query_signals(signals);
            let av = score_abstention_guard(&ctx);
            if ctx.max_facet_coverage_milli >= 750
                && av.prob_milli >= 550
                && av.spread_confidence_milli >= 400
            {
                let active_hits = ctx
                    .rows
                    .iter()
                    .filter(|r| {
                        !r.is_superseded_span && (r.query_facet_hits > 0 || r.bm25f_q16 > 0)
                    })
                    .count();
                if active_hits > 0 {
                    out.tail_lines.push(format!(
                        "[!DECISION2_EVIDENCE_PRESENT] verified_hits={active_hits} prob={} spread_conf={}",
                        av.prob_milli, av.spread_confidence_milli
                    ));
                }
            }
        }
    }

    if is_temporal
        && !bitemp_headers
            .iter()
            .any(|l| l.contains("[TEMPORAL_ORDINAL_LEDGER]"))
    {
        let mut earliest: Option<String> = None;
        let mut latest: Option<String> = None;
        let mut dated_docs = 0usize;
        for (idx, &(doc_id, _)) in scored_docs.iter().take(16).enumerate() {
            let clause = prepared_clauses
                .get(idx)
                .and_then(|o| o.as_ref())
                .map_or_else(|| soa.clause_str(doc_id), |p| p.clause.as_str());
            let iso = if clause.as_bytes().contains(&b'[') {
                extract_clause_iso_date(clause).map(ToOwned::to_owned)
            } else {
                None
            }
            .or_else(|| {
                soa.atom_id_at(doc_id)
                    .and_then(|aid| ep.get_atom(aid))
                    .and_then(extract_atom_anchor_iso)
            });
            if let Some(d) = iso {
                dated_docs += 1;
                earliest = Some(match earliest {
                    Some(e) if e <= d => e,
                    _ => d.clone(),
                });
                latest = Some(match latest {
                    Some(l) if l >= d => l,
                    _ => d,
                });
            }
        }
        if let (Some(e), Some(l)) = (earliest, latest)
            && dated_docs >= 2
        {
            out.tail_lines.push(format!(
                "[!DECISION2_TEMPORAL_SPAN] earliest={e} latest={l} dated_docs={dated_docs}"
            ));
        }
    }

    if let Some(plan) = subquery_plan
        && plan.legs.len() >= 2
    {
        let total_legs = plan.legs.len().min(8);
        let mut leg_mask_union = 0u8;
        let mut matched_docs = 0usize;
        for &(doc_id, _) in scored_docs.iter().take(24) {
            if let Some(&mask) = multihop_hints.doc_leg_masks.get(&doc_id)
                && mask != 0
            {
                leg_mask_union |= mask;
                matched_docs += 1;
            }
        }
        let covered = (0..total_legs)
            .filter(|i| (leg_mask_union & (1u8 << i)) != 0)
            .count();
        if covered > 0 {
            out.tail_lines.push(format!(
                "[!DECISION2_LEG_COVERAGE] legs={covered}/{total_legs} matched_docs={matched_docs}"
            ));
        }
    }

    out
}

#[derive(Clone, Copy, Debug)]
pub struct TileRubricCandidate<'a> {
    pub item_id: u32,
    pub bm25_score_milli: u32,
    pub matched_terms: u16,
    pub text: &'a str,
    pub is_assistant_turn: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileRubricVerdict {
    pub item_id: u32,
    pub rubric_bonus_milli: u32,
    pub answers_query: bool,
    pub spread_confidence_milli: u16,
}

#[must_use]
pub fn score_blob_tile_candidates_decision2(
    cfg: DecisionEngineConfig,
    query: &str,
    candidates: &[TileRubricCandidate<'_>],
) -> Vec<TileRubricVerdict> {
    if !cfg.enabled || !cfg.enable_tile_rubric_scoring || candidates.is_empty() {
        return Vec::new();
    }
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return Vec::new();
    }
    let mut facet_buf = [""; 12];
    let facet_len = extract_content_facets_buf(q_trimmed, &mut facet_buf);
    let facets = &facet_buf[..facet_len];
    let facet_total = u16::try_from(facets.len()).unwrap_or(u16::MAX);
    let mut facet_stems = [None; 12];
    precompute_facet_stems(facets, &mut facet_stems);
    let signals = QueryRoutingSignals::from_query(q_trimmed, false);
    let q_targets_asst = query_targets_assistant(q_trimmed);
    let limit = candidates.len().min(64);
    let mut out = Vec::with_capacity(limit);
    for cand in candidates.iter().take(limit) {
        let mut facet_hits = 0u16;
        for (idx, &f) in facets.iter().enumerate() {
            if self::features::clause_matches_facet_pre(
                cand.text,
                f,
                facet_stems.get(idx).copied().flatten(),
            ) {
                facet_hits = facet_hits.saturating_add(1);
            }
        }
        let isa_hits = detect_wh_isa_hits(signals.wh_target, cand.text);
        let mut distractor_penalty_milli = 0u16;
        if facet_total >= 2 && facet_hits == 0 {
            distractor_penalty_milli = 450;
        }
        if cand.is_assistant_turn && !q_targets_asst && facet_hits == 0 {
            distractor_penalty_milli = distractor_penalty_milli.saturating_add(250);
        }
        let row = DecisionFeatureRow {
            item_id: cand.item_id,
            bm25f_q16: cand.bm25_score_milli.min(2_400) << 10,
            exact_entity_hits: cand.matched_terms.min(4),
            query_facet_hits: facet_hits,
            query_facet_total: facet_total,
            ontology_syn_hits: 0,
            ontology_isa_hits: isa_hits,
            coref_inherited_hits: 0,
            temporal_overlap_milli: 0,
            aspect_match_milli: 0,
            is_superseded_span: false,
            is_active_latest_slot: true,
            is_contested: false,
            is_user_profile: false,
            is_assistant_turn: cand.is_assistant_turn,
            leg_mask: 0,
            authority_milli: 500,
            distractor_penalty_milli,
        };
        let sv = score_act_salience_5(&row);
        let rubric_bonus_milli = (sv
            .expected_score_milli
            .saturating_mul(u32::from(sv.spread_confidence_milli)))
            / 1_000;
        let nv = score_tile_answers_query(&row);
        let answers_query = nv.prob_milli >= 520 && nv.spread_confidence_milli >= 350;
        out.push(TileRubricVerdict {
            item_id: cand.item_id,
            rubric_bonus_milli,
            answers_query,
            spread_confidence_milli: sv.spread_confidence_milli,
        });
    }
    out
}

pub(crate) fn rerank_blob_tile_hits_decision2(
    store: &NormaStore,
    space_id: &str,
    query: &str,
    hits: &mut [crate::blob_tile_postings::BlobTilePostingHit],
) {
    let d2 = store.config.decision_engine;
    if !d2.enabled || !d2.enable_tile_rubric_scoring || hits.len() < 2 {
        return;
    }
    let n = hits.len().min(32);
    let mut kept_windows: Vec<(&str, u32)> = Vec::with_capacity(n);
    let mut slices: Vec<(usize, String)> = Vec::with_capacity(n);
    let mut duplicate_indices: Vec<usize> = Vec::new();
    for (idx, h) in hits.iter().take(n).enumerate() {
        let is_dup_window = kept_windows
            .iter()
            .any(|&(bid, start)| bid == h.blob_id.as_str() && h.byte_start.abs_diff(start) < 512);
        if is_dup_window {
            duplicate_indices.push(idx);
            continue;
        }
        let span = h.byte_end.saturating_sub(h.byte_start).clamp(256, 4_096) as usize;
        if let Ok(Some(txt)) =
            store.read_blob_tile_slice(space_id, &h.blob_id, h.byte_start as usize, span)
        {
            kept_windows.push((h.blob_id.as_str(), h.byte_start));
            slices.push((idx, txt));
        }
    }
    if slices.is_empty() {
        return;
    }
    let cands: Vec<TileRubricCandidate<'_>> = slices
        .iter()
        .map(|(idx, txt)| TileRubricCandidate {
            item_id: *idx as u32,
            bm25_score_milli: hits[*idx].score_milli,
            matched_terms: hits[*idx].matched_terms,
            text: txt.as_str(),
            is_assistant_turn: txt.contains("Assistant:") || txt.contains("[role:assistant]"),
        })
        .collect();
    for v in score_blob_tile_candidates_decision2(d2, query, &cands) {
        if let Some(h) = hits.get_mut(v.item_id as usize) {
            let bonus =
                (v.rubric_bonus_milli.saturating_mul(2)) + if v.answers_query { 2_500 } else { 0 };
            h.score_milli = h.score_milli.saturating_add(bonus);
        }
    }
    for dup_idx in duplicate_indices {
        if let Some(h) = hits.get_mut(dup_idx) {
            h.score_milli /= 2;
        }
    }
    hits.sort_unstable_by(|a, b| {
        b.score_milli
            .cmp(&a.score_milli)
            .then_with(|| b.matched_terms.cmp(&a.matched_terms))
            .then_with(|| a.tile_idx.cmp(&b.tile_idx))
    });
}
