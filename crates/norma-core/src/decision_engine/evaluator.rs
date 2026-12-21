use crate::fxhash::FxHashMap;
use crate::types::CoreError;

use super::primitives::{
    DECISION2_MAX_BATCH_QUESTIONS, DECISION2_MAX_OPTIONS, DECISION2_MIN_OPTIONS,
    expected_rubric_milli, margin_milli, shannon_entropy_milli, sigmoid_milli, softmax_milli_into,
    spread_confidence_milli,
};
use super::rules::evaluate_context_question_logits;
use super::{
    ChoiceOptionScore, DecisionAnswer, DecisionBatchOutput, DecisionEngineConfig,
    DecisionFeatureRow, DecisionQuestion, DecisionQuestionKind, DecisionTrace, DecisionVerdict,
    QueryRoutingSignals, SlotArbitrationInput,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecisionContext {
    pub rows: Vec<DecisionFeatureRow>,
    pub row_index_by_id: FxHashMap<u32, usize>,
    pub query_signals: QueryRoutingSignals,
    pub slot_input: Option<SlotArbitrationInput>,
    pub top_bm25f_q16: u32,
    pub max_facet_coverage_milli: u16,
    pub max_entity_hits: u16,
    pub max_ontology_hits: u16,
    pub has_non_superseded_evidence: bool,
    pub has_contested_evidence: bool,
    pub has_user_profile_rows: bool,
}

impl DecisionContext {
    #[must_use]
    pub fn from_rows(rows: Vec<DecisionFeatureRow>) -> Self {
        let mut row_index_by_id = FxHashMap::default();
        row_index_by_id.reserve(rows.len());
        let mut top_bm25f_q16 = 0u32;
        let mut max_facet_coverage_milli = 0u16;
        let mut max_entity_hits = 0u16;
        let mut max_ontology_hits = 0u16;
        let mut has_non_superseded_evidence = false;
        let mut has_contested_evidence = false;
        let mut has_user_profile_rows = false;

        for (idx, row) in rows.iter().enumerate() {
            row_index_by_id.insert(row.item_id, idx);
            top_bm25f_q16 = top_bm25f_q16.max(row.bm25f_q16);
            max_entity_hits = max_entity_hits.max(row.exact_entity_hits);
            let onto = row
                .ontology_syn_hits
                .saturating_add(row.ontology_isa_hits)
                .saturating_add(row.coref_inherited_hits);
            max_ontology_hits = max_ontology_hits.max(onto);
            if row.query_facet_total > 0 {
                let cov = ((u32::from(row.query_facet_hits) * 1_000)
                    / u32::from(row.query_facet_total))
                .min(1_000) as u16;
                max_facet_coverage_milli = max_facet_coverage_milli.max(cov);
            }
            if !row.is_superseded_span
                && (row.bm25f_q16 > 0
                    || row.exact_entity_hits > 0
                    || row.query_facet_hits > 0
                    || onto > 0)
            {
                has_non_superseded_evidence = true;
            }
            if row.is_contested {
                has_contested_evidence = true;
            }
            if row.is_user_profile {
                has_user_profile_rows = true;
            }
        }

        Self {
            rows,
            row_index_by_id,
            query_signals: QueryRoutingSignals::default(),
            slot_input: None,
            top_bm25f_q16,
            max_facet_coverage_milli,
            max_entity_hits,
            max_ontology_hits,
            has_non_superseded_evidence,
            has_contested_evidence,
            has_user_profile_rows,
        }
    }

    #[must_use]
    pub fn with_query_signals(mut self, query_signals: QueryRoutingSignals) -> Self {
        self.query_signals = query_signals;
        self
    }

    #[must_use]
    pub fn with_slot_input(mut self, slot_input: SlotArbitrationInput) -> Self {
        self.slot_input = Some(slot_input);
        self
    }

    #[must_use]
    pub fn row_for(&self, item_id: u32) -> Option<&DecisionFeatureRow> {
        self.row_index_by_id
            .get(&item_id)
            .and_then(|&idx| self.rows.get(idx))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecisionEngine {
    config: DecisionEngineConfig,
}

impl DecisionEngine {
    #[must_use]
    pub const fn new(config: DecisionEngineConfig) -> Self {
        Self { config }
    }

    #[must_use]
    pub const fn config(&self) -> DecisionEngineConfig {
        self.config
    }

    pub fn evaluate_batch(
        &self,
        ctx: &DecisionContext,
        questions: &[DecisionQuestion],
    ) -> Result<DecisionBatchOutput, CoreError> {
        if questions.len() > DECISION2_MAX_BATCH_QUESTIONS {
            return Err(CoreError::InvalidInput(format!(
                "decision batch size {} exceeds max {DECISION2_MAX_BATCH_QUESTIONS}",
                questions.len()
            )));
        }
        let mut answers = Vec::with_capacity(questions.len());
        let mut probs_scratch = Vec::with_capacity(16);

        for question in questions {
            let answer = self.evaluate_single_question(ctx, question, &mut probs_scratch)?;
            answers.push(answer);
        }

        Ok(DecisionBatchOutput { answers })
    }

    fn evaluate_single_question(
        &self,
        ctx: &DecisionContext,
        question: &DecisionQuestion,
        probs_scratch: &mut Vec<u16>,
    ) -> Result<DecisionAnswer, CoreError> {
        let (kind_tag, option_count) = validate_question_kind(&question.kind)?;
        let raw_logits_milli = if !self.config.enabled {
            match &question.kind {
                DecisionQuestionKind::Noul { .. } => vec![0],
                DecisionQuestionKind::Choice { options } => vec![0; options.len()],
                DecisionQuestionKind::Score { levels } => vec![0; usize::from(*levels)],
            }
        } else if !question.explicit_logits_milli.is_empty() {
            validate_explicit_logits(&question.kind, &question.explicit_logits_milli)?;
            question.explicit_logits_milli.clone()
        } else {
            evaluate_context_question_logits(self.config, ctx, question)?
        };

        let verdict = match &question.kind {
            DecisionQuestionKind::Noul { .. } => {
                let logit = raw_logits_milli.first().copied().unwrap_or(0);
                evaluate_noul_logit(&question.question_key, logit)
            }
            DecisionQuestionKind::Choice { .. } => evaluate_choice_logits_into(
                &question.question_key,
                &raw_logits_milli,
                probs_scratch,
            )?,
            DecisionQuestionKind::Score { .. } => evaluate_score_logits_into(
                &question.question_key,
                &raw_logits_milli,
                probs_scratch,
            )?,
        };

        Ok(DecisionAnswer {
            question_key: question.question_key.clone(),
            verdict,
            trace: DecisionTrace {
                kind_tag,
                option_count,
                target_item_id: question.target_item_id,
                raw_logits_milli,
            },
        })
    }
}

fn validate_question_kind(kind: &DecisionQuestionKind) -> Result<(&'static str, u8), CoreError> {
    match kind {
        DecisionQuestionKind::Noul { .. } => Ok(("noul", 2)),
        DecisionQuestionKind::Choice { options } => {
            let len = options.len();
            if !(DECISION2_MIN_OPTIONS..=DECISION2_MAX_OPTIONS).contains(&len) {
                return Err(CoreError::InvalidInput(format!(
                    "choice option count {len} outside allowed {DECISION2_MIN_OPTIONS}..={DECISION2_MAX_OPTIONS}"
                )));
            }
            Ok(("choice", len as u8))
        }
        DecisionQuestionKind::Score { levels } => {
            let len = usize::from(*levels);
            if !(DECISION2_MIN_OPTIONS..=DECISION2_MAX_OPTIONS).contains(&len) {
                return Err(CoreError::InvalidInput(format!(
                    "score levels {len} outside allowed {DECISION2_MIN_OPTIONS}..={DECISION2_MAX_OPTIONS}"
                )));
            }
            Ok(("score", *levels))
        }
    }
}

fn validate_explicit_logits(kind: &DecisionQuestionKind, logits: &[i32]) -> Result<(), CoreError> {
    let expected = match kind {
        DecisionQuestionKind::Noul { .. } => 1,
        DecisionQuestionKind::Choice { options } => options.len(),
        DecisionQuestionKind::Score { levels } => usize::from(*levels),
    };
    if logits.len() != expected {
        return Err(CoreError::InvalidInput(format!(
            "explicit logit len {} does not match expected {expected}",
            logits.len()
        )));
    }
    Ok(())
}

#[must_use]
pub fn evaluate_noul_logit(question_key: &str, logit_milli: i32) -> DecisionVerdict {
    let p_true = sigmoid_milli(logit_milli);
    let p_false = 1_000u16.saturating_sub(p_true);
    let probs_milli = vec![p_false, p_true];
    let entropy_milli = shannon_entropy_milli(&probs_milli);
    let margin = p_true.abs_diff(p_false);
    let spread_confidence = spread_confidence_milli(&probs_milli, false);
    DecisionVerdict {
        question_key: question_key.to_owned(),
        winning_index: u8::from(p_true >= 500),
        prob_milli: p_true,
        probs_milli,
        expected_score_milli: 0,
        entropy_milli,
        spread_confidence_milli: spread_confidence,
        margin_milli: margin,
    }
}

pub fn evaluate_choice_options(
    question_key: &str,
    options: &[ChoiceOptionScore],
) -> Result<DecisionVerdict, CoreError> {
    let len = options.len();
    if !(DECISION2_MIN_OPTIONS..=DECISION2_MAX_OPTIONS).contains(&len) {
        return Err(CoreError::InvalidInput(format!(
            "choice option count {len} outside allowed {DECISION2_MIN_OPTIONS}..={DECISION2_MAX_OPTIONS}"
        )));
    }
    let logits: Vec<i32> = options.iter().map(|o| o.raw_logit_milli).collect();
    let mut probs = Vec::with_capacity(len);
    evaluate_choice_logits_into(question_key, &logits, &mut probs)
}

pub fn evaluate_score_logits(
    question_key: &str,
    logits_milli: &[i32],
) -> Result<DecisionVerdict, CoreError> {
    let mut probs = Vec::with_capacity(logits_milli.len());
    evaluate_score_logits_into(question_key, logits_milli, &mut probs)
}

fn best_option_index(probs: &[u16], logits: &[i32]) -> usize {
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

fn evaluate_choice_logits_into(
    question_key: &str,
    logits: &[i32],
    probs_scratch: &mut Vec<u16>,
) -> Result<DecisionVerdict, CoreError> {
    softmax_milli_into(logits, probs_scratch)?;
    let best_idx = best_option_index(probs_scratch, logits);
    let probs_milli = probs_scratch.clone();
    let prob_milli = probs_milli.get(best_idx).copied().unwrap_or(0);
    let entropy_milli = shannon_entropy_milli(&probs_milli);
    let margin = margin_milli(&probs_milli);
    let spread_confidence = spread_confidence_milli(&probs_milli, false);
    Ok(DecisionVerdict {
        question_key: question_key.to_owned(),
        winning_index: best_idx as u8,
        prob_milli,
        probs_milli,
        expected_score_milli: 0,
        entropy_milli,
        spread_confidence_milli: spread_confidence,
        margin_milli: margin,
    })
}

fn evaluate_score_logits_into(
    question_key: &str,
    logits: &[i32],
    probs_scratch: &mut Vec<u16>,
) -> Result<DecisionVerdict, CoreError> {
    softmax_milli_into(logits, probs_scratch)?;
    let best_idx = best_option_index(probs_scratch, logits);
    let probs_milli = probs_scratch.clone();
    let prob_milli = probs_milli.get(best_idx).copied().unwrap_or(0);
    let expected = expected_rubric_milli(&probs_milli);
    let entropy_milli = shannon_entropy_milli(&probs_milli);
    let margin = margin_milli(&probs_milli);
    let spread_confidence = spread_confidence_milli(&probs_milli, true);
    Ok(DecisionVerdict {
        question_key: question_key.to_owned(),
        winning_index: best_idx as u8,
        prob_milli,
        probs_milli,
        expected_score_milli: expected,
        entropy_milli,
        spread_confidence_milli: spread_confidence,
        margin_milli: margin,
    })
}
