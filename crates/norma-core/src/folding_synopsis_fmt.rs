use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::{SalientEntity, SynopsisPhase};

pub(super) fn act_phase(idx: usize, total: usize) -> SynopsisPhase {
    if total <= 1 || idx == 0 {
        return SynopsisPhase::Beginning;
    }
    if idx + 1 == total {
        return SynopsisPhase::Ending;
    }
    let pct = (idx * 100) / total;
    if pct < 16 {
        SynopsisPhase::Beginning
    } else if pct < 86 {
        SynopsisPhase::MiddleTurningPoint
    } else {
        SynopsisPhase::Ending
    }
}
use super::lex::{HONORIFICS, clean_word_token};

pub(super) const TURNING_POINT_VERBS: &[&str] = &[
    "married",
    "marriage",
    "wedding",
    "engaged",
    "proposal",
    "proposed",
    "divorced",
    "widow",
    "widower",
    "inherited",
    "inheritance",
    "codicil",
    "estate",
    "fortune",
    "bankrupt",
    "debt",
    "died",
    "death",
    "killed",
    "murdered",
    "murder",
    "funeral",
    "suicide",
    "illness",
    "stroke",
    "discovered",
    "revealed",
    "confessed",
    "betrayed",
    "escaped",
    "fled",
    "banished",
    "arrested",
    "trial",
    "rescued",
    "adopted",
    "reconciled",
    "abandoned",
    "refused",
    "quarrel",
    "defeated",
    "survived",
    "disappeared",
    "departed",
    "returned",
    "accused",
    "uncovered",
    "expedition",
    "voyage",
    "pregnant",
    "born",
    "结婚",
    "去世",
    "死亡",
    "背叛",
    "揭露",
    "发现",
    "继承",
    "逃离",
    "重逢",
    "和解",
];

pub(super) const RELATION_CUES: &[(&str, &str)] = &[
    ("husband", "spouse"),
    ("wife", "spouse"),
    ("married", "married"),
    ("marriage", "married"),
    ("wedding", "married"),
    ("widow", "widow"),
    ("engaged", "engaged"),
    ("lover", "lover"),
    ("father", "family"),
    ("mother", "family"),
    ("son", "family"),
    ("daughter", "family"),
    ("brother", "sibling"),
    ("sister", "sibling"),
    ("uncle", "kin"),
    ("aunt", "kin"),
    ("cousin", "cousin"),
    ("nephew", "kin"),
    ("niece", "kin"),
    ("guardian", "guardian"),
    ("rival", "rival"),
    ("enemy", "rival"),
    ("friend", "friend"),
    ("companion", "companion"),
    ("partner", "partner"),
    ("colleague", "colleague"),
];

pub(super) struct CharacterArc {
    pub(super) first: String,
    pub(super) second: String,
    pub(super) relation: &'static str,
    pub(super) first_act: u8,
    pub(super) last_act: u8,
    pub(super) score: u64,
}

fn act_bucket(seg_idx: usize, total: usize) -> u8 {
    if total <= 1 || seg_idx == 0 {
        return 1;
    }
    if seg_idx + 1 == total {
        return 3;
    }
    let pct = (seg_idx * 100) / total;
    if pct < 20 {
        1
    } else if pct < 80 {
        2
    } else {
        3
    }
}

struct PairArcAcc {
    weight: u64,
    first_act: u8,
    last_act: u8,
    relation: Option<&'static str>,
}

fn strip_title<'a>(s: &'a str, p1: &str, p2: &str) -> Option<&'a str> {
    s.strip_prefix(p1)
        .or_else(|| s.strip_prefix(p2))
        .map(str::trim)
}

fn shares_spouse_surname(a: &str, b: &str) -> bool {
    let mr = |s| strip_title(s, "Mr ", "Mr. ");
    let mrs = |s| strip_title(s, "Mrs ", "Mrs. ");
    let pair = |x: Option<&str>, y: Option<&str>| {
        x.zip(y)
            .is_some_and(|(sa, sb)| !sa.is_empty() && sa.eq_ignore_ascii_case(sb))
    };
    pair(mr(a), mrs(b)) || pair(mrs(a), mr(b))
}

pub(super) fn is_meta_or_heading(sent: &str, lower: &str) -> bool {
    if sent.starts_with('#') || sent.chars().all(|c| !c.is_alphanumeric()) {
        return true;
    }
    let trimmed_low = lower.trim();
    if trimmed_low.starts_with("chapter ") && sent.len() < 64 {
        return true;
    }
    [
        "table of contents",
        "project gutenberg",
        "all rights reserved",
        "copyright ",
        "isbn ",
    ]
    .iter()
    .any(|m| trimmed_low.contains(m))
}

pub(super) fn extract_segment_title(slice: &str) -> String {
    for line in slice.lines().take(5) {
        let t = line.trim();
        if let Some(h) = t.strip_prefix('#') {
            return sanitize_line(h.trim_start_matches('#').trim(), 48);
        }
        let low = t.to_ascii_lowercase();
        if (low.starts_with("chapter ") || low.starts_with("part ") || low.starts_with("book "))
            && t.len() <= 64
        {
            return sanitize_line(t, 48);
        }
    }
    String::new()
}

fn find_between_relation(chunk: &str, name_a: &str, name_b: &str) -> Option<&'static str> {
    let pos_a = chunk.find(name_a)?;
    let pos_b = chunk.find(name_b)?;
    let (lo, hi) = if pos_a <= pos_b {
        (pos_a + name_a.len(), pos_b)
    } else {
        (pos_b + name_b.len(), pos_a)
    };
    if hi <= lo || hi.saturating_sub(lo) > 64 {
        return None;
    }
    let between = chunk.get(lo..hi)?.to_ascii_lowercase();
    RELATION_CUES
        .iter()
        .find(|&&(k, _)| between.contains(k))
        .map(|&(_, label)| label)
}

pub(super) fn extract_character_arcs(
    cleaned: &str,
    ranges: &[(usize, usize)],
    salient: &[SalientEntity],
) -> Vec<CharacterArc> {
    let top: Vec<&str> = salient.iter().take(10).map(|e| e.name.as_str()).collect();
    if top.len() < 2 || ranges.is_empty() {
        return Vec::new();
    }
    let total = ranges.len();
    let mut pairs: BTreeMap<(usize, usize), PairArcAcc> = BTreeMap::new();

    for a_i in 0..top.len() {
        for b_i in (a_i + 1)..top.len() {
            if shares_spouse_surname(top[a_i], top[b_i]) {
                pairs.insert(
                    (a_i, b_i),
                    PairArcAcc {
                        weight: 12,
                        first_act: 1,
                        last_act: 3,
                        relation: Some("spouse"),
                    },
                );
            }
        }
    }

    for (seg_idx, &(start, end)) in ranges.iter().enumerate() {
        let slice = cleaned.get(start..end).unwrap_or("");
        let act = act_bucket(seg_idx, total);
        for chunk in slice.split(['.', '!', '?', '\n', '。', '！', '？']) {
            if chunk.len() < 20 || chunk.len() > 360 {
                continue;
            }
            let mut present: Vec<usize> = Vec::new();
            for (ei, name) in top.iter().enumerate() {
                if chunk.contains(name) {
                    present.push(ei);
                }
            }
            if present.len() < 2 {
                continue;
            }
            let low = chunk.to_ascii_lowercase();
            let turning = TURNING_POINT_VERBS.iter().any(|&v| low.contains(v));
            for a_i in 0..present.len() {
                for b_i in (a_i + 1)..present.len() {
                    let i = present[a_i];
                    let j = present[b_i];
                    let Some(cue) = find_between_relation(chunk, top[i], top[j]) else {
                        continue;
                    };
                    let weight = 4u64.saturating_add(if turning { 2 } else { 0 });
                    let entry = pairs.entry((i, j)).or_insert(PairArcAcc {
                        weight: 0,
                        first_act: act,
                        last_act: act,
                        relation: None,
                    });
                    entry.weight = entry.weight.saturating_add(weight);
                    entry.first_act = entry.first_act.min(act);
                    entry.last_act = entry.last_act.max(act);
                    if entry.relation.is_none() {
                        entry.relation = Some(cue);
                    }
                }
            }
        }
    }

    let mut arcs: Vec<CharacterArc> = pairs
        .into_iter()
        .filter_map(|((i, j), acc)| {
            let relation = acc.relation?;
            if acc.weight < 8 {
                return None;
            }
            let span = u64::from(acc.last_act.saturating_sub(acc.first_act)) + 1;
            let score = acc.weight.saturating_mul(span);
            Some(CharacterArc {
                first: (*top.get(i)?).to_owned(),
                second: (*top.get(j)?).to_owned(),
                relation,
                first_act: acc.first_act,
                last_act: acc.last_act,
                score,
            })
        })
        .collect();
    arcs.sort_by(|a, b| {
        Reverse(a.score)
            .cmp(&Reverse(b.score))
            .then_with(|| a.first.cmp(&b.first))
            .then_with(|| a.second.cmp(&b.second))
    });
    arcs.truncate(5);
    arcs
}

pub(super) fn floor_boundary(s: &str, max_bytes: usize) -> usize {
    let mut pos = max_bytes.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

pub(super) fn ceil_boundary(s: &str, min_bytes: usize) -> usize {
    let mut pos = min_bytes.min(s.len());
    while pos < s.len() && !s.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

fn strip_leading_bracket_headers(line: &str) -> &str {
    let mut s = line.trim();
    loop {
        if let Some((bracket, tail)) = s.strip_prefix('[').and_then(|rest| rest.split_once(']'))
            && bracket.len() <= 128
        {
            s = tail.trim_start();
            continue;
        }
        return s;
    }
}

pub(super) fn strip_document_headers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let clean = strip_leading_bracket_headers(line);
        if clean.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(clean);
    }
    out
}

fn is_sentence_punct_end(text: &str, idx: usize, ch: char) -> Option<usize> {
    let mut end = idx + ch.len_utf8();
    if ch == '.' {
        let next_ch = text.get(end..).and_then(|r| r.chars().next());
        let next_ok =
            next_ch.is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | ')'));
        if !next_ok {
            return None;
        }
        let before = text.get(..idx).unwrap_or("");
        let last_tok = before
            .split_whitespace()
            .last()
            .map(|w| clean_word_token(w).to_ascii_lowercase())
            .unwrap_or_default();
        if HONORIFICS.contains(&last_tok.as_str()) {
            return None;
        }
    }
    while end < text.len()
        && let Some(next_ch) = text.get(end..).and_then(|r| r.chars().next())
        && matches!(next_ch, '"' | '\'' | '”' | '’' | ')')
    {
        end += next_ch.len_utf8();
    }
    Some(end)
}

pub(super) fn sanitize_line(s: &str, max_bytes: usize) -> String {
    let compact: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.len() <= max_bytes {
        return compact;
    }
    let raw_end = floor_boundary(&compact, max_bytes);
    if raw_end == 0 {
        return String::new();
    }
    let raw_head = compact.get(..raw_end).unwrap_or("");

    let mut best_sent: Option<usize> = None;
    let mut best_clause: Option<usize> = None;
    for (idx, ch) in raw_head.char_indices() {
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
            && let Some(end) = is_sentence_punct_end(raw_head, idx, ch)
            && end * 100 >= raw_end * 40
            && end >= 24
        {
            best_sent = Some(end);
        } else if matches!(ch, ';' | ',' | ':' | '；' | '，' | '：' | '—' | '–') {
            let after = idx + ch.len_utf8();
            let boundary_ok = raw_head
                .get(after..)
                .and_then(|r| r.chars().next())
                .is_none_or(char::is_whitespace);
            if boundary_ok && idx * 100 >= raw_end * 50 && idx >= 20 {
                best_clause = Some(idx);
            }
        }
    }

    if let Some(end) = best_sent {
        return compact.get(..end).unwrap_or("").trim_end().to_string();
    }

    let cut = if let Some(clause_end) = best_clause {
        clause_end
    } else {
        raw_head
            .rfind(char::is_whitespace)
            .filter(|&pos| pos * 100 >= raw_end * 55)
            .unwrap_or(raw_end)
    };
    compact
        .get(..cut)
        .unwrap_or("")
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—' | '–' | '，' | '；' | '：')
        })
        .to_string()
}

pub fn looks_like_structured_document(text: &str) -> bool {
    if text.len() < 1_536 {
        return false;
    }
    let mut headings = 0usize;
    for line in text.lines().take(256) {
        let t = line.trim();
        if t.is_empty() || t.len() > 120 {
            continue;
        }
        let b = t.as_bytes();
        let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
        let num_h = d > 0
            && b.get(d) == Some(&b'.')
            && b.get(d + 1..).is_some_and(|rest| {
                let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
                n > 0 && matches!(rest.get(n), Some(b' ' | b'\t'))
            });
        let low = t.to_ascii_lowercase();
        let kw_h = ["chapter ", "part ", "section ", "appendix "]
            .iter()
            .any(|p| low.starts_with(p));
        if num_h
            || kw_h
            || t.starts_with("# ")
            || t.starts_with("## ")
            || t.starts_with("### ")
            || (t.starts_with('第') && (t.contains('章') || t.contains('节')))
        {
            headings += 1;
            if headings >= 2 {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_fragmented_dialogue(sent: &str, lower: &str) -> bool {
    let dq = sent.bytes().filter(|&b| b == b'"').count();
    let curly_open = sent.chars().filter(|&c| c == '“').count();
    let curly_close = sent.chars().filter(|&c| c == '”').count();
    let unbalanced_quote = (dq % 2 == 1) || (curly_open != curly_close);
    let has_speech_tag = [
        "\" said ",
        "\" replied ",
        "\" asked ",
        "\" cried ",
        "\" answered ",
        "\" exclaimed ",
        "\" whispered ",
        "\" murmured ",
        "” said ",
        "” replied ",
        "” asked ",
        "said he",
        "said she",
    ]
    .iter()
    .any(|m| lower.contains(m));
    unbalanced_quote || has_speech_tag
}

pub(super) fn pack_segment_sentences(sentences: &[String], max_bytes: usize) -> String {
    if sentences.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let mut out = String::new();
    for sent in sentences {
        let needed = if out.is_empty() {
            sent.len()
        } else {
            out.len() + 1 + sent.len()
        };
        if needed <= max_bytes {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(sent);
        } else if out.is_empty() {
            return sanitize_line(sent, max_bytes);
        } else {
            let rem = max_bytes.saturating_sub(out.len() + 1);
            let min_rem = if out.len() < 180 { 32 } else { 64 };
            if rem >= min_rem {
                let tail = sanitize_line(sent, rem);
                if !tail.is_empty() {
                    out.push(' ');
                    out.push_str(&tail);
                }
            }
            break;
        }
    }
    out
}
