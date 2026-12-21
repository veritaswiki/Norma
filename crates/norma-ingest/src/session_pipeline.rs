use norma_core::bitemporal_engine::{
    BitemporalAblationConfig, BitemporalFactEngine, DefaultBitemporalEngine,
};
use norma_core::compiler::{
    TemporalInterval, civil_from_days, days_from_civil, epoch_day_to_iso,
    expand_interval_to_iso_tokens, extract_all_dates_with_anchor, iso_to_epoch_day,
};
use norma_core::coref_stack::SalienceStack;
use norma_core::eav_extract::ExtractedEavFact;
use norma_core::json::JsonValue;
use norma_core::json_parse::parse_json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionFormat {
    Jsonl,
    Locomo,
    LongMemEval,
    Mab,
    McpTranscript,
}

impl SessionFormat {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "jsonl" => Some(Self::Jsonl),
            "locomo" => Some(Self::Locomo),
            "longmemeval" | "lme" => Some(Self::LongMemEval),
            "mab" | "memoryagentbench" => Some(Self::Mab),
            "mcp-transcript" | "mcp_transcript" | "mcp" => Some(Self::McpTranscript),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawSessionTurn {
    pub session_id: String,
    pub timestamp: Option<String>,
    pub role: String,
    pub content: String,
    pub attachment_meta: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalizedTurn {
    pub session_id: String,
    pub timestamp: Option<String>,
    pub role: String,
    pub turn_idx: u32,
    pub raw_text: String,
    pub inherited_entities: Vec<String>,
    pub temporal_intervals: Vec<TemporalInterval>,
    pub temporal_iso_tokens: Vec<String>,
    pub derived_eav: Vec<ExtractedEavFact>,
    pub exemplar_pairs: Vec<(String, String)>,
    pub attachment_meta: Option<String>,
}

fn json_str_field<'a>(val: &'a JsonValue, keys: &[&str]) -> Option<&'a str> {
    let JsonValue::Object(map) = val else {
        return None;
    };
    for &k in keys {
        if let Some(JsonValue::String(s)) = map.get(k) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn parse_turn_object(
    obj: &JsonValue,
    default_session: &str,
    default_ts: Option<&str>,
) -> Option<RawSessionTurn> {
    let content = json_str_field(obj, &["content", "text", "message", "utterance", "value"])?;
    let role = json_str_field(obj, &["role", "speaker", "author", "from"]).unwrap_or("user");
    let session_id = json_str_field(obj, &["session_id", "session", "conv_id"])
        .unwrap_or(default_session)
        .to_owned();
    let timestamp = json_str_field(obj, &["timestamp", "date", "session_date", "ts"])
        .map(str::to_owned)
        .or_else(|| default_ts.map(str::to_owned));
    let attachment_meta = json_str_field(
        obj,
        &["blip_caption", "attachment", "image_caption", "file_hint"],
    )
    .map(str::to_owned);
    Some(RawSessionTurn {
        session_id,
        timestamp,
        role: role.to_owned(),
        content: content.to_owned(),
        attachment_meta,
    })
}

fn split_context_into_turns(
    ctx: &str,
    sess_id: &str,
    sess_ts: Option<&str>,
    out: &mut Vec<RawSessionTurn>,
) {
    let trimmed = ctx.trim();
    if trimmed.is_empty() {
        return;
    }
    let pieces: Vec<&str> = if trimmed.contains("\n\n") {
        trimmed
            .split("\n\n")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    } else if trimmed.contains('\n') {
        trimmed
            .lines()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    } else {
        vec![trimmed]
    };
    for piece in pieces {
        let (role, content) = parse_speaker_prefix(piece);
        if content.is_empty() {
            continue;
        }
        out.push(RawSessionTurn {
            session_id: sess_id.to_owned(),
            timestamp: sess_ts.map(str::to_owned),
            role: role.to_owned(),
            content: content.to_owned(),
            attachment_meta: None,
        });
    }
}

fn parse_speaker_prefix(line: &str) -> (&str, &str) {
    for (prefix, role) in [
        ("User:", "user"),
        ("USER:", "user"),
        ("Human:", "user"),
        ("Assistant:", "assistant"),
        ("ASSISTANT:", "assistant"),
        ("AI:", "assistant"),
        ("System:", "system"),
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return (role, rest.trim());
        }
    }
    ("user", line.trim())
}

fn collect_locomo_conversation(
    conv: &std::collections::BTreeMap<String, JsonValue>,
    sess_prefix: &str,
    fallback_ts: Option<&str>,
    out: &mut Vec<RawSessionTurn>,
) -> bool {
    let mut numbered: Vec<(usize, &str, &[JsonValue])> = Vec::new();
    for (k, v) in conv {
        if let Some(rest) = k.strip_prefix("session_")
            && let Ok(num) = rest.parse::<usize>()
            && let JsonValue::Array(turns) = v
        {
            numbered.push((num, k.as_str(), turns.as_slice()));
        }
    }
    if numbered.is_empty() {
        return false;
    }
    numbered.sort_unstable_by_key(|&(num, _, _)| num);
    for (_, key, turns) in numbered {
        let dt_key = format!("{key}_date_time");
        let d_key = format!("{key}_date");
        let s_date = conv
            .get(&dt_key)
            .or_else(|| conv.get(&d_key))
            .and_then(|v| match v {
                JsonValue::String(s) => {
                    let t = s.trim();
                    (!t.is_empty()).then_some(t)
                }
                _ => None,
            })
            .or(fallback_ts);
        let s_name = if sess_prefix.is_empty() || sess_prefix == "session_1" {
            key.to_owned()
        } else {
            format!("{sess_prefix}_{key}")
        };
        for t in turns {
            if let Some(parsed) = parse_turn_object(t, &s_name, s_date) {
                out.push(parsed);
            }
        }
    }
    true
}

fn collect_turns_from_json_value(
    val: &JsonValue,
    fallback_session: &str,
    out: &mut Vec<RawSessionTurn>,
) -> bool {
    match val {
        JsonValue::Array(items) => {
            if items.is_empty() {
                return true;
            }
            let mut recognized = false;
            for (idx, item) in items.iter().enumerate() {
                let sess = format!("{fallback_session}_{}", idx + 1);
                if collect_turns_from_json_value(item, &sess, out) {
                    recognized = true;
                }
            }
            recognized
        }
        JsonValue::Object(map) => {
            let sess_id = json_str_field(val, &["session_id", "conv_id", "sample_id", "id"])
                .unwrap_or(fallback_session);
            let sess_ts = json_str_field(val, &["timestamp", "date", "session_date"]);

            if let Some(JsonValue::Object(conv)) = map.get("conversation") {
                if collect_locomo_conversation(conv, sess_id, sess_ts, out) {
                    return true;
                }
                if collect_turns_from_json_value(&JsonValue::Object(conv.clone()), sess_id, out) {
                    return true;
                }
            }
            if collect_locomo_conversation(map, sess_id, sess_ts, out) {
                return true;
            }
            if let Some(JsonValue::Array(turns)) = map
                .get("turns")
                .or_else(|| map.get("messages"))
                .or_else(|| map.get("dialogue"))
            {
                for t in turns {
                    if let Some(parsed) = parse_turn_object(t, sess_id, sess_ts) {
                        out.push(parsed);
                    }
                }
                return true;
            }
            if let Some(JsonValue::Array(sessions)) =
                map.get("sessions").or_else(|| map.get("haystack_sessions"))
            {
                let dates = match map.get("haystack_dates") {
                    Some(JsonValue::Array(arr)) => Some(arr.as_slice()),
                    _ => None,
                };
                for (si, s_val) in sessions.iter().enumerate() {
                    let s_name = format!("{sess_id}_s{}", si + 1);
                    let s_date = dates
                        .and_then(|d| d.get(si))
                        .and_then(|v| match v {
                            JsonValue::String(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .or(sess_ts);
                    match s_val {
                        JsonValue::Array(turns) => {
                            for t in turns {
                                if let Some(parsed) = parse_turn_object(t, &s_name, s_date) {
                                    out.push(parsed);
                                }
                            }
                        }
                        JsonValue::Object(_) => {
                            collect_turns_from_json_value(s_val, &s_name, out);
                        }
                        _ => {}
                    }
                }
                return true;
            }
            if let Some(JsonValue::Array(chunks)) =
                map.get("chunks").or_else(|| map.get("documents"))
            {
                for (ci, item) in chunks.iter().enumerate() {
                    match item {
                        JsonValue::String(s) => split_context_into_turns(s, sess_id, sess_ts, out),
                        JsonValue::Object(_) => {
                            if let Some(parsed) =
                                parse_turn_object(item, &format!("{sess_id}_c{}", ci + 1), sess_ts)
                            {
                                out.push(parsed);
                            }
                        }
                        _ => {}
                    }
                }
                return true;
            }
            if let Some(JsonValue::String(ctx)) = map.get("context") {
                split_context_into_turns(ctx, sess_id, sess_ts, out);
                return true;
            }
            if let Some(parsed) = parse_turn_object(val, sess_id, sess_ts) {
                out.push(parsed);
                return true;
            }
            false
        }
        _ => false,
    }
}

pub fn parse_sessions(format: SessionFormat, input: &str) -> Result<Vec<RawSessionTurn>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut recognized = false;
    if matches!(
        format,
        SessionFormat::Locomo | SessionFormat::LongMemEval | SessionFormat::Mab
    ) && let Ok(val) = parse_json(trimmed)
    {
        recognized = collect_turns_from_json_value(&val, "session_1", &mut out);
    } else {
        for (line_idx, line) in trimmed.lines().enumerate() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            let val =
                parse_json(l).map_err(|e| format!("invalid json at line {}: {e}", line_idx + 1))?;
            if collect_turns_from_json_value(&val, &format!("session_{}", line_idx + 1), &mut out) {
                recognized = true;
            }
        }
    }
    if !recognized {
        return Err(format!(
            "unsupported {format:?} session payload: no recognized turns, conversation, or context fields"
        ));
    }
    Ok(out)
}

fn split_temporal_clauses(text: &str) -> Vec<&str> {
    let mut clauses = Vec::new();
    for seg in text.split(['.', ';', ',', '\n']) {
        let mut rest = seg.trim();
        while !rest.is_empty() {
            let lower = rest.to_ascii_lowercase();
            if let Some(pos) = lower.find(" and ") {
                if let Some(left) = rest.get(..pos).map(str::trim).filter(|s| !s.is_empty()) {
                    clauses.push(left);
                }
                rest = rest.get(pos + 5..).map(str::trim).unwrap_or("");
            } else {
                clauses.push(rest);
                break;
            }
        }
    }
    clauses
}

fn small_count_word(w: &str) -> Option<i32> {
    if let Ok(n) = w.parse::<i32>() {
        return (1..=366).contains(&n).then_some(n);
    }
    Some(match w {
        "a" | "an" | "one" => 1,
        "two" | "couple" => 2,
        "three" | "few" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        _ => return None,
    })
}

fn shift_epoch_day(base_day: i32, qty: i32, unit: &str, sign: i32) -> Option<i32> {
    let delta = qty.checked_mul(sign)?;
    match unit {
        "day" | "days" => Some(base_day.saturating_add(delta)),
        "week" | "weeks" => Some(base_day.saturating_add(delta.saturating_mul(7))),
        "month" | "months" | "year" | "years" => {
            let months = if unit.starts_with("year") {
                delta.saturating_mul(12)
            } else {
                delta
            };
            let (y, m, d) = civil_from_days(i64::from(base_day));
            let total_m = (y * 12) + i32::from(m - 1) + months;
            let (ny, nm) = (
                total_m.div_euclid(12),
                u8::try_from(total_m.rem_euclid(12) + 1).ok()?,
            );
            let leap = (ny % 4 == 0 && ny % 100 != 0) || ny % 400 == 0;
            let max_d = [
                31,
                if leap { 29 } else { 28 },
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ][usize::from(nm - 1)];
            i32::try_from(days_from_civil(ny, nm, d.min(max_d))).ok()
        }
        _ => None,
    }
}

fn resolve_inline_anchored_clause(clause: &str) -> Option<(i32, i32)> {
    let lower = clause.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|w| !w.is_empty())
        .collect();
    for i in 0..words.len() {
        let Some(qty) = words.get(i).and_then(|w| small_count_word(w)) else {
            continue;
        };
        let unit = *words.get(i + 1).unwrap_or(&"");
        let prep = *words.get(i + 2).unwrap_or(&"");
        let sign = match prep {
            "after" | "from" => 1i32,
            "before" => -1i32,
            _ => continue,
        };
        let needle = format!(" {prep} ");
        let Some(prep_pos) = lower.find(&needle) else {
            continue;
        };
        let tail = clause.get(prep_pos + needle.len()..).unwrap_or("");
        let inline_iso = extract_all_dates_with_anchor(tail, None)
            .into_iter()
            .next()?;
        let inline_day = iso_to_epoch_day(&inline_iso)?;
        return Some((inline_day, shift_epoch_day(inline_day, qty, unit, sign)?));
    }
    None
}

fn resolve_turn_temporal(
    content: &str,
    turn_anchor_iso: Option<&str>,
    last_narrative_iso: Option<&str>,
    engine: &DefaultBitemporalEngine,
) -> (Vec<TemporalInterval>, Vec<String>, Option<String>) {
    let cfg = engine.config();
    if !cfg.enabled || !cfg.temporal_fsm {
        return (Vec::new(), Vec::new(), None);
    }
    let mut intervals = Vec::new();
    let mut latest_content_iso: Option<String> = None;
    let push_iv = |out: &mut Vec<TemporalInterval>, iv: TemporalInterval| {
        if iv.start_epoch_day < iv.end_epoch_day && !out.contains(&iv) {
            out.push(iv);
        }
    };

    for clause in split_temporal_clauses(content) {
        if let Some((inline_day, resolved_day)) = resolve_inline_anchored_clause(clause) {
            push_iv(&mut intervals, TemporalInterval::exact_day(inline_day));
            push_iv(&mut intervals, TemporalInterval::exact_day(resolved_day));
            latest_content_iso = Some(epoch_day_to_iso(resolved_day));
            continue;
        }
        let padded = format!(" {} ", clause.to_ascii_lowercase());
        let is_anaphoric = [
            " later ",
            " afterwards ",
            " after that ",
            " following that ",
            " before that ",
        ]
        .iter()
        .any(|m| padded.contains(m));
        let has_inline = !extract_all_dates_with_anchor(clause, None).is_empty();
        let anchor = if !has_inline && is_anaphoric {
            last_narrative_iso.or(turn_anchor_iso)
        } else {
            turn_anchor_iso
        };
        for iv in engine.compile_temporal_intervals(clause, anchor) {
            latest_content_iso = Some(epoch_day_to_iso(iv.anchor_day));
            push_iv(&mut intervals, iv);
        }
    }

    if let Some(t_iso) = turn_anchor_iso
        && let Some(t_day) = iso_to_epoch_day(t_iso)
    {
        push_iv(&mut intervals, TemporalInterval::exact_day(t_day));
        if latest_content_iso.is_none() {
            latest_content_iso = Some(t_iso.to_owned());
        }
    }

    intervals.sort_unstable_by_key(|iv| (iv.start_epoch_day, iv.end_epoch_day));
    let mut temporal_iso_tokens = Vec::new();
    for iv in &intervals {
        for tok in expand_interval_to_iso_tokens(iv) {
            if !temporal_iso_tokens.contains(&tok) {
                temporal_iso_tokens.push(tok);
            }
        }
    }
    (intervals, temporal_iso_tokens, latest_content_iso)
}

#[must_use]
pub fn canonicalize_session_turns(
    turns: &[RawSessionTurn],
    cfg: &BitemporalAblationConfig,
) -> Vec<CanonicalizedTurn> {
    let engine = DefaultBitemporalEngine::new(*cfg);
    let mut stack = SalienceStack::new();
    let mut current_session = String::new();
    let mut turn_idx_in_session = 0u32;
    let mut last_narrative_iso: Option<String> = None;
    let mut out = Vec::with_capacity(turns.len());

    for raw in turns {
        if raw.session_id != current_session {
            current_session = raw.session_id.clone();
            stack = SalienceStack::new();
            turn_idx_in_session = 0;
            last_narrative_iso = None;
        }
        let formatted_raw = match raw.timestamp.as_deref().filter(|t| !t.trim().is_empty()) {
            Some(ts) => format!("[{ts} | {} | {}] {}", raw.session_id, raw.role, raw.content),
            None => format!("[{} | {}] {}", raw.session_id, raw.role, raw.content),
        };
        let anchor_iso = raw
            .timestamp
            .as_deref()
            .and_then(|ts| extract_all_dates_with_anchor(ts, None).into_iter().next())
            .or_else(|| {
                extract_all_dates_with_anchor(&raw.content, None)
                    .into_iter()
                    .next()
            });
        let anchor_day = anchor_iso.as_deref().and_then(iso_to_epoch_day);

        let inherited_entities =
            engine.resolve_coref(&mut stack, turn_idx_in_session, &formatted_raw);
        let (temporal_intervals, temporal_iso_tokens, next_narrative) = resolve_turn_temporal(
            &raw.content,
            anchor_iso.as_deref(),
            last_narrative_iso.as_deref(),
            &engine,
        );
        if next_narrative.is_some() {
            last_narrative_iso = next_narrative;
        }
        let derived_eav = engine.extract_eav(&formatted_raw, &raw.role, anchor_day);
        let exemplar_pairs = engine.extract_exemplars(&raw.content);

        out.push(CanonicalizedTurn {
            session_id: raw.session_id.clone(),
            timestamp: raw.timestamp.clone(),
            role: raw.role.clone(),
            turn_idx: turn_idx_in_session,
            raw_text: formatted_raw,
            inherited_entities,
            temporal_intervals,
            temporal_iso_tokens,
            derived_eav,
            exemplar_pairs,
            attachment_meta: raw.attachment_meta.clone(),
        });
        turn_idx_in_session = turn_idx_in_session.saturating_add(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jsonl_and_canonicalizes_losslessly() {
        let input = concat!(
            "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-04\",\"role\":\"user\",\"content\":\"I restored Halcyon, a folding kayak.\"}\n",
            "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-04\",\"role\":\"user\",\"content\":\"It floats without a keel. Marlo Quenby is famous for The Ivory Sundial.\"}\n"
        );
        let turns = parse_sessions(SessionFormat::Jsonl, input).expect("parse");
        assert_eq!(turns.len(), 2);
        let canon = canonicalize_session_turns(&turns, &BitemporalAblationConfig::all_enabled());
        assert_eq!(canon.len(), 2);
        assert!(
            canon[0]
                .raw_text
                .contains("I restored Halcyon, a folding kayak.")
        );
        assert!(canon[1].inherited_entities.iter().any(|e| e == "halcyon"));
        assert!(canon[1].derived_eav.iter().any(|f| f.slot == "famous_for"));
    }

    #[test]
    fn parses_synthetic_locomo_and_mab_and_rejects_unrecognized_json() {
        let locomo = r#"{
            "sample_id": "conv-1",
            "conversation": {
                "speaker_a": "Veda",
                "speaker_b": "Orin",
                "session_1_date_time": "1:56 pm on 8 May, 2023",
                "session_1": [
                    {"speaker": "Veda", "dia_id": "D1:1", "text": "Orin, the weather balloon cleared the ridge yesterday."},
                    {"speaker": "Orin", "dia_id": "D1:2", "text": "Good altitude!", "blip_caption": "a yellow balloon"}
                ],
                "session_2_date_time": "4:10 pm on 15 May, 2023",
                "session_2": [
                    {"speaker": "Veda", "dia_id": "D2:1", "text": "The receiver arrived in Oslo."}
                ]
            }
        }"#;
        let locomo_turns = parse_sessions(SessionFormat::Locomo, locomo).expect("parse locomo");
        assert_eq!(locomo_turns.len(), 3);
        assert_eq!(locomo_turns[0].role, "Veda");
        assert_eq!(
            locomo_turns[0].timestamp.as_deref(),
            Some("1:56 pm on 8 May, 2023")
        );
        assert_eq!(
            locomo_turns[1].attachment_meta.as_deref(),
            Some("a yellow balloon")
        );
        assert_eq!(locomo_turns[2].session_id, "conv-1_session_2");

        let mab = r#"{
            "context": "User: Alice lives in Austin.\n\nUser: Alice moved to Seattle.",
            "questions": ["Where does Alice live?"],
            "answers": ["Seattle"]
        }"#;
        let mab_turns = parse_sessions(SessionFormat::Mab, mab).expect("parse mab");
        assert_eq!(mab_turns.len(), 2);
        assert_eq!(mab_turns[0].content, "Alice lives in Austin.");
        assert_eq!(mab_turns[1].content, "Alice moved to Seattle.");

        assert!(
            parse_sessions(SessionFormat::Jsonl, "")
                .expect("empty")
                .is_empty()
        );
        assert!(parse_sessions(SessionFormat::Locomo, r#"{"unexpected": 1}"#).is_err());
        assert!(parse_sessions(SessionFormat::Mab, r#"{"unexpected": 1}"#).is_err());
    }

    #[test]
    fn speaker_isolation_and_anchored_relative_dates_avoid_drift() {
        let mk = |role: &str, ts: &str, content: &str| RawSessionTurn {
            session_id: "s1".into(),
            timestamp: Some(ts.into()),
            role: role.into(),
            content: content.into(),
            attachment_meta: None,
        };
        let turns = vec![
            mk(
                "Maria",
                "2024-03-10",
                "My colleague Elena moved to Berlin. I met Bob in London on 2024-03-10.",
            ),
            mk(
                "Carlos",
                "2024-03-27",
                "My brother Mateo moved to Madrid. Two weeks later I visited Paris and yesterday I saw the Louvre.",
            ),
            mk(
                "Maria",
                "2024-03-27",
                "He loves the sunny weather there. Three days after 2024-03-24 I fly to Rome.",
            ),
        ];
        let canon = canonicalize_session_turns(&turns, &BitemporalAblationConfig::all_enabled());
        let has = |idx: usize, iso: &str| canon[idx].temporal_iso_tokens.iter().any(|t| t == iso);
        assert!(has(1, "2024-03-24") && has(1, "2024-03-26") && !has(1, "2024-04-10"));
        assert!(has(2, "2024-03-27") && !has(2, "2024-03-30"));
        assert_eq!(canon[2].inherited_entities, ["bob"]);
    }
}
