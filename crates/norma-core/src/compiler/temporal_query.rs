use crate::fxhash::FxHashSet;

use super::super::temporal::{
    civil_from_days, extract_all_dates_with_anchor, extract_or_resolve_iso_date, format_iso_date,
    parse_iso_date,
};
use super::inline::{
    annotate_inline_temporal_dates, collect_body_resolved_dates, strip_leading_header_anchor,
};
use super::parse_cjk_explicit_date;

fn month_full_name(m: u8) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    }
}

fn normalize_relative_temporal_phrases(text: &str) -> String {
    let mut s = text.to_ascii_lowercase();
    for (from, to) in [
        ("a couple of ", "two "),
        ("couple of ", "two "),
        ("half a year", "6 months"),
        ("last night", "yesterday"),
        ("tonight", "today"),
        ("this morning", "today"),
        ("this afternoon", "today"),
        ("this evening", "today"),
    ] {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }
    s
}

#[must_use]
pub fn parse_reference_date_iso(
    question_date: Option<&str>,
    reference_timestamp_ms: Option<i64>,
) -> Option<String> {
    if let Some(raw) = question_date {
        let t = raw.trim();
        if !t.is_empty() {
            if let Some((y, m, d)) = parse_iso_date(t) {
                return Some(format_iso_date(y, m, d));
            }
            if t.len() > 10
                && let Some(prefix) = t.get(..10)
                && matches!(t.as_bytes().get(10), Some(b'T' | b't' | b' '))
                && let Some((y, m, d)) = parse_iso_date(prefix)
            {
                return Some(format_iso_date(y, m, d));
            }
            if let Some(iso) = extract_or_resolve_iso_date(t, None) {
                return Some(iso);
            }
            if let Some(cjk) = parse_cjk_explicit_date(t) {
                return Some(cjk);
            }
            if let Some(first) = extract_all_dates_with_anchor(t, None).into_iter().next() {
                return Some(first);
            }
        }
    }
    if let Some(ms) = reference_timestamp_ms {
        let days = ms.div_euclid(86_400_000);
        let (y, m, d) = civil_from_days(days);
        if (1900..=2100).contains(&y) {
            return Some(format_iso_date(y, m, d));
        }
    }
    None
}

fn collect_resolved_dates_normalized(text: &str, anchor_iso: &str) -> Vec<String> {
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let mut out = Vec::new();
    for iso in collect_body_resolved_dates(text, anchor_iso) {
        if parse_iso_date(&iso).is_some() && seen.insert(iso.clone()) {
            out.push(iso);
        }
    }
    let normalized = normalize_relative_temporal_phrases(text);
    for iso in collect_body_resolved_dates(&normalized, anchor_iso) {
        if parse_iso_date(&iso).is_some() && seen.insert(iso.clone()) {
            out.push(iso);
        }
    }
    out.sort_unstable();
    out
}

#[must_use]
pub fn resolve_query_temporal_anchors(
    query: &str,
    question_date: Option<&str>,
    reference_timestamp_ms: Option<i64>,
) -> Vec<String> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    if let Some(anchor_iso) = parse_reference_date_iso(question_date, reference_timestamp_ms) {
        return collect_resolved_dates_normalized(query, &anchor_iso);
    }
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let mut out = Vec::new();
    for iso in extract_all_dates_with_anchor(query, None) {
        if parse_iso_date(&iso).is_some() && seen.insert(iso.clone()) {
            out.push(iso);
        }
    }
    if let Some(cjk) = parse_cjk_explicit_date(query)
        && parse_iso_date(&cjk).is_some()
        && seen.insert(cjk.clone())
    {
        out.push(cjk);
    }
    out.sort_unstable();
    out
}

fn push_expanded_date_terms(iso: &str, seen: &mut FxHashSet<String>, out: &mut Vec<String>) {
    let Some((y, m, _)) = parse_iso_date(iso) else {
        return;
    };
    let canonical = iso.to_string();
    if seen.insert(canonical.clone()) {
        out.push(canonical);
    }
    let ym = format!("{y:04}-{m:02}");
    if seen.insert(ym.clone()) {
        out.push(ym);
    }
    let month_yr = format!("{} {y:04}", month_full_name(m));
    if seen.insert(month_yr.clone()) {
        out.push(month_yr);
    }
}

#[must_use]
pub fn expand_query_temporal_terms(
    query: &str,
    question_date: Option<&str>,
    reference_timestamp_ms: Option<i64>,
) -> Vec<String> {
    let resolved = resolve_query_temporal_anchors(query, question_date, reference_timestamp_ms);
    if resolved.is_empty() {
        return Vec::new();
    }
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let mut out = Vec::with_capacity(resolved.len() * 3);
    for iso in resolved {
        push_expanded_date_terms(&iso, &mut seen, &mut out);
    }
    out
}

#[must_use]
pub fn extract_inline_temporal_search_tokens(
    text: &str,
    fallback_anchor_iso: Option<&str>,
) -> Vec<String> {
    let (hdr_anchor, body) = strip_leading_header_anchor(text, fallback_anchor_iso);
    let Some(eff_anchor) = hdr_anchor.as_deref().or(fallback_anchor_iso) else {
        return Vec::new();
    };
    if parse_iso_date(eff_anchor).is_none() {
        return Vec::new();
    }
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let mut out = Vec::new();
    if let Some(ref h_iso) = hdr_anchor {
        push_expanded_date_terms(h_iso, &mut seen, &mut out);
    }
    for iso in collect_resolved_dates_normalized(body, eff_anchor) {
        push_expanded_date_terms(&iso, &mut seen, &mut out);
    }
    out
}

#[must_use]
pub fn annotate_text_with_inline_dates(text: &str, fallback_anchor_iso: Option<&str>) -> String {
    let (hdr_anchor, _) = strip_leading_header_anchor(text, fallback_anchor_iso);
    let Some(eff_anchor) = hdr_anchor.as_deref().or(fallback_anchor_iso) else {
        return text.to_string();
    };
    if parse_iso_date(eff_anchor).is_none() {
        return text.to_string();
    }
    annotate_inline_temporal_dates(text, eff_anchor)
}
