pub mod evaluator;
pub mod primitives;
pub mod rules;

#[cfg(test)]
#[path = "decision_engine_test.rs"]
mod decision_engine_test;

use crate::query_planner::{QueryIntent, classify_query_intent};

pub use evaluator::{
    DecisionContext, DecisionEngine, evaluate_choice_options, evaluate_noul_logit,
    evaluate_score_logits,
};
pub use primitives::{
    DECISION2_MAX_BATCH_QUESTIONS, DECISION2_MAX_OPTIONS, DECISION2_MIN_OPTIONS, Q16_ONE, exp_q16,
    expected_rubric_milli, isqrt_u128, margin_milli, shannon_entropy_milli,
    shannon_entropy_milli_slice, sigmoid_milli, softmax_milli_into, softmax_stack_into,
    spread_confidence_milli, spread_confidence_milli_slice,
};
pub use rules::{
    arbitrate_slot_collision, evaluate_ingest_op, score_abstention_guard, score_act_salience_5,
    score_completion_aspect_match, score_completion_aspect_match_fast, score_direct_evidence_match,
    score_evidence_rubric_5, score_evidence_rubric_5_fast, score_inject_user_profile,
    score_is_superseded_or_stale, score_is_superseded_or_stale_fast, score_query_intent,
    score_tile_answers_query, score_ttl_exemplar_class, score_wh_target, score_wh_target_fast,
    slot_arbitration_input_from_case,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IngestOp {
    Noop = 0,
    AddSet = 1,
    SupersedeSingle = 2,
    ContestedFork = 3,
    QuarantineE0 = 4,
}

impl IngestOp {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Noop => "NOOP",
            Self::AddSet => "ADD_SET",
            Self::SupersedeSingle => "SUPERSEDE_SINGLE",
            Self::ContestedFork => "CONTESTED_FORK",
            Self::QuarantineE0 => "QUARANTINE_E0",
        }
    }

    #[must_use]
    pub const fn from_index(idx: u8) -> Self {
        match idx {
            0 => Self::Noop,
            1 => Self::AddSet,
            2 => Self::SupersedeSingle,
            3 => Self::ContestedFork,
            _ => Self::QuarantineE0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WhTarget {
    Person = 0,
    Place = 1,
    Country = 2,
    Time = 3,
    Count = 4,
    Organization = 5,
    Object = 6,
    Reason = 7,
    #[default]
    Other = 8,
}

impl WhTarget {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Place => "place",
            Self::Country => "country",
            Self::Time => "time",
            Self::Count => "count",
            Self::Organization => "organization",
            Self::Object => "object",
            Self::Reason => "reason",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecisionEngineConfig {
    pub enabled: bool,
    pub enable_write_arbitration: bool,
    pub enable_intent_and_profile_gate: bool,
    pub enable_candidate_rubric_rerank: bool,
    pub enable_abstention_guard: bool,
    pub enable_ttl_choice_calibration: bool,
    pub enable_tile_rubric_scoring: bool,
}

impl Default for DecisionEngineConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            enable_write_arbitration: true,
            enable_intent_and_profile_gate: true,
            enable_candidate_rubric_rerank: true,
            enable_abstention_guard: true,
            enable_ttl_choice_calibration: true,
            enable_tile_rubric_scoring: true,
        }
    }
}

impl DecisionEngineConfig {
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            enable_write_arbitration: false,
            enable_intent_and_profile_gate: false,
            enable_candidate_rubric_rerank: false,
            enable_abstention_guard: false,
            enable_ttl_choice_calibration: false,
            enable_tile_rubric_scoring: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackVerdict {
    pub winning_index: u8,
    pub prob_milli: u16,
    pub expected_score_milli: u32,
    pub spread_confidence_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionQuestionKind {
    Noul {
        positive_label: &'static str,
        negative_label: &'static str,
    },
    Choice {
        options: Vec<String>,
    },
    Score {
        levels: u8,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecisionFeatureRow {
    pub item_id: u32,
    pub bm25f_q16: u32,
    pub exact_entity_hits: u16,
    pub query_facet_hits: u16,
    pub query_facet_total: u16,
    pub ontology_syn_hits: u16,
    pub ontology_isa_hits: u16,
    pub coref_inherited_hits: u16,
    pub temporal_overlap_milli: u16,
    pub aspect_match_milli: i16,
    pub is_superseded_span: bool,
    pub is_active_latest_slot: bool,
    pub is_contested: bool,
    pub is_user_profile: bool,
    pub is_assistant_turn: bool,
    pub leg_mask: u8,
    pub authority_milli: u16,
    pub distractor_penalty_milli: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotArbitrationInput {
    pub same_space_and_slot: bool,
    pub existing_is_single: bool,
    pub candidate_is_single: bool,
    pub candidate_confidence_milli: u16,
    pub values_identical_norm: bool,
    pub polarity_flipped: bool,
    pub numeric_delta_present: bool,
    pub temporal_progressed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceOptionScore {
    pub option_index: u8,
    pub label: String,
    pub raw_logit_milli: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionVerdict {
    pub question_key: String,
    pub winning_index: u8,
    pub prob_milli: u16,
    pub probs_milli: Vec<u16>,
    pub expected_score_milli: u32,
    pub entropy_milli: u16,
    pub spread_confidence_milli: u16,
    pub margin_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionQuestion {
    pub question_key: String,
    pub kind: DecisionQuestionKind,
    pub target_item_id: Option<u32>,
    pub explicit_logits_milli: Vec<i32>,
}

impl DecisionQuestion {
    #[must_use]
    pub fn noul(
        question_key: impl Into<String>,
        positive_label: &'static str,
        negative_label: &'static str,
        target_item_id: Option<u32>,
    ) -> Self {
        Self {
            question_key: question_key.into(),
            kind: DecisionQuestionKind::Noul {
                positive_label,
                negative_label,
            },
            target_item_id,
            explicit_logits_milli: Vec::new(),
        }
    }

    #[must_use]
    pub fn noul_with_logit(
        question_key: impl Into<String>,
        positive_label: &'static str,
        negative_label: &'static str,
        logit_milli: i32,
    ) -> Self {
        Self {
            question_key: question_key.into(),
            kind: DecisionQuestionKind::Noul {
                positive_label,
                negative_label,
            },
            target_item_id: None,
            explicit_logits_milli: vec![logit_milli],
        }
    }

    #[must_use]
    pub fn choice(
        question_key: impl Into<String>,
        options: Vec<String>,
        target_item_id: Option<u32>,
    ) -> Self {
        Self {
            question_key: question_key.into(),
            kind: DecisionQuestionKind::Choice { options },
            target_item_id,
            explicit_logits_milli: Vec::new(),
        }
    }

    #[must_use]
    pub fn choice_scored(
        question_key: impl Into<String>,
        scored_options: &[ChoiceOptionScore],
    ) -> Self {
        let mut options = Vec::with_capacity(scored_options.len());
        let mut logits = Vec::with_capacity(scored_options.len());
        for opt in scored_options {
            options.push(opt.label.clone());
            logits.push(opt.raw_logit_milli);
        }
        Self {
            question_key: question_key.into(),
            kind: DecisionQuestionKind::Choice { options },
            target_item_id: None,
            explicit_logits_milli: logits,
        }
    }

    #[must_use]
    pub fn score(question_key: impl Into<String>, levels: u8, target_item_id: Option<u32>) -> Self {
        Self {
            question_key: question_key.into(),
            kind: DecisionQuestionKind::Score { levels },
            target_item_id,
            explicit_logits_milli: Vec::new(),
        }
    }

    #[must_use]
    pub fn score_with_logits(
        question_key: impl Into<String>,
        levels: u8,
        logits_milli: Vec<i32>,
    ) -> Self {
        Self {
            question_key: question_key.into(),
            kind: DecisionQuestionKind::Score { levels },
            target_item_id: None,
            explicit_logits_milli: logits_milli,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionTrace {
    pub kind_tag: &'static str,
    pub option_count: u8,
    pub target_item_id: Option<u32>,
    pub raw_logits_milli: Vec<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionAnswer {
    pub question_key: String,
    pub verdict: DecisionVerdict,
    pub trace: DecisionTrace,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecisionBatchOutput {
    pub answers: Vec<DecisionAnswer>,
}

impl DecisionBatchOutput {
    #[must_use]
    pub fn get(&self, question_key: &str) -> Option<&DecisionVerdict> {
        self.answers
            .iter()
            .find(|a| a.question_key == question_key)
            .map(|a| &a.verdict)
    }

    #[must_use]
    pub fn get_for_item(&self, question_key: &str, item_id: u32) -> Option<&DecisionVerdict> {
        self.answers
            .iter()
            .find(|a| a.question_key == question_key && a.trace.target_item_id == Some(item_id))
            .map(|a| &a.verdict)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryRoutingSignals {
    pub planner_intent: Option<QueryIntent>,
    pub has_preference_cue: bool,
    pub has_abstention_cue: bool,
    pub has_temporal_cue: bool,
    pub has_multi_session_cue: bool,
    pub has_relational_cue: bool,
    pub has_summary_cue: bool,
    pub has_classification_cue: bool,
    pub has_profile_facts: bool,
    pub wh_target: WhTarget,
    pub query_leg_count: u8,
}

impl QueryRoutingSignals {
    #[must_use]
    pub fn from_query(query: &str, has_profile_facts: bool) -> Self {
        Self::from_query_icase(query, has_profile_facts)
    }

    #[must_use]
    pub fn from_query_icase(query: &str, has_profile_facts: bool) -> Self {
        let intent = classify_query_intent(query);
        let has_abstention_cue = intent == QueryIntent::AbstentionCheck
            || contains_pipe_icase(
                query,
                "did i ever mention|is there any mention|have i mentioned|if not mentioned|有没有提到|是否提到",
            );
        let has_first_person = contains_pipe_padded_icase(
            query,
            " i | my | me | mine | i'm | i've | i'd | for me| suit me|适合我|我喜欢|我偏好|我的",
        );
        let has_direct_rec = contains_pipe_icase(
            query,
            "recommend|recommendation|recommendations|suggest|what should i|which should i|help me choose|推荐|建议",
        );
        let has_pref_topic =
            contains_pipe_icase(query, "prefer|preference|favorite|favourite|allerg");
        let has_third_person_aux = contains_pipe_padded_icase(query, " does | his | her | their ")
            || has_third_person_for_target(query);
        let has_preference_cue = (has_first_person && has_pref_topic)
            || (has_direct_rec && (!has_third_person_aux || has_first_person));
        let has_temporal_cue = intent == QueryIntent::TemporalReasoning
            || contains_pipe_icase(
                query,
                "when |how many days|how many weeks|how many months|timeline|before |after |between |何时|几天|时间线",
            );
        let has_multi_session_cue = intent == QueryIntent::MultiSessionEnumeration
            || contains_pipe_icase(
                query,
                "how many|list all|all the |in total|altogether|一共|总共|列出所有",
            );
        let has_relational_cue = intent == QueryIntent::MultiHopRelational
            || contains_pipe_icase(
                query,
                "who is |whose |friend of|colleague|sister|brother|owner of|谁是",
            );
        Self {
            planner_intent: Some(intent),
            has_preference_cue,
            has_abstention_cue,
            has_temporal_cue,
            has_multi_session_cue,
            has_relational_cue,
            has_summary_cue: intent == QueryIntent::LongDocumentSummary,
            has_classification_cue: intent == QueryIntent::InContextClassification,
            has_profile_facts,
            wh_target: detect_wh_target_icase(query),
            query_leg_count: 1,
        }
    }
}

fn has_third_person_for_target(query: &str) -> bool {
    let bytes = query.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let boundary_ok = i == 0 || bytes.get(i - 1).is_some_and(|b| !b.is_ascii_alphanumeric());
        let is_for = bytes
            .get(i..i + 3)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"for"))
            && bytes.get(i + 3).is_some_and(u8::is_ascii_whitespace);
        if boundary_ok && is_for {
            let mut ws = i + 4;
            while bytes.get(ws).is_some_and(u8::is_ascii_whitespace) {
                ws += 1;
            }
            let mut we = ws;
            while bytes.get(we).is_some_and(u8::is_ascii_alphanumeric) {
                we += 1;
            }
            if let Some(word) = query.get(ws..we)
                && !word.is_empty()
            {
                let third_pron = word.eq_ignore_ascii_case("him")
                    || word.eq_ignore_ascii_case("her")
                    || word.eq_ignore_ascii_case("them");
                if third_pron {
                    return true;
                }
                let starts_upper = word.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
                let generic_non_person = word.eq_ignore_ascii_case("i")
                    || word.eq_ignore_ascii_case("the")
                    || word.eq_ignore_ascii_case("a")
                    || word.eq_ignore_ascii_case("an")
                    || word.eq_ignore_ascii_case("my")
                    || word.eq_ignore_ascii_case("me")
                    || word.eq_ignore_ascii_case("our")
                    || word.eq_ignore_ascii_case("us")
                    || word.eq_ignore_ascii_case("your");
                if starts_upper && !generic_non_person {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn contains_ascii_icase(raw: &str, pat: &str) -> bool {
    let raw_b = raw.as_bytes();
    let pat_b = pat.as_bytes();
    if pat_b.is_empty() {
        return true;
    }
    raw_b.len() >= pat_b.len()
        && raw_b
            .windows(pat_b.len())
            .any(|w| w.eq_ignore_ascii_case(pat_b))
}

fn contains_ascii_padded_icase(raw: &str, pat: &str) -> bool {
    let raw_b = raw.as_bytes();
    let pat_b = pat.as_bytes();
    let plen = pat_b.len();
    if plen == 0 {
        return true;
    }
    let vlen = raw_b.len().saturating_add(2);
    if plen > vlen {
        return false;
    }
    for start in 0..=(vlen - plen) {
        let mut matched = true;
        for (idx, &pb) in pat_b.iter().enumerate() {
            let vpos = start + idx;
            let rb = if vpos == 0 || vpos == raw_b.len() + 1 {
                b' '
            } else {
                raw_b.get(vpos - 1).copied().unwrap_or(0)
            };
            if !rb.eq_ignore_ascii_case(&pb) {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

pub(crate) fn contains_pipe_icase(raw: &str, pipe_list: &str) -> bool {
    pipe_list.split('|').any(|t| {
        !t.is_empty()
            && if t.is_ascii() {
                contains_ascii_icase(raw, t)
            } else {
                raw.contains(t)
            }
    })
}

fn contains_pipe_padded_icase(raw: &str, pipe_list: &str) -> bool {
    pipe_list.split('|').any(|t| {
        !t.is_empty()
            && if t.is_ascii() {
                contains_ascii_padded_icase(raw, t)
            } else {
                raw.contains(t)
            }
    })
}

fn detect_wh_target_icase(raw: &str) -> WhTarget {
    const WH_RULES: [(WhTarget, &str); 8] = [
        (
            WhTarget::Country,
            "which country|what country|what nation|which nation|哪国|哪个国家",
        ),
        (
            WhTarget::Person,
            "who |whose |whom |which person|what person|谁|哪位",
        ),
        (
            WhTarget::Time,
            "when |what date|what year|what month|what day|how long ago|什么时候|何时|哪天|哪年",
        ),
        (
            WhTarget::Count,
            "how many|how much|total number|多少|几个|几次",
        ),
        (
            WhTarget::Place,
            "where |which city|what city|what place|which state|哪里|在哪|哪个城市",
        ),
        (
            WhTarget::Organization,
            "which company|what company|which organization|what school|which university|哪家公司|哪个机构",
        ),
        (WhTarget::Reason, "why |for what reason|为什么|为何"),
        (WhTarget::Object, "what |which |什么"),
    ];
    for (target, pats) in WH_RULES {
        if contains_pipe_icase(raw, pats) {
            return target;
        }
    }
    WhTarget::Other
}
