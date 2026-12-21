use std::collections::BTreeSet;

use norma_core::{AtomKind, Cardinality, CompactStep, GuardPolarity, MAX_OPERATOR_STEPS};

use super::extract::{
    ensure_non_empty, is_prohibition_line, is_requirement_line, split_prohibition_and_redirect,
    strip_line_prefix, trim_field,
};
use super::types::{collapse_whitespace, redact_str, short_slug, state_atom, truncate_utf8_bytes};

pub(super) fn build_rule_kind(
    subject: &str,
    title: &str,
    content: &str,
    authoritative: bool,
) -> AtomKind {
    let c = collapse_whitespace(content);
    let merged = redact_str(&if title.is_empty() {
        c
    } else {
        format!("{title}: {c}")
    });
    let (polarity, rule, redirect) = if is_prohibition_line(&merged) {
        let (r, red) = split_prohibition_and_redirect(&merged);
        (GuardPolarity::Forbid, r, Some(red))
    } else if is_requirement_line(&merged) || authoritative {
        (GuardPolarity::Require, merged, None)
    } else {
        return state_atom(subject.into(), "preference", Cardinality::Single, merged);
    };
    AtomKind::Guard {
        target: subject.into(),
        polarity,
        rule,
        redirect,
        hard_pin: authoritative,
    }
}

pub(super) fn build_operator_kind(
    subject: &str,
    title: &str,
    content: &str,
    tags: &[String],
    lits: &[String],
) -> AtomKind {
    let domain = if title.is_empty() {
        subject.into()
    } else {
        format!("skill:{}", short_slug(title, 32))
    };
    let mut seen = BTreeSet::new();
    let match_terms: Vec<String> = (!title.is_empty())
        .then_some(title)
        .into_iter()
        .chain(tags.iter().map(String::as_str))
        .chain(lits.iter().map(String::as_str))
        .filter_map(|t| {
            let c = trim_field(t, 28);
            (c.len() >= 2 && seen.insert(c.to_lowercase())).then_some(c)
        })
        .take(5)
        .collect();
    let mut steps: Vec<CompactStep> = content
        .lines()
        .filter_map(|line| {
            let t = line.trim();
            let cand = ["## ", "### ", "- ", "* "]
                .iter()
                .find_map(|p| t.strip_prefix(p))
                .or_else(|| {
                    matches!(t.as_bytes(), [b'0'..=b'9', b'.' | b')', _, ..])
                        .then(|| t.get(2..))
                        .flatten()
                })?;
            let cmd = trim_field(cand, 56);
            (cmd.len() >= 4).then_some(CompactStep { cmd, expect: None })
        })
        .take(3.min(MAX_OPERATOR_STEPS))
        .collect();
    let collapsed = || redact_str(&collapse_whitespace(content));
    if steps.is_empty() {
        steps.push(CompactStep {
            cmd: ensure_non_empty(&trim_field(&collapsed(), 64), "inspect_blob"),
            expect: None,
        });
    }
    let post = if title.is_empty() {
        trim_field(&collapsed(), 60)
    } else {
        trim_field(title, 60)
    };
    AtomKind::Operator {
        domain,
        match_terms,
        steps,
        postcondition: ensure_non_empty(&post, "verified"),
    }
}

pub(super) fn build_concise_summary(
    title: &str,
    content: &str,
    lits: &[String],
    max_bytes: usize,
) -> String {
    let mut best = String::new();
    for raw in content.lines() {
        let t = strip_line_prefix(raw);
        if t.len() < 4
            || t.starts_with("---")
            || t.starts_with("```")
            || (!title.is_empty() && t.eq_ignore_ascii_case(title))
        {
            continue;
        }
        if !best.is_empty() {
            best.push_str("; ");
        }
        best.push_str(&collapse_whitespace(t));
        if best.len() >= max_bytes {
            break;
        }
    }
    if best.is_empty() {
        best = collapse_whitespace(content);
    }
    let mut summary = match (title.is_empty(), best.is_empty()) {
        (true, _) => best,
        (false, true) => title.into(),
        (false, false) => format!("{title} — {best}"),
    };
    for lit in lits.iter().take(3) {
        if !summary.contains(lit.as_str()) && summary.len() + lit.len() + 3 <= max_bytes {
            summary.push_str(" | ");
            summary.push_str(lit);
        }
    }
    ensure_non_empty(
        truncate_utf8_bytes(&redact_str(&summary), max_bytes),
        "record",
    )
}

#[must_use]
pub fn parse_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        return match n {
            10_000_000_000_000_001.. => Some(n / 1_000_000),
            10_000_000_000_001.. => Some(n / 1_000),
            10_000_000_001.. => Some(n),
            1_000_000_001.. => Some(n * 1_000),
            _ => None,
        };
    }
    if let Ok(f) = trimmed.parse::<f64>()
        && f.is_finite()
        && f > 1_000_000_000.0
    {
        return Some(if f > 10_000_000_000.0 {
            f as i64
        } else {
            (f * 1_000.0) as i64
        });
    }
    let b = trimmed.as_bytes();
    if b.len() >= 10 && b.get(4) == Some(&b'-') && b.get(7) == Some(&b'-') {
        let p = |r: std::ops::Range<usize>| trimmed.get(r).and_then(|s| s.parse::<i64>().ok());
        let (y, mo, d) = (p(0..4)?, p(5..7)?, p(8..10)?);
        if !(1970..=2150).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
            return None;
        }
        let (h, m, s) = if b.len() >= 19 && b.get(13) == Some(&b':') && b.get(16) == Some(&b':') {
            (
                p(11..13).unwrap_or(0),
                p(14..16).unwrap_or(0),
                p(17..19).unwrap_or(0),
            )
        } else {
            (0, 0, 0)
        };
        let ya = y - i64::from(mo <= 2);
        let era = if ya >= 0 { ya } else { ya - 399 } / 400;
        let yoe = ya - era * 400;
        let doy = (153 * if mo > 2 { mo - 3 } else { mo + 9 } + 2) / 5 + d - 1;
        let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
        return Some((days * 86_400 + h * 3_600 + m * 60 + s) * 1_000);
    }
    None
}
