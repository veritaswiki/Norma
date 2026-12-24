use std::borrow::Cow;

use norma_core::decision_engine::{QueryRoutingSignals, score_inject_user_profile};
use norma_core::query_planner::{looks_like_code_or_legal_text, strip_quoted_segments};
use norma_core::{AtomKind, AtomValue, LifecycleState, ScopeKey, estimate_tokens};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice};

use super::Decision2CompileAnchors;
use super::features::{clause_matches_facet_pre, contains_icase};
use crate::recall::entity_state_table::{
    EntityStateTable, query_entity_state_table, top_recent_profile_entries,
};
use crate::recall::score_table::CandScore;

const PROFILE_INJECT_SPREAD_MIN: u16 = 620;
const LEGACY_PROFILE_MAX_LINE_TOKENS: u32 = 48;
const LEGACY_PROFILE_VALUE_MAX_BYTES: usize = 96;
const LEGACY_PROFILE_MAX_LINE_BYTES: usize = 160;
pub(super) const OPEN_PREF_PROFILE_MAX_LINES: usize = 3;
pub(super) const OPEN_PREF_PROFILE_MAX_TOTAL_TOKENS: u32 = 140;
const OPEN_PREF_PROFILE_VALUE_MAX_BYTES: usize = 144;
pub(super) const OPEN_PREF_PROFILE_MAX_LINE_BYTES: usize = 192;

fn strip_leading_bracket_header(text: &str) -> &str {
    let mut cur = text.trim_start();
    while cur.starts_with('[') {
        let Some(end) = cur.find(']') else {
            break;
        };
        if end > 96 {
            break;
        }
        let Some(rest) = cur.get(end + 1..) else {
            break;
        };
        cur = rest.trim_start();
    }
    cur
}

fn unwrap_wire_clause_body(line: &str) -> Cow<'_, str> {
    let trimmed = line.trim();
    for sep in [" = \"", " += \""] {
        if trimmed.starts_with('[')
            && let Some(eq_pos) = trimmed.find(sep)
            && let Some(rest) = trimmed.get(eq_pos + sep.len()..)
        {
            let inner = rest.strip_suffix('"').unwrap_or(rest);
            let stripped = strip_leading_bracket_header(inner);
            if stripped.contains("\\\"") {
                return Cow::Owned(stripped.replace("\\\"", "\""));
            }
            return Cow::Borrowed(stripped);
        }
    }
    Cow::Borrowed(strip_leading_bracket_header(trimmed))
}

fn contains_ascii_word_icase(haystack: &str, word: &str) -> bool {
    let hb = haystack.as_bytes();
    let wb = word.as_bytes();
    let wlen = wb.len();
    if wlen == 0 || wlen > hb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + wlen <= hb.len() {
        if let Some(win) = hb.get(i..i + wlen)
            && win.eq_ignore_ascii_case(wb)
        {
            let left_ok = i == 0 || !hb.get(i - 1).is_some_and(u8::is_ascii_alphanumeric);
            let right_ok =
                i + wlen == hb.len() || !hb.get(i + wlen).is_some_and(u8::is_ascii_alphanumeric);
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn line_has_preference_statement(line: &str) -> bool {
    let body_cow = unwrap_wire_clause_body(line);
    let body = body_cow.trim();
    if body.is_empty() || looks_like_code_or_legal_text(body) {
        return false;
    }
    let unquoted_cow = strip_quoted_segments(body);
    let unquoted = unquoted_cow.trim();
    if unquoted.is_empty() {
        return false;
    }

    let has_fp_en = contains_ascii_word_icase(unquoted, "i")
        || contains_ascii_word_icase(unquoted, "my")
        || contains_ascii_word_icase(unquoted, "me")
        || contains_ascii_word_icase(unquoted, "myself")
        || contains_icase(unquoted, "i'm ")
        || contains_icase(unquoted, "i've ")
        || contains_icase(unquoted, "i'd ");
    if has_fp_en {
        const PREF_EN: &[&str] = &[
            "i prefer",
            "my favorite",
            "my favourite",
            "my preference",
            "i like ",
            "i love ",
            "i enjoy ",
            "i usually ",
            "i always ",
            "i'm allergic",
            "i am allergic",
            "allergic to",
            "i'm vegan",
            "i am vegan",
            "i'm vegetarian",
            "i am vegetarian",
            "i don't like",
            "i do not like",
            "i dislike",
            "i hate ",
            "i avoid",
            "trying to avoid",
            "try to avoid",
            "can't stand",
            "cannot stand",
            "i never ",
            "no longer",
            "used to",
            "switched to",
            "switched from",
            "switch to",
            "switch from",
            "changed my mind",
            "change my mind",
            "moved away from",
            "gave up ",
            "stopped drinking",
            "stopped eating",
            "stopped using",
            "cut out ",
            "cut back on",
        ];
        if PREF_EN.iter().any(|c| contains_icase(unquoted, c)) {
            return true;
        }
    }

    if !unquoted.is_ascii() && unquoted.contains('我') {
        const PREF_ZH: &[&str] = &[
            "我喜欢",
            "我偏好",
            "我更喜欢",
            "我更倾向",
            "我最爱",
            "我最喜欢",
            "我习惯",
            "我通常",
            "我的偏好",
            "我的口味",
            "我的习惯",
            "我的喜好",
            "我不再",
            "再也不",
            "不喜欢",
            "我讨厌",
            "我反感",
            "受不了",
            "忍受不了",
            "尽量避免",
            "避免吃",
            "避免喝",
            "忌口",
            "过敏",
            "戒掉",
            "戒了",
            "以前喜欢",
            "原来喜欢",
            "曾经喜欢",
            "过去喜欢",
            "改喝",
            "改吃",
            "改用",
            "改成",
            "换成",
            "转用",
            "转向",
            "改变主意",
            "改变了主意",
            "改了主意",
            "不再喝",
            "不再吃",
            "不再用",
            "不吃",
            "不喝",
        ];
        if PREF_ZH.iter().any(|c| unquoted.contains(c)) {
            return true;
        }
    }

    false
}

#[inline]
pub(super) fn has_preference_statement(clause: &str) -> bool {
    clause.lines().any(line_has_preference_statement)
}

struct CompactProfileLine {
    short_id: String,
    body_norm: String,
    line: String,
}

fn format_compact_profile_clause(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    doc_id: DocId,
    max_value_bytes: usize,
    max_line_bytes: usize,
) -> Option<CompactProfileLine> {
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
            if subject.starts_with("session:") {
                let compact_val = if trimmed.starts_with('[')
                    && let Some(close) = trimmed.find(']')
                    && close < 96
                {
                    let rest = trimmed.get(close + 1..).unwrap_or("").trim_start();
                    let date_part = trimmed
                        .get(1..close)
                        .and_then(|hdr| hdr.split('|').next())
                        .map(str::trim)
                        .unwrap_or("");
                    if !date_part.is_empty() && !rest.is_empty() {
                        format!("[{date_part}] {rest}")
                    } else if !rest.is_empty() {
                        rest.to_owned()
                    } else {
                        trimmed.to_owned()
                    }
                } else {
                    trimmed.to_owned()
                };
                let end = compact_val.floor_char_boundary(max_value_bytes);
                compact_val
                    .get(..end)
                    .unwrap_or(&compact_val)
                    .trim_end()
                    .to_owned()
            } else {
                let end = trimmed.floor_char_boundary(max_value_bytes);
                let capped = trimmed.get(..end).unwrap_or(trimmed).trim_end();
                format!("{subject}.{slot}={capped}")
            }
        }
        _ => clause_body_slice(soa.clause_str(doc_id)).trim().to_owned(),
    };
    if body.is_empty() {
        return None;
    }
    let short_id = atom.short_id();
    let prefix = format!("[DECISION2_USER_PROFILE @atom:{short_id}] \"");
    let avail_body_bytes = max_line_bytes.saturating_sub(prefix.len().saturating_add(1));
    if avail_body_bytes == 0 {
        return None;
    }
    let sanitized = body.replace('"', "'").replace('\n', " ");
    let body_end = sanitized.floor_char_boundary(avail_body_bytes);
    let capped_body = sanitized.get(..body_end).unwrap_or(&sanitized).trim_end();
    if capped_body.is_empty() {
        return None;
    }
    let line = format!("{prefix}{capped_body}\"");
    Some(CompactProfileLine {
        short_id: short_id.to_owned(),
        body_norm: capped_body.to_ascii_lowercase(),
        line,
    })
}

fn collect_scoped_profile_lines(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    tbl: &EntityStateTable,
    q_trimmed: &str,
    open_pref_gate: bool,
) -> Vec<CompactProfileLine> {
    if open_pref_gate {
        let mut cands: Vec<(bool, bool, u64, u32, DocId)> = Vec::new();
        for (doc_id, topic_score) in query_entity_state_table(tbl, q_trimmed, 6) {
            let (tbl_strong, origin_seq) = tbl
                .entry_meta(doc_id)
                .unwrap_or((false, soa.origin_seq(doc_id as usize)));
            let strong_pref = tbl_strong || has_preference_statement(soa.clause_str(doc_id));
            cands.push((true, strong_pref, origin_seq, topic_score, doc_id));
        }
        for (doc_id, tbl_strong, origin_seq) in top_recent_profile_entries(tbl, 8) {
            if cands.iter().any(|c| c.4 == doc_id) {
                continue;
            }
            let strong_pref = tbl_strong || has_preference_statement(soa.clause_str(doc_id));
            cands.push((false, strong_pref, origin_seq, 0, doc_id));
        }
        cands.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| a.4.cmp(&b.4))
        });
        cands
            .into_iter()
            .filter_map(|(_, _, _, _, doc_id)| {
                format_compact_profile_clause(
                    soa,
                    ep,
                    target_scope,
                    doc_id,
                    OPEN_PREF_PROFILE_VALUE_MAX_BYTES,
                    OPEN_PREF_PROFILE_MAX_LINE_BYTES,
                )
            })
            .take(8)
            .collect()
    } else {
        query_entity_state_table(tbl, q_trimmed, 6)
            .into_iter()
            .filter_map(|(doc_id, _)| {
                format_compact_profile_clause(
                    soa,
                    ep,
                    target_scope,
                    doc_id,
                    LEGACY_PROFILE_VALUE_MAX_BYTES,
                    LEGACY_PROFILE_MAX_LINE_BYTES,
                )
            })
            .take(3)
            .collect()
    }
}

pub(super) fn has_evolution_baseline(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    candidates: &[(u64, u64, DocId, CandScore)],
    facets: &[&str],
    facet_stems: &[Option<&str>; 12],
) -> bool {
    let mut superseded_slots: Vec<(&str, &str)> = Vec::new();
    for slot in candidates {
        if let Some(atom) = soa.atom_id_at(slot.2).and_then(|aid| ep.get_atom(aid))
            && atom.status == LifecycleState::Superseded
            && let AtomKind::State {
                subject, slot: sl, ..
            } = &atom.kind
        {
            superseded_slots.push((subject.as_str(), sl.as_str()));
        }
    }
    candidates.iter().any(|slot| {
        let doc_id = slot.2;
        let flags = soa.flag(doc_id as usize);
        if (flags & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != SOA_FLAG_ACTIVE {
            return false;
        }
        let has_signal = slot.3.lex_milli > 0
            || slot.3.trig_milli > 0
            || slot.3.sem_milli > 0
            || slot.3.struct_milli > 0;
        if !has_signal {
            return false;
        }
        let clause = soa.clause_str(doc_id);
        if clause.contains("[SUPERSEDED") {
            return false;
        }
        let atom = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid));
        if atom.is_some_and(|a| a.status == LifecycleState::Superseded) {
            return false;
        }
        let same_slot = atom.is_some_and(|a| {
            matches!(
                &a.kind,
                AtomKind::State { subject, slot: sl, .. }
                    if superseded_slots
                        .iter()
                        .any(|&(s, k)| s == subject.as_str() && k == sl.as_str())
            )
        });
        if same_slot {
            return true;
        }
        if !facets.is_empty() {
            facets
                .iter()
                .zip(facet_stems.iter())
                .any(|(&f, &st)| clause_matches_facet_pre(clause, f, st))
        } else {
            slot.3.lex_milli > 0
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_profile_injection(
    enable_intent_and_profile_gate: bool,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    q_trimmed: &str,
    facets: &[&str],
    profile_table: Option<&EntityStateTable>,
    need_profile: bool,
    open_pref_gate: bool,
    compiled_prefix: &str,
    compiled_delta: &str,
    bitemp_headers: &[String],
    signals: &mut QueryRoutingSignals,
    out: &mut Decision2CompileAnchors,
) {
    let scoped_profile_lines: Vec<CompactProfileLine> = if need_profile {
        profile_table
            .map(|tbl| {
                collect_scoped_profile_lines(soa, ep, target_scope, tbl, q_trimmed, open_pref_gate)
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let has_profile_facts = !scoped_profile_lines.is_empty();
    signals.has_profile_facts = has_profile_facts;

    let delta_has_pref = if need_profile && has_profile_facts {
        contains_icase(compiled_delta, "[user_profile_state]")
            || contains_icase(compiled_delta, "user:self")
            || has_preference_statement(compiled_delta)
    } else {
        true
    };
    let allow_profile_inject = if open_pref_gate {
        !contains_icase(compiled_delta, "[user_profile_state]")
    } else {
        !delta_has_pref
    };
    if enable_intent_and_profile_gate && allow_profile_inject && has_profile_facts {
        let pv = score_inject_user_profile(signals, has_profile_facts);
        if pv.prob_milli >= 500 && pv.spread_confidence_milli >= PROFILE_INJECT_SPREAD_MIN {
            let mut injected_tokens = 0u32;
            let mut seen_short_ids: Vec<String> = Vec::new();
            let mut seen_bodies: Vec<String> = Vec::new();
            for cand in scoped_profile_lines {
                if !open_pref_gate {
                    let has_new_facet = facets.iter().any(|f| {
                        contains_icase(&cand.line, f) && !contains_icase(compiled_delta, f)
                    });
                    if !has_new_facet {
                        continue;
                    }
                }
                let short_tag = format!("@atom:{}", cand.short_id);
                let wire_tag = format!("[{} ", cand.short_id);
                let already_present = (!cand.short_id.is_empty()
                    && (compiled_prefix.contains(&short_tag)
                        || compiled_delta.contains(&short_tag)
                        || compiled_prefix.contains(&wire_tag)
                        || compiled_delta.contains(&wire_tag)
                        || seen_short_ids.iter().any(|s| s == &cand.short_id)))
                    || compiled_delta.contains(&cand.line)
                    || bitemp_headers
                        .iter()
                        .any(|h| h == &cand.line || h.contains(&short_tag))
                    || seen_bodies.iter().any(|b| b == &cand.body_norm);
                if already_present {
                    continue;
                }
                let tok = estimate_tokens(&cand.line);
                if open_pref_gate {
                    if tok == 0
                        || cand.line.len() > OPEN_PREF_PROFILE_MAX_LINE_BYTES
                        || injected_tokens.saturating_add(tok) > OPEN_PREF_PROFILE_MAX_TOTAL_TOKENS
                    {
                        continue;
                    }
                    out.header_lines.push(cand.line);
                    out.profile_lines_injected = out.profile_lines_injected.saturating_add(1);
                    injected_tokens = injected_tokens.saturating_add(tok);
                    seen_short_ids.push(cand.short_id);
                    seen_bodies.push(cand.body_norm);
                    if out.profile_lines_injected >= OPEN_PREF_PROFILE_MAX_LINES {
                        break;
                    }
                } else if tok <= LEGACY_PROFILE_MAX_LINE_TOKENS {
                    out.header_lines.push(cand.line);
                    out.profile_lines_injected = 1;
                    break;
                }
            }
        }
    }
}
