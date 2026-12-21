#[path = "folding_synopsis.rs"]
mod synopsis;
#[path = "folding_tiles.rs"]
mod tiles;

pub use synopsis::{
    ChapterSynopsis, DEFAULT_SYNOPSIS_MAX_TOKENS, DocumentSynopsis, SalientEntity, SynopsisPhase,
    build_hierarchical_synopsis, looks_like_structured_document,
};
pub use tiles::{
    DEFAULT_SKELETON_SECTIONS, LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS, MicroAtomSlice,
    NarrativeTile, bm25_search_tiles, fold_long_document_dual_track, slice_text_micro_atoms,
    slice_text_micro_atoms_default, tile_document_lossless, tile_document_lossless_tokens,
};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::budget::{MAX_ATOM_TOKENS, estimate_tokens};

const MIN_SECTION_BYTES: usize = 512;
const MAX_SECTION_BYTES: usize = 16_384;
const MAX_TITLE_BYTES: usize = 64;
const MAX_TRANSITION_BYTES: usize = 64;
const MAX_SECTION_ENTITIES: usize = 8;
const MAX_SECTION_TRANSITIONS: usize = 4;
const MAX_SECTION_MARKERS: usize = 4;
const MAX_GLOBAL_ENTITIES: usize = 24;
const WRAPPER_TOKEN_RESERVE: u32 = 36;

const STOPWORDS: &[&str] = &[
    "the",
    "this",
    "that",
    "these",
    "those",
    "there",
    "then",
    "than",
    "when",
    "where",
    "what",
    "which",
    "while",
    "with",
    "from",
    "into",
    "over",
    "under",
    "after",
    "before",
    "between",
    "through",
    "during",
    "about",
    "above",
    "below",
    "chapter",
    "section",
    "session",
    "step",
    "phase",
    "note",
    "summary",
    "overview",
    "however",
    "therefore",
    "because",
    "although",
    "since",
    "also",
    "next",
    "first",
    "second",
    "third",
    "finally",
    "some",
    "many",
    "most",
    "each",
    "every",
    "other",
    "such",
    "here",
    "they",
    "them",
    "their",
    "your",
    "have",
    "will",
    "would",
    "could",
    "should",
    "been",
    "being",
    "were",
    "does",
    "done",
    "just",
    "only",
    "very",
    "more",
    "much",
    "well",
    "even",
    "back",
    "still",
    "none",
    "true",
    "false",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldSectionRange {
    pub section_index: u32,
    pub title: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub entities: Vec<String>,
    pub transitions: Vec<String>,
    pub sequence_markers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralFoldIndex {
    pub doc_id: String,
    pub total_bytes: usize,
    pub section_count: u32,
    pub sections: Vec<FoldSectionRange>,
    pub global_entities: Vec<String>,
}

#[must_use]
pub fn fold_long_document(
    doc_id: &str,
    text: &str,
    max_section_bytes: usize,
) -> StructuralFoldIndex {
    let max_bytes = max_section_bytes.clamp(MIN_SECTION_BYTES, MAX_SECTION_BYTES);
    if text.is_empty() {
        return StructuralFoldIndex {
            doc_id: doc_id.to_string(),
            total_bytes: 0,
            section_count: 0,
            sections: Vec::new(),
            global_entities: Vec::new(),
        };
    }

    let ranges = partition_document_ranges(text, max_bytes);
    let mut sections = Vec::with_capacity(ranges.len());
    let mut entity_freq: BTreeMap<String, usize> = BTreeMap::new();

    for (idx, (byte_start, byte_end)) in ranges.into_iter().enumerate() {
        let slice = text.get(byte_start..byte_end).unwrap_or("");
        let entities = extract_entities(slice);
        for entity in &entities {
            *entity_freq.entry(entity.clone()).or_insert(0) += 1;
        }
        sections.push(FoldSectionRange {
            section_index: u32::try_from(idx).unwrap_or(u32::MAX),
            title: extract_title(slice),
            byte_start,
            byte_end,
            entities,
            transitions: extract_transitions(slice),
            sequence_markers: extract_sequence_markers(slice),
        });
    }

    let mut ranked: Vec<(String, usize)> = entity_freq.into_iter().collect();
    ranked.sort_by(|a, b| Reverse(a.1).cmp(&Reverse(b.1)).then_with(|| a.0.cmp(&b.0)));
    let global_entities = ranked
        .into_iter()
        .take(MAX_GLOBAL_ENTITIES)
        .map(|(entity, _)| entity)
        .collect();

    StructuralFoldIndex {
        doc_id: doc_id.to_string(),
        total_bytes: text.len(),
        section_count: u32::try_from(sections.len()).unwrap_or(u32::MAX),
        sections,
        global_entities,
    }
}

#[must_use]
pub fn render_fold_skeleton_line(section: &FoldSectionRange, blob_id: &str) -> String {
    let max_tokens = u32::from(MAX_ATOM_TOKENS).saturating_sub(WRAPPER_TOKEN_RESERVE);
    let suffix = format!(
        "@blob:{}[{}..{}]",
        sanitize_inline(blob_id),
        section.byte_start,
        section.byte_end
    );
    let mut parts = vec![format!("sec={}", section.section_index)];
    let clean_title = sanitize_inline(&section.title);
    if !clean_title.is_empty() {
        parts.push(format!("title=\"{clean_title}\""));
    }
    push_joined_field(&mut parts, "seq", &section.sequence_markers, ",");
    push_joined_field(&mut parts, "ent", &section.entities, ",");
    push_joined_field(&mut parts, "tr", &section.transitions, "; ");
    fit_within_token_budget(&parts.join(" "), &suffix, max_tokens)
}

#[must_use]
pub fn render_fold_map_summary(index: &StructuralFoldIndex, blob_id: &str) -> String {
    let max_tokens = u32::from(MAX_ATOM_TOKENS).saturating_sub(WRAPPER_TOKEN_RESERVE);
    let suffix = format!("@blob:{}", sanitize_inline(blob_id));
    let mut parts = vec![
        format!("doc={}", sanitize_inline(&index.doc_id)),
        format!("sections={}", index.section_count),
        format!("bytes={}", index.total_bytes),
    ];
    push_joined_field(&mut parts, "ent", &index.global_entities, ",");
    fit_within_token_budget(&parts.join(" "), &suffix, max_tokens)
}

fn push_joined_field(parts: &mut Vec<String>, key: &str, items: &[String], sep: &str) {
    if !items.is_empty() {
        let joined = items
            .iter()
            .map(|s| sanitize_inline(s))
            .collect::<Vec<String>>()
            .join(sep);
        parts.push(format!("{key}=[{joined}]"));
    }
}

fn partition_document_ranges(text: &str, max_bytes: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let total = text.len();
    let mut cursor = 0usize;

    while cursor < total {
        let raw_limit = cursor.saturating_add(max_bytes).min(total);
        let mut limit = floor_char_boundary(text, raw_limit);
        if limit <= cursor {
            limit = next_char_boundary(text, cursor);
        }

        let window = text.get(cursor..limit).unwrap_or("");
        let split_end = if let Some(rel_heading) = find_first_structural_heading(window) {
            cursor.saturating_add(rel_heading)
        } else if limit == total {
            total
        } else if let Some(rel_para) = window
            .rfind("\n\n")
            .map(|p| p.saturating_add(2))
            .filter(|&e| e > 0 && e <= window.len())
        {
            cursor.saturating_add(rel_para)
        } else if let Some(rel_nl) = window.rfind('\n') {
            cursor.saturating_add(rel_nl).saturating_add(1)
        } else if let Some(rel_ws) = find_last_whitespace_end(window) {
            cursor.saturating_add(rel_ws)
        } else {
            limit
        };

        let end = if split_end > cursor && split_end <= total && text.is_char_boundary(split_end) {
            split_end
        } else {
            limit
        };
        ranges.push((cursor, end));
        cursor = end;
    }
    ranges
}

fn find_first_structural_heading(window: &str) -> Option<usize> {
    let mut offset = 0usize;
    for (idx, line) in window.split_inclusive('\n').enumerate() {
        if idx > 0 && is_structural_heading_line(line) {
            return Some(offset);
        }
        offset = offset.saturating_add(line.len());
    }
    None
}

fn is_structural_heading_line(line: &str) -> bool {
    let t = line.trim_start_matches([' ', '\t']);
    t.starts_with("# ")
        || t.starts_with("## ")
        || t.starts_with("### ")
        || t.starts_with("=== ")
        || starts_with_ascii_ci(t, "chapter ")
        || starts_with_ascii_ci(t, "section ")
        || starts_with_ascii_ci(t, "session ")
}

fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn find_last_whitespace_end(window: &str) -> Option<usize> {
    for (idx, ch) in window.char_indices().rev() {
        if ch.is_whitespace() {
            let end = idx.saturating_add(ch.len_utf8());
            if end > 0 && end <= window.len() {
                return Some(end);
            }
        }
    }
    None
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut pos = idx.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    match s.get(idx..).and_then(|rest| rest.chars().next()) {
        Some(ch) => idx.saturating_add(ch.len_utf8()).min(s.len()),
        None => s.len(),
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    s.get(..floor_char_boundary(s, max_bytes)).unwrap_or("")
}

fn sanitize_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    out.trim().to_string()
}

fn extract_title(section_text: &str) -> String {
    for line in section_text.lines() {
        let stripped = line.trim().trim_start_matches('#').trim();
        if !stripped.is_empty() {
            return truncate_utf8_bytes(stripped, MAX_TITLE_BYTES).to_string();
        }
    }
    String::new()
}

fn extract_entities(section_text: &str) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for raw in section_text.split_whitespace() {
        let token = raw.trim_matches(|c: char| {
            !c.is_alphanumeric() && c != ':' && c != '_' && c != '-' && !is_cjk(c)
        });
        if !token.is_empty()
            && (is_colon_namespaced_entity(token) || is_title_or_camel_entity(token))
        {
            set.insert(token.to_string());
        }
    }
    extract_cjk_spans(section_text, &mut set);
    set.into_iter().take(MAX_SECTION_ENTITIES).collect()
}

fn is_colon_namespaced_entity(token: &str) -> bool {
    let Some((lhs, rhs)) = token.split_once(':') else {
        return false;
    };
    if lhs.len() < 2 || rhs.is_empty() {
        return false;
    }
    lhs.bytes().any(|b| b.is_ascii_alphabetic())
        && lhs
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && rhs
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
        && !lhs.eq_ignore_ascii_case("http")
        && !lhs.eq_ignore_ascii_case("https")
}

fn is_title_or_camel_entity(token: &str) -> bool {
    if token.len() < 3 || token.len() > 48 || !token.is_ascii() {
        return false;
    }
    let bytes = token.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_uppercase)
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return false;
    }
    let has_lower = bytes.iter().any(u8::is_ascii_lowercase);
    let has_internal_upper = bytes
        .get(1..)
        .is_some_and(|r| r.iter().any(u8::is_ascii_uppercase));
    (has_lower || has_internal_upper) && !STOPWORDS.contains(&token.to_ascii_lowercase().as_str())
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

fn extract_cjk_spans(section_text: &str, out: &mut BTreeSet<String>) {
    let mut current = String::new();
    let mut char_count = 0usize;
    for ch in section_text.chars() {
        if is_cjk(ch) {
            if char_count < 6 {
                current.push(ch);
            }
            char_count += 1;
        } else {
            if char_count >= 2 && !current.is_empty() {
                out.insert(current.clone());
            }
            current.clear();
            char_count = 0;
        }
    }
    if char_count >= 2 && !current.is_empty() {
        out.insert(current);
    }
}

fn extract_transitions(section_text: &str) -> Vec<String> {
    const MARKERS: [&str; 12] = [
        "->",
        "=>",
        "changed to",
        "moved to",
        "became",
        "replaced",
        "superseded",
        "upgraded",
        "migrated",
        "switched",
        "decided",
        "resolved",
    ];
    let mut results = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for line in section_text.lines() {
        for raw_clause in line.split([';', '。', '；']) {
            let trimmed = raw_clause.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if MARKERS.iter().any(|m| lower.contains(m)) {
                let clipped = truncate_utf8_bytes(trimmed, MAX_TRANSITION_BYTES).trim();
                if !clipped.is_empty() && seen.insert(clipped.to_string()) {
                    results.push(clipped.to_string());
                    if results.len() >= MAX_SECTION_TRANSITIONS {
                        return results;
                    }
                }
            }
        }
    }
    results
}

fn extract_sequence_markers(section_text: &str) -> Vec<String> {
    let mut results = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let bytes = section_text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len && results.len() < MAX_SECTION_MARKERS {
        if i + 10 <= len && is_iso_date_at(bytes, i) {
            let prev_ok = i == 0 || !bytes.get(i - 1).is_some_and(u8::is_ascii_digit);
            let next_ok = i + 10 == len || !bytes.get(i + 10).is_some_and(u8::is_ascii_digit);
            if prev_ok
                && next_ok
                && let Some(date_str) = section_text.get(i..i + 10)
            {
                if seen.insert(date_str.to_string()) {
                    results.push(date_str.to_string());
                }
                i += 10;
                continue;
            }
        }
        if let Some((marker, advance)) = match_numbered_marker(section_text, i) {
            if seen.insert(marker.clone()) {
                results.push(marker);
            }
            i = i.saturating_add(advance);
            continue;
        }
        i = next_char_boundary(section_text, i);
    }
    results
}

fn is_iso_date_at(bytes: &[u8], i: usize) -> bool {
    let Some(s) = bytes.get(i..i + 10) else {
        return false;
    };
    s.get(4) == Some(&b'-')
        && s.get(7) == Some(&b'-')
        && s.get(0..4)
            .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
        && s.get(5..7)
            .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
        && s.get(8..10)
            .is_some_and(|p| p.iter().all(u8::is_ascii_digit))
}

fn match_numbered_marker(text: &str, start: usize) -> Option<(String, usize)> {
    const PREFIXES: [(&str, &str); 4] = [
        ("chapter", "Chapter"),
        ("session", "Session"),
        ("step", "Step"),
        ("phase", "Phase"),
    ];
    if start > 0 {
        let prev = text.as_bytes().get(start - 1)?;
        if prev.is_ascii_alphanumeric() || *prev == b'_' {
            return None;
        }
    }
    let rest = text.get(start..)?;
    for (needle, canonical) in PREFIXES {
        if starts_with_ascii_ci(rest, needle) {
            let after_word = rest.get(needle.len()..)?;
            let ws_len = after_word
                .bytes()
                .take_while(|b| *b == b' ' || *b == b'\t')
                .count();
            if ws_len == 0 {
                continue;
            }
            let after_ws = after_word.get(ws_len..)?;
            let digit_len = after_ws.bytes().take_while(u8::is_ascii_digit).count();
            if digit_len == 0 {
                continue;
            }
            let digits = after_ws.get(..digit_len)?;
            return Some((
                format!("{canonical} {digits}"),
                needle.len() + ws_len + digit_len,
            ));
        }
    }
    None
}

fn binary_search_utf8_fit<F>(text: &str, max_tokens: u32, build: F) -> Option<String>
where
    F: Fn(&str) -> String,
{
    let mut bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    bounds.push(text.len());
    let mut lo = 0usize;
    let mut hi = bounds.len().saturating_sub(1);
    let mut best: Option<String> = None;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let head = text
            .get(..bounds.get(mid).copied().unwrap_or(0))
            .unwrap_or("");
        let candidate = build(head);
        if estimate_tokens(&candidate) <= max_tokens {
            best = Some(candidate);
            lo = mid.saturating_add(1);
        } else if mid == 0 {
            break;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    best
}

fn snap_clean_utf8_boundary(head: &str) -> &str {
    let trimmed = head.trim_end();
    if trimmed.is_empty() {
        return "";
    }
    let mut best_sent: Option<usize> = None;
    let mut best_clause: Option<usize> = None;
    for (idx, ch) in trimmed.char_indices() {
        let after = idx + ch.len_utf8();
        let next_ws_or_end = trimmed
            .get(after..)
            .and_then(|r| r.chars().next())
            .is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | ')' | ']'));
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
            && next_ws_or_end
            && after * 100 >= trimmed.len() * 40
            && after >= 16
        {
            best_sent = Some(after);
        } else if matches!(ch, ';' | ',' | ':' | '；' | '，' | '：')
            && next_ws_or_end
            && idx * 100 >= trimmed.len() * 50
            && idx >= 12
        {
            best_clause = Some(idx);
        }
    }
    if let Some(end) = best_sent {
        return trimmed.get(..end).unwrap_or(trimmed).trim_end();
    }
    let cut = if let Some(clause_end) = best_clause {
        clause_end
    } else {
        trimmed
            .rfind(char::is_whitespace)
            .filter(|&pos| pos * 100 >= trimmed.len() * 55)
            .unwrap_or(trimmed.len())
    };
    trimmed
        .get(..cut)
        .unwrap_or(trimmed)
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—' | '–' | '，' | '；' | '：')
        })
}

fn fit_within_token_budget(prefix: &str, suffix: &str, max_tokens: u32) -> String {
    let full = if prefix.is_empty() {
        suffix.to_string()
    } else {
        format!("{prefix} {suffix}")
    };
    if estimate_tokens(&full) <= max_tokens {
        return full;
    }
    if let Some(fitted) = binary_search_utf8_fit(prefix, max_tokens, |head| {
        let clipped = snap_clean_utf8_boundary(head);
        if clipped.is_empty() {
            suffix.to_string()
        } else {
            format!("{clipped} {suffix}")
        }
    }) {
        return fitted;
    }
    binary_search_utf8_fit(suffix, max_tokens, str::to_string).unwrap_or_default()
}

#[cfg(test)]
#[path = "folding_test.rs"]
mod tests;
