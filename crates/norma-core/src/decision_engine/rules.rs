use crate::distill_contract::{ArbitrationSource, SlotArbitrationOutcome, SlotCollisionCase};
use crate::query_planner::QueryIntent;
use crate::types::{Cardinality, CoreError};

use super::evaluator::{
    DecisionContext, evaluate_choice_options, evaluate_noul_logit, evaluate_score_logits,
};
use super::primitives::{
    expected_rubric_milli, sigmoid_milli, softmax_stack_into, spread_confidence_milli_slice,
};
use super::{
    ChoiceOptionScore, DecisionEngineConfig, DecisionFeatureRow, DecisionQuestion,
    DecisionQuestionKind, DecisionVerdict, IngestOp, QueryRoutingSignals, SlotArbitrationInput,
    StackVerdict, WhTarget, contains_pipe_icase,
};

fn normalized_eq(a: &str, b: &str) -> bool {
    let (mut it_a, mut it_b) = (a.split_whitespace(), b.split_whitespace());
    loop {
        match (it_a.next(), it_b.next()) {
            (None, None) => return true,
            (Some(wa), Some(wb)) if wa.eq_ignore_ascii_case(wb) => {}
            _ => return false,
        }
    }
}

fn has_negation_marker(s: &str) -> bool {
    contains_pipe_icase(
        s,
        "not |no |never |none|disabled|false|stopped|quit |不|没有",
    )
}

fn best_option_index_stack<const K: usize>(probs: &[u16; K], logits: &[i32; K]) -> usize {
    let mut best_idx = 0usize;
    let mut best_prob = probs.first().copied().unwrap_or(0);
    let mut best_logit = logits.first().copied().unwrap_or(i32::MIN);
    for (idx, (&p, &l)) in probs.iter().zip(logits.iter()).enumerate() {
        if p > best_prob || (p == best_prob && l > best_logit) {
            best_idx = idx;
            best_prob = p;
            best_logit = l;
        }
    }
    best_idx
}

fn stack_noul_verdict(logit_milli: i32) -> StackVerdict {
    let p_true = sigmoid_milli(logit_milli);
    let p_false = 1_000u16.saturating_sub(p_true);
    let probs = [p_false, p_true];
    StackVerdict {
        winning_index: u8::from(p_true >= 500),
        prob_milli: p_true,
        expected_score_milli: 0,
        spread_confidence_milli: spread_confidence_milli_slice(&probs, 2, false),
    }
}

fn stack_choice_verdict<const K: usize>(logits: &[i32; K]) -> StackVerdict {
    let probs = softmax_stack_into(logits);
    let best_idx = best_option_index_stack(&probs, logits);
    StackVerdict {
        winning_index: best_idx as u8,
        prob_milli: probs.get(best_idx).copied().unwrap_or(0),
        expected_score_milli: 0,
        spread_confidence_milli: spread_confidence_milli_slice(&probs, K, false),
    }
}

fn stack_score_verdict<const K: usize>(logits: &[i32; K]) -> StackVerdict {
    let probs = softmax_stack_into(logits);
    let best_idx = best_option_index_stack(&probs, logits);
    StackVerdict {
        winning_index: best_idx as u8,
        prob_milli: probs.get(best_idx).copied().unwrap_or(0),
        expected_score_milli: expected_rubric_milli(&probs),
        spread_confidence_milli: spread_confidence_milli_slice(&probs, K, true),
    }
}

fn first_signed_number(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let b = *bytes.get(idx)?;
        if b.is_ascii_digit() || (b == b'-' && bytes.get(idx + 1).is_some_and(u8::is_ascii_digit)) {
            let start = idx;
            idx += 1;
            while idx < bytes.len() && bytes.get(idx).is_some_and(u8::is_ascii_digit) {
                idx += 1;
            }
            if let Some(slice) = s.get(start..idx)
                && let Ok(v) = slice.parse::<i64>()
            {
                return Some(v);
            }
        } else {
            idx += 1;
        }
    }
    None
}

fn extract_iso_date(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for i in 0..=bytes.len() - 10 {
        let w = bytes.get(i..i + 10)?;
        let is_ymd = w
            .get(0..4)
            .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
            && w.get(4) == Some(&b'-')
            && w.get(5..7)
                .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
            && w.get(7) == Some(&b'-')
            && w.get(8..10)
                .is_some_and(|p| p.iter().all(u8::is_ascii_digit));
        if is_ymd {
            return s.get(i..i + 10);
        }
    }
    None
}

#[must_use]
pub fn slot_arbitration_input_from_case(case: &SlotCollisionCase) -> SlotArbitrationInput {
    let same_space_and_slot = !case.space_id.trim().is_empty()
        && !case.subject.trim().is_empty()
        && !case.slot.trim().is_empty();
    let numeric_delta_present = matches!((first_signed_number(&case.existing_value), first_signed_number(&case.candidate_value)), (Some(a), Some(b)) if a != b);
    let temporal_progressed = matches!((extract_iso_date(&case.existing_value), extract_iso_date(&case.candidate_value)), (Some(da), Some(db)) if db > da);
    SlotArbitrationInput {
        same_space_and_slot,
        existing_is_single: case.existing_cardinality == Cardinality::Single,
        candidate_is_single: case.candidate_cardinality == Cardinality::Single,
        candidate_confidence_milli: case.candidate_confidence_milli,
        values_identical_norm: normalized_eq(&case.existing_value, &case.candidate_value),
        polarity_flipped: has_negation_marker(&case.existing_value)
            != has_negation_marker(&case.candidate_value),
        numeric_delta_present,
        temporal_progressed,
    }
}

fn score_supersede_single_logit(input: &SlotArbitrationInput) -> i32 {
    if !input.existing_is_single || !input.candidate_is_single {
        return -2_600;
    }
    if input.candidate_confidence_milli < 800 {
        return -900 - i32::from(800u16.saturating_sub(input.candidate_confidence_milli)) * 3;
    }
    let mut logit = 1_400 + i32::from(input.candidate_confidence_milli.saturating_sub(800)) * 4;
    if input.same_space_and_slot {
        logit += 400;
    }
    if input.numeric_delta_present || input.temporal_progressed {
        logit += 350;
    }
    if input.polarity_flipped {
        logit += 200;
    }
    logit
}

fn score_ingest_op_logits(input: &SlotArbitrationInput) -> [i32; 5] {
    let (mut noop, mut add_set, mut supersede, mut contested, mut quarantine) =
        (-1_800, -600, -1_200, -1_400, -2_200);
    if input.candidate_confidence_milli < 400 {
        quarantine += 2_600;
    }
    if input.values_identical_norm && input.same_space_and_slot {
        noop += 3_800;
    } else if input.existing_is_single && input.candidate_is_single {
        if input.candidate_confidence_milli >= 800 {
            supersede += 3_000;
            if input.numeric_delta_present || input.temporal_progressed {
                supersede += 600;
            }
            if input.polarity_flipped && !input.temporal_progressed {
                contested += 1_100;
            }
        } else {
            contested += 1_900;
        }
    } else if !input.values_identical_norm {
        add_set += 2_400;
    }
    [noop, add_set, supersede, contested, quarantine]
}

fn choice_verdict_from_slice(key: &str, labels: &[&str], logits: &[i32]) -> DecisionVerdict {
    let scored: Vec<ChoiceOptionScore> = logits
        .iter()
        .zip(labels.iter())
        .enumerate()
        .map(|(i, (&raw_logit_milli, &label))| ChoiceOptionScore {
            option_index: i as u8,
            label: label.to_owned(),
            raw_logit_milli,
        })
        .collect();
    evaluate_choice_options(key, &scored).unwrap_or_else(|_| evaluate_noul_logit(key, 0))
}

#[must_use]
pub fn evaluate_ingest_op(input: &SlotArbitrationInput) -> (IngestOp, DecisionVerdict) {
    let labels = [
        IngestOp::Noop.as_str(),
        IngestOp::AddSet.as_str(),
        IngestOp::SupersedeSingle.as_str(),
        IngestOp::ContestedFork.as_str(),
        IngestOp::QuarantineE0.as_str(),
    ];
    let verdict = choice_verdict_from_slice("ingest_op", &labels, &score_ingest_op_logits(input));
    (IngestOp::from_index(verdict.winning_index), verdict)
}

#[must_use]
pub fn arbitrate_slot_collision(case: &SlotCollisionCase) -> SlotArbitrationOutcome {
    let input = slot_arbitration_input_from_case(case);
    let noul_verdict =
        evaluate_noul_logit("supersede_single", score_supersede_single_logit(&input));
    let single_update = input.existing_is_single
        && input.candidate_is_single
        && input.candidate_confidence_milli >= 800
        && noul_verdict.prob_milli >= 500;
    SlotArbitrationOutcome {
        resolved_cardinality: if single_update {
            Cardinality::Single
        } else {
            Cardinality::Set
        },
        supersede_existing: single_update,
        score_milli: Some(noul_verdict.prob_milli),
        source: ArbitrationSource::DecisionModel,
    }
}

fn query_intent_logits(signals: &QueryRoutingSignals) -> [i32; 7] {
    let mut logits = [600, -800, -800, -800, -800, -800, -800];
    if let Some(intent) = signals.planner_intent {
        let idx = match intent {
            QueryIntent::SingleFact => 0,
            QueryIntent::MultiSessionEnumeration => 1,
            QueryIntent::MultiHopRelational => 2,
            QueryIntent::TemporalReasoning => 3,
            QueryIntent::LongDocumentSummary => 4,
            QueryIntent::InContextClassification => 5,
            QueryIntent::AbstentionCheck => 6,
        };
        if let Some(slot) = logits.get_mut(idx) {
            *slot += 2_200;
        }
    }
    for (flag, idx, delta) in [
        (signals.has_multi_session_cue, 1usize, 900i32),
        (signals.has_relational_cue, 2, 900),
        (signals.has_temporal_cue, 3, 1_000),
        (signals.has_summary_cue, 4, 1_000),
        (signals.has_classification_cue, 5, 1_100),
        (signals.has_abstention_cue, 6, 1_200),
    ] {
        if flag && let Some(slot) = logits.get_mut(idx) {
            *slot += delta;
        }
    }
    logits
}

#[must_use]
pub fn score_query_intent(signals: &QueryRoutingSignals) -> DecisionVerdict {
    const LABELS: [&str; 7] = [
        "single_fact",
        "multi_session_enumeration",
        "multi_hop_relational",
        "temporal_reasoning",
        "long_document_summary",
        "in_context_classification",
        "abstention_check",
    ];
    choice_verdict_from_slice("query_intent", &LABELS, &query_intent_logits(signals))
}

fn inject_user_profile_logit(signals: &QueryRoutingSignals, ctx_has_profile_rows: bool) -> i32 {
    if signals.has_abstention_cue || signals.has_classification_cue || signals.has_summary_cue {
        return -3_200;
    }
    if signals.has_preference_cue || signals.has_open_advisory_cue {
        return if signals.has_profile_facts || ctx_has_profile_rows {
            3_400
        } else {
            2_800
        };
    }
    if signals.has_profile_facts && !signals.has_temporal_cue && !signals.has_multi_session_cue {
        return -1_200;
    }
    -3_000
}

#[must_use]
pub fn score_inject_user_profile(
    signals: &QueryRoutingSignals,
    ctx_has_profile_rows: bool,
) -> DecisionVerdict {
    evaluate_noul_logit(
        "inject_user_profile",
        inject_user_profile_logit(signals, ctx_has_profile_rows),
    )
}

fn wh_target_logits(signals: &QueryRoutingSignals) -> [i32; 9] {
    let mut logits = [-900i32; 9];
    if let Some(slot) = logits.get_mut(signals.wh_target as usize) {
        *slot = 2_400;
    }
    for (flag, idx, delta) in [
        (signals.has_temporal_cue, WhTarget::Time as usize, 900i32),
        (signals.has_multi_session_cue, WhTarget::Count as usize, 700),
        (signals.has_relational_cue, WhTarget::Person as usize, 500),
    ] {
        if flag && let Some(slot) = logits.get_mut(idx) {
            *slot += delta;
        }
    }
    logits
}

#[must_use]
pub fn score_wh_target(signals: &QueryRoutingSignals) -> DecisionVerdict {
    const LABELS: [&str; 9] = [
        "person",
        "place",
        "country",
        "time",
        "count",
        "organization",
        "object",
        "reason",
        "other",
    ];
    choice_verdict_from_slice("wh_target", &LABELS, &wh_target_logits(signals))
}

#[must_use]
pub fn score_wh_target_fast(signals: &QueryRoutingSignals) -> StackVerdict {
    stack_choice_verdict(&wh_target_logits(signals))
}

fn facet_coverage_milli(row: &DecisionFeatureRow) -> i32 {
    if row.query_facet_total == 0 {
        return 0;
    }
    ((i32::from(row.query_facet_hits) * 1_000) / i32::from(row.query_facet_total)).clamp(0, 1_000)
}

fn row_signal_strength_milli(row: &DecisionFeatureRow) -> i32 {
    let bm25_term = ((row.bm25f_q16 >> 10) as i32).min(2_400);
    let entity_term = i32::from(row.exact_entity_hits.min(6)) * 450;
    let facet_term = (facet_coverage_milli(row) * 2_200) / 1_000;
    let onto_sum = row
        .ontology_syn_hits
        .saturating_add(row.ontology_isa_hits)
        .saturating_add(row.coref_inherited_hits)
        .min(8);
    let onto_term = i32::from(onto_sum) * 320;
    let temp_term = (i32::from(row.temporal_overlap_milli.min(1_000)) * 900) / 1_000;
    let active_bonus = if row.is_active_latest_slot { 500 } else { 0 };
    let auth_bonus = (i32::from(row.authority_milli.min(2_000)) * 300) / 1_000;
    let stale_penalty = if row.is_superseded_span { 3_200 } else { 0 };
    let contested_penalty = if row.is_contested { 650 } else { 0 };
    let dist_penalty = i32::from(row.distractor_penalty_milli.min(3_000));
    let aspect_term = i32::from(row.aspect_match_milli.clamp(-1_500, 1_500));
    bm25_term
        + entity_term
        + facet_term
        + onto_term
        + temp_term
        + active_bonus
        + auth_bonus
        + aspect_term
        - stale_penalty
        - contested_penalty
        - dist_penalty
}

fn superseded_or_stale_logit(row: &DecisionFeatureRow) -> i32 {
    let mut logit = -2_200i32;
    if row.is_superseded_span {
        logit += 4_800;
    }
    if row.is_contested && !row.is_active_latest_slot {
        logit += 1_900;
    }
    if row.aspect_match_milli < -300 {
        logit += i32::from(-row.aspect_match_milli).min(1_500);
    }
    if row.is_active_latest_slot && !row.is_superseded_span {
        logit -= 1_000;
    }
    logit
}

fn tile_answers_query_logit(row: &DecisionFeatureRow) -> i32 {
    let bonus = if row.is_assistant_turn && row.query_facet_hits > 0 {
        650
    } else {
        0
    };
    row_signal_strength_milli(row) - 1_500 + bonus
}

fn completion_aspect_match_logit(row: &DecisionFeatureRow) -> i32 {
    let mut logit = i32::from(row.aspect_match_milli) * 2
        + (i32::from(row.temporal_overlap_milli.min(1_000)) * 900) / 1_000;
    if row.is_superseded_span {
        logit -= 2_400;
    }
    if row.is_active_latest_slot {
        logit += 450;
    }
    logit
}

fn rubric_5_logits_from_strength(strength: i32, row: &DecisionFeatureRow) -> [i32; 5] {
    if row.is_superseded_span {
        return [2_600, 900, -800, -2_400, -3_200];
    }
    let target_milli = (strength.clamp(0, 6_000) * 4_000) / 6_000;
    let sharpness = if row.exact_entity_hits > 0 && facet_coverage_milli(row) >= 700 {
        2_200
    } else if row.distractor_penalty_milli > 600 {
        1_100
    } else {
        1_600
    };
    let mut out = [0i32; 5];
    for (lvl, slot) in out.iter_mut().enumerate() {
        *slot = 2_000 - (((lvl as i32) * 1_000 - target_milli).abs() * sharpness) / 1_000;
    }
    out
}

#[must_use]
pub fn score_direct_evidence_match(row: &DecisionFeatureRow) -> DecisionVerdict {
    evaluate_noul_logit(
        "direct_evidence_match",
        row_signal_strength_milli(row) - 1_400,
    )
}

#[must_use]
pub fn score_is_superseded_or_stale(row: &DecisionFeatureRow) -> DecisionVerdict {
    evaluate_noul_logit("is_superseded_or_stale", superseded_or_stale_logit(row))
}

#[must_use]
pub fn score_is_superseded_or_stale_fast(row: &DecisionFeatureRow) -> StackVerdict {
    stack_noul_verdict(superseded_or_stale_logit(row))
}

#[must_use]
pub fn score_evidence_rubric_5(row: &DecisionFeatureRow) -> DecisionVerdict {
    let logits = rubric_5_logits_from_strength(row_signal_strength_milli(row), row);
    evaluate_score_logits("evidence_rubric_5", &logits)
        .unwrap_or_else(|_| evaluate_noul_logit("evidence_rubric_5", 0))
}

#[must_use]
pub fn score_evidence_rubric_5_fast(row: &DecisionFeatureRow) -> StackVerdict {
    let logits = rubric_5_logits_from_strength(row_signal_strength_milli(row), row);
    stack_score_verdict(&logits)
}

#[must_use]
pub fn score_act_salience_5(row: &DecisionFeatureRow) -> DecisionVerdict {
    let strength = row_signal_strength_milli(row) + if row.is_assistant_turn { 500 } else { 0 };
    let logits = rubric_5_logits_from_strength(strength, row);
    evaluate_score_logits("act_salience_5", &logits)
        .unwrap_or_else(|_| evaluate_noul_logit("act_salience_5", 0))
}

#[must_use]
pub fn score_tile_answers_query(row: &DecisionFeatureRow) -> DecisionVerdict {
    evaluate_noul_logit("tile_answers_query", tile_answers_query_logit(row))
}

#[must_use]
pub fn score_completion_aspect_match(row: &DecisionFeatureRow) -> DecisionVerdict {
    evaluate_noul_logit(
        "completion_aspect_match",
        completion_aspect_match_logit(row),
    )
}

#[must_use]
pub fn score_completion_aspect_match_fast(row: &DecisionFeatureRow) -> StackVerdict {
    stack_noul_verdict(completion_aspect_match_logit(row))
}

fn abstention_guard_logit(ctx: &DecisionContext) -> i32 {
    if !ctx.has_non_superseded_evidence || ctx.rows.is_empty() {
        return -2_800;
    }
    let is_abstention = ctx.query_signals.has_abstention_cue
        || ctx.query_signals.planner_intent == Some(QueryIntent::AbstentionCheck);
    if is_abstention {
        let best_active_cov = ctx
            .rows
            .iter()
            .filter(|r| !r.is_superseded_span)
            .map(facet_coverage_milli)
            .max()
            .unwrap_or(0);
        let has_unfaceted_entity = ctx
            .rows
            .iter()
            .any(|r| !r.is_superseded_span && r.query_facet_total == 0 && r.exact_entity_hits > 0);
        if (ctx.max_facet_coverage_milli < 750 || best_active_cov < 750) && !has_unfaceted_entity {
            return -2_000;
        }
    }
    let best_strength = ctx
        .rows
        .iter()
        .filter(|r| !r.is_superseded_span)
        .map(row_signal_strength_milli)
        .max()
        .unwrap_or(-2_000);
    let mut logit = best_strength - 1_250;
    if ctx.max_entity_hits > 0 && ctx.max_facet_coverage_milli >= 500 {
        logit += 750;
    }
    if ctx.max_ontology_hits > 0 && ctx.top_bm25f_q16 > 0 {
        logit += 450;
    }
    logit
}

#[must_use]
pub fn score_abstention_guard(ctx: &DecisionContext) -> DecisionVerdict {
    evaluate_noul_logit("abstention_guard", abstention_guard_logit(ctx))
}

pub fn score_ttl_exemplar_class(
    class_scores: &[ChoiceOptionScore],
) -> Result<DecisionVerdict, CoreError> {
    evaluate_choice_options("ttl_exemplar_class", class_scores)
}

pub(super) fn evaluate_context_question_logits(
    config: DecisionEngineConfig,
    ctx: &DecisionContext,
    question: &DecisionQuestion,
) -> Result<Vec<i32>, CoreError> {
    let key = question.question_key.as_str();
    match &question.kind {
        DecisionQuestionKind::Noul { .. } => {
            let logit = match key {
                "supersede_single" => match (config.enable_write_arbitration, &ctx.slot_input) {
                    (true, Some(slot_in)) => score_supersede_single_logit(slot_in),
                    _ => 0,
                },
                "inject_user_profile" if config.enable_intent_and_profile_gate => {
                    inject_user_profile_logit(&ctx.query_signals, ctx.has_user_profile_rows)
                }
                "direct_evidence_match" if config.enable_candidate_rubric_rerank => {
                    row_signal_strength_milli(require_row(ctx, question.target_item_id, key)?)
                        - 1_400
                }
                "is_superseded_or_stale" if config.enable_candidate_rubric_rerank => {
                    superseded_or_stale_logit(require_row(ctx, question.target_item_id, key)?)
                }
                "tile_answers_query" if config.enable_tile_rubric_scoring => {
                    tile_answers_query_logit(require_row(ctx, question.target_item_id, key)?)
                }
                "completion_aspect_match" if config.enable_candidate_rubric_rerank => {
                    completion_aspect_match_logit(require_row(ctx, question.target_item_id, key)?)
                }
                "abstention_guard" if config.enable_abstention_guard => abstention_guard_logit(ctx),
                "inject_user_profile"
                | "direct_evidence_match"
                | "is_superseded_or_stale"
                | "tile_answers_query"
                | "completion_aspect_match"
                | "abstention_guard" => 0,
                _ => {
                    return Err(CoreError::InvalidInput(format!(
                        "unknown noul question_key '{key}'"
                    )));
                }
            };
            Ok(vec![logit])
        }
        DecisionQuestionKind::Choice { options } => match key {
            "ingest_op" if options.len() == 5 => {
                match (config.enable_write_arbitration, &ctx.slot_input) {
                    (true, Some(slot_in)) => Ok(score_ingest_op_logits(slot_in).to_vec()),
                    _ => Ok(vec![0; 5]),
                }
            }
            "query_intent" if options.len() == 7 => Ok(if config.enable_intent_and_profile_gate {
                query_intent_logits(&ctx.query_signals).to_vec()
            } else {
                vec![0; 7]
            }),
            "wh_target" if options.len() == 9 => Ok(if config.enable_intent_and_profile_gate {
                wh_target_logits(&ctx.query_signals).to_vec()
            } else {
                vec![0; 9]
            }),
            _ => Err(CoreError::InvalidInput(format!(
                "choice '{key}' (len={}) requires explicit logits",
                options.len()
            ))),
        },
        DecisionQuestionKind::Score { levels } => match key {
            "evidence_rubric_5" if *levels == 5 => {
                if !config.enable_candidate_rubric_rerank {
                    return Ok(vec![0; 5]);
                }
                let row = require_row(ctx, question.target_item_id, key)?;
                Ok(rubric_5_logits_from_strength(row_signal_strength_milli(row), row).to_vec())
            }
            "act_salience_5" if *levels == 5 => {
                if !config.enable_tile_rubric_scoring {
                    return Ok(vec![0; 5]);
                }
                let row = require_row(ctx, question.target_item_id, key)?;
                let strength =
                    row_signal_strength_milli(row) + if row.is_assistant_turn { 500 } else { 0 };
                Ok(rubric_5_logits_from_strength(strength, row).to_vec())
            }
            _ => Err(CoreError::InvalidInput(format!(
                "score '{key}' (levels={levels}) requires explicit logits"
            ))),
        },
    }
}

fn require_row<'a>(
    ctx: &'a DecisionContext,
    target_item_id: Option<u32>,
    key: &str,
) -> Result<&'a DecisionFeatureRow, CoreError> {
    let item_id = target_item_id.ok_or_else(|| {
        CoreError::InvalidInput(format!("question '{key}' requires target_item_id"))
    })?;
    ctx.row_for(item_id).ok_or_else(|| {
        CoreError::InvalidInput(format!("question '{key}' target_item_id {item_id} missing"))
    })
}
