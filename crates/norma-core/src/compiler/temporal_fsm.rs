use crate::compiler::temporal::{
    civil_from_days, days_from_civil, extract_all_dates_with_anchor, format_iso_date,
    parse_iso_date,
};
use crate::fxhash::FxHashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TemporalGranularity {
    ExactDay,
    FuzzyWindow,
    Week,
    Month,
    Quarter,
    Season,
    Year,
    OpenEnded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TemporalInterval {
    pub start_epoch_day: i32,
    pub end_epoch_day: i32,
    pub anchor_day: i32,
    pub granularity: TemporalGranularity,
}

impl TemporalInterval {
    #[must_use]
    pub const fn exact_day(day: i32) -> Self {
        Self {
            start_epoch_day: day,
            end_epoch_day: day.saturating_add(1),
            anchor_day: day,
            granularity: TemporalGranularity::ExactDay,
        }
    }

    #[must_use]
    pub const fn overlaps(&self, other: &Self) -> bool {
        self.start_epoch_day < other.end_epoch_day && other.start_epoch_day < self.end_epoch_day
    }

    #[must_use]
    pub const fn contains_day(&self, day: i32) -> bool {
        self.start_epoch_day <= day && day < self.end_epoch_day
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TemporalOrdinal {
    First,
    Last,
    Nth(u32),
    DurationWeeks,
    DurationDays,
}

fn month_name_to_num(word: &str) -> Option<u8> {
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

fn word_to_small_u32(word: &str) -> Option<u32> {
    if let Ok(n) = word.parse::<u32>() {
        return Some(n);
    }
    match word {
        "a" | "an" | "one" => Some(1),
        "two" | "couple" => Some(2),
        "three" | "few" => Some(3),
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

fn ordinal_word_to_u32(word: &str) -> Option<u32> {
    match word {
        "first" | "1st" => Some(1),
        "second" | "2nd" => Some(2),
        "third" | "3rd" => Some(3),
        "fourth" | "4th" => Some(4),
        "fifth" | "5th" => Some(5),
        "sixth" | "6th" => Some(6),
        "seventh" | "7th" => Some(7),
        "eighth" | "8th" => Some(8),
        "ninth" | "9th" => Some(9),
        "tenth" | "10th" => Some(10),
        _ => {
            let trimmed = word
                .strip_suffix("st")
                .or_else(|| word.strip_suffix("nd"))
                .or_else(|| word.strip_suffix("rd"))
                .or_else(|| word.strip_suffix("th"))?;
            trimmed.parse::<u32>().ok().filter(|&v| v > 0 && v <= 100)
        }
    }
}

fn parse_year_token(tok: &str) -> Option<i32> {
    if tok.len() != 4 {
        return None;
    }
    let y = tok.parse::<i32>().ok()?;
    (1900..=2100).contains(&y).then_some(y)
}

fn parse_day_token(tok: &str) -> Option<u8> {
    let trimmed = tok
        .trim_end_matches("st")
        .trim_end_matches("nd")
        .trim_end_matches("rd")
        .trim_end_matches("th");
    let d = trimmed.parse::<u8>().ok()?;
    (1..=31).contains(&d).then_some(d)
}

fn month_bounds_epoch_days(year: i32, month: u8) -> (i32, i32) {
    let start = days_from_civil(year, month, 1) as i32;
    let (ny, nm) = if month >= 12 {
        (year.saturating_add(1), 1u8)
    } else {
        (year, month.saturating_add(1))
    };
    let end = days_from_civil(ny, nm, 1) as i32;
    (start, end)
}

#[must_use]
pub fn iso_to_epoch_day(iso: &str) -> Option<i32> {
    let (y, m, d) = parse_iso_date(iso)?;
    i32::try_from(days_from_civil(y, m, d)).ok()
}

#[must_use]
pub fn epoch_day_to_iso(day: i32) -> String {
    let (y, m, d) = civil_from_days(i64::from(day));
    format_iso_date(y, m, d)
}

fn split_lower_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn push_unique(out: &mut Vec<TemporalInterval>, iv: TemporalInterval) {
    if iv.start_epoch_day < iv.end_epoch_day && !out.contains(&iv) {
        out.push(iv);
    }
}

fn extract_between_ranges(
    words: &[String],
    default_year: Option<i32>,
    out: &mut Vec<TemporalInterval>,
) {
    let n = words.len();
    for i in 0..n {
        if words.get(i).map(String::as_str) != Some("between") {
            continue;
        }
        let window_end = (i + 12).min(n);
        let slice = words.get(i + 1..window_end).unwrap_or(&[]);
        let Some(and_pos) = slice.iter().position(|w| w == "and" || w == "to") else {
            continue;
        };
        let left = slice.get(..and_pos).unwrap_or(&[]);
        let right = slice.get(and_pos + 1..).unwrap_or(&[]);
        let explicit_year = right
            .iter()
            .chain(left.iter())
            .find_map(|w| parse_year_token(w))
            .or(default_year);
        let Some(year) = explicit_year else {
            continue;
        };
        let left_date = parse_day_month_pair(left, year);
        let right_date = parse_day_month_pair(right, year);
        if let (Some(s), Some(e)) = (left_date, right_date)
            && s <= e
        {
            let mid = s + (e - s) / 2;
            push_unique(
                out,
                TemporalInterval {
                    start_epoch_day: s,
                    end_epoch_day: e.saturating_add(1),
                    anchor_day: mid,
                    granularity: TemporalGranularity::FuzzyWindow,
                },
            );
        }
    }
}

fn parse_day_month_pair(tokens: &[String], year: i32) -> Option<i32> {
    if tokens.len() >= 2 {
        if let (Some(d), Some(m)) = (
            parse_day_token(tokens.first()?),
            month_name_to_num(tokens.get(1)?),
        ) {
            return i32::try_from(days_from_civil(year, m, d)).ok();
        }
        if let (Some(m), Some(d)) = (
            month_name_to_num(tokens.first()?),
            parse_day_token(tokens.get(1)?),
        ) {
            return i32::try_from(days_from_civil(year, m, d)).ok();
        }
    }
    None
}

fn extract_relative_offsets(words: &[String], anchor_day: i32, out: &mut Vec<TemporalInterval>) {
    let n = words.len();
    for i in 0..n {
        let w = words.get(i).map(String::as_str).unwrap_or("");
        if w == "yesterday" {
            let d = anchor_day.saturating_sub(1);
            push_unique(out, TemporalInterval::exact_day(d));
            continue;
        }
        if w == "today" {
            push_unique(out, TemporalInterval::exact_day(anchor_day));
            continue;
        }
        if w == "tomorrow" {
            let d = anchor_day.saturating_add(1);
            push_unique(out, TemporalInterval::exact_day(d));
            continue;
        }
        if w == "last"
            && let Some(unit) = words.get(i + 1).map(String::as_str)
        {
            match unit {
                "week" => {
                    let center = anchor_day.saturating_sub(7);
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: center.saturating_sub(2),
                            end_epoch_day: center.saturating_add(3),
                            anchor_day: center,
                            granularity: TemporalGranularity::Week,
                        },
                    );
                }
                "weekend" => {
                    let center = anchor_day.saturating_sub(5);
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: anchor_day.saturating_sub(8),
                            end_epoch_day: anchor_day.saturating_sub(1),
                            anchor_day: center,
                            granularity: TemporalGranularity::FuzzyWindow,
                        },
                    );
                }
                "month" => {
                    let (y, m, _) = civil_from_days(i64::from(anchor_day));
                    let (py, pm) = if m <= 1 {
                        (y.saturating_sub(1), 12u8)
                    } else {
                        (y, m.saturating_sub(1))
                    };
                    let (s, e) = month_bounds_epoch_days(py, pm);
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: s,
                            end_epoch_day: e,
                            anchor_day: s + (e - s) / 2,
                            granularity: TemporalGranularity::Month,
                        },
                    );
                }
                "year" => {
                    let (y, _, _) = civil_from_days(i64::from(anchor_day));
                    let py = y.saturating_sub(1);
                    let s = days_from_civil(py, 1, 1) as i32;
                    let e = days_from_civil(y, 1, 1) as i32;
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: s,
                            end_epoch_day: e,
                            anchor_day: s + (e - s) / 2,
                            granularity: TemporalGranularity::Year,
                        },
                    );
                }
                _ => {}
            }
        }
        if (w == "ago" || w == "prior" || w == "earlier") && i >= 2 {
            let unit = words.get(i - 1).map(String::as_str).unwrap_or("");
            let qty_word = words.get(i - 2).map(String::as_str).unwrap_or("");
            let qty = word_to_small_u32(qty_word).or_else(|| {
                if qty_word == "of" && i >= 3 {
                    words.get(i - 3).and_then(|x| word_to_small_u32(x))
                } else {
                    None
                }
            });
            let Some(k) = qty.filter(|&v| v > 0 && v <= 52) else {
                continue;
            };
            let k_i32 = k as i32;
            match unit {
                "day" | "days" => {
                    let center = anchor_day.saturating_sub(k_i32);
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: center.saturating_sub(1),
                            end_epoch_day: center.saturating_add(2),
                            anchor_day: center,
                            granularity: TemporalGranularity::FuzzyWindow,
                        },
                    );
                }
                "week" | "weeks" => {
                    let center = anchor_day.saturating_sub(k_i32.saturating_mul(7));
                    let pad = if k == 1 { 2 } else { 3 };
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: center.saturating_sub(pad),
                            end_epoch_day: center.saturating_add(pad + 1),
                            anchor_day: center,
                            granularity: TemporalGranularity::FuzzyWindow,
                        },
                    );
                }
                "month" | "months" => {
                    let center = anchor_day.saturating_sub(k_i32.saturating_mul(30));
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: center.saturating_sub(7),
                            end_epoch_day: center.saturating_add(8),
                            anchor_day: center,
                            granularity: TemporalGranularity::FuzzyWindow,
                        },
                    );
                }
                "year" | "years" => {
                    let center = anchor_day.saturating_sub(k_i32.saturating_mul(365));
                    push_unique(
                        out,
                        TemporalInterval {
                            start_epoch_day: center.saturating_sub(30),
                            end_epoch_day: center.saturating_add(31),
                            anchor_day: center,
                            granularity: TemporalGranularity::FuzzyWindow,
                        },
                    );
                }
                _ => {}
            }
        }
    }
}

fn extract_month_intervals(
    words: &[String],
    default_year: Option<i32>,
    out: &mut Vec<TemporalInterval>,
) {
    let n = words.len();
    for i in 0..n {
        let Some(m) = words.get(i).and_then(|w| month_name_to_num(w)) else {
            continue;
        };
        let next_is_day = words.get(i + 1).and_then(|w| parse_day_token(w)).is_some();
        let prev_is_day = i > 0 && words.get(i - 1).and_then(|w| parse_day_token(w)).is_some();
        if next_is_day || prev_is_day {
            continue;
        }
        let year = words
            .get(i + 1)
            .and_then(|w| parse_year_token(w))
            .or_else(|| {
                if words.get(i + 1).map(String::as_str) == Some("and") {
                    words.get(i + 3).and_then(|w| parse_year_token(w))
                } else {
                    None
                }
            })
            .or(default_year);
        let Some(y) = year else {
            continue;
        };
        let (s, e) = month_bounds_epoch_days(y, m);
        push_unique(
            out,
            TemporalInterval {
                start_epoch_day: s,
                end_epoch_day: e,
                anchor_day: s + (e - s) / 2,
                granularity: TemporalGranularity::Month,
            },
        );
    }
}

#[must_use]
pub fn extract_temporal_intervals(text: &str, anchor_iso: Option<&str>) -> Vec<TemporalInterval> {
    let mut out = Vec::new();
    let anchor_day = anchor_iso.and_then(iso_to_epoch_day);
    let default_year = anchor_day.map(|d| civil_from_days(i64::from(d)).0);

    for iso in extract_all_dates_with_anchor(text, anchor_iso) {
        if let Some(day) = iso_to_epoch_day(&iso) {
            push_unique(&mut out, TemporalInterval::exact_day(day));
        }
    }

    let words = split_lower_words(text);
    extract_between_ranges(&words, default_year, &mut out);
    if let Some(ad) = anchor_day {
        extract_relative_offsets(&words, ad, &mut out);
    }
    extract_month_intervals(&words, default_year, &mut out);
    out.sort_unstable_by_key(|iv| (iv.start_epoch_day, iv.end_epoch_day));
    out
}

#[must_use]
pub fn detect_temporal_ordinal(query: &str) -> Option<TemporalOrdinal> {
    let lower = query.to_ascii_lowercase();
    if lower.contains("how many weeks")
        || lower.contains("weeks had passed")
        || lower.contains("weeks passed")
        || lower.contains("weeks between")
        || query.contains("几周")
    {
        return Some(TemporalOrdinal::DurationWeeks);
    }
    if lower.contains("how many days")
        || lower.contains("days had passed")
        || lower.contains("days passed")
        || lower.contains("days between")
        || query.contains("几天")
    {
        return Some(TemporalOrdinal::DurationDays);
    }
    let words = split_lower_words(&lower);
    for (i, w) in words.iter().enumerate() {
        if w == "first" || w == "earliest" || w == "initial" {
            return Some(TemporalOrdinal::First);
        }
        if (w == "last" || w == "latest" || w == "most")
            && words
                .get(i + 1)
                .map(String::as_str)
                .is_none_or(|n| !matches!(n, "week" | "month" | "year" | "weekend" | "night"))
        {
            if w == "most" && words.get(i + 1).map(String::as_str) != Some("recent") {
                continue;
            }
            return Some(TemporalOrdinal::Last);
        }
        if let Some(ord) = ordinal_word_to_u32(w)
            && ord >= 2
        {
            return Some(TemporalOrdinal::Nth(ord));
        }
    }
    None
}

#[must_use]
pub fn expand_interval_to_iso_tokens(interval: &TemporalInterval) -> Vec<String> {
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let mut out = Vec::new();
    let span = interval
        .end_epoch_day
        .saturating_sub(interval.start_epoch_day);
    let mut push = |tok: String| {
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    };
    let (ay, am, ad) = civil_from_days(i64::from(interval.anchor_day));
    push(format_iso_date(ay, am, ad));
    push(format!("{ay:04}-{am:02}"));

    if span <= 14 {
        let mut d = interval.start_epoch_day;
        while d < interval.end_epoch_day {
            let (y, m, day) = civil_from_days(i64::from(d));
            push(format_iso_date(y, m, day));
            push(format!("{y:04}-{m:02}"));
            d = d.saturating_add(1);
        }
    } else if span <= 400 {
        let (sy, sm, _) = civil_from_days(i64::from(interval.start_epoch_day));
        let (ey, em, _) = civil_from_days(i64::from(interval.end_epoch_day.saturating_sub(1)));
        let mut y = sy;
        let mut m = sm;
        let mut guard = 0u32;
        while (y < ey || (y == ey && m <= em)) && guard < 16 {
            push(format!("{y:04}-{m:02}"));
            if m >= 12 {
                y = y.saturating_add(1);
                m = 1;
            } else {
                m = m.saturating_add(1);
            }
            guard += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_week_and_four_weeks_ago() {
        let ivs = extract_temporal_intervals(
            "Which prototype did I test a week ago?",
            Some("2023-02-07"),
        );
        let anchor = iso_to_epoch_day("2023-02-07").expect("anchor");
        assert!(ivs.iter().any(|iv| {
            iv.granularity == TemporalGranularity::FuzzyWindow
                && iv.start_epoch_day == anchor - 9
                && iv.end_epoch_day == anchor - 4
                && iv.anchor_day == anchor - 7
        }));

        let ivs4 = extract_temporal_intervals(
            "Did the weather balloon leave the hangar four weeks ago?",
            Some("2023-04-01"),
        );
        let anchor4 = iso_to_epoch_day("2023-04-01").expect("anchor4");
        assert!(ivs4.iter().any(|iv| {
            iv.granularity == TemporalGranularity::FuzzyWindow
                && iv.start_epoch_day == anchor4 - 31
                && iv.end_epoch_day == anchor4 - 24
                && iv.anchor_day == anchor4 - 28
        }));
    }

    #[test]
    fn between_and_month_union_intervals() {
        let ivs =
            extract_temporal_intervals("between 26 March and 20 April 2023", Some("2023-05-01"));
        let s = iso_to_epoch_day("2023-03-26").expect("s");
        let e = iso_to_epoch_day("2023-04-21").expect("e");
        assert!(
            ivs.iter()
                .any(|iv| iv.start_epoch_day == s && iv.end_epoch_day == e)
        );

        let m_ivs =
            extract_temporal_intervals("events in January and March 2023", Some("2023-05-01"));
        assert!(
            m_ivs
                .iter()
                .any(|iv| iv.granularity == TemporalGranularity::Month
                    && iv.start_epoch_day == iso_to_epoch_day("2023-01-01").expect("j"))
        );
        assert!(
            m_ivs
                .iter()
                .any(|iv| iv.granularity == TemporalGranularity::Month
                    && iv.start_epoch_day == iso_to_epoch_day("2023-03-01").expect("m"))
        );
    }

    #[test]
    fn ordinal_detection() {
        assert_eq!(
            detect_temporal_ordinal("When did Orin first perform in Torino?"),
            Some(TemporalOrdinal::First)
        );
        assert_eq!(
            detect_temporal_ordinal(
                "How many weeks had passed since we poured the foundation when we installed the 12th steel arch?"
            ),
            Some(TemporalOrdinal::DurationWeeks)
        );
    }
}
