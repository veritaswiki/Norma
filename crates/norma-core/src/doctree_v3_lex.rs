use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::budget::estimate_tokens;
use crate::doctree_v3_lex_tables::{HONORIFIC_PREFIXES, QUERY_STOP, STOP_ENTITIES};
pub(crate) use crate::doctree_v3_lex_tables::{SETTING_REL_CUES, TURNING_CUES};
use crate::narrative_slice_engine::{
    BLOB_TILE_OVERLAP_TOKENS, BLOB_TILE_TARGET_TOKENS, BlobTileSpan, MAX_BLOB_TILES_4MIB,
    MAX_INDEXED_BLOB_BYTES, SubqueryLegCoverage,
};

const MAX_SENTENCE_BYTES: usize = 360;

pub(crate) fn floor_char(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn ceil_char(s: &str, min_bytes: usize) -> usize {
    let mut pos = min_bytes.min(s.len());
    while pos < s.len() && !s.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

pub(crate) fn snap_end(text: &str, start: usize, raw_end: usize) -> usize {
    let clamped = floor_char(text, raw_end.min(text.len()));
    if clamped <= start {
        return ceil_char(text, start.saturating_add(1));
    }
    let span = clamped.saturating_sub(start);
    let win_start = ceil_char(text, clamped.saturating_sub((span / 5).min(256)));
    if let Some(win) = text.get(win_start..clamped) {
        if let Some(rel) = win.rfind('\n') {
            let cand = win_start.saturating_add(rel).saturating_add(1);
            if cand > start && cand <= clamped {
                return cand;
            }
        }
        if let Some(rel) = win.rfind(['.', '!', '?', '。', '！', '？']) {
            let ch_len = win
                .get(rel..)
                .and_then(|r| r.chars().next())
                .map_or(1, char::len_utf8);
            let cand = win_start.saturating_add(rel).saturating_add(ch_len);
            if cand > start && cand <= clamped {
                return cand;
            }
        }
        if let Some(rel) = win.as_bytes().iter().rposition(u8::is_ascii_whitespace) {
            let cand = win_start.saturating_add(rel).saturating_add(1);
            if cand > start && cand <= clamped {
                return cand;
            }
        }
    }
    clamped
}

fn snap_start(text: &str, raw_start: usize, end: usize) -> usize {
    let clamped = ceil_char(text, raw_start.min(end));
    let win_end = floor_char(text, clamped.saturating_add(96).min(end));
    if let Some(win) = text.get(clamped..win_end)
        && let Some(rel) = win.as_bytes().iter().position(u8::is_ascii_whitespace)
    {
        let cand = clamped.saturating_add(rel).saturating_add(1);
        if cand > clamped && cand < end {
            return cand;
        }
    }
    clamped
}

pub(crate) fn slice_blob_tiles_4mib_impl(text: &str) -> Vec<BlobTileSpan> {
    if text.is_empty() {
        return Vec::new();
    }
    let capped_len = floor_char(text, MAX_INDEXED_BLOB_BYTES);
    let capped = text.get(..capped_len).unwrap_or("");
    if capped.is_empty() {
        return Vec::new();
    }
    let sample_len = floor_char(capped, 16_384);
    let sample = capped.get(..sample_len).unwrap_or(capped);
    let sample_toks = estimate_tokens(sample).max(1) as f32;
    let avg_bpt = ((sample.len() as f32) / sample_toks).clamp(1.2, 6.0);
    let base_target = ((f32::from(BLOB_TILE_TARGET_TOKENS) * avg_bpt) as usize).clamp(1_600, 3_600);
    let overlap_bytes =
        ((f32::from(BLOB_TILE_OVERLAP_TOKENS) * avg_bpt) as usize).clamp(160, base_target / 3);
    let min_step = capped
        .len()
        .div_ceil(MAX_BLOB_TILES_4MIB.saturating_sub(2).max(1));
    let target_bytes = base_target.max(min_step.saturating_add(overlap_bytes).saturating_add(256));

    let mut out = Vec::new();
    let mut start = 0usize;
    while start < capped.len() && out.len() < MAX_BLOB_TILES_4MIB {
        let raw_end = if out.len() + 1 == MAX_BLOB_TILES_4MIB {
            capped.len()
        } else {
            start.saturating_add(target_bytes).min(capped.len())
        };
        let end = if raw_end >= capped.len() {
            capped.len()
        } else {
            snap_end(capped, start, raw_end)
        };
        if end <= start {
            break;
        }
        let slice = capped.get(start..end).unwrap_or("");
        if !slice.trim().is_empty() {
            let tok_est = u16::try_from(estimate_tokens(slice).max(1)).unwrap_or(u16::MAX);
            out.push(BlobTileSpan {
                tile_idx: u16::try_from(out.len()).unwrap_or(u16::MAX),
                byte_start: u32::try_from(start).unwrap_or(u32::MAX),
                byte_end: u32::try_from(end).unwrap_or(u32::MAX),
                token_est: tok_est,
            });
        }
        if end >= capped.len() {
            break;
        }
        let anchor = end.saturating_sub(overlap_bytes);
        let snapped = snap_start(capped, anchor, end);
        let next = if snapped > start && snapped <= end {
            snapped
        } else {
            let fb = floor_char(capped, anchor);
            if fb > start && fb <= end {
                fb
            } else {
                let step = ceil_char(capped, start.saturating_add(1));
                if step > start && step <= end {
                    step
                } else {
                    end
                }
            }
        };
        start = next;
    }
    out
}

fn strip_bracket_prefix(line: &str) -> &str {
    let mut s = line.trim();
    loop {
        if let Some((brk, tail)) = s.strip_prefix('[').and_then(|r| r.split_once(']'))
            && brk.len() <= 128
        {
            s = tail.trim_start();
            continue;
        }
        return s;
    }
}

pub(crate) fn clean_slice_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        let cleaned = strip_bracket_prefix(line);
        if cleaned.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        if cleaned.contains('\u{00ac}') {
            let norm = cleaned.replace("\u{00ac} ", "").replace('\u{00ac}', "");
            out.push_str(&norm);
        } else {
            out.push_str(cleaned);
        }
    }
    out
}

fn clean_word(raw: &str) -> &str {
    let t = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '’');
    t.strip_suffix("'s")
        .or_else(|| t.strip_suffix("’s"))
        .unwrap_or(t)
}

fn is_valid_entity_token(w: &str) -> bool {
    if w.len() < 2 || w.contains('\'') || w.contains('’') {
        return false;
    }
    w.chars().next().is_some_and(char::is_uppercase) && w.chars().skip(1).any(char::is_lowercase)
}

pub(crate) fn sanitize_sentence(s: &str, max_bytes: usize) -> String {
    let compact: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.len() <= max_bytes {
        return compact;
    }
    let end = floor_char(&compact, max_bytes);
    let head = compact.get(..end).unwrap_or("");
    let cut = head
        .rfind(['.', '!', '?', '。', '！', '？'])
        .filter(|&p| p * 100 >= end * 45)
        .map(|p| {
            p + head
                .get(p..)
                .and_then(|r| r.chars().next())
                .map_or(1, char::len_utf8)
        })
        .or_else(|| {
            head.rfind(char::is_whitespace)
                .filter(|&p| p * 100 >= end * 55)
        })
        .unwrap_or(end);
    compact.get(..cut).unwrap_or("").trim().to_owned()
}

pub(crate) fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if !matches!(ch, '.' | '!' | '?' | '\n' | '。' | '！' | '？') {
            continue;
        }
        if ch == '.' {
            let next_ok = text
                .get(idx + 1..)
                .and_then(|r| r.chars().next())
                .is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | ')'));
            if !next_ok {
                continue;
            }
            let before = text.get(start..idx).unwrap_or("");
            let last = before
                .split_whitespace()
                .last()
                .map(|w| clean_word(w).to_ascii_lowercase())
                .unwrap_or_default();
            if HONORIFIC_PREFIXES.contains(&last.as_str()) {
                continue;
            }
        }
        let end = idx + ch.len_utf8();
        if let Some(seg) = text.get(start..end) {
            let clean = sanitize_sentence(seg, MAX_SENTENCE_BYTES);
            let starts_lower = clean.chars().next().is_some_and(char::is_lowercase);
            if clean.len() >= 28 && !starts_lower {
                out.push(clean);
            }
        }
        start = end;
    }
    if start < text.len()
        && let Some(tail) = text.get(start..)
    {
        let clean = sanitize_sentence(tail, MAX_SENTENCE_BYTES);
        let starts_lower = clean.chars().next().is_some_and(char::is_lowercase);
        if clean.len() >= 28 && !starts_lower {
            out.push(clean);
        }
    }
    out
}

pub(crate) fn extract_heading(slice: &str, ch_idx: usize, act: u8) -> String {
    for line in slice.lines().take(6) {
        let t = strip_bracket_prefix(line);
        if let Some(h) = t.strip_prefix('#') {
            let clean = sanitize_sentence(h.trim_start_matches('#').trim(), 48);
            if !clean.is_empty() {
                return clean;
            }
        }
        let low = t.to_ascii_lowercase();
        if (low.starts_with("chapter ") || low.starts_with("part ") || low.starts_with("book "))
            && t.len() <= 64
        {
            return sanitize_sentence(t, 48);
        }
    }
    format!("Act{act}-Ch{:02}", ch_idx + 1)
}

#[derive(Default)]
struct EntStat {
    mentions: usize,
    spread: usize,
    mid_sent: usize,
    honorific: bool,
    act_mask: u8,
}

fn extract_proper_nouns_in_slice(cleaned: &str) -> BTreeMap<String, (usize, usize, bool)> {
    let mut counts: BTreeMap<String, (usize, usize, bool)> = BTreeMap::new();
    for line in cleaned.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let mut i = 0usize;
        let mut at_start = true;
        while i < tokens.len() {
            let raw = tokens[i];
            let ends_sent = raw.ends_with(['.', '!', '?', '。', '！', '？']);
            let w = clean_word(raw);
            let is_cap = is_valid_entity_token(w);
            let low = w.to_ascii_lowercase();
            let is_hon = HONORIFIC_PREFIXES.contains(&low.as_str());
            if is_cap && (!STOP_ENTITIES.contains(&low.as_str()) || is_hon) {
                let mut phrase = vec![w];
                let mut j = i + 1;
                let mut prev_end = ends_sent;
                while j < tokens.len() && phrase.len() < 3 && (!prev_end || is_hon) {
                    let nr = tokens[j];
                    let nw = clean_word(nr);
                    let ncap = is_valid_entity_token(nw);
                    let nlow = nw.to_ascii_lowercase();
                    if ncap && !STOP_ENTITIES.contains(&nlow.as_str()) {
                        phrase.push(nw);
                        prev_end = nr.ends_with(['.', '!', '?', '。', '！', '？']);
                        j += 1;
                    } else {
                        break;
                    }
                }
                if phrase.len() >= 2 || (!is_hon && w.len() >= 3) {
                    let key = phrase.join(" ");
                    let e = counts.entry(key).or_insert((0, 0, false));
                    e.0 = e.0.saturating_add(1);
                    if !at_start {
                        e.1 = e.1.saturating_add(1);
                    }
                    if phrase.len() >= 2 && is_hon {
                        e.2 = true;
                    }
                }
                at_start = prev_end;
                i = j;
                continue;
            }
            at_start = ends_sent;
            i += 1;
        }
    }
    counts
}

pub(crate) type GlobalEntitySummary = (String, usize, u8);

pub(crate) fn compute_global_entities(
    chapter_texts: &[(u8, String)],
) -> (Vec<GlobalEntitySummary>, Vec<Vec<String>>) {
    let mut global: BTreeMap<String, EntStat> = BTreeMap::new();
    let mut per_ch: Vec<Vec<String>> = Vec::with_capacity(chapter_texts.len());
    for (act, cleaned) in chapter_texts {
        let local = extract_proper_nouns_in_slice(cleaned);
        let mut ranked: Vec<(String, usize)> = Vec::with_capacity(local.len());
        let bit = 1u8 << act.saturating_sub(1).min(2);
        for (name, (m, mid, hon)) in local {
            let st = global.entry(name.clone()).or_default();
            st.mentions = st.mentions.saturating_add(m);
            st.spread = st.spread.saturating_add(1);
            st.mid_sent = st.mid_sent.saturating_add(mid);
            st.honorific = st.honorific || hon;
            st.act_mask |= bit;
            ranked.push((name, m));
        }
        ranked.sort_by(|a, b| Reverse(a.1).cmp(&Reverse(b.1)).then_with(|| a.0.cmp(&b.0)));
        per_ch.push(ranked.into_iter().take(6).map(|(n, _)| n).collect());
    }

    let min_spread = if chapter_texts.len() >= 6 { 2 } else { 1 };
    let mut scored: Vec<(u64, String, usize, u8)> = global
        .into_iter()
        .filter(|(n, st)| {
            st.spread >= min_spread && (st.mid_sent > 0 || st.honorific || n.contains(' '))
        })
        .map(|(n, st)| {
            let sp = st.spread as u64;
            let acts = u64::from(st.act_mask.count_ones());
            let sc = sp
                .saturating_mul(sp)
                .saturating_mul(14)
                .saturating_add((st.mentions as u64).saturating_mul(2))
                .saturating_add((st.mid_sent as u64).saturating_mul(8))
                .saturating_add(acts.saturating_mul(40))
                .saturating_add(if st.honorific {
                    sp.saturating_mul(20)
                } else {
                    0
                })
                .saturating_add(if n.contains(' ') {
                    sp.saturating_mul(16)
                } else {
                    0
                });
            (sc, n, st.spread, st.act_mask)
        })
        .collect();
    scored.sort_by(|a, b| Reverse(a.0).cmp(&Reverse(b.0)).then_with(|| a.1.cmp(&b.1)));

    let mut dedup: Vec<(String, usize, u8)> = Vec::with_capacity(16);
    for (_, name, spread, mask) in scored {
        let low = name.to_ascii_lowercase();
        let dup = dedup.iter().any(|(e, esp, _)| {
            let el = e.to_ascii_lowercase();
            (el.contains(&low) && spread <= esp.saturating_add(2))
                || (low.contains(&el) && *esp >= spread)
        });
        if !dup {
            dedup.push((name, spread, mask));
            if dedup.len() >= 14 {
                break;
            }
        }
    }
    (dedup, per_ch)
}

pub(crate) fn tokenize_content_terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let low = raw.trim().to_ascii_lowercase();
        if low.chars().count() < 3 || QUERY_STOP.contains(&low.as_str()) {
            continue;
        }
        if seen.insert(low.clone()) {
            out.push(low);
        }
    }
    out
}

pub(crate) fn analyze_subquery_coverage_impl(
    query: &str,
    compiled_text_lower: &str,
) -> Vec<SubqueryLegCoverage> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let plan = crate::subquery_decomposer::decompose_subqueries(trimmed, None);
    let clean = if plan.clean_query.trim().is_empty() {
        trimmed
    } else {
        plan.clean_query.trim()
    };

    let mut leg_specs: Vec<(String, Vec<String>)> = Vec::new();
    if plan.legs.len() >= 2 {
        for leg in plan.legs.into_iter().take(6) {
            let mut terms = Vec::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for raw in leg.focus_terms.into_iter().chain(leg.shared_terms) {
                let low = raw.trim().to_ascii_lowercase();
                if low.chars().count() >= 3
                    && !QUERY_STOP.contains(&low.as_str())
                    && seen.insert(low.clone())
                {
                    terms.push(low);
                }
            }
            if !terms.is_empty() {
                let label = sanitize_sentence(&terms.join(" "), 120);
                leg_specs.push((label, terms));
            }
        }
    }
    if leg_specs.is_empty() {
        let mut raw_legs: Vec<String> = Vec::new();
        for sep in [
            " and ",
            " as well as ",
            " vs ",
            " versus ",
            " compared to ",
            "; ",
            "；",
            "以及",
            "并且",
        ] {
            if let Some((a, b)) = clean.split_once(sep)
                && a.trim().len() >= 6
                && b.trim().len() >= 6
            {
                raw_legs.push(a.trim().to_owned());
                raw_legs.push(b.trim().to_owned());
                break;
            }
        }
        if raw_legs.is_empty() {
            raw_legs.push(clean.to_owned());
        }
        raw_legs.truncate(6);
        for leg in raw_legs {
            let terms = tokenize_content_terms(&leg);
            leg_specs.push((sanitize_sentence(&leg, 120), terms));
        }
    }

    let mut out = Vec::with_capacity(leg_specs.len());
    for (idx, (leg_query, terms)) in leg_specs.into_iter().enumerate() {
        let mut matched = Vec::new();
        let mut missing = Vec::new();
        for t in terms {
            if compiled_text_lower.contains(t.as_str()) {
                matched.push(t);
            } else {
                missing.push(t);
            }
        }
        let total = matched.len().saturating_add(missing.len());
        let conf = matched
            .len()
            .saturating_mul(1_000)
            .checked_div(total)
            .map_or(1_000, |v| u32::try_from(v).unwrap_or(1_000));
        let covered = missing.is_empty() || (total >= 3 && conf >= 650);
        out.push(SubqueryLegCoverage {
            leg_id: u8::try_from(idx + 1).unwrap_or(u8::MAX),
            leg_query,
            covered,
            matched_terms: matched,
            missing_terms: missing,
            top_confidence_milli: conf,
        });
    }
    out
}
