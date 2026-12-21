use crate::fxhash::FxHashSet;

use super::temporal::{
    civil_from_days, days_between_iso, days_from_civil, days_in_month, format_iso_date,
    parse_iso_date,
};
use crate::causal_state::Tier0DirectAnswer;
use crate::tier0_solver::{DatedEvidence, compute_idf_filtered_date_diff};

#[path = "temporal_inline.rs"]
mod inline;
#[path = "temporal_query.rs"]
mod query;
#[cfg(test)]
#[path = "temporal_resolve_test.rs"]
mod tests;

pub use inline::annotate_inline_temporal_dates;
pub use query::{
    annotate_text_with_inline_dates, expand_query_temporal_terms,
    extract_inline_temporal_search_tokens, parse_reference_date_iso,
    resolve_query_temporal_anchors,
};

use inline::{
    collect_body_resolved_dates, contains_fuzzy_temporal_expr, strip_leading_header_anchor,
};

const TIER0_MIN_CONFIDENCE_MILLI: u32 = 950;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporalDurationAnswer {
    pub answer: String,
    pub days_diff: i64,
    pub years_diff: Option<i64>,
    pub from_iso: String,
    pub to_iso: String,
    pub supporting_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TemporalQueryUnit {
    Years,
    Months,
    Weeks,
    Days,
    PointDate,
}

#[must_use]
pub const fn weekday_index(y: i32, m: u8, d: u8) -> u8 {
    (days_from_civil(y, m, d) + 4).rem_euclid(7) as u8
}

#[must_use]
pub const fn weekday_name(y: i32, m: u8, d: u8) -> &'static str {
    match weekday_index(y, m, d) {
        0 => "Sunday",
        1 => "Monday",
        2 => "Tuesday",
        3 => "Wednesday",
        4 => "Thursday",
        5 => "Friday",
        _ => "Saturday",
    }
}

fn parse_weekday_word(word: &str) -> Option<i64> {
    match word {
        "sunday" | "sun" => Some(0),
        "monday" | "mon" => Some(1),
        "tuesday" | "tue" | "tues" => Some(2),
        "wednesday" | "wed" => Some(3),
        "thursday" | "thu" | "thur" | "thurs" => Some(4),
        "friday" | "fri" => Some(5),
        "saturday" | "sat" => Some(6),
        _ => None,
    }
}

fn parse_month_word(word: &str) -> Option<u8> {
    match word {
        "january" | "jan" => Some(1),
        "february" | "feb" => Some(2),
        "march" | "mar" => Some(3),
        "april" | "apr" => Some(4),
        "may" => Some(5),
        "june" | "jun" => Some(6),
        "july" | "jul" => Some(7),
        "august" | "aug" => Some(8),
        "september" | "sep" | "sept" => Some(9),
        "october" | "oct" => Some(10),
        "november" | "nov" => Some(11),
        "december" | "dec" => Some(12),
        _ => None,
    }
}

fn trailing_ascii_digits(s: &str) -> String {
    let rev: Vec<char> = s.chars().rev().take_while(char::is_ascii_digit).collect();
    rev.into_iter().rev().collect()
}

fn parse_leading_u8(s: &str) -> Option<(u8, &str)> {
    let len = s.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=2).contains(&len) {
        return None;
    }
    Some((s.get(..len)?.parse::<u8>().ok()?, s.get(len..)?))
}

fn parse_cjk_explicit_date(text: &str) -> Option<String> {
    for (year_end, ch) in text.char_indices() {
        if ch != '年' {
            continue;
        }
        let year_str = trailing_ascii_digits(text.get(..year_end)?);
        let Ok(year) = year_str.parse::<i32>() else {
            continue;
        };
        if year_str.len() != 4 {
            continue;
        }
        let after_year = text.get(year_end + ch.len_utf8()..)?;
        let Some((month, rest_m)) = parse_leading_u8(after_year) else {
            continue;
        };
        let Some(after_month) = rest_m.strip_prefix('月') else {
            continue;
        };
        let Some((day, tail)) = parse_leading_u8(after_month) else {
            continue;
        };
        if (1..=12).contains(&month)
            && (tail.starts_with('日') || tail.starts_with('号'))
            && day >= 1
            && day <= days_in_month(year, month)
        {
            return Some(format_iso_date(year, month, day));
        }
    }
    None
}

fn parse_leading_number(prefix: &str) -> Option<i64> {
    let trimmed = prefix.trim_end();
    let ascii = trailing_ascii_digits(trimmed);
    if !ascii.is_empty() {
        return ascii.parse::<i64>().ok().filter(|&v| v > 0);
    }
    const CJK_NUMS: [(char, i64); 11] = [
        ('一', 1),
        ('二', 2),
        ('两', 2),
        ('三', 3),
        ('四', 4),
        ('五', 5),
        ('六', 6),
        ('七', 7),
        ('八', 8),
        ('九', 9),
        ('十', 10),
    ];
    let last = trimmed.chars().last()?;
    CJK_NUMS.iter().find_map(|&(c, v)| (c == last).then_some(v))
}

fn shift_years_clamped(ay: i32, am: u8, ad: u8, delta_years: i32) -> String {
    let target_y = ay.saturating_add(delta_years);
    format_iso_date(target_y, am, ad.min(days_in_month(target_y, am)))
}

fn shift_days_iso(anchor_days: i64, delta_days: i64) -> String {
    let (y, m, d) = civil_from_days(anchor_days.saturating_add(delta_days));
    format_iso_date(y, m, d)
}

fn resolve_cjk_relative_date(
    text: &str,
    ay: i32,
    am: u8,
    ad: u8,
    anchor_days: i64,
) -> Option<String> {
    if let Some(explicit) = parse_cjk_explicit_date(text) {
        return Some(explicit);
    }
    for (suffix, unit_days, is_year, sign) in [
        ("天前", 1_i64, false, -1_i64),
        ("天后", 1_i64, false, 1_i64),
        ("周前", 7_i64, false, -1_i64),
        ("周后", 7_i64, false, 1_i64),
        ("年前", 0_i64, true, -1_i64),
        ("年后", 0_i64, true, 1_i64),
    ] {
        if let Some(n) = text
            .find(suffix)
            .and_then(|pos| text.get(..pos))
            .and_then(parse_leading_number)
        {
            if is_year {
                let delta = i32::try_from(n.saturating_mul(sign)).ok()?;
                return Some(shift_years_clamped(ay, am, ad, delta));
            }
            return Some(shift_days_iso(
                anchor_days,
                n.saturating_mul(unit_days).saturating_mul(sign),
            ));
        }
    }
    for (token, delta_days) in [
        ("前天", -2_i64),
        ("昨天", -1_i64),
        ("明天", 1_i64),
        ("后天", 2_i64),
        ("上周", -7_i64),
        ("下周", 7_i64),
    ] {
        if text.contains(token) {
            return Some(shift_days_iso(anchor_days, delta_days));
        }
    }
    if text.contains("去年") {
        return Some(shift_years_clamped(ay, am, ad, -1));
    }
    if text.contains("明年") {
        return Some(shift_years_clamped(ay, am, ad, 1));
    }
    None
}

#[must_use]
pub fn resolve_weekday_relative_date(text: &str, anchor_iso: &str) -> Option<String> {
    let (ay, am, ad) = parse_iso_date(anchor_iso)?;
    let anchor_days = days_from_civil(ay, am, ad);
    let anchor_wd = i64::from(weekday_index(ay, am, ad));
    if let Some(cjk) = resolve_cjk_relative_date(text, ay, am, ad, anchor_days) {
        return Some(cjk);
    }
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    for pair in words.windows(2) {
        let (Some(first), Some(second)) = (pair.first(), pair.get(1)) else {
            continue;
        };
        if let Some(target_wd) = parse_weekday_word(second) {
            let offset = match first.as_str() {
                "last" | "previous" => {
                    let back = (anchor_wd - target_wd).rem_euclid(7);
                    -if back == 0 { 7 } else { back }
                }
                "next" => {
                    let fwd = (target_wd - anchor_wd).rem_euclid(7);
                    if fwd == 0 { 7 } else { fwd }
                }
                "this" => (target_wd - anchor_wd + 3).rem_euclid(7) - 3,
                _ => continue,
            };
            return Some(shift_days_iso(anchor_days, offset));
        }
        if let ("in", Some(month)) = (first.as_str(), parse_month_word(second)) {
            return Some(format_iso_date(ay, month, 1));
        }
    }
    None
}

fn detect_temporal_unit(query: &str) -> Option<TemporalQueryUnit> {
    let lower = query.to_ascii_lowercase();
    let rules: [(TemporalQueryUnit, &[&str], &[&str]); 5] = [
        (
            TemporalQueryUnit::Years,
            &["how many years", "years ago", "years between", "years old"],
            &["几年", "多少年"],
        ),
        (
            TemporalQueryUnit::Months,
            &["how many months", "months ago", "months between"],
            &["几个月", "多少个月"],
        ),
        (
            TemporalQueryUnit::Weeks,
            &["how many weeks", "weeks ago", "weeks between"],
            &["几周", "多少周"],
        ),
        (
            TemporalQueryUnit::Days,
            &["how many days", "days ago", "days between", "how long"],
            &["几天", "多少天", "相差"],
        ),
        (
            TemporalQueryUnit::PointDate,
            &[" when ", "what date", "which date", "what day"],
            &["什么时候", "哪一天", "几月几日"],
        ),
    ];
    for (unit, en_keys, zh_keys) in rules {
        if en_keys.iter().any(|k| lower.contains(k)) || zh_keys.iter().any(|k| query.contains(k)) {
            return Some(unit);
        }
    }
    lower
        .starts_with("when ")
        .then_some(TemporalQueryUnit::PointDate)
}

fn calendar_years_and_months(from_iso: &str, to_iso: &str) -> Option<(i64, i64)> {
    let (a, b) = (parse_iso_date(from_iso)?, parse_iso_date(to_iso)?);
    let ((sy, sm, sd), (ey, em, ed)) = if a <= b { (a, b) } else { (b, a) };
    let years = i64::from(ey) - i64::from(sy) - i64::from((em, ed) < (sm, sd));
    let months =
        (i64::from(ey) - i64::from(sy)) * 12 + (i64::from(em) - i64::from(sm)) - i64::from(ed < sd);
    Some((years.max(0), months.max(0)))
}

fn format_unit_answer(
    unit: TemporalQueryUnit,
    days_diff: i64,
    from_iso: &str,
    to_iso: &str,
) -> (String, Option<i64>) {
    let abs_days = days_diff.abs();
    let cal = calendar_years_and_months(from_iso, to_iso);
    let years_diff = cal.map(|(y, _)| y);
    match unit {
        TemporalQueryUnit::Years => {
            let y = years_diff.unwrap_or(abs_days / 365);
            let yl = if y == 1 { "year" } else { "years" };
            let text = if abs_days >= 365 {
                format!("{y} {yl} ({abs_days} days)")
            } else {
                format!("{y} {yl}")
            };
            (text, Some(y))
        }
        TemporalQueryUnit::Months => {
            let m = cal.map_or(abs_days / 30, |(_, m)| m);
            (
                format!("{m} {}", if m == 1 { "month" } else { "months" }),
                years_diff,
            )
        }
        TemporalQueryUnit::Weeks => {
            let (w, r) = (abs_days / 7, abs_days % 7);
            let wl = if w == 1 { "week" } else { "weeks" };
            let text = if r == 0 {
                format!("{w} {wl}")
            } else {
                format!("{w} {wl} and {r} {}", if r == 1 { "day" } else { "days" })
            };
            (text, years_diff)
        }
        TemporalQueryUnit::Days => {
            let text = if abs_days >= 365 {
                let y = years_diff.filter(|&v| v > 0).unwrap_or(abs_days / 365);
                let yl = if y == 1 { "year" } else { "years" };
                format!("{y} {yl} ({abs_days} days)")
            } else {
                format!("{abs_days} {}", if abs_days == 1 { "day" } else { "days" })
            };
            (text, years_diff)
        }
        TemporalQueryUnit::PointDate => match parse_iso_date(from_iso) {
            Some((y, m, d)) => (
                format!("{from_iso} ({})", weekday_name(y, m, d)),
                years_diff,
            ),
            None => (from_iso.to_string(), years_diff),
        },
    }
}

fn extract_content_tokens(text: &str) -> FxHashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "when", "what", "which", "where",
        "how", "many", "much", "did", "does", "was", "were", "are", "has", "have", "had", "ago",
        "between", "days", "weeks", "months", "years", "date", "day", "happen", "happened",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 3 && !STOP.contains(&w.as_str()))
        .collect()
}

fn solve_single_event_temporal(
    query: &str,
    unit: TemporalQueryUnit,
    evidence: &[DatedEvidence],
) -> Option<TemporalDurationAnswer> {
    let query_tokens = extract_content_tokens(query);
    if query_tokens.is_empty() || evidence.is_empty() {
        return None;
    }
    let (mut best_idx, mut best_score, mut runner_up) = (None, 0usize, 0usize);
    for (idx, item) in evidence.iter().enumerate() {
        let item_tokens = extract_content_tokens(&item.text);
        let overlap = query_tokens
            .iter()
            .filter(|q| {
                item_tokens.iter().any(|d| {
                    q.as_str() == d.as_str()
                        || (q.len() >= 4
                            && d.len() >= 4
                            && (d.starts_with(q.as_str()) || q.starts_with(d.as_str())))
                })
            })
            .count();
        if overlap > best_score {
            runner_up = best_score;
            best_score = overlap;
            best_idx = Some(idx);
        } else if overlap > runner_up {
            runner_up = overlap;
        }
    }
    if best_score < if query_tokens.len() == 1 { 1 } else { 2 } || best_score == runner_up {
        return None;
    }
    let item = evidence.get(best_idx?)?;
    let (hdr_anchor, body) = strip_leading_header_anchor(&item.text, item.anchor_iso.as_deref());
    let anchor_iso = hdr_anchor.as_deref().or(item.anchor_iso.as_deref())?;
    let resolved = collect_body_resolved_dates(body, anchor_iso);
    if resolved.len() != 1 || contains_fuzzy_temporal_expr(body) {
        return None;
    }
    let event_iso = resolved.first()?.clone();
    parse_iso_date(&event_iso)?;
    let days_diff = days_between_iso(&event_iso, anchor_iso).unwrap_or(0);
    if unit != TemporalQueryUnit::PointDate && days_diff == 0 {
        return None;
    }
    let (answer, years_diff) = format_unit_answer(unit, days_diff, &event_iso, anchor_iso);
    Some(TemporalDurationAnswer {
        answer,
        days_diff,
        years_diff,
        from_iso: event_iso,
        to_iso: anchor_iso.to_string(),
        supporting_ids: vec![item.id.clone()],
    })
}

#[must_use]
pub fn compute_temporal_duration_answer(
    query: &str,
    evidence: &[DatedEvidence],
) -> Option<TemporalDurationAnswer> {
    let unit = detect_temporal_unit(query)?;
    let mut idf_diff = (unit != TemporalQueryUnit::PointDate)
        .then(|| compute_idf_filtered_date_diff(query, evidence))
        .flatten();
    if let Some(mut diff) = idf_diff.take()
        && parse_iso_date(&diff.from_iso).is_some()
        && parse_iso_date(&diff.to_iso).is_some()
    {
        if diff.from_iso > diff.to_iso {
            std::mem::swap(&mut diff.from_iso, &mut diff.to_iso);
        }
        diff.matched_ids.sort_unstable();
        diff.matched_ids.dedup();
        let days_diff = days_between_iso(&diff.from_iso, &diff.to_iso).unwrap_or(diff.abs_days);
        let (answer, years_diff) =
            format_unit_answer(unit, days_diff, &diff.from_iso, &diff.to_iso);
        return Some(TemporalDurationAnswer {
            answer,
            days_diff,
            years_diff,
            from_iso: diff.from_iso,
            to_iso: diff.to_iso,
            supporting_ids: diff.matched_ids,
        });
    }
    solve_single_event_temporal(query, unit, evidence)
}

fn is_ambiguous_or_fuzzy_temporal(text: &str) -> bool {
    if contains_fuzzy_temporal_expr(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    [
        "approx",
        "circa ",
        "nearly ",
        "almost ",
        "maybe ",
        "probably ",
        "or so",
        "sometime in",
        "early ",
        "late ",
        "mid-",
        "mid ",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

#[must_use]
pub fn solve_temporal_tier0_answer(
    query: &str,
    evidence: &[DatedEvidence],
) -> Option<Tier0DirectAnswer> {
    if is_ambiguous_or_fuzzy_temporal(query) {
        return None;
    }
    let resolved = compute_temporal_duration_answer(query, evidence)?;
    if resolved.supporting_ids.is_empty()
        || parse_iso_date(&resolved.from_iso).is_none()
        || parse_iso_date(&resolved.to_iso).is_none()
    {
        return None;
    }
    let mut matched_items = 0usize;
    let mut single_exact_body = false;
    for sid in &resolved.supporting_ids {
        let item = evidence.iter().find(|e| e.id == *sid)?;
        matched_items += 1;
        let (hdr_anchor, body) =
            strip_leading_header_anchor(&item.text, item.anchor_iso.as_deref());
        if is_ambiguous_or_fuzzy_temporal(body) {
            return None;
        }
        let eff_anchor = hdr_anchor.as_deref().or(item.anchor_iso.as_deref());
        if let Some(a) = eff_anchor {
            let body_dates = collect_body_resolved_dates(body, a);
            if body_dates.len() >= 2 {
                return None;
            }
            if resolved.supporting_ids.len() == 1
                && body_dates.len() == 1
                && body_dates.first().map(String::as_str) == Some(resolved.from_iso.as_str())
            {
                single_exact_body = true;
            }
        }
    }
    if matched_items == 0 {
        return None;
    }
    let confidence_milli = if resolved.supporting_ids.len() >= 2 {
        960
    } else if single_exact_body {
        955
    } else {
        890
    };
    if confidence_milli < TIER0_MIN_CONFIDENCE_MILLI {
        return None;
    }
    let mut audit_trail = vec![format!(
        "temporal_resolve: from={} to={} days_diff={}",
        resolved.from_iso, resolved.to_iso, resolved.days_diff
    )];
    if let Some(years) = resolved.years_diff {
        audit_trail.push(format!("temporal_resolve: years_diff={years}"));
    }
    Some(Tier0DirectAnswer {
        answer: resolved.answer,
        confidence_milli,
        supporting_atom_ids: resolved.supporting_ids,
        audit_trail,
    })
}
