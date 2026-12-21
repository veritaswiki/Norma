use crate::fxhash::FxHashSet;

use super::super::temporal::{
    days_from_civil, days_in_month, extract_all_dates_with_anchor, extract_or_resolve_iso_date,
    format_iso_date, parse_iso_date, resolve_relative_date_expr,
};
use super::{
    parse_weekday_word, resolve_weekday_relative_date, shift_days_iso, weekday_index, weekday_name,
};

const FUZZY_TEMPORAL_PHRASES: &[&str] = &[
    "last weekend",
    "this weekend",
    "next weekend",
    "previous weekend",
    "the weekend before",
    "over the weekend",
    "on the weekend",
    "the week before",
    "last week",
    "previous week",
    "next week",
    "the month before",
    "last month",
    "previous month",
    "next month",
    "a few",
    "few days",
    "few weeks",
    "few months",
    "few years",
    "several",
    "couple of",
    "recently",
    "the other day",
    "sometime",
    "roughly",
    "approximately",
    "around ",
    "about a ",
    "earlier this",
    "earlier that",
];

fn add_months_clamped(ay: i32, am: u8, ad: u8, delta_months: i32) -> String {
    let total = ay
        .saturating_mul(12)
        .saturating_add(i32::from(am) - 1)
        .saturating_add(delta_months);
    let ny = total.div_euclid(12);
    let nm = (total.rem_euclid(12) + 1) as u8;
    let nd = ad.min(days_in_month(ny, nm)).max(1);
    format_iso_date(ny, nm, nd)
}

fn parse_en_count_word(tok: &str) -> Option<i64> {
    if let Ok(v) = tok.parse::<i64>() {
        return (1..=3_650).contains(&v).then_some(v);
    }
    match tok {
        "a" | "an" | "one" => Some(1),
        "two" | "couple" => Some(2),
        "three" => Some(3),
        "four" => Some(4),
        "five" => Some(5),
        "six" => Some(6),
        "seven" => Some(7),
        "eight" => Some(8),
        "nine" => Some(9),
        "ten" => Some(10),
        "eleven" => Some(11),
        "twelve" => Some(12),
        "thirteen" => Some(13),
        "fourteen" => Some(14),
        "fifteen" => Some(15),
        "sixteen" => Some(16),
        "seventeen" => Some(17),
        "eighteen" => Some(18),
        "nineteen" => Some(19),
        "twenty" => Some(20),
        _ => None,
    }
}

pub(super) fn strip_leading_header_anchor<'a>(
    text: &'a str,
    fallback_anchor: Option<&str>,
) -> (Option<String>, &'a str) {
    let mut s = text.trim_start();
    let mut found = None;
    while let Some((bracket, tail)) = s.strip_prefix('[').and_then(|r| r.split_once(']')) {
        if bracket.len() > 128 {
            break;
        }
        if found.is_none() {
            found = extract_or_resolve_iso_date(bracket, fallback_anchor);
        }
        s = tail.trim_start();
    }
    (found, s)
}

pub(super) fn contains_fuzzy_temporal_expr(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    FUZZY_TEMPORAL_PHRASES.iter().any(|p| lower.contains(p))
}

fn push_unique_iso(iso: String, seen: &mut FxHashSet<String>, out: &mut Vec<String>) {
    if parse_iso_date(&iso).is_some() && seen.insert(iso.clone()) {
        out.push(iso);
    }
}

fn collect_all_relative_en(
    body: &str,
    anchor_iso: &str,
    seen: &mut FxHashSet<String>,
    out: &mut Vec<String>,
) {
    let Some((ay, am, ad)) = parse_iso_date(anchor_iso) else {
        return;
    };
    let base_days = days_from_civil(ay, am, ad);
    let anchor_wd = i64::from(weekday_index(ay, am, ad));
    let words: Vec<String> = body
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();

    for i in 0..words.len() {
        let w = words[i].as_str();
        let next1 = words.get(i + 1).map(String::as_str);
        let next2 = words.get(i + 2).map(String::as_str);
        let next3 = words.get(i + 3).map(String::as_str);
        if w == "day" && next1 == Some("before") && next2 == Some("yesterday") {
            push_unique_iso(shift_days_iso(base_days, -2), seen, out);
            continue;
        }
        if w == "day" && next1 == Some("after") && next2 == Some("tomorrow") {
            push_unique_iso(shift_days_iso(base_days, 2), seen, out);
            continue;
        }
        if w == "last" && next1 == Some("night") {
            push_unique_iso(shift_days_iso(base_days, -1), seen, out);
            continue;
        }
        if w == "earlier" && next1 == Some("this") && next2 == Some("month") {
            let td = if ad <= 10 { (ad / 2).max(1) } else { 5 };
            push_unique_iso(format_iso_date(ay, am, td), seen, out);
            continue;
        }
        if matches!(w, "beginning" | "start")
            && next1 == Some("of")
            && next2 == Some("this")
            && next3 == Some("month")
        {
            push_unique_iso(format_iso_date(ay, am, 1), seen, out);
            continue;
        }
        if w == "middle" && next1 == Some("of") && next2 == Some("this") && next3 == Some("month") {
            push_unique_iso(format_iso_date(ay, am, 15), seen, out);
            continue;
        }
        if w == "earlier" && next1 == Some("this") && next2 == Some("week") {
            let back = anchor_wd.clamp(1, 3);
            push_unique_iso(shift_days_iso(base_days, -back), seen, out);
            continue;
        }
        if w == "couple"
            && next1 == Some("of")
            && let Some(unit) = next2
        {
            let is_ago = matches!(next3, Some("ago" | "earlier" | "before"));
            let is_in = matches!(next3, Some("later" | "after"))
                || (i >= 1 && words.get(i - 1).map(String::as_str) == Some("in"))
                || (i >= 2
                    && words.get(i - 2).map(String::as_str) == Some("in")
                    && words.get(i - 1).map(String::as_str) == Some("a"));
            let sign = if is_ago {
                -1i64
            } else if is_in {
                1i64
            } else {
                0i64
            };
            if sign != 0 {
                let signed = 2i64.saturating_mul(sign);
                match unit {
                    "day" | "days" => push_unique_iso(shift_days_iso(base_days, signed), seen, out),
                    "week" | "weeks" => {
                        push_unique_iso(
                            shift_days_iso(base_days, signed.saturating_mul(7)),
                            seen,
                            out,
                        );
                    }
                    "month" | "months" => {
                        if let Ok(dm) = i32::try_from(signed) {
                            push_unique_iso(add_months_clamped(ay, am, ad, dm), seen, out);
                        }
                    }
                    "year" | "years" => {
                        if let Ok(dm) = i32::try_from(signed.saturating_mul(12)) {
                            push_unique_iso(add_months_clamped(ay, am, ad, dm), seen, out);
                        }
                    }
                    _ => {}
                }
                continue;
            }
        }
        if w == "yesterday" {
            let is_part = i >= 2
                && words.get(i - 2).map(String::as_str) == Some("day")
                && words.get(i - 1).map(String::as_str) == Some("before");
            if !is_part {
                push_unique_iso(shift_days_iso(base_days, -1), seen, out);
            }
            continue;
        }
        if w == "tomorrow" {
            let is_part = i >= 2
                && words.get(i - 2).map(String::as_str) == Some("day")
                && words.get(i - 1).map(String::as_str) == Some("after");
            if !is_part {
                push_unique_iso(shift_days_iso(base_days, 1), seen, out);
            }
            continue;
        }
        if w == "today" {
            push_unique_iso(format_iso_date(ay, am, ad), seen, out);
            continue;
        }
        if matches!(w, "last" | "previous" | "next" | "this")
            && let Some(unit) = next1
        {
            if unit == "weekend" {
                if matches!(w, "last" | "previous") {
                    let days_since_sun = if anchor_wd == 0 { 7 } else { anchor_wd };
                    push_unique_iso(shift_days_iso(base_days, -(days_since_sun + 1)), seen, out);
                    push_unique_iso(shift_days_iso(base_days, -days_since_sun), seen, out);
                } else if w == "next" {
                    let days_to_sat = if anchor_wd == 6 {
                        7
                    } else {
                        (6 - anchor_wd).rem_euclid(7)
                    };
                    push_unique_iso(shift_days_iso(base_days, days_to_sat), seen, out);
                    push_unique_iso(shift_days_iso(base_days, days_to_sat + 1), seen, out);
                }
                continue;
            }
            if let Some(target_wd) = parse_weekday_word(unit) {
                let offset = match w {
                    "last" | "previous" => {
                        let back = (anchor_wd - target_wd).rem_euclid(7);
                        -if back == 0 { 7 } else { back }
                    }
                    "next" => {
                        let fwd = (target_wd - anchor_wd).rem_euclid(7);
                        if fwd == 0 { 7 } else { fwd }
                    }
                    _ => (target_wd - anchor_wd + 3).rem_euclid(7) - 3,
                };
                push_unique_iso(shift_days_iso(base_days, offset), seen, out);
                continue;
            }
            let dir = if w == "next" {
                1
            } else if matches!(w, "last" | "previous") {
                -1
            } else {
                0
            };
            if dir != 0 {
                match unit {
                    "week" => {
                        push_unique_iso(shift_days_iso(base_days, 7 * i64::from(dir)), seen, out);
                    }
                    "month" => push_unique_iso(add_months_clamped(ay, am, ad, dir), seen, out),
                    "year" => push_unique_iso(add_months_clamped(ay, am, ad, 12 * dir), seen, out),
                    _ => {}
                }
            }
        }
        if let Some(n) = parse_en_count_word(w)
            && let Some(unit) = next1
        {
            let is_ago = matches!(next2, Some("ago" | "earlier" | "before"));
            let is_in = matches!(next2, Some("later" | "after"))
                || (i >= 1 && words.get(i - 1).map(String::as_str) == Some("in"));
            let sign = if is_ago {
                -1i64
            } else if is_in {
                1i64
            } else {
                0i64
            };
            if sign != 0 {
                let signed = n.saturating_mul(sign);
                match unit {
                    "day" | "days" => {
                        push_unique_iso(shift_days_iso(base_days, signed), seen, out);
                    }
                    "week" | "weeks" => {
                        push_unique_iso(
                            shift_days_iso(base_days, signed.saturating_mul(7)),
                            seen,
                            out,
                        );
                    }
                    "month" | "months" => {
                        if let Ok(dm) = i32::try_from(signed) {
                            push_unique_iso(add_months_clamped(ay, am, ad, dm), seen, out);
                        }
                    }
                    "year" | "years" => {
                        if let Ok(dm) = i32::try_from(signed.saturating_mul(12)) {
                            push_unique_iso(add_months_clamped(ay, am, ad, dm), seen, out);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) fn collect_body_resolved_dates(body: &str, anchor_iso: &str) -> Vec<String> {
    let mut seen = FxHashSet::default();
    let mut resolved = Vec::new();
    for iso in extract_all_dates_with_anchor(body, Some(anchor_iso)) {
        push_unique_iso(iso, &mut seen, &mut resolved);
    }
    collect_all_relative_en(body, anchor_iso, &mut seen, &mut resolved);
    for segment in std::iter::once(body).chain(
        body.split(['.', '!', '?', ';', ',', '\n', '。', '！', '？', '；', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        if let Some(iso) = resolve_relative_date_expr(segment, anchor_iso) {
            push_unique_iso(iso, &mut seen, &mut resolved);
        }
        if let Some(iso) = resolve_weekday_relative_date(segment, anchor_iso) {
            push_unique_iso(iso, &mut seen, &mut resolved);
        }
    }
    resolved
}

fn month_part_cue(y: i32, m: u8, d: u8) -> String {
    let part = match d {
        1..=10 => "early",
        11..=20 => "mid",
        _ => "late",
    };
    let mon = match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    };
    format!("{part}-{mon} {y:04}")
}

#[must_use]
pub fn annotate_inline_temporal_dates(text: &str, anchor_iso: &str) -> String {
    let (hdr_anchor, body) = strip_leading_header_anchor(text, Some(anchor_iso));
    let eff_anchor = hdr_anchor.as_deref().unwrap_or(anchor_iso);
    let dates = collect_body_resolved_dates(body, eff_anchor);
    if dates.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + dates.len() * 68);
    out.push_str(text);
    for iso in dates {
        let Some((y, m, d)) = parse_iso_date(&iso) else {
            continue;
        };
        if !out.contains(&format!("[RESOLVED_DATE: {iso}")) {
            out.push_str(&format!(
                " [RESOLVED_DATE: {iso} ({})]",
                weekday_name(y, m, d)
            ));
        }
        if !out.contains(&format!("[date:{iso}")) {
            out.push_str(&format!(" [date:{iso} ({})]", month_part_cue(y, m, d)));
        }
    }
    out
}

#[cfg(test)]
mod m4_tests {
    use super::*;

    #[test]
    fn annotates_relative_expressions_with_month_part_cues() {
        let ann = annotate_inline_temporal_dates(
            "[2023-01-23 | s1 | user] I visited the clinic last week and moved two weeks ago.",
            "2023-01-23",
        );
        assert!(
            ann.contains("[RESOLVED_DATE: 2023-01-16 (Monday)]"),
            "{ann}"
        );
        assert!(ann.contains("[date:2023-01-16 (mid-Jan 2023)]"), "{ann}");
        assert!(ann.contains("[date:2023-01-09 (early-Jan 2023)]"), "{ann}");

        let ann_early = annotate_inline_temporal_dates(
            "[2023-01-23 | s1 | user] Earlier this month I started my electrical project.",
            "2023-01-23",
        );
        assert!(
            ann_early.contains("[date:2023-01-05 (early-Jan 2023)]"),
            "{ann_early}"
        );

        let ann_couple = annotate_inline_temporal_dates(
            "[2023-03-20 | s1 | user] I bought a mug a couple of weeks ago.",
            "2023-03-20",
        );
        assert!(
            ann_couple.contains("[date:2023-03-06 (early-Mar 2023)]"),
            "{ann_couple}"
        );
    }
}
