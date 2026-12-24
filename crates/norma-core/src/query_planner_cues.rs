use std::borrow::Cow;

use crate::budget::estimate_tokens;

use super::contains_any;

pub fn strip_few_shot_wrapper(query: &str) -> Cow<'_, str> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.contains("for example") {
        return Cow::Borrowed(trimmed);
    }

    let mut ex_line_start: Option<usize> = None;
    let mut ex_body_start: Option<usize> = None;
    let mut offset = 0usize;
    for raw_line in trimmed.split_inclusive('\n') {
        let line_start = offset;
        offset = offset.saturating_add(raw_line.len());
        let line_trim = raw_line.trim_start();
        let ltrim_low = line_trim.to_ascii_lowercase();
        if ltrim_low.starts_with("for example:")
            || ltrim_low.starts_with("for example :")
            || ltrim_low == "for example"
        {
            ex_line_start = Some(line_start);
            ex_body_start = Some(offset.min(trimmed.len()));
            break;
        }
    }
    let (Some(ex_start), Some(body_start)) = (ex_line_start, ex_body_start) else {
        return Cow::Borrowed(trimmed);
    };
    let rest = trimmed.get(body_start..).unwrap_or("");
    if rest.trim().is_empty() {
        return Cow::Borrowed(trimmed);
    }

    let mut now_boundary: Option<usize> = None;
    let mut answer_q_boundary: Option<usize> = None;
    let mut last_question_boundary: Option<usize> = None;
    let mut after_output_boundary: Option<usize> = None;
    let mut saw_output_line = false;

    let mut cur = 0usize;
    for raw_line in rest.split_inclusive('\n') {
        let line_start = cur;
        cur = cur.saturating_add(raw_line.len());
        let line_trim = raw_line.trim();
        if line_trim.is_empty() {
            continue;
        }
        let low = line_trim.to_ascii_lowercase();
        if saw_output_line && after_output_boundary.is_none() {
            after_output_boundary = Some(line_start);
        }
        if now_boundary.is_none()
            && (low.starts_with("now ")
                || low.starts_with("now,")
                || low.starts_with("please answer"))
        {
            now_boundary = Some(line_start);
        }
        if low.starts_with("answer the question:") {
            let tail_after = rest
                .get(line_start + "answer the question:".len()..)
                .unwrap_or("")
                .trim();
            if !tail_after.is_empty() {
                answer_q_boundary = Some(line_start);
            }
        }
        if low.starts_with("question:") {
            let tail_after = rest
                .get(line_start + "question:".len()..)
                .unwrap_or("")
                .trim();
            if !tail_after.is_empty() {
                last_question_boundary = Some(line_start);
            }
        }
        if low.starts_with("output:") {
            let after_colon = line_trim.get("output:".len()..).unwrap_or("").trim();
            if !after_colon.is_empty() {
                saw_output_line = true;
            }
        }
    }

    let chosen_rel = now_boundary
        .or(answer_q_boundary)
        .or(last_question_boundary)
        .or(after_output_boundary);
    let Some(rel_start) = chosen_rel else {
        return Cow::Borrowed(trimmed);
    };
    let tail = rest.get(rel_start..).unwrap_or("").trim();
    if tail.is_empty() {
        return Cow::Borrowed(trimmed);
    }
    let head = trimmed.get(..ex_start).unwrap_or("").trim();
    if head.is_empty() {
        Cow::Borrowed(tail)
    } else {
        Cow::Owned(format!("{head}\n{tail}"))
    }
}

fn find_mcq_marker_span(bytes: &[u8], pos: usize) -> Option<(u8, usize)> {
    let b0 = *bytes.get(pos)?;
    if b0 == b'(' {
        let letter = *bytes.get(pos + 1)?;
        let close = *bytes.get(pos + 2)?;
        if matches!(letter, b'A'..=b'D' | b'a'..=b'd') && close == b')' {
            let left_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
            if left_ok {
                return Some((letter.to_ascii_uppercase(), pos + 3));
            }
        }
        return None;
    }
    if matches!(b0, b'A'..=b'D') {
        let sep = *bytes.get(pos + 1)?;
        if matches!(sep, b'.' | b')' | b':') {
            let left_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
            let right_ok = bytes
                .get(pos + 2)
                .is_none_or(|&b| b.is_ascii_whitespace() || b.is_ascii_alphanumeric());
            if left_ok && right_ok {
                return Some((b0, pos + 2));
            }
        }
    }
    None
}

#[must_use]
pub fn extract_mcq_option_facets(query: &str) -> Vec<String> {
    let clean = strip_few_shot_wrapper(query);
    if !has_narrative_mcq_cues(clean.as_ref()) {
        return Vec::new();
    }
    let s = clean.as_ref();
    let bytes = s.as_bytes();
    let mut markers: Vec<(u8, usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some((opt, after)) = find_mcq_marker_span(bytes, i) {
            markers.push((opt, i, after));
            i = after;
        } else {
            i += 1;
        }
    }
    if markers.len() < 2 {
        return Vec::new();
    }
    let has_a = markers.iter().any(|&(c, _, _)| c == b'A');
    let has_b = markers.iter().any(|&(c, _, _)| c == b'B');
    if !has_a || !has_b {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(4);
    for idx in 0..markers.len() {
        let (_, _, start) = markers[idx];
        let raw_end = markers.get(idx + 1).map_or(s.len(), |&(_, ns, _)| ns);
        if start >= raw_end {
            continue;
        }
        let seg = s.get(start..raw_end).unwrap_or("").trim();
        let line = seg.lines().next().unwrap_or(seg).trim();
        let cleaned = line
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '|'))
            .trim();
        if cleaned.len() >= 2 && cleaned.len() <= 120 && !out.iter().any(|x| x == cleaned) {
            out.push(cleaned.to_owned());
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

#[inline]
fn eq_icase_bytes(a: &[u8], lower_b: &[u8]) -> bool {
    a.len() == lower_b.len() && a.eq_ignore_ascii_case(lower_b)
}

pub(super) fn contains_bytes_icase(haystack: &[u8], lower_needle: &[u8]) -> bool {
    if lower_needle.is_empty() || lower_needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(lower_needle.len())
        .any(|w| w.eq_ignore_ascii_case(lower_needle))
}

pub(super) fn contains_phrase_bounded_icase(haystack: &[u8], lower_phrase: &[u8]) -> bool {
    if lower_phrase.is_empty() || lower_phrase.len() > haystack.len() {
        return false;
    }
    let mut i = 0usize;
    while i + lower_phrase.len() <= haystack.len() {
        if let Some(win) = haystack.get(i..i + lower_phrase.len())
            && win.eq_ignore_ascii_case(lower_phrase)
        {
            let left_ok = i == 0 || !haystack[i - 1].is_ascii_alphanumeric();
            let right_ok = i + lower_phrase.len() == haystack.len()
                || !haystack[i + lower_phrase.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn has_possessive_s(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    for i in 1..bytes.len().saturating_sub(2) {
        if bytes[i] == b'\'' && bytes[i - 1].is_ascii_alphanumeric() {
            if matches!(bytes[i + 1], b's' | b'S') && bytes[i + 2] == b' ' {
                return true;
            }
        } else if bytes[i] == 0xE2
            && bytes.get(i..i + 3) == Some(&[0xE2, 0x80, 0x99])
            && bytes[i - 1].is_ascii_alphanumeric()
            && bytes
                .get(i + 3..i + 5)
                .is_some_and(|t| matches!(t[0], b's' | b'S') && t[1] == b' ')
        {
            return true;
        }
    }
    false
}

#[inline]
fn is_rel_single_word(w: &[u8]) -> bool {
    let Some(&first) = w.first() else {
        return false;
    };
    match (w.len(), first.to_ascii_lowercase()) {
        (4, b'w') => eq_icase_bytes(w, b"wife"),
        (6, b'f') => eq_icase_bytes(w, b"father"),
        (6, b'm') => eq_icase_bytes(w, b"mentor") || eq_icase_bytes(w, b"mother"),
        (6, b's') => eq_icase_bytes(w, b"sister") || eq_icase_bytes(w, b"spouse"),
        (7, b'b') => eq_icase_bytes(w, b"brother"),
        (7, b'h') => eq_icase_bytes(w, b"husband"),
        (7, b'l') => eq_icase_bytes(w, b"located"),
        (7, b'm') => eq_icase_bytes(w, b"married"),
        (7, b'p') => eq_icase_bytes(w, b"parents") || eq_icase_bytes(w, b"partner"),
        (7, b's') => eq_icase_bytes(w, b"sibling"),
        (8, b'e') => eq_icase_bytes(w, b"employer"),
        (8, b'h') => eq_icase_bytes(w, b"hometown"),
        (9, b'c') => eq_icase_bytes(w, b"colleague"),
        (10, b'b') => eq_icase_bytes(w, b"birthplace"),
        (11, b'c') => eq_icase_bytes(w, b"citizenship"),
        (11, b'n') => eq_icase_bytes(w, b"nationality"),
        (13, b'h') => eq_icase_bytes(w, b"headquartered"),
        _ => false,
    }
}

#[inline]
fn is_rel_word_pair(prev: &[u8], cur: &[u8]) -> bool {
    let Some(&pf) = prev.first() else {
        return false;
    };
    match (prev.len(), pf.to_ascii_lowercase()) {
        (4, b'a') => eq_icase_bytes(prev, b"alma") && eq_icase_bytes(cur, b"mater"),
        (4, b'b') => eq_icase_bytes(prev, b"born") && eq_icase_bytes(cur, b"in"),
        (4, b'g') => eq_icase_bytes(prev, b"grow") && eq_icase_bytes(cur, b"up"),
        (4, b'h') => eq_icase_bytes(prev, b"home") && eq_icase_bytes(cur, b"country"),
        (4, b'l') => eq_icase_bytes(prev, b"live") && eq_icase_bytes(cur, b"in"),
        (4, b'm') => {
            eq_icase_bytes(prev, b"move")
                && (eq_icase_bytes(cur, b"from") || eq_icase_bytes(cur, b"to"))
        }
        (4, b'w') => {
            (eq_icase_bytes(prev, b"what")
                && (eq_icase_bytes(cur, b"country")
                    || eq_icase_bytes(cur, b"city")
                    || eq_icase_bytes(cur, b"continent")))
                || (eq_icase_bytes(prev, b"work") && eq_icase_bytes(cur, b"at"))
        }
        (5, b'l') => {
            (eq_icase_bytes(prev, b"lives") || eq_icase_bytes(prev, b"lived"))
                && eq_icase_bytes(cur, b"in")
        }
        (5, b'm') => {
            eq_icase_bytes(prev, b"moved")
                && (eq_icase_bytes(cur, b"from") || eq_icase_bytes(cur, b"to"))
        }
        (5, b'o') => eq_icase_bytes(prev, b"owned") && eq_icase_bytes(cur, b"by"),
        (5, b'w') => {
            (eq_icase_bytes(prev, b"which")
                && (eq_icase_bytes(cur, b"country")
                    || eq_icase_bytes(cur, b"city")
                    || eq_icase_bytes(cur, b"continent")))
                || (eq_icase_bytes(prev, b"works")
                    && (eq_icase_bytes(cur, b"at") || eq_icase_bytes(cur, b"for")))
        }
        (6, b'a') => eq_icase_bytes(prev, b"author") && eq_icase_bytes(cur, b"of"),
        (6, b'f') => eq_icase_bytes(prev, b"friend") && eq_icase_bytes(cur, b"of"),
        (6, b'm') => eq_icase_bytes(prev, b"member") && eq_icase_bytes(cur, b"of"),
        (6, b'w') => {
            eq_icase_bytes(prev, b"worked")
                && (eq_icase_bytes(cur, b"at") || eq_icase_bytes(cur, b"for"))
        }
        (7, b'b') => eq_icase_bytes(prev, b"belongs") && eq_icase_bytes(cur, b"to"),
        (7, b'c') => eq_icase_bytes(prev, b"capital") && eq_icase_bytes(cur, b"of"),
        (7, b'f') => {
            (eq_icase_bytes(prev, b"founder") && eq_icase_bytes(cur, b"of"))
                || (eq_icase_bytes(prev, b"founded") && eq_icase_bytes(cur, b"by"))
        }
        (7, b'w') => eq_icase_bytes(prev, b"written") && eq_icase_bytes(cur, b"by"),
        (8, b'd') => {
            (eq_icase_bytes(prev, b"directed") && eq_icase_bytes(cur, b"by"))
                || (eq_icase_bytes(prev, b"director") && eq_icase_bytes(cur, b"of"))
        }
        (8, b'e') => eq_icase_bytes(prev, b"educated") && eq_icase_bytes(cur, b"at"),
        (8, b'g') => eq_icase_bytes(prev, b"graduate") && eq_icase_bytes(cur, b"from"),
        (8, b'r') => {
            eq_icase_bytes(prev, b"relocate")
                && (eq_icase_bytes(cur, b"from") || eq_icase_bytes(cur, b"to"))
        }
        (9, b'g') => eq_icase_bytes(prev, b"graduated") && eq_icase_bytes(cur, b"from"),
        (9, b'r') => {
            eq_icase_bytes(prev, b"relocated")
                && (eq_icase_bytes(cur, b"to") || eq_icase_bytes(cur, b"from"))
        }
        _ => false,
    }
}

#[must_use]
pub fn has_relational_hop_cues(query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.len() < 4 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if trimmed.is_ascii()
        && !bytes.contains(&b' ')
        && bytes
            .iter()
            .any(|&b| matches!(b, b':' | b'_' | b'/' | b'.' | b'0'..=b'9'))
    {
        return false;
    }
    if !trimmed.is_ascii() {
        const CJK_REL: &[&str] = &[
            "谁的",
            "所在的",
            "出生于",
            "毕业于",
            "位于",
            "搬到",
            "工作于",
            "配偶",
            "国籍",
            "家乡",
        ];
        if trimmed.matches('的').count() >= 2 || contains_any(trimmed, CJK_REL) {
            return true;
        }
    }
    if (bytes.contains(&b'\'') || bytes.contains(&0xE2)) && has_possessive_s(bytes) {
        return true;
    }

    let mut of_count = 0u8;
    let mut prev: &[u8] = &[];
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i > start
            && let Some(cur) = bytes.get(start..i)
        {
            if eq_icase_bytes(cur, b"of") {
                let left_space = start > 0 && bytes[start - 1] == b' ';
                let right_space = i < bytes.len() && bytes[i] == b' ';
                if left_space && right_space {
                    of_count = of_count.saturating_add(1);
                    if of_count >= 2 {
                        return true;
                    }
                }
            }
            if is_rel_single_word(cur) || (!prev.is_empty() && is_rel_word_pair(prev, cur)) {
                return true;
            }
            prev = cur;
        }
    }
    false
}

#[inline]
fn is_mcq_single_word(w: &[u8], followed_by_colon: bool) -> bool {
    let Some(&first) = w.first() else {
        return false;
    };
    match (w.len(), first.to_ascii_lowercase()) {
        (5, b'a') => eq_icase_bytes(w, b"alibi"),
        (6, b'd') => eq_icase_bytes(w, b"deduce"),
        (6, b'k') => eq_icase_bytes(w, b"killer"),
        (6, b'm') => eq_icase_bytes(w, b"motive"),
        (7, b'c') => {
            eq_icase_bytes(w, b"culprit") || (followed_by_colon && eq_icase_bytes(w, b"choices"))
        }
        (7, b'o') => followed_by_colon && eq_icase_bytes(w, b"options"),
        (7, b's') => eq_icase_bytes(w, b"suspect"),
        (8, b'm') => eq_icase_bytes(w, b"murderer"),
        (9, b'd') => eq_icase_bytes(w, b"deduction") || eq_icase_bytes(w, b"detective"),
        _ => false,
    }
}

#[inline]
fn is_mcq_window(w3: &[u8], w2: &[u8], w1: &[u8], w0: &[u8]) -> bool {
    if !w1.is_empty() {
        let pair_hit = match (w1.len(), w1[0].to_ascii_lowercase()) {
            (3, b'w') => {
                eq_icase_bytes(w1, b"who")
                    && (eq_icase_bytes(w0, b"committed")
                        || eq_icase_bytes(w0, b"killed")
                        || eq_icase_bytes(w0, b"stole"))
            }
            (5, b'w') => eq_icase_bytes(w1, b"which") && eq_icase_bytes(w0, b"option"),
            (7, b'c') => eq_icase_bytes(w1, b"correct") && eq_icase_bytes(w0, b"option"),
            _ => false,
        };
        if pair_hit {
            return true;
        }
    }
    if !w2.is_empty()
        && eq_icase_bytes(w2, b"in")
        && eq_icase_bytes(w1, b"the")
        && (eq_icase_bytes(w0, b"story")
            || eq_icase_bytes(w0, b"passage")
            || eq_icase_bytes(w0, b"novel")
            || eq_icase_bytes(w0, b"text"))
    {
        return true;
    }
    if !w3.is_empty() {
        if eq_icase_bytes(w3, b"which")
            && eq_icase_bytes(w2, b"of")
            && eq_icase_bytes(w1, b"the")
            && eq_icase_bytes(w0, b"following")
        {
            return true;
        }
        if eq_icase_bytes(w3, b"according")
            && eq_icase_bytes(w2, b"to")
            && eq_icase_bytes(w1, b"the")
            && (eq_icase_bytes(w0, b"story") || eq_icase_bytes(w0, b"passage"))
        {
            return true;
        }
    }
    false
}

#[must_use]
pub fn has_narrative_mcq_cues(query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.len() < 5 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if trimmed.is_ascii()
        && !bytes.contains(&b' ')
        && !bytes.contains(&b')')
        && (bytes
            .iter()
            .any(|&b| matches!(b, b'_' | b'/' | b'.' | b'0'..=b'9'))
            || (bytes.contains(&b':') && !bytes.ends_with(b":")))
    {
        return false;
    }
    if !trimmed.is_ascii() {
        const CJK_MCQ: &[&str] = &[
            "下列哪项",
            "以下哪项",
            "根据文章",
            "根据故事",
            "凶手",
            "嫌疑人",
            "选项",
        ];
        if contains_any(trimmed, CJK_MCQ) {
            return true;
        }
    }
    if bytes.contains(&b')') {
        let has_paren_opts = bytes.contains(&b'(')
            && contains_bytes_icase(bytes, b"(a)")
            && contains_bytes_icase(bytes, b"(b)");
        let has_r_paren_opts = contains_phrase_bounded_icase(bytes, b"a)")
            && contains_phrase_bounded_icase(bytes, b"b)");
        if has_paren_opts || has_r_paren_opts {
            return true;
        }
    }
    if (bytes.contains(&b'.') || bytes.contains(&b':'))
        && (trimmed.contains("A.") || trimmed.contains("A:"))
        && (trimmed.contains("B.") || trimmed.contains("B:"))
        && (trimmed.contains("C.") || trimmed.contains("C:"))
    {
        return true;
    }

    let (mut w3, mut w2, mut w1): (&[u8], &[u8], &[u8]) = (&[], &[], &[]);
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i > start
            && let Some(w0) = bytes.get(start..i)
        {
            let followed_by_colon = bytes.get(i).copied() == Some(b':');
            if is_mcq_single_word(w0, followed_by_colon) || is_mcq_window(w3, w2, w1, w0) {
                return true;
            }
            w3 = w2;
            w2 = w1;
            w1 = w0;
        }
    }
    false
}

pub(super) fn truncate_to_token_budget(text: &str, max_tokens: u32) -> String {
    if estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let mut bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    bounds.push(text.len());
    let mut lo = 0usize;
    let mut hi = bounds.len().saturating_sub(1);
    let mut best_end = 0usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let end = bounds.get(mid).copied().unwrap_or(0);
        let slice = text.get(..end).unwrap_or("").trim_end();
        if estimate_tokens(slice) <= max_tokens {
            best_end = end;
            lo = mid.saturating_add(1);
        } else if mid == 0 {
            break;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    let head = text.get(..best_end).unwrap_or("").trim_end();
    if head.is_empty() {
        return String::new();
    }
    let mut best_sent: Option<usize> = None;
    let mut best_clause: Option<usize> = None;
    for (idx, ch) in head.char_indices() {
        let after = idx + ch.len_utf8();
        let next_ws_or_end = head
            .get(after..)
            .and_then(|r| r.chars().next())
            .is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | ')'));
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
            && next_ws_or_end
            && after * 100 >= head.len() * 40
            && after >= 20
        {
            best_sent = Some(after);
        } else if matches!(ch, ';' | ',' | ':' | '；' | '，' | '：')
            && next_ws_or_end
            && idx * 100 >= head.len() * 50
            && idx >= 16
        {
            best_clause = Some(idx);
        }
    }
    if let Some(end) = best_sent {
        return head.get(..end).unwrap_or("").trim_end().to_string();
    }
    let cut = if let Some(clause_end) = best_clause {
        clause_end
    } else {
        head.rfind(char::is_whitespace)
            .filter(|&pos| pos * 100 >= head.len() * 55)
            .unwrap_or(head.len())
    };
    head.get(..cut)
        .unwrap_or("")
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—' | '–' | '，' | '；' | '：')
        })
        .to_string()
}
