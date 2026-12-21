use crate::types::{Anchor, Atom, AtomKind, AtomValue, EpistemicTier};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PinnedPartition {
    General,
    UserProfilePreference,
    PinnedRuleSchema,
}

#[inline]
fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    !n.is_empty() && h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[inline]
fn extract_prefixed_session(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    let colon = trimmed.find(':')?;
    let prefix = trimmed.get(..colon)?;
    let is_sess = prefix.eq_ignore_ascii_case("sess")
        || prefix.eq_ignore_ascii_case("session")
        || prefix.eq_ignore_ascii_case("conv")
        || prefix.eq_ignore_ascii_case("thread")
        || prefix.eq_ignore_ascii_case("chat")
        || prefix.eq_ignore_ascii_case("ep")
        || prefix.eq_ignore_ascii_case("episode")
        || prefix.eq_ignore_ascii_case("dialog")
        || prefix.eq_ignore_ascii_case("dialogue");
    if !is_sess {
        return None;
    }
    let rest = trimmed.get(colon + 1..)?;
    if rest.is_empty() {
        return None;
    }
    let end_off = rest.find([':', '/', '#']).unwrap_or(rest.len());
    (end_off > 0)
        .then(|| trimmed.get(..colon + 1 + end_off))
        .flatten()
}

#[must_use]
pub fn atom_session_anchor(atom: &Atom) -> Option<&str> {
    if let Some(s) = atom
        .scope
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(s);
    }
    let primary = match &atom.kind {
        AtomKind::State { subject, .. } => subject.as_str(),
        AtomKind::Operator { domain, .. } => domain.as_str(),
        AtomKind::Guard { target, .. } => target.as_str(),
    };
    extract_prefixed_session(primary).or_else(|| {
        atom.subjects
            .iter()
            .find_map(|s| extract_prefixed_session(s))
    })
}

#[inline]
fn is_pref_slot(slot: &str) -> bool {
    if slot.len() < 4 {
        return false;
    }
    if !slot
        .as_bytes()
        .iter()
        .any(|&b| matches!(b, b'_' | b'-' | b':'))
    {
        let list: &[&str] = match slot.as_bytes().first().map_or(0, u8::to_ascii_lowercase) {
            b'a' => &["allergy", "allergies", "avoid"],
            b'c' => &["constraint", "constraints"],
            b'd' => &["diet", "dietary", "dislike", "dislikes"],
            b'e' => &["editor"],
            b'f' => &["favorite", "favourite"],
            b'h' => &["habit", "habits", "hobby", "hobbies"],
            b'i' => &["interest", "interests"],
            b'l' => &["like", "likes"],
            b'p' => &["pref", "preference", "preferences"],
            b's' => &["style"],
            b't' => &["tone", "taste"],
            b'w' => &["workflow"],
            _ => return false,
        };
        return list.iter().any(|&w| slot.eq_ignore_ascii_case(w));
    }
    const PREF_SLOTS: [&str; 17] = [
        "pref",
        "favorite",
        "favourite",
        "like",
        "dislike",
        "allergy",
        "diet",
        "habit",
        "hobby",
        "interest",
        "style",
        "avoid",
        "constraint",
        "tone",
        "taste",
        "editor",
        "workflow",
    ];
    PREF_SLOTS.iter().any(|n| contains_ascii_icase(slot, n))
}

#[inline]
fn is_explicit_preference_atom(atom: &Atom) -> bool {
    match &atom.kind {
        AtomKind::State { subject, slot, .. } => {
            let subj_hit = matches!(
                subject.as_bytes().first().map(u8::to_ascii_lowercase),
                Some(b'n' | b'p' | b'u')
            ) && (contains_ascii_icase(subject, "nowledge:preference:")
                || subject
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("pref:"))
                || subject
                    .get(..9)
                    .is_some_and(|p| p.eq_ignore_ascii_case("user:pref")));
            subj_hit || is_pref_slot(slot)
        }
        AtomKind::Guard { target, .. } => {
            matches!(
                target.as_bytes().first().map(u8::to_ascii_lowercase),
                Some(b'n' | b'p')
            ) && (contains_ascii_icase(target, "nowledge:preference:")
                || target
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("pref:")))
        }
        AtomKind::Operator { .. } => false,
    }
}

#[inline]
fn has_implicit_preference_phrase(text: &str) -> bool {
    if text.len() < 5 {
        return false;
    }
    const CJK_PHRASES: [&str; 6] = ["偏好", "喜欢", "不喜欢", "忌口", "过敏", "习惯"];
    let mut prev = "";
    for raw in text.split_whitespace() {
        let w = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '\'');
        if w.len() >= 4 {
            let hit = match w.as_bytes().first().map_or(0, u8::to_ascii_lowercase) {
                b'a' => w.eq_ignore_ascii_case("allergic") || w.eq_ignore_ascii_case("avoid"),
                b'd' => {
                    w.get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case("dislike"))
                        || w.eq_ignore_ascii_case("dairy-free")
                }
                b'e' => w.eq_ignore_ascii_case("enjoy") || w.eq_ignore_ascii_case("enjoys"),
                b'f' => w.eq_ignore_ascii_case("favorite") || w.eq_ignore_ascii_case("favourite"),
                b'g' => w.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("gluten")),
                b'h' => w.eq_ignore_ascii_case("hate") || w.eq_ignore_ascii_case("halal"),
                b'i' => w.eq_ignore_ascii_case("intolerant"),
                b'k' => w.eq_ignore_ascii_case("kosher"),
                b'n' => w.eq_ignore_ascii_case("nut-free"),
                b'p' => w.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("prefer")),
                b'v' => w.eq_ignore_ascii_case("vegetarian") || w.eq_ignore_ascii_case("vegan"),
                _ => false,
            };
            if hit {
                return true;
            }
        }
        if !prev.is_empty() {
            let pair = (w.eq_ignore_ascii_case("than") && prev.eq_ignore_ascii_case("rather"))
                || (w.eq_ignore_ascii_case("of") && prev.eq_ignore_ascii_case("instead"))
                || (w.eq_ignore_ascii_case("use")
                    && (prev.eq_ignore_ascii_case("always")
                        || prev.eq_ignore_ascii_case("never")
                        || prev.eq_ignore_ascii_case("only")))
                || (w.eq_ignore_ascii_case("like")
                    && (prev.eq_ignore_ascii_case("don't")
                        || prev.eq_ignore_ascii_case("not")
                        || prev.eq_ignore_ascii_case("i")));
            if pair {
                return true;
            }
        }
        prev = w;
    }
    !text.is_ascii() && CJK_PHRASES.iter().any(|p| text.contains(p))
}

#[must_use]
pub fn is_preference_atom(atom: &Atom) -> bool {
    if is_explicit_preference_atom(atom) {
        return true;
    }
    match &atom.kind {
        AtomKind::State {
            value: AtomValue::Literal(lit),
            ..
        } => has_implicit_preference_phrase(lit),
        AtomKind::Guard { rule, redirect, .. } => {
            has_implicit_preference_phrase(rule)
                || redirect
                    .as_deref()
                    .is_some_and(has_implicit_preference_phrase)
        }
        AtomKind::State { .. } | AtomKind::Operator { .. } => false,
    }
}

#[must_use]
pub fn extract_date_marker(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() < 10 {
        return None;
    }
    for (pos, &c) in b.iter().enumerate() {
        if (c != b'-' && c != b'/') || pos < 4 || pos + 6 > b.len() {
            continue;
        }
        if b.get(pos + 3) != Some(&c) {
            continue;
        }
        let start = pos - 4;
        if b.get(start..pos)
            .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
            && b.get(pos + 1..pos + 3)
                .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
            && b.get(pos + 4..pos + 6)
                .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
        {
            return s.get(start..start + 10);
        }
    }
    None
}

#[inline]
fn has_month_day_marker(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 5 {
        return false;
    }
    const MONTHS: [&[u8]; 12] = [
        b"january",
        b"february",
        b"march",
        b"april",
        b"may",
        b"june",
        b"july",
        b"august",
        b"september",
        b"october",
        b"november",
        b"december",
    ];
    for (pos, &c) in b.iter().enumerate() {
        if c != b' ' || pos < 3 || !b.get(pos + 1).is_some_and(u8::is_ascii_digit) {
            continue;
        }
        if MONTHS.iter().any(|m| {
            pos >= m.len()
                && b.get(pos - m.len()..pos)
                    .is_some_and(|p| p.eq_ignore_ascii_case(m))
        }) {
            return true;
        }
    }
    false
}

#[inline]
#[must_use]
pub fn has_active_ttl_anchor(atom: &Atom) -> bool {
    atom.anchors
        .iter()
        .any(|a| matches!(a, Anchor::LeaseUntilMs { .. }))
}

#[must_use]
pub fn atom_temporal_anchor(atom: &Atom) -> Option<&str> {
    match &atom.kind {
        AtomKind::State {
            subject,
            value: AtomValue::Literal(lit),
            ..
        } => extract_date_marker(lit).or_else(|| extract_date_marker(subject)),
        AtomKind::State { subject, .. } => extract_date_marker(subject),
        AtomKind::Guard { target, rule, .. } => {
            extract_date_marker(rule).or_else(|| extract_date_marker(target))
        }
        AtomKind::Operator { domain, .. } => extract_date_marker(domain),
    }
}

#[must_use]
pub fn is_temporal_or_ttl_atom(atom: &Atom) -> bool {
    const TEMP_SLOTS: [&str; 21] = [
        "date",
        "time",
        "when",
        "schedule",
        "deadline",
        "ttl",
        "lease",
        "valid_until",
        "expires",
        "expiry",
        "timeline",
        "milestone",
        "chronolog",
        "history",
        "order",
        "event",
        "started",
        "finished",
        "completed",
        "updated",
        "window",
    ];
    if has_active_ttl_anchor(atom) {
        return true;
    }
    match &atom.kind {
        AtomKind::State { slot, value, .. } => {
            let slot_hit = !matches!(
                slot.as_str(),
                "note"
                    | "summary"
                    | "value"
                    | "body"
                    | "text"
                    | "spec"
                    | "refs"
                    | "status"
                    | "current"
                    | "content"
                    | "data"
                    | "info"
                    | "fact"
                    | "entry"
                    | "record"
                    | "result"
            ) && TEMP_SLOTS.iter().any(|n| contains_ascii_icase(slot, n));
            slot_hit
                || matches!(
                    value,
                    AtomValue::Literal(lit)
                        if extract_date_marker(lit).is_some() || has_month_day_marker(lit)
                )
        }
        AtomKind::Guard { rule, .. } => {
            extract_date_marker(rule).is_some() || has_month_day_marker(rule)
        }
        AtomKind::Operator { .. } => false,
    }
}

#[inline]
fn is_rule_schema_slot(slot: &str) -> bool {
    const RULE_SLOTS: [&str; 14] = [
        "rule",
        "schema",
        "policy",
        "format",
        "template",
        "few_shot",
        "fewshot",
        "example",
        "demonstration",
        "instruction",
        "protocol",
        "rubric",
        "output_spec",
        "constraint_rule",
    ];
    RULE_SLOTS.iter().any(|n| contains_ascii_icase(slot, n))
}

#[inline]
fn is_rule_schema_subject(subject: &str) -> bool {
    const RULE_PREFS: [&str; 11] = [
        "rule:",
        "schema:",
        "policy:",
        "ttl:",
        "nowledge:rule:",
        "policy:nowledge:",
        "prompt:",
        "demo:",
        "fewshot:",
        "few_shot:",
        "instruction:",
    ];
    RULE_PREFS.iter().any(|p| {
        subject
            .get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p))
    })
}

#[inline]
fn has_rule_schema_phrase(text: &str) -> bool {
    const PHRASES: [&str; 8] = [
        "always respond",
        "output format",
        "json schema",
        "rule:",
        "few-shot",
        "example:",
        "must follow",
        "when asked",
    ];
    text.len() >= 5 && PHRASES.iter().any(|p| contains_ascii_icase(text, p))
}

#[inline]
fn is_profile_trait_slot(slot: &str) -> bool {
    const TRAIT_SLOTS: [&str; 16] = [
        "residence",
        "location",
        "home",
        "city",
        "career",
        "job",
        "occupation",
        "role",
        "family",
        "spouse",
        "partner",
        "pet",
        "lifestyle",
        "bio",
        "trait",
        "background",
    ];
    TRAIT_SLOTS.iter().any(|n| contains_ascii_icase(slot, n))
}

#[inline]
fn is_profile_subject(subject: &str) -> bool {
    const PREFS: [&str; 5] = [
        "user:",
        "profile:",
        "persona:",
        "pref:",
        "nowledge:preference:",
    ];
    PREFS.iter().any(|p| {
        subject
            .get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p))
    })
}

#[must_use]
pub fn classify_pinned_partition(atom: &Atom) -> PinnedPartition {
    match &atom.kind {
        AtomKind::Operator { .. } => PinnedPartition::PinnedRuleSchema,
        AtomKind::Guard { target, rule, .. } => {
            if is_explicit_preference_atom(atom) {
                PinnedPartition::UserProfilePreference
            } else if is_rule_schema_subject(target)
                || has_rule_schema_phrase(rule)
                || atom.is_hard_pin()
            {
                PinnedPartition::PinnedRuleSchema
            } else if is_preference_atom(atom) {
                PinnedPartition::UserProfilePreference
            } else {
                PinnedPartition::PinnedRuleSchema
            }
        }
        AtomKind::State {
            subject,
            slot,
            value,
            ..
        } => {
            if is_rule_schema_subject(subject)
                || is_rule_schema_slot(slot)
                || matches!(value, AtomValue::Literal(lit) if has_rule_schema_phrase(lit))
            {
                PinnedPartition::PinnedRuleSchema
            } else if is_preference_atom(atom)
                || is_profile_subject(subject)
                || is_profile_trait_slot(slot)
            {
                PinnedPartition::UserProfilePreference
            } else {
                PinnedPartition::General
            }
        }
    }
}

#[must_use]
pub fn is_rule_schema_atom(atom: &Atom) -> bool {
    classify_pinned_partition(atom) == PinnedPartition::PinnedRuleSchema
}

#[must_use]
pub fn atom_signal_boost_milli(
    atom: &Atom,
    pref_intent: bool,
    temp_intent: bool,
    has_query_signal: bool,
) -> u64 {
    atom_signal_boost_with_rule_milli(atom, pref_intent, temp_intent, false, has_query_signal)
}

#[must_use]
pub fn atom_signal_boost_with_rule_milli(
    atom: &Atom,
    pref_intent: bool,
    temp_intent: bool,
    rule_intent: bool,
    has_query_signal: bool,
) -> u64 {
    let partition = classify_pinned_partition(atom);
    atom_signal_boost_with_partition_milli(
        atom,
        partition,
        pref_intent,
        temp_intent,
        rule_intent,
        has_query_signal,
    )
}

#[must_use]
pub fn atom_signal_boost_with_partition_milli(
    atom: &Atom,
    partition: PinnedPartition,
    pref_intent: bool,
    temp_intent: bool,
    rule_intent: bool,
    has_query_signal: bool,
) -> u64 {
    let partition_match = (pref_intent && partition == PinnedPartition::UserProfilePreference)
        || (rule_intent && partition == PinnedPartition::PinnedRuleSchema);
    if !has_query_signal && !partition_match {
        return 0;
    }
    let mut boost = 0u64;
    if pref_intent {
        let explicit_pref = is_explicit_preference_atom(atom);
        let implicit_pref = !explicit_pref && is_preference_atom(atom);
        if explicit_pref {
            boost = boost.saturating_add(45_000);
        } else if implicit_pref
            || partition == PinnedPartition::UserProfilePreference
            || matches!(atom.kind, AtomKind::Guard { .. })
        {
            boost = boost.saturating_add(42_000);
        }
        if atom.tier == EpistemicTier::E3Axiom
            && (explicit_pref
                || implicit_pref
                || partition == PinnedPartition::UserProfilePreference)
        {
            boost = boost.saturating_add(5_000);
        }
    } else if is_explicit_preference_atom(atom) {
        boost = boost.saturating_add(1_800);
    }
    if rule_intent && partition == PinnedPartition::PinnedRuleSchema {
        boost = boost.saturating_add(48_000);
        if atom.tier == EpistemicTier::E3Axiom || atom.is_hard_pin() {
            boost = boost.saturating_add(6_000);
        }
    }
    if has_active_ttl_anchor(atom) {
        boost = boost.saturating_add(if temp_intent { 7_500 } else { 3_500 });
    } else if temp_intent && is_temporal_or_ttl_atom(atom) {
        boost = boost.saturating_add(6_500);
    }
    boost
}
