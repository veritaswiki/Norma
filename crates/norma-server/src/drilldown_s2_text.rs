use std::collections::BTreeSet;

use norma_core::{MAX_COMPILE_BYTES, estimate_tokens, extract_compact_evidence_snippet};

use crate::mcp_dispatch::truncate_utf8_in_place;

pub(super) const MAX_INJECTED_CLAUSE_TOKENS: u32 = 110;

const S2_STOPWORDS: &[&str] = &[
    "about",
    "after",
    "again",
    "against",
    "almost",
    "already",
    "also",
    "although",
    "always",
    "among",
    "another",
    "answer",
    "around",
    "because",
    "before",
    "being",
    "between",
    "could",
    "during",
    "every",
    "first",
    "found",
    "great",
    "having",
    "however",
    "into",
    "might",
    "never",
    "nothing",
    "other",
    "people",
    "please",
    "question",
    "really",
    "should",
    "since",
    "something",
    "still",
    "their",
    "there",
    "these",
    "thing",
    "things",
    "think",
    "those",
    "though",
    "through",
    "under",
    "until",
    "using",
    "where",
    "which",
    "while",
    "whose",
    "without",
    "would",
    "output",
];

pub(super) const CAUSAL_ANSWER_CUES: &[&str] = &[
    "because",
    "since",
    "therefore",
    "due to",
    "caused",
    "reason",
    "resulting",
    "required",
    "solely",
    "instead",
    "recommend",
    "answer",
    "因为",
    "由于",
    "所以",
    "原因",
    "导致",
];

pub(super) fn extract_clause_atom_id(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let (id, _) = rest.split_once(' ')?;
    (id.len() >= 6 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

pub(super) fn strip_scoped_delta_lines(delta_block: &str) -> Vec<String> {
    delta_block
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "[SCOPED_DELTA]" && *l != "[/SCOPED_DELTA]")
        .map(ToOwned::to_owned)
        .collect()
}

pub(super) fn extract_query_content_terms(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let low = raw.trim().to_ascii_lowercase();
        let min_len = if low.is_ascii() { 4 } else { 2 };
        if low.chars().count() < min_len || S2_STOPWORDS.contains(&low.as_str()) {
            continue;
        }
        if seen.insert(low.clone()) {
            out.push(low);
        }
    }
    out
}

pub(super) fn extract_clause_subject_prefix(clause: &str) -> Option<&str> {
    let after_meta = clause.split_once("] ").map_or(clause, |(_, r)| r);
    let head = after_meta.split_whitespace().next()?;
    let subj = head.rsplit_once('.').map(|(s, _)| s)?;
    if let Some(rest) = subj.strip_prefix("session:")
        && let Some((sess, _role)) = rest.rsplit_once(':')
    {
        return subj.get(..("session:".len() + sess.len()));
    }
    Some(subj)
}

pub(super) fn extract_auto_tile_base_prefix(clause: &str) -> Option<&str> {
    let after_meta = clause.split_once("] ").map_or(clause, |(_, r)| r);
    let slot_part = after_meta.split_whitespace().next()?;
    let (base, tail) = slot_part.rsplit_once("_t")?;
    (tail.len() >= 2 && tail.bytes().all(|b| b.is_ascii_digit())).then_some(base)
}

pub(super) fn compact_injected_clause(clause: &str, query: &str, max_tok: u32) -> String {
    let cap = max_tok.clamp(24, MAX_INJECTED_CLAUSE_TOKENS);
    if estimate_tokens(clause) <= cap {
        return clause.to_owned();
    }
    let split = clause
        .split_once(" += \"")
        .map(|(p, b)| (p, " += \"", b))
        .or_else(|| clause.split_once("] \"").map(|(p, b)| (p, "] \"", b)));
    let Some((prefix, sep, body_raw)) = split else {
        let max_bytes = (cap as usize).saturating_mul(3);
        let end = clause
            .char_indices()
            .take_while(|(i, _)| *i < max_bytes)
            .last()
            .map_or(clause.len(), |(i, c)| i + c.len_utf8());
        return clause.get(..end).unwrap_or(clause).to_owned();
    };
    let body = body_raw.strip_suffix('"').unwrap_or(body_raw);
    let body_cap = cap
        .saturating_sub(estimate_tokens(prefix).saturating_add(4))
        .max(16);
    let compact = extract_compact_evidence_snippet(body, query, body_cap);
    let trimmed = compact.trim();
    if trimmed.is_empty() {
        return clause.to_owned();
    }
    let formatted = format!(
        "{prefix}{sep}{}\"",
        trimmed.replace('"', "'").replace('\n', " ")
    );
    if estimate_tokens(&formatted) <= cap {
        return formatted;
    }
    let max_body_bytes = (body_cap as usize).saturating_mul(3);
    let end = trimmed
        .char_indices()
        .take_while(|(i, _)| *i < max_body_bytes)
        .last()
        .map_or(trimmed.len(), |(i, c)| i + c.len_utf8());
    let cut = trimmed.get(..end).unwrap_or(trimmed).trim_end();
    format!(
        "{prefix}{sep}{}\"",
        cut.replace('"', "'").replace('\n', " ")
    )
}

pub(super) fn build_scoped_delta(existing: &[String], added: &[String]) -> String {
    let mut new_delta = String::from("[SCOPED_DELTA]\n");
    for line in existing {
        new_delta.push_str(line);
        new_delta.push('\n');
    }
    for line in added {
        new_delta.push_str(line);
        new_delta.push('\n');
    }
    new_delta.push_str("[/SCOPED_DELTA]");
    if new_delta.len() > MAX_COMPILE_BYTES {
        truncate_utf8_in_place(&mut new_delta, MAX_COMPILE_BYTES);
    }
    new_delta
}

pub(super) fn build_candidate_full_text(
    orig_full: &str,
    orig_delta: &str,
    new_delta: &str,
) -> String {
    let mut out = if !orig_delta.is_empty() && orig_full.contains(orig_delta) {
        orig_full.replacen(orig_delta, new_delta, 1)
    } else if orig_full.is_empty() {
        new_delta.to_owned()
    } else {
        let mut base = orig_full.to_owned();
        if let Some(pos) = base.find("[SCOPED_DELTA]") {
            base.truncate(pos);
        }
        if !base.is_empty() && !base.ends_with('\n') {
            base.push('\n');
        }
        base.push_str(new_delta);
        base
    };
    if out.len() > MAX_COMPILE_BYTES {
        truncate_utf8_in_place(&mut out, MAX_COMPILE_BYTES);
    }
    out
}
