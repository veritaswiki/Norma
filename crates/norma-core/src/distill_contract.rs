use std::collections::BTreeMap;

use crate::budget::estimate_tokens;
use crate::hex::encode as hex_encode;
use crate::json::{JsonValue, parse_json, to_json_string};
use crate::redact::Redactor;
use crate::types::{
    AtomKind, AtomValue, BlobKind, Cardinality, CoreError, ScopeKey, has_visible_text,
    truncate_utf8_chars,
};

#[path = "distill_noise.rs"]
mod noise;

pub use noise::{
    DistillSignalKind, NoiseGateDecision, detect_distill_signals, evaluate_noise_gate,
    is_diagnostic_log_dump, is_low_signal_chatter, is_system_injected_context,
    normalize_value_iso_dates, resolve_relative_date_bilingual, unix_ms_to_iso_date,
};

pub const DISTILL_ACTOR_HARNESS: &str = "norma-distill";
pub const DEFAULT_DECISION_MODEL: &str = "gemini-decision/gemini-decision-1";
pub const DECISION_QUESTION_KEY_SUPERSEDE: &str = "supersede_single";
pub const DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI: u16 = 650;
pub const MAX_DISTILL_SUBJECT_CHARS: usize = 96;
pub const MAX_DISTILL_SLOT_CHARS: usize = 96;
pub const MAX_DISTILL_VALUE_CHARS: usize = 512;
pub const MAX_CONSOLIDATOR_ATOM_TOKENS: u32 = 120;
pub const MAX_CONSOLIDATOR_ATOM_VALUE_TOKENS: u32 = 84;

pub const DISTILL_SYSTEM_PROMPT_V2: &str = concat!(
    "You are Norma's deterministic write-time knowledge consolidator (zero-vector, zero-read-LLM).\n",
    "Compile the input batch into atomic, redacted, <=120-token state atoms.\n",
    "Rules:\n",
    "1. Resolve pronouns and coreferences (I/my/he/she/they/it) to explicit entity subjects.\n",
    "2. Resolve every relative date against anchor_iso_date into explicit YYYY-MM-DD ISO dates.\n",
    "3. Normalize slots to canonical snake_case (residence, occupation, budget, status, phone, email, preference_<facet>, active_config).\n",
    "4. Mark numeric or state updates on mutable slots as cardinality='single' to trigger Supersession.\n",
    "5. Route explicit and implicit user preferences to subject='user:profile' (or 'user:<name>') and slot='preference_<facet>'.\n",
    "6. Preserve source_event_seq and source_blob_id verbatim; omit secrets, logs, and filler.\n",
    "7. Output strict JSON only: {\"atoms\":[{\"subject\":\"string\",\"slot\":\"string\",\"cardinality\":\"single|set\",\"value\":\"string\",\"confidence\":0.0,\"source_event_seq\":0,\"source_blob_id\":\"optional\"}]}.\n"
);

pub const DISTILL_SYSTEM_PROMPT_V1: &str = concat!(
    "You are Norma's deterministic write-time knowledge compiler.\n",
    "Extract concise, high-signal structured state atoms from the provided input batch.\n",
    "Rules:\n",
    "1. Preserve lossless provenance: copy each item's source_event_seq and source_blob_id verbatim.\n",
    "2. Resolve every relative date expression against the item's anchor_iso_date into an explicit YYYY-MM-DD ISO date inside value.\n",
    "3. Choose cardinality='single' ONLY for mutable single-valued state slots (current preference, active config, latest location/role); choose cardinality='set' for coexisting facts, events, or multi-valued items.\n",
    "4. Skip transient logs, greetings, and filler; return an empty atoms array when nothing durable is present.\n",
    "5. Output strict JSON only with schema: {\"atoms\":[{\"subject\":\"string\",\"slot\":\"string\",\"cardinality\":\"single|set\",\"value\":\"string\",\"confidence\":0.0,\"source_event_seq\":0,\"source_blob_id\":\"optional\"}]}.\n"
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistillCandidateInput {
    pub event_seq: u64,
    pub space_id: String,
    pub scope: ScopeKey,
    pub blob_id: Option<String>,
    pub blob_kind: Option<BlobKind>,
    pub source_atom_id: Option<String>,
    pub actor_harness: String,
    pub session_id: String,
    pub anchor_iso_date: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistilledAtomDraft {
    pub subject: String,
    pub slot: String,
    pub cardinality: Cardinality,
    pub value: String,
    pub confidence_milli: u16,
    pub source_event_seq: Option<u64>,
    pub source_blob_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotCollisionCase {
    pub space_id: String,
    pub subject: String,
    pub slot: String,
    pub existing_atom_id: String,
    pub existing_value: String,
    pub existing_cardinality: Cardinality,
    pub candidate_value: String,
    pub candidate_cardinality: Cardinality,
    pub candidate_confidence_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArbitrationSource {
    DecisionModel,
    DeterministicFallback { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotArbitrationOutcome {
    pub resolved_cardinality: Cardinality,
    pub supersede_existing: bool,
    pub score_milli: Option<u16>,
    pub source: ArbitrationSource,
}

#[must_use]
pub const fn frozen_distill_system_prompt() -> &'static str {
    DISTILL_SYSTEM_PROMPT_V1
}

#[must_use]
pub fn frozen_distill_prefix_blake3() -> String {
    hex_encode(blake3::hash(DISTILL_SYSTEM_PROMPT_V1.as_bytes()).as_bytes())
}

pub fn validate_distill_model(model: &str) -> Result<(), CoreError> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidInput(
            "distill model must not be empty".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("gemini-4-carbon") || lower == "carbon" || lower.ends_with("/carbon") {
        return Err(CoreError::InvalidInput(format!(
            "forbidden distill model '{trimmed}'"
        )));
    }
    Ok(())
}

#[must_use]
pub fn build_openai_distill_payload(
    model: &str,
    batch: &[DistillCandidateInput],
    max_tokens: u32,
) -> JsonValue {
    let items: Vec<JsonValue> = batch
        .iter()
        .map(|item| {
            let mut m = BTreeMap::new();
            m.insert("source_event_seq".into(), JsonValue::from(item.event_seq));
            m.insert("space_id".into(), JsonValue::from(item.space_id.as_str()));
            m.insert(
                "anchor_iso_date".into(),
                JsonValue::from(item.anchor_iso_date.as_str()),
            );
            m.insert(
                "source_blob_id".into(),
                JsonValue::from(item.blob_id.as_deref()),
            );
            m.insert(
                "text".into(),
                JsonValue::from(truncate_utf8_chars(&item.text, 4_000)),
            );
            JsonValue::Object(m)
        })
        .collect();
    let mut items_obj = BTreeMap::new();
    items_obj.insert("items".into(), JsonValue::Array(items));
    let user_body = to_json_string(&JsonValue::Object(items_obj));

    let mut resp_fmt = BTreeMap::new();
    resp_fmt.insert("type".into(), JsonValue::from("json_object"));

    let mut sys_msg = BTreeMap::new();
    sys_msg.insert("role".into(), JsonValue::from("system"));
    sys_msg.insert("content".into(), JsonValue::from(DISTILL_SYSTEM_PROMPT_V1));

    let mut usr_msg = BTreeMap::new();
    usr_msg.insert("role".into(), JsonValue::from("user"));
    usr_msg.insert("content".into(), JsonValue::from(user_body));

    let mut root = BTreeMap::new();
    root.insert("model".into(), JsonValue::from(model));
    root.insert("temperature".into(), JsonValue::from(0.0));
    root.insert(
        "max_tokens".into(),
        JsonValue::from(max_tokens.clamp(128, 4_096)),
    );
    root.insert("response_format".into(), JsonValue::Object(resp_fmt));
    root.insert(
        "messages".into(),
        JsonValue::Array(vec![JsonValue::Object(sys_msg), JsonValue::Object(usr_msg)]),
    );
    JsonValue::Object(root)
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let after_lang = rest
        .find('\n')
        .and_then(|pos| rest.get(pos + 1..))
        .unwrap_or(rest);
    after_lang
        .trim_end()
        .strip_suffix("```")
        .map(str::trim)
        .unwrap_or_else(|| after_lang.trim())
}

fn parse_confidence_milli(v: Option<&JsonValue>) -> u16 {
    let Some(val) = v else {
        return 750;
    };
    if let Some(f) = val.as_f64() {
        if !f.is_finite() {
            return 0;
        }
        let scaled = if f <= 1.0 {
            (f.clamp(0.0, 1.0) * 1_000.0).round()
        } else {
            f.clamp(0.0, 1_000.0).round()
        };
        return scaled as u16;
    }
    if let Some(n) = val.as_u64() {
        return u16::try_from(n.min(1_000)).unwrap_or(1_000);
    }
    750
}

fn normalize_identifier(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_utf8_chars(collapsed.trim(), max_chars).to_string()
}

fn extract_atoms_array(root: &JsonValue) -> Result<&Vec<JsonValue>, CoreError> {
    if let Some(arr) = root.as_array() {
        return Ok(arr);
    }
    if let Some(arr) = root.get("atoms").and_then(JsonValue::as_array) {
        return Ok(arr);
    }
    Err(CoreError::InvalidInput(
        "distill payload missing 'atoms' array".into(),
    ))
}

pub fn parse_openai_distill_response(
    raw_json: &str,
    anchor_iso: &str,
) -> Result<Vec<DistilledAtomDraft>, CoreError> {
    let parsed: JsonValue = parse_json(raw_json.trim())
        .map_err(|e| CoreError::InvalidInput(format!("invalid distill JSON response: {e}")))?;
    let inner_root = if let Some(content) = parsed
        .get("choices")
        .and_then(JsonValue::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(JsonValue::as_str)
    {
        let cleaned = strip_code_fences(content);
        parse_json(cleaned)
            .map_err(|e| CoreError::InvalidInput(format!("invalid distill content JSON: {e}")))?
    } else {
        parsed
    };
    let arr = extract_atoms_array(&inner_root)?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let subject = obj
            .get("subject")
            .and_then(JsonValue::as_str)
            .map(|s| normalize_identifier(s, MAX_DISTILL_SUBJECT_CHARS))
            .unwrap_or_default();
        let slot = obj
            .get("slot")
            .and_then(JsonValue::as_str)
            .map(|s| normalize_identifier(s, MAX_DISTILL_SLOT_CHARS))
            .unwrap_or_default();
        let raw_value = obj
            .get("value")
            .or_else(|| obj.get("value_with_absolute_iso_date"))
            .and_then(|v| match v {
                JsonValue::String(s) => Some(s.clone()),
                JsonValue::Number(n) => {
                    let mut buf = String::new();
                    crate::json::write_json_value(&mut buf, &JsonValue::Number(*n));
                    Some(buf)
                }
                JsonValue::Bool(b) => Some(b.to_string()),
                _ => None,
            })
            .unwrap_or_default();
        if !has_visible_text(&subject) || !has_visible_text(&slot) || !has_visible_text(&raw_value)
        {
            continue;
        }
        let cardinality = obj
            .get("cardinality")
            .and_then(JsonValue::as_str)
            .and_then(Cardinality::from_str_opt)
            .unwrap_or(Cardinality::Set);
        let confidence_milli = parse_confidence_milli(obj.get("confidence"));
        let source_event_seq = obj.get("source_event_seq").and_then(JsonValue::as_u64);
        let source_blob_id = obj
            .get("source_blob_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let normalized_val = normalize_value_iso_dates(&raw_value, anchor_iso);
        let capped_val = truncate_utf8_chars(&normalized_val, MAX_DISTILL_VALUE_CHARS).to_string();
        out.push(DistilledAtomDraft {
            subject,
            slot,
            cardinality,
            value: capped_val,
            confidence_milli,
            source_event_seq,
            source_blob_id,
        });
    }
    Ok(out)
}

#[must_use]
pub fn draft_to_atom_kind(draft: &DistilledAtomDraft, cardinality: Cardinality) -> AtomKind {
    AtomKind::State {
        subject: draft.subject.clone(),
        slot: draft.slot.clone(),
        cardinality,
        value: AtomValue::Literal(draft.value.clone()),
    }
}

#[must_use]
pub fn build_decision_arbitration_payload(model: &str, case: &SlotCollisionCase) -> JsonValue {
    let state = format!(
        "space={}\nsubject={}\nslot={}\nexisting_atom_id={}\nexisting_cardinality={}\nexisting_value={}\ncandidate_cardinality={}\ncandidate_value={}\ncandidate_confidence_milli={}",
        case.space_id,
        case.subject,
        case.slot,
        case.existing_atom_id,
        case.existing_cardinality.as_str(),
        truncate_utf8_chars(&case.existing_value, 400),
        case.candidate_cardinality.as_str(),
        truncate_utf8_chars(&case.candidate_value, 400),
        case.candidate_confidence_milli,
    );
    let mut criteria = BTreeMap::new();
    criteria.insert(
        "true".into(),
        JsonValue::from("Single-valued mutable state slot where candidate_value updates, corrects, or replaces existing_value."),
    );
    criteria.insert(
        "false".into(),
        JsonValue::from("Multi-valued set slot where both existing_value and candidate_value are distinct coexisting facts, preferences, or events."),
    );
    let mut q_body = BTreeMap::new();
    q_body.insert("type".into(), JsonValue::from("noul"));
    q_body.insert(
        "instructions".into(),
        JsonValue::from("Determine whether candidate_value replaces/supersedes existing_value in a single-valued state slot, or whether both values should coexist in a multi-valued set slot."),
    );
    q_body.insert("criteria".into(), JsonValue::Object(criteria));

    let mut questions = BTreeMap::new();
    questions.insert(
        DECISION_QUESTION_KEY_SUPERSEDE.into(),
        JsonValue::Object(q_body),
    );

    let mut root = BTreeMap::new();
    root.insert("model".into(), JsonValue::from(model));
    root.insert("state".into(), JsonValue::from(state));
    root.insert("questions".into(), JsonValue::Object(questions));
    JsonValue::Object(root)
}

#[must_use]
pub fn deterministic_slot_arbitration_fallback(
    case: &SlotCollisionCase,
    reason: impl Into<String>,
) -> SlotArbitrationOutcome {
    let mut outcome = crate::decision_engine::arbitrate_slot_collision(case);
    outcome.score_milli = None;
    outcome.source = ArbitrationSource::DeterministicFallback {
        reason: reason.into(),
    };
    outcome
}

fn extract_noul_milli(answer: &JsonValue) -> Option<u16> {
    let obj = answer.as_object()?;
    let raw = obj
        .get("noul")
        .or_else(|| obj.get("probability"))
        .or_else(|| obj.get("value"))?;
    if let Some(b) = raw.as_bool() {
        return Some(if b { 1_000 } else { 0 });
    }
    let f = raw.as_f64()?;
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

#[must_use]
pub fn parse_decision_arbitration_response(
    status_code: u16,
    body: &str,
    case: &SlotCollisionCase,
    supersede_threshold_milli: u16,
) -> SlotArbitrationOutcome {
    if !(200..300).contains(&status_code) {
        return deterministic_slot_arbitration_fallback(case, format!("http_{status_code}"));
    }
    let Ok(parsed) = parse_json(body.trim()) else {
        return deterministic_slot_arbitration_fallback(case, "invalid_json");
    };
    let Some(answer) = parsed
        .get("answers")
        .and_then(JsonValue::as_object)
        .and_then(|a| a.get(DECISION_QUESTION_KEY_SUPERSEDE))
    else {
        return deterministic_slot_arbitration_fallback(case, "missing_supersede_answer");
    };
    let Some(score_milli) = extract_noul_milli(answer) else {
        return deterministic_slot_arbitration_fallback(case, "invalid_noul_score");
    };
    let supersede = score_milli >= supersede_threshold_milli;
    SlotArbitrationOutcome {
        resolved_cardinality: if supersede {
            Cardinality::Single
        } else {
            Cardinality::Set
        },
        supersede_existing: supersede,
        score_milli: Some(score_milli),
        source: ArbitrationSource::DecisionModel,
    }
}

#[must_use]
pub const fn frozen_consolidator_system_prompt() -> &'static str {
    DISTILL_SYSTEM_PROMPT_V2
}

#[must_use]
pub fn frozen_consolidator_prefix_blake3() -> String {
    hex_encode(blake3::hash(DISTILL_SYSTEM_PROMPT_V2.as_bytes()).as_bytes())
}

#[must_use]
pub fn build_openai_consolidator_payload(
    model: &str,
    batch: &[DistillCandidateInput],
    max_tokens: u32,
) -> JsonValue {
    let mut payload = build_openai_distill_payload(model, batch, max_tokens);
    if let Some(messages) = payload
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(JsonValue::as_array_mut)
        && let Some(sys) = messages.first_mut().and_then(JsonValue::as_object_mut)
    {
        sys.insert("content".into(), JsonValue::from(DISTILL_SYSTEM_PROMPT_V2));
    }
    payload
}

#[must_use]
pub fn canonicalize_distill_slot(raw_slot: &str) -> String {
    let mut norm = String::with_capacity(raw_slot.len());
    let mut prev_sep = false;
    for ch in raw_slot.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            norm.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !ch.is_ascii() && !ch.is_whitespace() {
            norm.push(ch);
            prev_sep = false;
        } else if !prev_sep && !norm.is_empty() {
            norm.push('_');
            prev_sep = true;
        }
    }
    let clean = norm.trim_matches('_');
    const ALIAS_GROUPS: &[(&str, &str)] = &[
        (
            "residence",
            "city|current_city|home|home_city|hometown|lives_in|living_in|location|current_location|address|residence",
        ),
        (
            "occupation",
            "job|current_job|employer|company|works_at|workplace|role|job_title|title|profession|career|occupation",
        ),
        ("phone", "phone|phone_number|mobile|telephone|cell"),
        ("email", "email|email_address|mail"),
        (
            "budget",
            "budget|monthly_budget|budget_limit|spending_limit",
        ),
        ("salary", "salary|income|compensation|pay"),
        ("price", "price|cost|fee|rate"),
        ("count", "count|quantity|total|amount|number_of"),
        ("status", "status|state|current_status|active_status"),
        (
            "active_config",
            "config|setting|active_config|configuration",
        ),
        ("model", "model|default_model|active_model"),
        ("backend", "backend|embed_backend|storage_backend"),
        ("version", "version|current_version"),
        (
            "preference_diet",
            "diet|dietary|allergy|allergies|food_preference|favorite_food|favourite_food|preferred_food",
        ),
        (
            "preference_style",
            "style|communication_style|response_style|output_style",
        ),
        (
            "preference_tool",
            "tool_preference|editor|ide|preferred_tool|favorite_tool",
        ),
        (
            "preference_language",
            "language|preferred_language|favorite_language",
        ),
    ];
    for (canon, group) in ALIAS_GROUPS {
        if group.split('|').any(|k| k == clean) {
            return (*canon).into();
        }
    }
    if let Some(rest) = clean
        .strip_prefix("favorite_")
        .or_else(|| clean.strip_prefix("favourite_"))
        .or_else(|| clean.strip_prefix("preferred_"))
        .or_else(|| clean.strip_prefix("likes_"))
    {
        truncate_utf8_chars(&format!("preference_{rest}"), MAX_DISTILL_SLOT_CHARS).to_string()
    } else {
        truncate_utf8_chars(clean, MAX_DISTILL_SLOT_CHARS).to_string()
    }
}

#[must_use]
pub fn is_single_valued_canonical_slot(slot: &str) -> bool {
    const SINGLE_SLOTS: &str = "residence|occupation|phone|email|budget|salary|price|count|status|active_config|model|backend|version|weight|age|score|deadline|schedule|timezone|car|pet|relationship|marital_status";
    let canon = canonicalize_distill_slot(slot);
    canon.starts_with("preference_") || SINGLE_SLOTS.split('|').any(|s| s == canon)
}

fn any_pipe_kw(text: &str, low: &str, pipe_list: &str) -> bool {
    pipe_list
        .split('|')
        .any(|k| !k.is_empty() && (low.contains(k) || text.contains(k)))
}

#[must_use]
pub fn is_preference_draft(subject: &str, slot: &str, value: &str) -> bool {
    const PREF_VAL_KWS: &str = "prefer|favorite|favourite|allergic|vegetarian|vegan|dislike|can't stand|keep it concise|too verbose|偏好|喜欢|过敏|吃素|不吃|太啰嗦";
    let (s_low, sl_low, v_low) = (
        subject.to_ascii_lowercase(),
        slot.to_ascii_lowercase(),
        value.to_ascii_lowercase(),
    );
    ["user:", "profile:", "pref:", "persona:"]
        .iter()
        .any(|p| s_low.starts_with(p))
        || any_pipe_kw(slot, &sl_low, "prefer|favorite|favourite|diet|allergy")
        || any_pipe_kw(value, &v_low, PREF_VAL_KWS)
}

pub fn normalize_preference_draft(draft: &mut DistilledAtomDraft) {
    let canon_slot = canonicalize_distill_slot(&draft.slot);
    if is_preference_draft(&draft.subject, &canon_slot, &draft.value) {
        let s_low = draft.subject.to_ascii_lowercase();
        if !["user:", "profile:", "pref:", "persona:"]
            .iter()
            .any(|p| s_low.starts_with(p))
        {
            let owner = draft.subject.trim();
            draft.subject = if owner.is_empty()
                || matches!(owner.to_ascii_lowercase().as_str(), "user" | "i")
                || owner == "我"
            {
                "user:profile".into()
            } else {
                truncate_utf8_chars(
                    &format!("user:{}", owner.to_ascii_lowercase().replace(' ', "_")),
                    MAX_DISTILL_SUBJECT_CHARS,
                )
                .to_string()
            };
        }
        draft.slot = if canon_slot.starts_with("preference_") {
            canon_slot
        } else if matches!(canon_slot.as_str(), "" | "preference" | "likes") {
            "preference_general".into()
        } else {
            truncate_utf8_chars(&format!("preference_{canon_slot}"), MAX_DISTILL_SLOT_CHARS)
                .to_string()
        };
    } else if !canon_slot.is_empty() {
        draft.slot = canon_slot;
    }
}

#[must_use]
pub fn cap_draft_value_to_atom_budget(subject: &str, slot: &str, value: &str) -> String {
    let redacted = Redactor::global().redact_cow(value);
    let clean = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let overhead = estimate_tokens(subject)
        .saturating_add(estimate_tokens(slot))
        .saturating_add(24);
    let budget = MAX_CONSOLIDATOR_ATOM_TOKENS
        .saturating_sub(overhead)
        .clamp(16, MAX_CONSOLIDATOR_ATOM_VALUE_TOKENS);
    if estimate_tokens(&clean) <= budget {
        return truncate_utf8_chars(&clean, MAX_DISTILL_VALUE_CHARS).to_string();
    }
    let (mut lo, mut hi) = (0usize, clean.chars().count());
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if estimate_tokens(truncate_utf8_chars(&clean, mid)) <= budget {
            lo = mid;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    truncate_utf8_chars(&clean, lo).to_string()
}

#[must_use]
pub fn resolve_coreference_text(
    text: &str,
    speaker: Option<&str>,
    active_entity: Option<&str>,
) -> String {
    let mut out = text.trim().to_string();
    let owner = speaker
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("assistant"))
        .unwrap_or("user");
    for (pat, rep) in [
        ("I'm ", format!("{owner} is ")),
        ("I've ", format!("{owner} has ")),
        ("I ", format!("{owner} ")),
        ("my ", format!("{owner}'s ")),
        ("My ", format!("{owner}'s ")),
        ("我的", format!("{owner}的")),
        ("我", owner.to_string()),
    ] {
        if let Some(rest) = out.strip_prefix(pat) {
            out = format!("{rep}{rest}");
            break;
        }
    }
    if let Some(ent) = active_entity.map(str::trim).filter(|e| !e.is_empty()) {
        if let Some(rest) = ["His ", "Her ", "Their "]
            .iter()
            .find_map(|p| out.strip_prefix(p))
        {
            out = format!("{ent}'s {rest}");
        } else if let Some(rest) = ["He ", "She ", "They ", "It "]
            .iter()
            .find_map(|p| out.strip_prefix(p))
        {
            out = format!("{ent} {rest}");
        } else if let Some(rest) = ["他们", "她们", "他", "她", "它"]
            .iter()
            .find_map(|p| out.strip_prefix(p))
        {
            out = format!("{ent}{rest}");
        }
    }
    out
}

#[cfg(test)]
#[path = "distill_contract_test.rs"]
mod tests;
