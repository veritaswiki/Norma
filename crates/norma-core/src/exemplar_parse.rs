use std::cmp::Ordering;

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::exemplar_knn::{BoundaryExemplar, LabeledExemplar};
use crate::tokenize::for_each_doc_token_hash;

pub(super) const SHAPE_HAS_ACRONYM: u64 = 0x51a0_0001_0000_0002;
const SHAPE_HAS_DIGIT: u64 = 0x51a0_0003_0000_0002;
const SHAPE_QFRAME_SEED: u64 = 0x51a0_0004_0000_0000;

fn extract_question_frame_hash(text: &str) -> Option<u64> {
    let body = strip_leading_metadata_headers(text).trim();
    if !body.ends_with('?') && !body.ends_with('？') {
        return None;
    }
    let words: Vec<String> = body
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if words.len() < 3 {
        return None;
    }
    let w0 = words.first()?.as_str();
    if !matches!(
        w0,
        "what" | "who" | "where" | "when" | "why" | "how" | "which"
    ) {
        return None;
    }
    let w1 = words.get(1)?.as_str();
    let w_last = words.last()?.as_str();
    let mut h = SHAPE_QFRAME_SEED ^ 0xcbf2_9ce4_8422_2325;
    for part in [w0, "|", w1, "|", w_last] {
        for b in part.as_bytes() {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Some(h | 1)
}

const INPUT_KEYS: &[&str] = &[
    "input",
    "text",
    "sentence",
    "query",
    "review",
    "example",
    "question",
    "utterance",
    "message",
    "passage",
    "document",
    "headline",
    "comment",
    "输入",
    "文本",
    "句子",
    "问题",
    "示例",
    "评论",
];

const LABEL_KEYS: &[&str] = &[
    "label",
    "category",
    "sentiment",
    "intent",
    "class",
    "output",
    "answer",
    "tag",
    "topic",
    "type",
    "标签",
    "类别",
    "分类",
    "意图",
    "情感",
    "答案",
    "输出",
];

const DELIMITERS: &[&str] = &[" -> ", " => ", "->", "=>", "\t"];

const PROSE_STOP_WORDS: &[&str] = &[
    " the ",
    " is ",
    " was ",
    " are ",
    " were ",
    " that ",
    " with ",
    " from ",
    " because ",
    " when ",
    " which ",
    " where ",
];

const MIN_EXEMPLARS: usize = 8;
const MIN_EXPLICIT_KV_BYPASS: usize = 12;
const MAX_PENDING_BYTES: usize = 2_048;

fn floor_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn ceil_boundary(s: &str, min_bytes: usize) -> usize {
    let mut start = min_bytes.min(s.len());
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    start
}

fn append_pending_bounded(prev: &mut String, line: &str) {
    if prev.len() + 1 + line.len() <= MAX_PENDING_BYTES {
        prev.push('\n');
        prev.push_str(line);
        return;
    }
    let half = MAX_PENDING_BYTES / 2;
    let head_end = floor_boundary(prev, half);
    let head = prev.get(..head_end).unwrap_or("").to_owned();
    let mut combined_tail =
        String::with_capacity(prev.len().saturating_sub(head_end) + 1 + line.len());
    if let Some(rest) = prev.get(head_end..) {
        combined_tail.push_str(rest);
    }
    combined_tail.push('\n');
    combined_tail.push_str(line);
    let tail_start = ceil_boundary(&combined_tail, combined_tail.len().saturating_sub(half));
    let tail = combined_tail.get(tail_start..).unwrap_or("");
    prev.clear();
    prev.push_str(&head);
    prev.push('\n');
    prev.push_str(tail);
}

#[must_use]
pub fn extract_labeled_exemplars_from_texts(items: &[(String, String)]) -> Vec<LabeledExemplar> {
    let mut extracted = Vec::new();
    let mut total_nonempty_lines: usize = 0;
    let mut extracted_lines: usize = 0;
    let mut explicit_kv_pairs: usize = 0;

    for (item_id, raw_text) in items {
        let (mut pending, mut pending_explicit, mut pairs): (
            Option<String>,
            bool,
            Vec<(String, String)>,
        ) = (None, false, Vec::new());
        for raw_line in raw_text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            total_nonempty_lines += 1;
            let line = strip_leading_metadata_headers(raw_line);
            if line.is_empty() {
                pending = None;
                pending_explicit = false;
                continue;
            }
            if let Some(rest) = strip_key_prefix(line, INPUT_KEYS) {
                if let Some(pair) = split_same_line_kv(rest) {
                    pairs.push(pair);
                    extracted_lines += 1;
                    explicit_kv_pairs += 1;
                    pending = None;
                    pending_explicit = false;
                } else {
                    pending = (rest.chars().count() >= 3).then(|| rest.to_string());
                    pending_explicit = pending.is_some();
                }
            } else if let Some(raw_lbl) = strip_key_prefix(line, LABEL_KEYS) {
                if let Some(inp) = pending.take() {
                    let lbl = clean_label(raw_lbl);
                    let lbl_ok = is_valid_label(&lbl)
                        && (pending_explicit || is_strict_class_token(raw_lbl, &lbl));
                    if lbl_ok {
                        pairs.push((inp, lbl));
                        extracted_lines += 2;
                        explicit_kv_pairs += 1;
                    }
                }
                pending_explicit = false;
            } else if let Some(p) = parse_delimiter_pair(line) {
                pairs.push(p);
                extracted_lines += 1;
                pending = None;
                pending_explicit = false;
            } else if let Some(p) = split_same_line_kv(line) {
                pairs.push(p);
                extracted_lines += 1;
                explicit_kv_pairs += 1;
                pending = None;
                pending_explicit = false;
            } else if line.chars().count() >= 3 {
                if let Some(ref mut prev) = pending {
                    append_pending_bounded(prev, line);
                } else {
                    pending = Some(line.to_string());
                    pending_explicit = false;
                }
            } else {
                pending = None;
                pending_explicit = false;
            }
        }
        let multi = pairs.len() > 1;
        for (idx, (text, label)) in pairs.into_iter().enumerate() {
            let id = if multi {
                format!("{item_id}#{idx}")
            } else {
                item_id.clone()
            };
            extracted.push(LabeledExemplar { id, label, text });
        }
    }

    let distinct: FxHashSet<&str> = extracted.iter().map(|e| e.label.as_str()).collect();
    let purity_ok = extracted_lines.saturating_mul(4) >= total_nonempty_lines
        || explicit_kv_pairs >= MIN_EXPLICIT_KV_BYPASS;
    if extracted.len() < MIN_EXEMPLARS || distinct.len() < 2 || !purity_ok {
        Vec::new()
    } else {
        extracted
    }
}

fn is_metadata_header(tag: &str) -> bool {
    let t = tag.trim();
    if t.is_empty() || t.len() > 128 {
        return false;
    }
    if t.contains('|') {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    if [
        "session",
        "user",
        "assistant",
        "system",
        "speaker",
        "turn",
        "role",
        "ctx",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        return true;
    }
    let has_digit = t.bytes().any(|b| b.is_ascii_digit());
    has_digit && (t.contains('-') || t.contains(':') || t.contains('/'))
}

fn strip_leading_metadata_headers(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start();
        let Some((tag, rest)) = trimmed.strip_prefix('[').and_then(|s| s.split_once(']')) else {
            return trimmed;
        };
        if !is_metadata_header(tag) {
            return trimmed;
        }
        line = rest;
    }
}

fn strip_key_prefix<'a>(line: &'a str, keys: &[&str]) -> Option<&'a str> {
    for (idx, ch) in line.char_indices().take_while(|&(i, _)| i <= 40) {
        if ch == ':' || ch == '：' {
            let key = line.get(..idx)?.trim().to_lowercase();
            let rest = line.get(idx + ch.len_utf8()..)?.trim();
            return keys.contains(&key.as_str()).then_some(rest);
        }
    }
    None
}

fn split_same_line_kv(rest: &str) -> Option<(String, String)> {
    let mut prev_sep = false;
    for (idx, ch) in rest.char_indices() {
        if prev_sep
            && let Some(raw) = rest
                .get(idx..)
                .and_then(|t| strip_key_prefix(t.trim_start(), LABEL_KEYS))
        {
            let text = rest
                .get(..idx)?
                .trim()
                .trim_end_matches([';', ',', '|', '-', '—', '；', '，'])
                .trim();
            let lbl = clean_label(raw);
            if text.chars().count() >= 3 && is_valid_label(&lbl) {
                return Some((text.to_string(), lbl));
            }
        }
        prev_sep = ch.is_whitespace() || matches!(ch, ';' | ',' | '|' | '/' | '—' | '；' | '，');
    }
    None
}

fn parse_delimiter_pair(line: &str) -> Option<(String, String)> {
    for &delim in DELIMITERS {
        if let Some((left, right)) = line.rsplit_once(delim) {
            let txt = left.trim();
            let lbl = clean_label(right);
            if txt.chars().count() >= 3 && is_strict_class_token(right, &lbl) {
                return Some((txt.to_string(), lbl));
            }
        }
    }
    None
}

fn is_strict_class_token(raw_right: &str, cleaned: &str) -> bool {
    let raw = raw_right.trim();
    if raw.is_empty()
        || raw.ends_with(['?', '!'])
        || raw.contains([':', ';', '(', ')', '|', ',', '"', '\''])
    {
        return false;
    }
    let char_len = cleaned.chars().count();
    let word_count = cleaned.split_whitespace().count();
    if !(1..=36).contains(&char_len) || !(1..=3).contains(&word_count) {
        return false;
    }
    if raw.ends_with('.') && word_count > 1 {
        return false;
    }
    if !cleaned.chars().all(|c| {
        c.is_alphanumeric() || c.is_whitespace() || matches!(c, '_' | '-' | '/' | '+' | '&')
    }) {
        return false;
    }
    if word_count >= 2 {
        let padded = format!(" {} ", cleaned.to_ascii_lowercase());
        if PROSE_STOP_WORDS.iter().any(|w| padded.contains(w)) {
            return false;
        }
    }
    is_valid_label(cleaned)
}

fn clean_label(raw: &str) -> String {
    raw.trim()
        .trim_matches(['"', '\'', '`', '.', ';', ','])
        .trim()
        .to_string()
}

fn is_valid_label(label: &str) -> bool {
    (1..=48).contains(&label.chars().count())
        && (1..=5).contains(&label.split_whitespace().count())
        && !label.chars().any(char::is_control)
}

pub(super) fn compact_head_tail_snippet(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let total = compact.chars().count();
    if total <= max_chars {
        return compact;
    }
    let half = max_chars / 2;
    let head: String = compact.chars().take(half).collect();
    let tail: String = compact.chars().skip(total.saturating_sub(half)).collect();
    format!("{head} ... {tail}")
}

pub(super) fn format_tiebreak_hint(
    class_votes: &[(String, u64)],
    boundary: &[BoundaryExemplar],
) -> String {
    let votes: Vec<String> = class_votes
        .iter()
        .take(5)
        .map(|(l, v)| format!("{l}={v}"))
        .collect();
    let top_label = class_votes.first().map(|(l, _)| l.as_str()).unwrap_or("");
    let second_label = class_votes.get(1).map(|(l, _)| l.as_str()).unwrap_or("");
    let mut out = String::from(
        "[CLASSIFICATION_TASK]\nClassification task: output ONLY the single best label supported by the contrastive exemplars and votes below; do not explain or answer the example text literally.",
    );
    if !top_label.is_empty() {
        out.push_str(&format!("\nTop voted label: {top_label}"));
    }
    if !top_label.is_empty() && !second_label.is_empty() {
        out.push_str(&format!(
            "\nBoundary candidates: {top_label} vs {second_label}"
        ));
    }
    out.push_str(&format!("\nVotes: {}", votes.join(", ")));
    if !boundary.is_empty() {
        out.push_str("\nContrastive boundary exemplars:");
        for ex in boundary {
            let snippet = compact_head_tail_snippet(&ex.text, 220);
            out.push_str(&format!(
                "\n- label={} (score={}) {}",
                ex.label, ex.score_milli, snippet
            ));
        }
    }
    out.push_str("\n[/CLASSIFICATION_TASK]");
    out
}

fn has_allcaps_acronym_token(text: &str) -> bool {
    let body = strip_leading_metadata_headers(text);
    body.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
        (2..=8).contains(&tok.len())
            && tok.bytes().all(|b| b.is_ascii_uppercase())
            && !matches!(tok, "US" | "UK" | "TV" | "AM" | "PM" | "OK")
    })
}

pub(super) fn extract_word_features(text: &str) -> (FxHashMap<u64, u32>, f64) {
    let mut tokens = Vec::new();
    for_each_doc_token_hash(text, |h| tokens.push(h));
    let mut tf: FxHashMap<u64, u32> = FxHashMap::default();
    for &h in &tokens {
        *tf.entry(h & !1).or_insert(0) += 1;
    }
    for pair in tokens.windows(2) {
        if let (Some(&a), Some(&b)) = (pair.first(), pair.get(1)) {
            let bh =
                (a.rotate_left(17) ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0xbf58_476d_1ce4_e5b9)
                    | 1;
            *tf.entry(bh).or_insert(0) += 1;
        }
    }
    if has_allcaps_acronym_token(text) {
        *tf.entry(SHAPE_HAS_ACRONYM).or_insert(0) += 2;
    }
    if text.bytes().any(|b| b.is_ascii_digit()) {
        *tf.entry(SHAPE_HAS_DIGIT).or_insert(0) += 1;
    }
    if let Some(qh) = extract_question_frame_hash(text) {
        *tf.entry(qh).or_insert(0) += 3;
    }
    (
        tf,
        ((tokens.len() + tokens.len().saturating_sub(1)) as f64).max(1.0),
    )
}

pub(super) fn extract_char_ngrams(text: &str) -> FxHashMap<u64, u32> {
    let mut chars = vec![' '];
    for word in text.split_whitespace() {
        chars.extend(word.chars().flat_map(char::to_lowercase));
        chars.push(' ');
    }
    let mut tf: FxHashMap<u64, u32> = FxHashMap::default();
    for n in 3..=5 {
        for win in chars.windows(n) {
            if n == 3 && win.first() != Some(&' ') {
                continue;
            }
            let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (n as u64);
            for &c in win {
                h = (h ^ u64::from(c as u32)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            *tf.entry(h).or_insert(0) += 1;
        }
    }
    tf
}

pub(super) fn baseline_l1_normalize(scores: &[f64]) -> Vec<f64> {
    let n = scores.len();
    if n == 0 {
        return Vec::new();
    }
    let (min_v, max_v) = scores
        .iter()
        .copied()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    if !min_v.is_finite() || !max_v.is_finite() || (max_v - min_v) <= 1e-12 {
        return vec![1.0 / (n as f64); n];
    }
    let shifted: Vec<f64> = scores.iter().map(|&v| (v - min_v).max(0.0)).collect();
    let sum: f64 = shifted.iter().sum();
    if sum <= 1e-12 {
        vec![1.0 / (n as f64); n]
    } else {
        shifted.into_iter().map(|v| v / sum).collect()
    }
}

pub(super) fn softmax(scores: &[f64]) -> Vec<f64> {
    let n = scores.len();
    if n == 0 {
        return Vec::new();
    }
    let max_v = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = scores.iter().map(|&v| (v - max_v).exp()).collect();
    let sum: f64 = exps.iter().sum();
    if sum <= 1e-12 || !sum.is_finite() {
        vec![1.0 / (n as f64); n]
    } else {
        exps.into_iter().map(|e| e / sum).collect()
    }
}

pub(super) fn cmp_f64_desc(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

pub(super) fn to_milli(v: f64) -> u64 {
    if !v.is_finite() {
        0
    } else {
        (v * 1000.0).round().clamp(0.0, 1000.0) as u64
    }
}

#[cfg(test)]
mod m4_tests {
    use super::*;

    #[test]
    fn extracts_unprefixed_and_multiline_label_pairs_while_rejecting_prose() {
        let mut items = Vec::new();
        for i in 0..5 {
            items.push((
                format!("a_{i}"),
                format!("minimum payment due on car bill {i}\nlabel: 12"),
            ));
            items.push((
                format!("b_{i}"),
                format!(
                    "[2023-05-01 | user] User: freeze my stolen card {i}\nSystem: Sure\nlabel: 45"
                ),
            ));
        }
        let ex = extract_labeled_exemplars_from_texts(&items);
        assert_eq!(ex.len(), 10);
        assert!(
            ex.iter()
                .any(|e| e.label == "12" && e.text.contains("car bill"))
        );
        assert!(
            ex.iter()
                .any(|e| e.label == "45" && e.text.contains("stolen card"))
        );

        let prose: Vec<(String, String)> = (0..12)
            .map(|i| {
                (
                    format!("p_{i}"),
                    format!("Chapter {i}: The curator discussed the museum exhibit schedule."),
                )
            })
            .collect();
        assert!(extract_labeled_exemplars_from_texts(&prose).is_empty());
    }

    #[test]
    fn preserves_trailing_label_for_long_multiline_exemplars() {
        let mut items = Vec::new();
        let filler = "This is a detailed customer inquiry describing international wire processing and compliance checks. ".repeat(14);
        for i in 0..5 {
            items.push((
                format!("long_a_{i}"),
                format!("input: transfer inquiry {i}\n{filler}\nclosing status pending\nlabel: 18"),
            ));
            items.push((
                format!("long_b_{i}"),
                format!("input: card inquiry {i}\n{filler}\nclosing status frozen\nlabel: 45"),
            ));
        }
        let ex = extract_labeled_exemplars_from_texts(&items);
        assert_eq!(ex.len(), 10);
        assert!(
            ex.iter()
                .any(|e| e.label == "18" && e.text.contains("closing status pending"))
        );
        assert!(
            ex.iter()
                .any(|e| e.label == "45" && e.text.contains("closing status frozen"))
        );
    }
}
