use norma_core::compiler::{
    expand_query_temporal_terms, extract_inline_temporal_search_tokens, parse_iso_date,
    parse_reference_date_iso,
};
use norma_core::{NO_PARENT_IDX, QueryTerm, lemmatize_english_token};
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice};

use super::score_table::ScoreTable;
use super::types::CH_BM25;

fn is_temporal_or_glue_query_term(t: &str) -> bool {
    const NON_CONTENT: &str = " what when where which who whom whose how why many much did does do done was were are is be been being has have had can could would should will shall the and for with from into onto about after before between during since until while this that these those happened happen occurred occur date day days week weeks month months year years ago last next yesterday today tomorrow tonight morning afternoon evening night january february march april may june july august september october november december jan feb mar apr jun jul aug sep sept oct nov dec monday tuesday wednesday thursday friday saturday sunday mon tue tues wed thu thur thurs fri sat sun ";
    t.len() < 3
        || t.bytes().all(|b| b.is_ascii_digit())
        || NON_CONTENT.split_ascii_whitespace().any(|w| w == t)
}

fn parse_month_word(lower: &str) -> Option<(u8, &'static str)> {
    match lower {
        "january" | "jan" => Some((1, "January")),
        "february" | "feb" => Some((2, "February")),
        "march" | "mar" => Some((3, "March")),
        "april" | "apr" => Some((4, "April")),
        "may" => Some((5, "May")),
        "june" | "jun" => Some((6, "June")),
        "july" | "jul" => Some((7, "July")),
        "august" | "aug" => Some((8, "August")),
        "september" | "sep" | "sept" => Some((9, "September")),
        "october" | "oct" => Some((10, "October")),
        "november" | "nov" => Some((11, "November")),
        "december" | "dec" => Some((12, "December")),
        _ => None,
    }
}

pub(super) fn expand_query_temporal_with_months(
    query: &str,
    question_date: Option<&str>,
    reference_timestamp_ms: Option<i64>,
) -> Vec<String> {
    let mut out = expand_query_temporal_terms(query, question_date, reference_timestamp_ms);
    let Some(anchor_iso) = parse_reference_date_iso(question_date, reference_timestamp_ms) else {
        return out;
    };
    let Some((ay, am, _)) = parse_iso_date(&anchor_iso) else {
        return out;
    };
    let words: Vec<&str> = query
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let explicit_year = words.iter().find_map(|w| {
        (w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()))
            .then(|| w.parse::<i32>().ok())
            .flatten()
            .filter(|&y| (1900..=2100).contains(&y))
    });
    for (idx, &raw) in words.iter().enumerate() {
        let lower = raw.to_ascii_lowercase();
        let Some((m, full_name)) = parse_month_word(&lower) else {
            continue;
        };
        let prev = idx.checked_sub(1).and_then(|p| words.get(p)).copied();
        let prev_prep = prev.is_some_and(|p| {
            matches!(
                p.to_ascii_lowercase().as_str(),
                "in" | "during"
                    | "of"
                    | "on"
                    | "last"
                    | "next"
                    | "this"
                    | "from"
                    | "since"
                    | "until"
                    | "before"
                    | "after"
                    | "by"
                    | "around"
            )
        });
        let next_is_year = words.get(idx + 1).is_some_and(|n| {
            n.len() == 4
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<i32>().is_ok_and(|y| (1900..=2100).contains(&y))
        });
        if matches!(lower.as_str(), "may" | "mar")
            && !prev_prep
            && !next_is_year
            && !(raw == "May" && idx > 0)
        {
            continue;
        }
        let year = explicit_year.unwrap_or_else(|| {
            if prev.is_some_and(|p| p.eq_ignore_ascii_case("next")) {
                if m > am { ay } else { ay + 1 }
            } else if m <= am {
                ay
            } else {
                ay - 1
            }
        });
        let ym = format!("{year:04}-{m:02}");
        if !out.contains(&ym) {
            out.push(ym);
        }
        let m_yr = format!("{full_name} {year}");
        if !out.contains(&m_yr) {
            out.push(m_yr);
        }
    }
    out
}

fn days_from_civil(y: i32, m: u8, d: u8) -> i32 {
    let mut yy = i64::from(y);
    let mm = i64::from(m);
    let dd = i64::from(d);
    if mm <= 2 {
        yy -= 1;
    }
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let doy = (153 * (mm + if mm > 2 { -3 } else { 9 }) + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) as i32
}

pub(super) fn apply_temporal_anchor_boosts(
    soa: &SpaceSoaArena,
    expanded_terms: &[String],
    temporal_bmp_hits: &[(u32, u32)],
    query_terms: &[QueryTerm],
    arena: &str,
    scores: &mut ScoreTable,
) {
    if expanded_terms.is_empty() {
        return;
    }
    let has_content_words = query_terms.iter().any(|qt| {
        qt.parent_exact_idx == NO_PARENT_IDX && !is_temporal_or_glue_query_term(qt.text(arena))
    });
    let mut content_terms: Vec<String> = Vec::new();
    if has_content_words {
        for qt in query_terms {
            if qt.parent_exact_idx != NO_PARENT_IDX {
                continue;
            }
            let txt = qt.text(arena);
            if is_temporal_or_glue_query_term(txt) {
                continue;
            }
            if !content_terms.iter().any(|t| t == txt) {
                content_terms.push(txt.to_owned());
            }
            let lem = lemmatize_english_token(txt);
            if lem.len() >= 3 && lem != txt && !content_terms.iter().any(|t| t == &lem) {
                content_terms.push(lem);
            }
        }
    }
    let pure_date_mode = scores.is_empty() || content_terms.is_empty();

    let mut full_isos: Vec<(String, Option<i32>)> = Vec::new();
    let mut yms: Vec<String> = Vec::new();
    for term_str in expanded_terms {
        if term_str.len() == 10
            && term_str.as_bytes().get(4) == Some(&b'-')
            && term_str.as_bytes().get(7) == Some(&b'-')
        {
            let day = parse_iso_date(term_str).map(|(y, m, d)| days_from_civil(y, m, d));
            full_isos.push((term_str.clone(), day));
        } else if term_str.len() == 7 && term_str.as_bytes().get(4) == Some(&b'-') {
            yms.push(term_str.clone());
        }
    }

    if !full_isos.is_empty() || !yms.is_empty() {
        for idx in 0..soa.len() {
            let doc_id = idx as u32;
            let f = soa.flag(idx);
            if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
                continue;
            }
            let anchor_day = soa.anchor_date(idx);
            let body = clause_body_slice(soa.clause_str(doc_id));
            let val_body = body
                .split_once(" = ")
                .map_or(body, |(_, v)| v.trim().trim_matches('"'));
            let mut iso_match = full_isos
                .iter()
                .any(|(s, d)| (d.is_some() && *d == anchor_day) || val_body.contains(s.as_str()));
            let mut inline_resolved_match = false;
            if !iso_match && !full_isos.is_empty() && has_relative_temporal_cue(val_body) {
                let resolved = extract_inline_temporal_search_tokens(val_body, None);
                if resolved
                    .iter()
                    .any(|tok| full_isos.iter().any(|(s, _)| s == tok))
                {
                    iso_match = true;
                    inline_resolved_match = true;
                }
            }
            let ym_match = !iso_match && yms.iter().any(|ym| val_body.contains(ym.as_str()));
            if iso_match || ym_match {
                let (lex_pts, struct_pts) = if pure_date_mode {
                    if iso_match {
                        (2_000, 450)
                    } else {
                        (1_200, 250)
                    }
                } else if iso_match {
                    (12_000, 1_800)
                } else {
                    (8_000, 1_200)
                };
                let has_content_hit = pure_date_mode
                    || inline_resolved_match
                    || content_terms.iter().any(|ct| {
                        let cb = ct.as_bytes();
                        !cb.is_empty()
                            && val_body
                                .as_bytes()
                                .windows(cb.len())
                                .any(|w| w.eq_ignore_ascii_case(cb))
                    })
                    || val_body
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .filter(|w| w.len() >= 3)
                        .any(|w| {
                            let lem = lemmatize_english_token(w);
                            content_terms.iter().any(|ct| ct == &lem)
                        });
                if pure_date_mode
                    || inline_resolved_match
                    || (has_content_hit && scores.get(doc_id).is_some())
                {
                    let sc = scores.add_lex(doc_id, lex_pts, CH_BM25);
                    sc.struct_milli = sc.struct_milli.max(struct_pts);
                } else if iso_match && has_content_hit {
                    let sc = scores.entry_mut(doc_id);
                    sc.sem_milli = sc.sem_milli.max(120);
                }
            }
        }
    }

    for &(doc_id, raw_sc) in temporal_bmp_hits {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        if pure_date_mode || scores.get(doc_id).is_some() {
            let sc = scores.add_lex(doc_id, raw_sc.clamp(220, 1_200), CH_BM25);
            sc.struct_milli = sc.struct_milli.max(100);
        }
    }
}

#[inline]
fn has_relative_temporal_cue(body: &str) -> bool {
    let b = body.as_bytes();
    b.len() >= 10
        && (b.windows(9).any(|w| w.eq_ignore_ascii_case(b"yesterday"))
            || b.windows(5).any(|w| w.eq_ignore_ascii_case(b"today"))
            || b.windows(8).any(|w| w.eq_ignore_ascii_case(b"tomorrow"))
            || b.windows(4).any(|w| w.eq_ignore_ascii_case(b" ago"))
            || b.windows(5).any(|w| w.eq_ignore_ascii_case(b"last "))
            || b.windows(5).any(|w| w.eq_ignore_ascii_case(b"next ")))
}
