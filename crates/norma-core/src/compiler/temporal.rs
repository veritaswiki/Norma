use std::fmt::Write as _;

use super::signals::extract_date_marker;

const MIN_CALENDAR_YEAR: i32 = 1900;
const MAX_CALENDAR_YEAR: i32 = 2100;
const MAX_PAIRWISE_DATES: usize = 16;
const MAX_PAIRWISE_DIFFS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairwiseDateDiff {
    pub from_iso: String,
    pub to_iso: String,
    pub days_diff: i64,
}

#[inline]
#[must_use]
pub const fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

#[inline]
#[must_use]
pub const fn days_in_month(y: i32, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[must_use]
pub const fn days_from_civil(y: i32, m: u8, d: u8) -> i64 {
    let y_adj = (y as i64) - if m <= 2 { 1 } else { 0 };
    let era = if y_adj >= 0 {
        y_adj / 400
    } else {
        (y_adj - 399) / 400
    };
    let yoe = (y_adj - era * 400) as u64;
    let mp = if m > 2 {
        (m - 3) as u64
    } else {
        (m + 9) as u64
    };
    let doy = (153 * mp + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[must_use]
pub const fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z_adj = z + 719_468;
    let era = if z_adj >= 0 {
        z_adj / 146_097
    } else {
        (z_adj - 146_096) / 146_097
    };
    let doe = (z_adj - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y_base = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let y = (y_base + if m <= 2 { 1 } else { 0 }) as i32;
    (y, m, d)
}

#[must_use]
pub fn parse_iso_date(s: &str) -> Option<(i32, u8, u8)> {
    let t = s.trim();
    if t.len() < 10 {
        return None;
    }
    let head = t.get(..10)?;
    let sep = head.as_bytes().get(4).copied()?;
    if (sep != b'-' && sep != b'/') || head.as_bytes().get(7).copied() != Some(sep) {
        return None;
    }
    let y: i32 = head.get(0..4)?.parse().ok()?;
    let m: u8 = head.get(5..7)?.parse().ok()?;
    let d: u8 = head.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    Some((y, m, d))
}

#[must_use]
pub fn format_iso_date(y: i32, m: u8, d: u8) -> String {
    let mut out = String::with_capacity(10);
    let _ = write!(&mut out, "{y:04}-{m:02}-{d:02}");
    out
}

#[must_use]
pub fn days_between_iso(a: &str, b: &str) -> Option<i64> {
    let (ay, am, ad) = parse_iso_date(a)?;
    let (by, bm, bd) = parse_iso_date(b)?;
    Some(days_from_civil(by, bm, bd).saturating_sub(days_from_civil(ay, am, ad)))
}

fn add_months_clamped(y: i32, m: u8, d: u8, delta_months: i32) -> (i32, u8, u8) {
    let total = y
        .saturating_mul(12)
        .saturating_add(i32::from(m) - 1)
        .saturating_add(delta_months);
    let ny = total.div_euclid(12);
    let nm = (total.rem_euclid(12) + 1) as u8;
    let nd = d.min(days_in_month(ny, nm)).max(1);
    (ny, nm, nd)
}

fn parse_small_count(tok: &str) -> Option<i64> {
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
        _ => None,
    }
}

fn parse_month_name(tok: &str) -> Option<u8> {
    match tok {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn extract_named_month_date(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    for i in 0..words.len() {
        let Some(m) = parse_month_name(&words[i]) else {
            continue;
        };
        if let (Some(d_str), Some(y_str)) = (words.get(i + 1), words.get(i + 2)) {
            let d_clean = d_str
                .trim_end_matches("st")
                .trim_end_matches("nd")
                .trim_end_matches("rd")
                .trim_end_matches("th");
            if let (Ok(d), Ok(y)) = (d_clean.parse::<u8>(), y_str.parse::<i32>())
                && (1900..=2100).contains(&y)
                && d >= 1
                && d <= days_in_month(y, m)
            {
                return Some(format_iso_date(y, m, d));
            }
        }
        if i >= 1
            && let (Some(d_str), Some(y_str)) = (words.get(i - 1), words.get(i + 1))
        {
            let d_clean = d_str
                .trim_end_matches("st")
                .trim_end_matches("nd")
                .trim_end_matches("rd")
                .trim_end_matches("th");
            if let (Ok(d), Ok(y)) = (d_clean.parse::<u8>(), y_str.parse::<i32>())
                && (1900..=2100).contains(&y)
                && d >= 1
                && d <= days_in_month(y, m)
            {
                return Some(format_iso_date(y, m, d));
            }
        }
    }
    None
}

#[must_use]
pub fn resolve_relative_date_expr(text: &str, anchor_iso: &str) -> Option<String> {
    let (ay, am, ad) = parse_iso_date(anchor_iso)?;
    let base_days = days_from_civil(ay, am, ad);
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    for i in 0..words.len() {
        let w = words[i].as_str();
        if w == "day"
            && words.get(i + 1).map(String::as_str) == Some("before")
            && words.get(i + 2).map(String::as_str) == Some("yesterday")
        {
            let (y, m, d) = civil_from_days(base_days - 2);
            return Some(format_iso_date(y, m, d));
        }
        if w == "day"
            && words.get(i + 1).map(String::as_str) == Some("after")
            && words.get(i + 2).map(String::as_str) == Some("tomorrow")
        {
            let (y, m, d) = civil_from_days(base_days + 2);
            return Some(format_iso_date(y, m, d));
        }
        if w == "yesterday" {
            let (y, m, d) = civil_from_days(base_days - 1);
            return Some(format_iso_date(y, m, d));
        }
        if w == "today" {
            return Some(format_iso_date(ay, am, ad));
        }
        if w == "tomorrow" {
            let (y, m, d) = civil_from_days(base_days + 1);
            return Some(format_iso_date(y, m, d));
        }
        if (w == "last" || w == "previous")
            && let Some(unit) = words.get(i + 1).map(String::as_str)
        {
            match unit {
                "week" => {
                    let (y, m, d) = civil_from_days(base_days - 7);
                    return Some(format_iso_date(y, m, d));
                }
                "month" => {
                    let (y, m, d) = add_months_clamped(ay, am, ad, -1);
                    return Some(format_iso_date(y, m, d));
                }
                "year" => {
                    let (y, m, d) = add_months_clamped(ay, am, ad, -12);
                    return Some(format_iso_date(y, m, d));
                }
                _ => {}
            }
        }
        if w == "next"
            && let Some(unit) = words.get(i + 1).map(String::as_str)
        {
            match unit {
                "week" => {
                    let (y, m, d) = civil_from_days(base_days + 7);
                    return Some(format_iso_date(y, m, d));
                }
                "month" => {
                    let (y, m, d) = add_months_clamped(ay, am, ad, 1);
                    return Some(format_iso_date(y, m, d));
                }
                "year" => {
                    let (y, m, d) = add_months_clamped(ay, am, ad, 12);
                    return Some(format_iso_date(y, m, d));
                }
                _ => {}
            }
        }
        if let Some(n) = parse_small_count(w)
            && let Some(unit) = words.get(i + 1).map(String::as_str)
        {
            let next2 = words.get(i + 2).map(String::as_str);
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
                        let (y, m, d) = civil_from_days(base_days.saturating_add(signed));
                        return Some(format_iso_date(y, m, d));
                    }
                    "week" | "weeks" => {
                        let (y, m, d) =
                            civil_from_days(base_days.saturating_add(signed.saturating_mul(7)));
                        return Some(format_iso_date(y, m, d));
                    }
                    "month" | "months" => {
                        let dm = i32::try_from(signed).unwrap_or(0);
                        let (y, m, d) = add_months_clamped(ay, am, ad, dm);
                        return Some(format_iso_date(y, m, d));
                    }
                    "year" | "years" => {
                        let dm = i32::try_from(signed.saturating_mul(12)).unwrap_or(0);
                        let (y, m, d) = add_months_clamped(ay, am, ad, dm);
                        return Some(format_iso_date(y, m, d));
                    }
                    _ => {}
                }
            }
        }
    }
    None
}

#[must_use]
pub fn extract_or_resolve_iso_date(text: &str, anchor_iso: Option<&str>) -> Option<String> {
    if let Some(raw) = extract_date_marker(text)
        && let Some((y, m, d)) = parse_iso_date(raw)
    {
        return Some(format_iso_date(y, m, d));
    }
    if let Some(named) = extract_named_month_date(text) {
        return Some(named);
    }
    if let Some(anchor) = anchor_iso
        && let Some((ay, _, _)) = parse_iso_date(anchor)
        && let Some(first) = extract_month_day_with_year(text, ay).into_iter().next()
    {
        return Some(first);
    }
    anchor_iso.and_then(|a| resolve_relative_date_expr(text, a))
}

fn parse_day_ordinal_u8(token: &str) -> Option<u8> {
    let stripped = token
        .strip_suffix("st")
        .or_else(|| token.strip_suffix("nd"))
        .or_else(|| token.strip_suffix("rd"))
        .or_else(|| token.strip_suffix("th"))
        .unwrap_or(token);
    if stripped.is_empty() || stripped.len() > 2 || !stripped.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day = stripped.parse::<u8>().ok()?;
    (1..=31).contains(&day).then_some(day)
}

fn parse_year_i32(token: &str) -> Option<i32> {
    if token.len() != 4 || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year = token.parse::<i32>().ok()?;
    (MIN_CALENDAR_YEAR..=MAX_CALENDAR_YEAR)
        .contains(&year)
        .then_some(year)
}

fn collect_iso_dates(text: &str, out: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i + 10 <= len {
        let sep = bytes[i + 4];
        if (sep == b'-' || sep == b'/')
            && bytes[i + 7] == sep
            && let Some(slice) = text.get(i..i + 10)
            && let Some((y, m, d)) = parse_iso_date(slice)
        {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let next_ok = i + 10 == len || !bytes[i + 10].is_ascii_digit();
            if prev_ok && next_ok && (MIN_CALENDAR_YEAR..=MAX_CALENDAR_YEAR).contains(&y) {
                out.push(format_iso_date(y, m, d));
                i += 10;
                continue;
            }
        }
        i += 1;
    }
}

fn collect_named_month_dates(text: &str, default_year: Option<i32>, out: &mut Vec<String>) {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let n = words.len();
    let mut i = 0usize;
    while i < n {
        if let Some(m) = parse_month_name(&words[i])
            && i + 1 < n
            && let Some(d) = parse_day_ordinal_u8(&words[i + 1])
        {
            let explicit_y = words.get(i + 2).and_then(|t| parse_year_i32(t));
            if let Some(y) = explicit_y.or(default_year)
                && d >= 1
                && d <= days_in_month(y, m)
            {
                out.push(format_iso_date(y, m, d));
                i += if explicit_y.is_some() { 3 } else { 2 };
                continue;
            }
        }
        if let Some(d) = parse_day_ordinal_u8(&words[i]) {
            let (m_idx, m_opt) = if i + 2 < n && words[i + 1] == "of" {
                (i + 2, parse_month_name(&words[i + 2]))
            } else if i + 1 < n {
                (i + 1, parse_month_name(&words[i + 1]))
            } else {
                (i, None)
            };
            if let Some(m) = m_opt {
                let explicit_y = words.get(m_idx + 1).and_then(|t| parse_year_i32(t));
                if let Some(y) = explicit_y.or(default_year)
                    && d >= 1
                    && d <= days_in_month(y, m)
                {
                    out.push(format_iso_date(y, m, d));
                    i = if explicit_y.is_some() {
                        m_idx + 2
                    } else {
                        m_idx + 1
                    };
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn is_short_date_prep(word: &str) -> bool {
    matches!(
        word,
        "on" | "since" | "from" | "until" | "by" | "before" | "after" | "dated"
    )
}

fn collect_short_slash_dates(text: &str, default_year: Option<i32>, out: &mut Vec<String>) {
    let Some(y) = default_year else {
        return;
    };
    let mut prev_prep = false;
    for raw in text.split_whitespace() {
        let cleaned = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/');
        if prev_prep
            && let Some((m_str, d_str)) = cleaned.split_once('/')
            && !d_str.contains('/')
            && (1..=2).contains(&m_str.len())
            && (1..=2).contains(&d_str.len())
            && m_str.bytes().all(|b| b.is_ascii_digit())
            && d_str.bytes().all(|b| b.is_ascii_digit())
            && let (Ok(m), Ok(d)) = (m_str.parse::<u8>(), d_str.parse::<u8>())
            && (1..=12).contains(&m)
            && d >= 1
            && d <= days_in_month(y, m)
        {
            out.push(format_iso_date(y, m, d));
        }
        let low = cleaned.to_ascii_lowercase();
        prev_prep = is_short_date_prep(&low);
    }
}

#[must_use]
pub fn extract_month_day_with_year(text: &str, default_year: i32) -> Vec<String> {
    let mut out = Vec::new();
    collect_named_month_dates(text, Some(default_year), &mut out);
    collect_short_slash_dates(text, Some(default_year), &mut out);
    out.sort_unstable();
    out.dedup();
    out
}

#[must_use]
pub fn extract_all_dates_with_anchor(text: &str, anchor_iso: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    collect_iso_dates(text, &mut out);
    let default_year = anchor_iso.and_then(parse_iso_date).map(|(y, _, _)| y);
    collect_named_month_dates(text, default_year, &mut out);
    collect_short_slash_dates(text, default_year, &mut out);
    if let Some(anchor) = anchor_iso
        && let Some(rel) = resolve_relative_date_expr(text, anchor)
    {
        out.push(rel);
    }
    out.sort_unstable();
    out.dedup();
    out
}

#[must_use]
pub fn compute_pairwise_day_diffs(iso_dates: &[String]) -> Vec<PairwiseDateDiff> {
    let mut valid: Vec<(i64, String)> = Vec::new();
    for raw in iso_dates {
        if let Some((y, m, d)) = parse_iso_date(raw) {
            valid.push((days_from_civil(y, m, d), format_iso_date(y, m, d)));
        }
    }
    valid.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    valid.dedup_by(|a, b| a.0 == b.0);
    let n = valid.len();
    if n < 2 {
        return Vec::new();
    }
    let mut diffs = Vec::new();
    if n <= MAX_PAIRWISE_DATES {
        for i in 0..n {
            for j in (i + 1)..n {
                if diffs.len() >= MAX_PAIRWISE_DIFFS {
                    return diffs;
                }
                diffs.push(PairwiseDateDiff {
                    from_iso: valid[i].1.clone(),
                    to_iso: valid[j].1.clone(),
                    days_diff: valid[j].0.saturating_sub(valid[i].0),
                });
            }
        }
    } else {
        for i in 0..(n - 1) {
            if diffs.len() >= MAX_PAIRWISE_DIFFS {
                return diffs;
            }
            diffs.push(PairwiseDateDiff {
                from_iso: valid[i].1.clone(),
                to_iso: valid[i + 1].1.clone(),
                days_diff: valid[i + 1].0.saturating_sub(valid[i].0),
            });
        }
        if diffs.len() < MAX_PAIRWISE_DIFFS {
            diffs.push(PairwiseDateDiff {
                from_iso: valid[0].1.clone(),
                to_iso: valid[n - 1].1.clone(),
                days_diff: valid[n - 1].0.saturating_sub(valid[0].0),
            });
        }
    }
    diffs
}
