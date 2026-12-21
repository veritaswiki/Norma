use crate::fxhash::FxHashSet;
use crate::types::ScopeKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SupersededSourceSpan {
    pub turn_doc_id: u32,
    pub byte_start: u16,
    pub byte_end: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedEavFact {
    pub subject: String,
    pub canonical_subject: String,
    pub slot: String,
    pub value: String,
    pub byte_start: u16,
    pub byte_end: u16,
    pub is_user_background: bool,
    pub valid_from_day: Option<i32>,
}

#[must_use]
pub fn canonicalize_eav_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

#[must_use]
pub fn compute_eav_slot_key(
    space_id: &str,
    scope: &ScopeKey,
    canonical_subject: &str,
    canonical_slot: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"norma.v3.eav.slot.v1\0");
    hasher.update(space_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(scope.workspace.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(scope.repo.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(scope.task.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical_subject.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical_slot.as_bytes());
    let hex = hasher.finalize().to_hex();
    let short = hex.as_str().get(..24).unwrap_or(hex.as_str());
    format!("eav:{short}")
}

fn clause_slices(text: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    for (idx, ch) in text.char_indices() {
        let next = idx + ch.len_utf8();
        let is_break = matches!(ch, '\n' | ';' | '!' | '?' | '。' | '！' | '？' | '；')
            || (ch == '.'
                && bytes
                    .get(next)
                    .is_none_or(|&n| n == b' ' || n == b'\n' || n == b'\r' || n == b'\t'));
        if is_break {
            if let Some(seg) = text.get(start..next) {
                let trimmed = seg.trim();
                if !trimmed.is_empty() {
                    let lead = seg.len().saturating_sub(seg.trim_start().len());
                    let s = start + lead;
                    let e = s + trimmed.len();
                    out.push((s, e, trimmed));
                }
            }
            start = next;
        }
    }
    if start < text.len()
        && let Some(seg) = text.get(start..)
    {
        let trimmed = seg.trim();
        if !trimmed.is_empty() {
            let lead = seg.len().saturating_sub(seg.trim_start().len());
            let s = start + lead;
            let e = s + trimmed.len();
            out.push((s, e, trimmed));
        }
    }
    out
}

fn strip_header_prefix_len(clause: &str) -> usize {
    let trimmed = clause.trim_start();
    let lead = clause.len().saturating_sub(trimmed.len());
    if trimmed.starts_with('[')
        && let Some(end) = trimmed.find(']')
        && end < 160
    {
        let after = trimmed.get(end + 1..).unwrap_or("");
        let extra = after.len().saturating_sub(after.trim_start().len());
        return lead + end + 1 + extra;
    }
    lead
}

pub(super) fn clean_value(raw: &str) -> String {
    let mut s = raw.trim();
    for stop in [
        " because ",
        " since ",
        " although ",
        " while ",
        " which ",
        " and my ",
        " and i ",
        " but ",
    ] {
        if let Some(pos) = s.to_ascii_lowercase().find(stop)
            && let Some(prefix) = s.get(..pos)
        {
            s = prefix.trim();
        }
    }
    s.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ','
                | ';'
                | '!'
                | '?'
                | '"'
                | '\''
                | ' '
                | '。'
                | '，'
                | '；'
                | '！'
                | '？'
                | '“'
                | '”'
                | '「'
                | '」'
        )
    })
    .to_owned()
}

fn clean_subject_before(before: &str) -> String {
    let mut s = before.trim();
    for sep in [',', ':', '-', '(', ';'] {
        if let Some(pos) = s.rfind(sep)
            && let Some(tail) = s.get(pos + 1..)
        {
            let t = tail.trim();
            if t.len() >= 2 {
                s = t;
            }
        }
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let take_start = words.len().saturating_sub(6);
    let mut tail = words.get(take_start..).unwrap_or(&[]).join(" ");
    for lead in [
        "actually ",
        "now ",
        "currently ",
        "recently ",
        "update ",
        "note that ",
        "remember that ",
        "the sport of ",
    ] {
        if tail.to_ascii_lowercase().starts_with(lead)
            && let Some(rest) = tail.get(lead.len()..)
        {
            tail = rest.trim().to_owned();
        }
    }
    tail.trim_matches(|c: char| matches!(c, '"' | '\'' | ' ' | '.' | ','))
        .to_owned()
}

fn parse_number_token(tok: &str) -> Option<String> {
    let cleaned = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ',' && c != '.');
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if let Some(num_part) = lower.strip_suffix('k')
        && let Ok(v) = num_part.replace(',', "").parse::<f64>()
        && v > 0.0
    {
        return Some(format!("{}", (v * 1000.0).round() as u64));
    }
    let digits = lower.replace(',', "");
    if digits.chars().all(|c| c.is_ascii_digit()) && !digits.is_empty() {
        return Some(digits);
    }
    None
}

fn extract_pages_read(
    body: &str,
    body_lower: &str,
    turn_quoted_hint: Option<&str>,
    abs_start: usize,
    abs_end: usize,
    anchor_day: Option<i32>,
    out: &mut Vec<ExtractedEavFact>,
) {
    if !body_lower.contains("page") {
        return;
    }
    let words: Vec<&str> = body.split_whitespace().collect();
    let mut found_num: Option<String> = None;
    let mut book_hint: Option<String> = None;

    for (i, &w) in words.iter().enumerate() {
        let wl = w.to_ascii_lowercase();
        let wl_clean = wl.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if (wl_clean == "page" || wl_clean == "pages")
            && i + 1 < words.len()
            && let Some(n) = parse_number_token(words.get(i + 1).copied().unwrap_or(""))
        {
            found_num = Some(n);
        }
        if (wl_clean == "page" || wl_clean == "pages")
            && i > 0
            && let Some(n) = parse_number_token(words.get(i - 1).copied().unwrap_or(""))
        {
            found_num = Some(n);
        }
    }

    if let Some(q1) = body.find('\'').or_else(|| body.find('"'))
        && let Some(delim) = body.as_bytes().get(q1).copied()
        && let Some(after) = body.get(q1 + 1..)
        && let Some(q2) = after.find(delim as char)
        && let Some(quoted) = after.get(..q2)
        && quoted.len() >= 4
    {
        book_hint = Some(quoted.trim().to_owned());
    } else if let Some(pos) = body_lower
        .find("pages of ")
        .or_else(|| body_lower.find("page of "))
    {
        let offset = if body_lower
            .get(pos..)
            .is_some_and(|s| s.starts_with("pages of "))
        {
            9
        } else {
            8
        };
        if let Some(rest) = body.get(pos + offset..) {
            let candidate = clean_value(rest);
            if candidate.len() >= 3 {
                book_hint = Some(candidate);
            }
        }
    }

    if let Some(num) = found_num {
        let subj = book_hint
            .or_else(|| turn_quoted_hint.map(str::to_owned))
            .unwrap_or_else(|| "current_book".to_owned());
        let canon = canonicalize_eav_key(&subj);
        if !canon.is_empty() {
            out.push(ExtractedEavFact {
                subject: subj,
                canonical_subject: canon,
                slot: "pages_read".to_owned(),
                value: num,
                byte_start: u16::try_from(abs_start).unwrap_or(u16::MAX),
                byte_end: u16::try_from(abs_end).unwrap_or(u16::MAX),
                is_user_background: false,
                valid_from_day: anchor_day,
            });
        }
    }
}

fn extract_followers_count(
    body: &str,
    body_lower: &str,
    abs_start: usize,
    abs_end: usize,
    anchor_day: Option<i32>,
    out: &mut Vec<ExtractedEavFact>,
) {
    if !body_lower.contains("follower") {
        return;
    }
    let words: Vec<&str> = body.split_whitespace().collect();
    let mut count: Option<String> = None;
    for (i, &w) in words.iter().enumerate() {
        let wl = w.to_ascii_lowercase();
        if wl.starts_with("follower") {
            if i > 0
                && let Some(n) = parse_number_token(words.get(i - 1).copied().unwrap_or(""))
            {
                count = Some(n);
                break;
            }
            if i >= 2
                && let Some(n) = parse_number_token(words.get(i - 2).copied().unwrap_or(""))
            {
                count = Some(n);
                break;
            }
            if i + 1 < words.len()
                && let Some(n) = parse_number_token(words.get(i + 1).copied().unwrap_or(""))
            {
                count = Some(n);
                break;
            }
        }
    }
    if let Some(num) = count {
        let platform = if body_lower.contains("instagram") {
            "instagram"
        } else if body_lower.contains("twitter") || body_lower.contains(" x ") {
            "twitter"
        } else if body_lower.contains("tiktok") {
            "tiktok"
        } else if body_lower.contains("youtube") {
            "youtube"
        } else {
            "social"
        };
        out.push(ExtractedEavFact {
            subject: platform.to_owned(),
            canonical_subject: platform.to_owned(),
            slot: "followers_count".to_owned(),
            value: num,
            byte_start: u16::try_from(abs_start).unwrap_or(u16::MAX),
            byte_end: u16::try_from(abs_end).unwrap_or(u16::MAX),
            is_user_background: false,
            valid_from_day: anchor_day,
        });
    }
}

const RELATION_PATTERNS: &[(&str, &str)] = &[
    (" is famous for ", "famous_for"),
    (" was famous for ", "famous_for"),
    (" is best known for ", "famous_for"),
    (" is known for ", "famous_for"),
    (" is renowned for ", "famous_for"),
    (" is associated with the sport of ", "sport_associated"),
    (" was associated with the sport of ", "sport_associated"),
    (" is associated with ", "associated_with"),
    (" was associated with ", "associated_with"),
    (" plays the sport of ", "sport_associated"),
    (" played the sport of ", "sport_associated"),
    (" competes in ", "sport_associated"),
    (" competed in ", "sport_associated"),
    (" originated in ", "origin_continent"),
    (" originally hails from ", "origin_continent"),
    (" hails from ", "origin_continent"),
    (" is a citizen of ", "country_of_citizenship"),
    (" holds citizenship in ", "country_of_citizenship"),
    (" nationality is ", "country_of_citizenship"),
    (" moved to ", "residence"),
    (" relocated to ", "residence"),
    (" now lives in ", "residence"),
    (" lives in ", "residence"),
    (" live in ", "residence"),
    (" was promoted to ", "job_role"),
    (" got promoted to ", "job_role"),
    (" now works as ", "job_role"),
    (" works as ", "job_role"),
    (" work as ", "job_role"),
    (" works at ", "employer"),
    (" work at ", "employer"),
    (" is headquartered in ", "headquarters"),
    (" is the capital of ", "capital_of"),
    (" is married to ", "spouse"),
    (" follows the religion of ", "religion"),
    (" practices ", "religion"),
    (" speaks ", "language_spoken"),
    (" subscribed to ", "active_subscription"),
    (" switched to ", "active_subscription"),
];

fn is_first_person_subject(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "i" | "i'm" | "i am" | "i've" | "i have" | "my" | "me" | "we"
    )
}

fn extract_relation_patterns(
    body: &str,
    body_lower: &str,
    abs_start: usize,
    abs_end: usize,
    anchor_day: Option<i32>,
    out: &mut Vec<ExtractedEavFact>,
) {
    let padded_lower = format!(" {body_lower} ");
    let mut matched_slots: FxHashSet<&str> = FxHashSet::default();
    for &(pat, slot) in RELATION_PATTERNS {
        if matched_slots.contains(slot) {
            continue;
        }
        if let Some(pos) = padded_lower.find(pat) {
            let before_end = pos.saturating_sub(1).min(body.len());
            let after_start = (pos + pat.len()).saturating_sub(1).min(body.len());
            let Some(before) = body.get(..before_end) else {
                continue;
            };
            let Some(after) = body.get(after_start..) else {
                continue;
            };
            let raw_val = clean_value(after);
            if raw_val.len() < 2 || raw_val.len() > 96 {
                continue;
            }
            let raw_subj = clean_subject_before(before);
            let is_self = raw_subj.is_empty() || is_first_person_subject(&raw_subj);
            let subject = if is_self {
                "user:self".to_owned()
            } else {
                raw_subj
            };
            let canon_subj = if is_self {
                "user:self".to_owned()
            } else {
                canonicalize_eav_key(&subject)
            };
            if canon_subj.is_empty() {
                continue;
            }
            matched_slots.insert(slot);
            out.push(ExtractedEavFact {
                subject,
                canonical_subject: canon_subj,
                slot: slot.to_owned(),
                value: raw_val,
                byte_start: u16::try_from(abs_start).unwrap_or(u16::MAX),
                byte_end: u16::try_from(abs_end).unwrap_or(u16::MAX),
                is_user_background: is_self,
                valid_from_day: anchor_day,
            });
        }
    }
    if !body.is_ascii() {
        extract_cjk_relation_patterns(
            body,
            abs_start,
            abs_end,
            anchor_day,
            &mut matched_slots,
            out,
        );
    }
}

const CJK_RELATION_PATTERNS: &[(&str, &str)] = &[
    ("搬到了", "residence"),
    ("搬去", "residence"),
    ("搬到", "residence"),
    ("居住在", "residence"),
    ("住在", "residence"),
    ("现在住在", "residence"),
    ("毕业于", "education"),
    ("就职于", "employer"),
    ("工作于", "employer"),
    ("正在学习", "language_learning"),
    ("在学", "language_learning"),
    ("偏好", "preference"),
];

fn extract_cjk_relation_patterns(
    body: &str,
    abs_start: usize,
    abs_end: usize,
    anchor_day: Option<i32>,
    matched_slots: &mut FxHashSet<&str>,
    out: &mut Vec<ExtractedEavFact>,
) {
    for &(pat, slot) in CJK_RELATION_PATTERNS {
        if matched_slots.contains(slot) {
            continue;
        }
        let Some(pos) = body.find(pat) else {
            continue;
        };
        let Some(before) = body.get(..pos) else {
            continue;
        };
        let Some(after) = body.get(pos + pat.len()..) else {
            continue;
        };
        let raw_val = clean_value(after);
        if raw_val.chars().count() < 2 || raw_val.len() > 96 {
            continue;
        }
        let trimmed_before = before
            .trim()
            .rsplit(['，', '、', ',', ':', '：', ' '])
            .next()
            .unwrap_or("")
            .trim();
        let is_self = trimmed_before.is_empty() || matches!(trimmed_before, "我" | "我们" | "本人");
        let subject = if is_self {
            "user:self".to_owned()
        } else {
            trimmed_before.to_owned()
        };
        let canon_subj = if is_self {
            "user:self".to_owned()
        } else {
            canonicalize_eav_key(&subject)
        };
        if canon_subj.is_empty() {
            continue;
        }
        matched_slots.insert(slot);
        out.push(ExtractedEavFact {
            subject,
            canonical_subject: canon_subj,
            slot: slot.to_owned(),
            value: raw_val,
            byte_start: u16::try_from(abs_start).unwrap_or(u16::MAX),
            byte_end: u16::try_from(abs_end).unwrap_or(u16::MAX),
            is_user_background: is_self || slot == "language_learning" || slot == "preference",
            valid_from_day: anchor_day,
        });
    }
}

fn extract_turn_quoted_title(text: &str) -> Option<&str> {
    for delim in ['"', '\''] {
        if let Some(q1) = text.find(delim)
            && let Some(after) = text.get(q1 + 1..)
            && let Some(q2) = after.find(delim)
            && let Some(q) = after.get(..q2).map(str::trim)
            && q.len() >= 4
            && q.len() <= 96
            && q.contains(' ')
        {
            return Some(q);
        }
    }
    None
}

#[must_use]
pub fn extract_eav_facts(
    text: &str,
    speaker_role: &str,
    anchor_day: Option<i32>,
) -> Vec<ExtractedEavFact> {
    let mut out = Vec::new();
    let mut seen: FxHashSet<(String, String, String)> = FxHashSet::default();
    let turn_quoted_hint = extract_turn_quoted_title(text);

    for (c_start, c_end, clause) in clause_slices(text) {
        let hdr_len = strip_header_prefix_len(clause);
        let body = clause.get(hdr_len..).unwrap_or(clause).trim();
        if body.len() < 6 {
            continue;
        }
        let abs_start = c_start + hdr_len;
        let abs_end = c_end;
        let body_lower = body.to_ascii_lowercase();

        let mut local = Vec::new();
        extract_pages_read(
            body,
            &body_lower,
            turn_quoted_hint,
            abs_start,
            abs_end,
            anchor_day,
            &mut local,
        );
        extract_followers_count(
            body,
            &body_lower,
            abs_start,
            abs_end,
            anchor_day,
            &mut local,
        );
        extract_relation_patterns(
            body,
            &body_lower,
            abs_start,
            abs_end,
            anchor_day,
            &mut local,
        );
        extract_user_background(
            body,
            &body_lower,
            speaker_role,
            abs_start,
            abs_end,
            anchor_day,
            &mut local,
        );

        for fact in local {
            let key = (
                fact.canonical_subject.clone(),
                fact.slot.clone(),
                fact.value.to_ascii_lowercase(),
            );
            if seen.insert(key) {
                out.push(fact);
            }
        }
    }
    out
}

#[path = "eav_extract_query.rs"]
mod query;

use query::extract_user_background;
pub use query::{detect_query_eav_focus, extract_exemplar_pairs};

#[cfg(test)]
#[path = "eav_extract_test.rs"]
mod tests;
