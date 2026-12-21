use norma_core::fxhash::FxHashMap;
use norma_core::{Atom, AtomKind, AtomValue, hash_term_u64, normalize_entity_alias};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED};

use super::score_table::{CandScore, ScoreTable};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnRole {
    User,
    Assistant,
    Other,
}

#[inline]
fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

#[inline]
fn contains_icase(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    !nb.is_empty()
        && nb.len() <= hb.len()
        && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

#[inline]
pub(crate) fn strip_tile_suffix(slot: &str) -> Option<&str> {
    let b = slot.as_bytes();
    if b.len() < 6 {
        return None;
    }
    let split = b.len() - 5;
    if b.get(split..split + 2) == Some(b"_t")
        && b.get(split + 2..)
            .is_some_and(|d| d.len() == 3 && d.iter().all(u8::is_ascii_digit))
    {
        slot.get(..split)
    } else {
        None
    }
}

pub(crate) fn detect_atom_role(atom: &Atom) -> TurnRole {
    let AtomKind::State {
        subject,
        slot,
        value: AtomValue::Literal(text),
        ..
    } = &atom.kind
    else {
        return TurnRole::Other;
    };
    let head = text.get(..floor_char_boundary(text, 96)).unwrap_or("");
    if contains_icase(head, "| user]")
        || contains_icase(head, "[user]")
        || contains_icase(head, "user:")
        || contains_icase(slot, "user")
        || contains_icase(subject, ":user")
        || contains_icase(subject, "_user")
    {
        return TurnRole::User;
    }
    if contains_icase(head, "| assistant]")
        || contains_icase(head, "[assistant]")
        || contains_icase(head, "assistant:")
        || contains_icase(slot, "assistant")
        || contains_icase(subject, ":assistant")
        || contains_icase(subject, "_assistant")
    {
        return TurnRole::Assistant;
    }
    TurnRole::Other
}

pub(crate) fn resolve_atom_role(soa: &SpaceSoaArena, ep: &EpistemicState, atom: &Atom) -> TurnRole {
    let direct = detect_atom_role(atom);
    if direct != TurnRole::Other {
        return direct;
    }
    let AtomKind::State { subject, slot, .. } = &atom.kind else {
        return TurnRole::Other;
    };
    let Some(base_slot) = strip_tile_suffix(slot) else {
        return TurnRole::Other;
    };
    if slot.ends_with("_t000") {
        return TurnRole::Other;
    }
    let norm = normalize_entity_alias(subject);
    let key = if norm.is_empty() {
        subject.trim().to_ascii_lowercase()
    } else {
        norm
    };
    let sh = hash_term_u64(&key);
    let mut found = TurnRole::Other;
    soa.visit_subject_docs(sh, |doc_id| {
        if found != TurnRole::Other {
            return;
        }
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            return;
        }
        if let Some(cand) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State {
                subject: s2,
                slot: sl2,
                ..
            } = &cand.kind
            && s2 == subject
            && sl2.strip_suffix("_t000") == Some(base_slot)
        {
            found = detect_atom_role(cand);
        }
    });
    found
}

pub(super) fn atom_session_key<'a>(
    soa: &'a SpaceSoaArena,
    doc_id: DocId,
    atom: &'a Atom,
) -> &'a str {
    if let Some(s) = atom
        .scope
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s;
    }
    let es = soa.session_str(doc_id);
    if es != "default" {
        return es;
    }
    if let AtomKind::State {
        subject,
        value: AtomValue::Literal(text),
        ..
    } = &atom.kind
    {
        if let Some(rest) = subject
            .strip_prefix("turn:")
            .or_else(|| subject.strip_prefix("session:"))
            .or_else(|| subject.strip_prefix("sess:"))
        {
            let seg = rest.split(':').next().unwrap_or(rest).trim();
            if !seg.is_empty() {
                return seg;
            }
        }
        let trimmed = text.trim_start();
        if trimmed.starts_with('[')
            && let Some(close) = trimmed.find(']')
            && close > 1
            && close < 96
            && let Some(inner) = trimmed.get(1..close)
        {
            let mut parts = inner.split('|');
            let _first = parts.next();
            if let Some(second) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
                return second;
            }
        }
    }
    "default"
}

pub(crate) fn query_targets_assistant(query: &str) -> bool {
    let has_you = contains_icase(query, "you");
    let has_zh_ni = !query.is_ascii() && query.contains('你');
    if !has_you && !has_zh_ni && !contains_icase(query, "prev") && !contains_icase(query, "we ") {
        return false;
    }
    if has_you {
        const DIRECT: [&str; 38] = [
            "you mentioned",
            "you recommended",
            "you provided",
            "you suggested",
            "you gave",
            "you listed",
            "you shared",
            "you said",
            "you told",
            "you wrote",
            "you referred",
            "you were referring",
            "you made",
            "you offered",
            "you explained",
            "you described",
            "you named",
            "you brought up",
            "you outlined",
            "you highlighted",
            "your recommendation",
            "your suggestion",
            "your list",
            "your response",
            "your answer",
            "your reply",
            "your previous",
            "your explanation",
            "your advice",
            "your move",
            "list you",
            "recipes you",
            "books you",
            "brands you",
            "resources you",
            "jobs you",
            "websites you",
            "move you",
        ];
        if DIRECT.iter().any(|p| contains_icase(query, p)) {
            return true;
        }
    }
    if has_zh_ni {
        const ZH: [&str; 7] = [
            "你之前提到",
            "你推荐",
            "你列出",
            "你给的",
            "你说的",
            "你的建议",
            "你的回答",
        ];
        if ZH.iter().any(|p| query.contains(p)) {
            return true;
        }
    }
    let has_prev_ctx = contains_icase(query, "previous conversation")
        || contains_icase(query, "previous chat")
        || contains_icase(query, "our previous")
        || contains_icase(query, "we discussed")
        || contains_icase(query, "we talked");
    if !has_prev_ctx {
        return false;
    }
    contains_icase(query, "remind me")
        || contains_icase(query, "follow up on")
        || contains_icase(query, "going through our")
        || contains_icase(query, "looking back at")
}

fn has_url_or_domain(text: &str) -> bool {
    const MARKERS: [&str; 9] = [
        "http://", "https://", "www.", ".org", ".com", ".edu", ".gov", ".io", ".net",
    ];
    MARKERS.iter().any(|m| contains_icase(text, m))
}

fn has_list_items(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        let at_line_start = i == 0 || bytes[i - 1] == b'\n';
        if !at_line_start {
            continue;
        }
        if let Some(rest) = text.get(i..) {
            let t = rest.trim_start_matches(' ');
            if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("• ") {
                return true;
            }
            let digits = t.bytes().take_while(u8::is_ascii_digit).count();
            if (1..=2).contains(&digits)
                && matches!(t.as_bytes().get(digits), Some(b'.' | b')'))
                && t.as_bytes().get(digits + 1) == Some(&b' ')
            {
                return true;
            }
        }
    }
    false
}

fn has_proper_noun_or_quoted_detail(text: &str) -> bool {
    if text.contains("**") {
        return true;
    }
    let mut cap_mid = 0usize;
    let mut prev_sent_end = true;
    for raw in text.split_whitespace() {
        let cleaned = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '.');
        if !prev_sent_end
            && cleaned.len() >= 3
            && cleaned.is_ascii()
            && cleaned
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_uppercase())
            && cleaned.bytes().any(|b| b.is_ascii_lowercase())
        {
            cap_mid += 1;
            if cap_mid >= 2 {
                return true;
            }
        }
        prev_sent_end = raw.ends_with(['.', '!', '?', ':', ']']);
    }
    false
}

pub(crate) fn assistant_tail_detail_bonus(text: &str, is_tail_tile: bool) -> u32 {
    let mut bonus = 0u32;
    if has_url_or_domain(text) {
        bonus = bonus.saturating_add(320);
    }
    if has_list_items(text) {
        bonus = bonus.saturating_add(260);
    }
    if has_proper_noun_or_quoted_detail(text) {
        bonus = bonus.saturating_add(180);
    }
    if is_tail_tile && bonus > 0 {
        bonus = bonus.saturating_add(240);
    }
    bonus
}

pub(super) fn apply_assistant_query_boosts(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    scores: &mut ScoreTable,
) {
    if !query_targets_assistant(query) || scores.is_empty() || scores.len() > 2_048 {
        return;
    }
    let mut updates: Vec<(DocId, u32)> = Vec::new();
    scores.for_each(|doc_id, _| {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && resolve_atom_role(soa, ep, atom) == TurnRole::Assistant
            && let AtomKind::State {
                slot,
                value: AtomValue::Literal(text),
                ..
            } = &atom.kind
        {
            let is_tail = strip_tile_suffix(slot).is_some() && !slot.ends_with("_t000");
            let add_sem = 450_u32.saturating_add(assistant_tail_detail_bonus(text, is_tail));
            updates.push((doc_id, add_sem));
        }
    });
    for (doc_id, add_sem) in updates {
        let sc = scores.entry_mut(doc_id);
        sc.sem_milli = sc.sem_milli.saturating_add(add_sem);
    }
}

pub(super) fn dedup_assistant_tiles(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    ranked: Vec<(DocId, CandScore)>,
    query: &str,
) -> Vec<(DocId, CandScore)> {
    if ranked.len() <= 1 {
        return ranked;
    }
    let target_asst = query_targets_assistant(query);
    let max_per_monologue: usize = if target_asst { 4 } else { 1 };
    let mut seen_asst_tile: FxHashMap<(&str, &str, &str), usize> = FxHashMap::default();
    let mut out = Vec::with_capacity(ranked.len());
    for item in ranked {
        if let Some(atom) = soa.atom_id_at(item.0).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State { subject, slot, .. } = &atom.kind
            && let Some(base_slot) = strip_tile_suffix(slot)
            && resolve_atom_role(soa, ep, atom) == TurnRole::Assistant
        {
            let sess = atom_session_key(soa, item.0, atom);
            let cnt = seen_asst_tile
                .entry((sess, subject.as_str(), base_slot))
                .or_insert(0);
            if *cnt >= max_per_monologue {
                continue;
            }
            *cnt += 1;
        }
        out.push(item);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_query_detection_and_tail_detail_bonus() {
        assert!(query_targets_assistant(
            "We discussed how to calibrate the harbor gauge. Which tide table is on the website you mentioned?"
        ));
        assert!(query_targets_assistant(
            "Which lighthouse occupied the 7th position on the route list you provided?"
        ));
        assert!(!query_targets_assistant(
            "How many days went into my survey of the copper shoals?"
        ));
        let url_tail = assistant_tail_detail_bonus("2. tides.example.org: Gauge readings.", true);
        let plain_head = assistant_tail_detail_bonus("Sure, here is an overview.", false);
        assert!(url_tail > plain_head + 400);
    }
}
