use std::collections::BTreeMap;

use crate::json::{JsonValue, parse_json};
use crate::redact::Redactor;
use crate::types::CoreError;

pub const SYSTEMONE_MAX_BATCH_QUESTIONS: usize = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemOneQuestionKind {
    Noul {
        instructions: String,
        true_criteria: String,
        false_criteria: String,
    },
    Choice {
        instructions: String,
        options: Vec<String>,
    },
    Score {
        instructions: String,
        min: i32,
        max: i32,
        criteria: BTreeMap<String, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemOneQuestionSpec {
    pub id: String,
    pub kind: SystemOneQuestionKind,
}

impl SystemOneQuestionSpec {
    #[must_use]
    pub fn noul(
        id: impl Into<String>,
        instructions: impl Into<String>,
        true_criteria: impl Into<String>,
        false_criteria: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: SystemOneQuestionKind::Noul {
                instructions: instructions.into(),
                true_criteria: true_criteria.into(),
                false_criteria: false_criteria.into(),
            },
        }
    }

    #[must_use]
    pub fn choice(
        id: impl Into<String>,
        instructions: impl Into<String>,
        options: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: SystemOneQuestionKind::Choice {
                instructions: instructions.into(),
                options,
            },
        }
    }

    #[must_use]
    pub fn score(
        id: impl Into<String>,
        instructions: impl Into<String>,
        min: i32,
        max: i32,
        criteria: BTreeMap<String, String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: SystemOneQuestionKind::Score {
                instructions: instructions.into(),
                min,
                max,
                criteria,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemOneAnswer {
    Noul {
        probability_milli: u16,
    },
    Choice {
        choice: String,
        confidence_milli: u16,
        probabilities_milli: BTreeMap<String, u16>,
    },
    Score {
        score_milli: u16,
        raw_score_milli: i64,
        confidence_milli: u16,
    },
}

impl SystemOneAnswer {
    #[must_use]
    pub const fn noul_milli(&self) -> Option<u16> {
        match self {
            Self::Noul { probability_milli } => Some(*probability_milli),
            _ => None,
        }
    }

    #[must_use]
    pub fn normalized_score_milli(&self, min: i32, max: i32) -> Option<u16> {
        let Self::Score {
            raw_score_milli, ..
        } = self
        else {
            return None;
        };
        Some(normalize_raw_score_milli(*raw_score_milli, min, max))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemOneBatchResponse {
    pub model: String,
    pub answers: BTreeMap<String, SystemOneAnswer>,
}

fn redact_owned(input: &str) -> String {
    Redactor::global().redact_cow(input).into_owned()
}

pub fn build_systemone_batch_payload(
    model: &str,
    state: &str,
    questions: &[SystemOneQuestionSpec],
) -> Result<JsonValue, CoreError> {
    let model_trimmed = model.trim();
    if model_trimmed.is_empty() {
        return Err(CoreError::InvalidInput(
            "systemone model must not be empty".into(),
        ));
    }
    if questions.is_empty() {
        return Err(CoreError::InvalidInput(
            "systemone batch must contain at least one question".into(),
        ));
    }
    if questions.len() > SYSTEMONE_MAX_BATCH_QUESTIONS {
        return Err(CoreError::InvalidInput(format!(
            "systemone batch exceeds maximum of {SYSTEMONE_MAX_BATCH_QUESTIONS} questions"
        )));
    }
    let mut q_map = BTreeMap::new();
    for spec in questions {
        let q_id = spec.id.trim();
        if q_id.is_empty() {
            return Err(CoreError::InvalidInput(
                "systemone question id must not be empty".into(),
            ));
        }
        if q_map.contains_key(q_id) {
            return Err(CoreError::InvalidInput(format!(
                "duplicate systemone question id '{q_id}'"
            )));
        }
        let mut q_obj = BTreeMap::new();
        match &spec.kind {
            SystemOneQuestionKind::Noul {
                instructions,
                true_criteria,
                false_criteria,
            } => {
                q_obj.insert("type".into(), JsonValue::from("noul"));
                q_obj.insert(
                    "instructions".into(),
                    JsonValue::from(redact_owned(instructions)),
                );
                let mut crit = BTreeMap::new();
                crit.insert("true".into(), JsonValue::from(redact_owned(true_criteria)));
                crit.insert(
                    "false".into(),
                    JsonValue::from(redact_owned(false_criteria)),
                );
                q_obj.insert("criteria".into(), JsonValue::Object(crit));
            }
            SystemOneQuestionKind::Choice {
                instructions,
                options,
            } => {
                if options.len() < 2 {
                    return Err(CoreError::InvalidInput(format!(
                        "choice question '{q_id}' requires at least 2 options"
                    )));
                }
                q_obj.insert("type".into(), JsonValue::from("choice"));
                q_obj.insert(
                    "instructions".into(),
                    JsonValue::from(redact_owned(instructions)),
                );
                let mut crit = BTreeMap::new();
                for opt in options {
                    let clean_opt = redact_owned(opt);
                    let desc = format!(
                        "Select '{clean_opt}' when the state best matches option '{clean_opt}'."
                    );
                    crit.insert(clean_opt, JsonValue::from(desc));
                }
                q_obj.insert("criteria".into(), JsonValue::Object(crit));
            }
            SystemOneQuestionKind::Score {
                instructions,
                min,
                max,
                criteria,
            } => {
                if min >= max {
                    return Err(CoreError::InvalidInput(format!(
                        "score question '{q_id}' requires min < max"
                    )));
                }
                q_obj.insert("type".into(), JsonValue::from("score"));
                q_obj.insert(
                    "instructions".into(),
                    JsonValue::from(redact_owned(instructions)),
                );
                let span = usize::try_from(max.saturating_sub(*min).saturating_add(1))
                    .unwrap_or(5)
                    .clamp(2, 16);
                let mut ordered_levels = Vec::with_capacity(span);
                for step in 0..span {
                    let level_num = min.saturating_add(i32::try_from(step).unwrap_or(0));
                    let key_1 = level_num.to_string();
                    let key_0 = step.to_string();
                    let desc = criteria
                        .get(&key_1)
                        .or_else(|| criteria.get(&key_0))
                        .cloned()
                        .unwrap_or_else(|| {
                            format!(
                                "Rubric level {} out of {span} ordered relevance levels.",
                                step + 1
                            )
                        });
                    ordered_levels.push(JsonValue::from(redact_owned(&desc)));
                }
                q_obj.insert("criteria".into(), JsonValue::Array(ordered_levels));
            }
        }
        q_map.insert(redact_owned(q_id), JsonValue::Object(q_obj));
    }
    let mut root = BTreeMap::new();
    root.insert("model".into(), JsonValue::from(redact_owned(model_trimmed)));
    root.insert("state".into(), JsonValue::from(redact_owned(state)));
    root.insert("questions".into(), JsonValue::Object(q_map));
    Ok(JsonValue::Object(root))
}

fn probability_value_to_milli(val: &JsonValue) -> Option<u16> {
    if let Some(b) = val.as_bool() {
        return Some(if b { 1_000 } else { 0 });
    }
    let f = val.as_f64()?;
    if !f.is_finite() {
        return None;
    }
    let scaled = if f <= 1.0 {
        (f.clamp(0.0, 1.0) * 1_000.0).round()
    } else {
        f.clamp(0.0, 1_000.0).round()
    };
    Some(scaled as u16)
}

fn normalize_raw_score_milli(raw_score_milli: i64, min: i32, max: i32) -> u16 {
    if max <= min {
        return 0;
    }
    let min_milli = i64::from(min).saturating_mul(1_000);
    let max_milli = i64::from(max).saturating_mul(1_000);
    let span = max_milli.saturating_sub(min_milli);
    if span <= 0 {
        return 0;
    }
    let clamped = raw_score_milli.clamp(min_milli, max_milli);
    let num = clamped
        .saturating_sub(min_milli)
        .saturating_mul(1_000)
        .saturating_add(span / 2);
    u16::try_from((num / span).clamp(0, 1_000)).unwrap_or(1_000)
}

fn parse_single_answer(
    obj: &BTreeMap<String, JsonValue>,
    score_bounds: Option<(i32, i32)>,
) -> Option<SystemOneAnswer> {
    let explicit_type = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .map(str::to_ascii_lowercase);
    let inferred = match explicit_type.as_deref() {
        Some("noul") => "noul",
        Some("choice") => "choice",
        Some("score") => "score",
        _ => {
            if obj.contains_key("noul") || obj.contains_key("probability") {
                "noul"
            } else if obj.contains_key("choice") || obj.contains_key("winner") {
                "choice"
            } else if obj.contains_key("score") || obj.contains_key("expected_score") {
                "score"
            } else {
                "noul"
            }
        }
    };
    match inferred {
        "noul" => {
            let raw = obj
                .get("noul")
                .or_else(|| obj.get("probability"))
                .or_else(|| obj.get("value"))?;
            let probability_milli = probability_value_to_milli(raw)?;
            Some(SystemOneAnswer::Noul { probability_milli })
        }
        "choice" => {
            let choice = obj
                .get("choice")
                .or_else(|| obj.get("winner"))
                .and_then(JsonValue::as_str)
                .map(redact_owned)?;
            let mut probabilities_milli = BTreeMap::new();
            if let Some(prob_map) = obj
                .get("probabilities")
                .or_else(|| obj.get("probs"))
                .or_else(|| obj.get("scores"))
                .and_then(JsonValue::as_object)
            {
                for (k, v) in prob_map {
                    if let Some(m) = probability_value_to_milli(v) {
                        probabilities_milli.insert(redact_owned(k), m);
                    }
                }
            }
            let confidence_milli = obj
                .get("confidence")
                .and_then(probability_value_to_milli)
                .or_else(|| probabilities_milli.get(&choice).copied())
                .unwrap_or(1_000);
            Some(SystemOneAnswer::Choice {
                choice,
                confidence_milli,
                probabilities_milli,
            })
        }
        "score" => {
            let raw_val = obj
                .get("score")
                .or_else(|| obj.get("expected_score"))
                .or_else(|| obj.get("value"))?
                .as_f64()?;
            if !raw_val.is_finite() {
                return None;
            }
            let raw_score_milli = (raw_val * 1_000.0).round() as i64;
            let legend_bounds = obj
                .get("legend")
                .and_then(JsonValue::as_object)
                .and_then(|leg| {
                    (leg.len() >= 2).then(|| {
                        let top = i32::try_from(leg.len().saturating_sub(1)).unwrap_or(4);
                        (0, top)
                    })
                });
            let bounds = legend_bounds.or(score_bounds).or_else(|| {
                let min_v = obj.get("min").and_then(JsonValue::as_i64)?;
                let max_v = obj.get("max").and_then(JsonValue::as_i64)?;
                Some((i32::try_from(min_v).ok()?, i32::try_from(max_v).ok()?))
            });
            let score_milli = match bounds {
                Some((min_v, max_v)) => normalize_raw_score_milli(raw_score_milli, min_v, max_v),
                None if (0.0..=1.0).contains(&raw_val) => (raw_val * 1_000.0).round() as u16,
                None => normalize_raw_score_milli(raw_score_milli, 1, 5),
            };
            let confidence_milli = obj
                .get("confidence")
                .and_then(probability_value_to_milli)
                .unwrap_or(1_000);
            Some(SystemOneAnswer::Score {
                score_milli,
                raw_score_milli,
                confidence_milli,
            })
        }
        _ => None,
    }
}

pub fn parse_systemone_batch_response(raw_json: &str) -> Result<SystemOneBatchResponse, CoreError> {
    parse_systemone_batch_response_for_specs(raw_json, &[])
}

pub fn parse_systemone_batch_response_for_specs(
    raw_json: &str,
    specs: &[SystemOneQuestionSpec],
) -> Result<SystemOneBatchResponse, CoreError> {
    let parsed = parse_json(raw_json.trim())
        .map_err(|e| CoreError::InvalidInput(format!("invalid systemone JSON response: {e}")))?;
    let root = parsed
        .as_object()
        .ok_or_else(|| CoreError::InvalidInput("systemone response root must be object".into()))?;
    let model = root
        .get("model")
        .and_then(JsonValue::as_str)
        .map(redact_owned)
        .unwrap_or_default();
    let answers_obj = root
        .get("answers")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| {
            CoreError::InvalidInput("systemone response missing 'answers' object".into())
        })?;

    let mut score_bounds_by_id: BTreeMap<&str, (i32, i32)> = BTreeMap::new();
    for spec in specs {
        if let SystemOneQuestionKind::Score { min, max, .. } = spec.kind {
            score_bounds_by_id.insert(spec.id.as_str(), (min, max));
        }
    }

    let mut answers = BTreeMap::new();
    for (q_id, raw_ans) in answers_obj {
        let Some(ans_obj) = raw_ans.as_object() else {
            continue;
        };
        let bounds = score_bounds_by_id.get(q_id.as_str()).copied();
        if let Some(parsed_ans) = parse_single_answer(ans_obj, bounds) {
            answers.insert(redact_owned(q_id), parsed_ans);
        }
    }
    Ok(SystemOneBatchResponse { model, answers })
}
