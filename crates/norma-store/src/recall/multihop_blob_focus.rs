use norma_core::lemmatize_english_token;

use crate::derived_cache_types::CachedBlobIndex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DateStamp<'a> {
    pub(super) raw: &'a str,
    pub(super) iso: String,
}

pub(super) fn is_blob_boilerplate(tok: &str) -> bool {
    const BOILER: &str = " current date now answer question time the and for with that this from have has had was were are been what when where which how many much did does any some about not sure one two three four five thinking feeling like making made something extra need want tips advice suggestions suggest recommend recommendations upcoming choose could would should trying really just very into more most also only other there their they them your lately recently help know think feel getting going doing being having taking looking give tell please thanks thank well good great nice best better little bit lot kind type sort way ways thing things stuff part ";
    tok.len() < 3 || BOILER.split_ascii_whitespace().any(|w| w == tok)
}

fn parse_date_at(text: &str, pos: usize) -> Option<DateStamp<'_>> {
    let b = text.as_bytes();
    if pos + 10 > b.len() {
        return None;
    }
    let sep = b[pos + 4];
    if (sep != b'/' && sep != b'-') || b[pos + 7] != sep {
        return None;
    }
    if pos > 0 && b[pos - 1].is_ascii_digit() {
        return None;
    }
    if pos + 10 < b.len() && b[pos + 10].is_ascii_digit() {
        return None;
    }
    if !b
        .get(pos..pos + 4)
        .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
        || !b
            .get(pos + 5..pos + 7)
            .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
        || !b
            .get(pos + 8..pos + 10)
            .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
    {
        return None;
    }
    let y_str = text.get(pos..pos + 4)?;
    let m_str = text.get(pos + 5..pos + 7)?;
    let d_str = text.get(pos + 8..pos + 10)?;
    let y = y_str.parse::<u16>().ok()?;
    let m = m_str.parse::<u8>().ok()?;
    let d = d_str.parse::<u8>().ok()?;
    if !(1900..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let raw = text.get(pos..pos + 10)?;
    Some(DateStamp {
        raw,
        iso: format!("{y_str}-{m_str}-{d_str}"),
    })
}

pub(super) fn extract_last_date_stamp(text: &str) -> Option<DateStamp<'_>> {
    let b = text.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let mut pos = b.len() - 10;
    loop {
        if (b[pos + 4] == b'/' || b[pos + 4] == b'-')
            && let Some(stamp) = parse_date_at(text, pos)
        {
            return Some(stamp);
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
    }
    None
}

pub(super) fn find_date_stamp_before_offset<'a>(
    entries: &[&'a CachedBlobIndex],
    bi: usize,
    ti: usize,
    byte_off: usize,
) -> Option<DateStamp<'a>> {
    let cur = entries.get(bi)?.tiles.get(ti)?;
    let mut end = byte_off.min(cur.text.len());
    while end > 0 && !cur.text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(prefix) = cur.text.get(..end)
        && let Some(stamp) = extract_last_date_stamp(prefix)
    {
        return Some(stamp);
    }
    let mut back_bi = bi;
    let mut back_ti = ti;
    for _ in 0..8 {
        if back_ti > 0 {
            back_ti -= 1;
        } else if back_bi > 0 {
            back_bi -= 1;
            let len = entries.get(back_bi)?.tiles.len();
            if len == 0 {
                return None;
            }
            back_ti = len - 1;
        } else {
            return None;
        }
        if let Some(tile) = entries.get(back_bi).and_then(|e| e.tiles.get(back_ti))
            && let Some(stamp) = extract_last_date_stamp(tile.text.as_ref())
        {
            return Some(stamp);
        }
    }
    None
}

pub(super) fn find_nearest_date_stamp<'a>(
    entries: &[&'a CachedBlobIndex],
    bi: usize,
    ti: usize,
) -> Option<DateStamp<'a>> {
    let len = entries.get(bi)?.tiles.get(ti)?.text.len();
    find_date_stamp_before_offset(entries, bi, ti, len)
}

fn push_subdivided_segment(text: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    if end <= start {
        return;
    }
    const MAX_SEG_BYTES: usize = 680;
    if end - start <= MAX_SEG_BYTES {
        out.push((start, end));
        return;
    }
    let b = text.as_bytes();
    let mut cur = start;
    while cur < end {
        let target = cur.saturating_add(MAX_SEG_BYTES).min(end);
        if target >= end {
            out.push((cur, end));
            break;
        }
        let mut split = target;
        let floor = cur.saturating_add(240).min(target);
        let mut scan = target;
        while scan > floor {
            if scan >= 2
                && matches!(b[scan - 2], b'.' | b'?' | b'!' | b';')
                && b[scan - 1].is_ascii_whitespace()
            {
                split = scan;
                break;
            }
            scan -= 1;
        }
        while split < end && !text.is_char_boundary(split) {
            split += 1;
        }
        if split <= cur {
            split = end;
        }
        out.push((cur, split));
        cur = split;
    }
}

pub(super) fn split_text_segments(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let mut raw_bounds: Vec<(usize, usize)> = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        let is_delim = b[i] == b'\n'
            || b[i] == b'{'
            || b[i] == b'}'
            || (i + 1 < b.len() && b[i] == b'\\' && b[i + 1] == b'n');
        if is_delim {
            if i > seg_start {
                raw_bounds.push((seg_start, i));
            }
            if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] == b'n' {
                i += 2;
            } else {
                i += 1;
            }
            seg_start = i;
        } else {
            i += 1;
        }
    }
    if seg_start < b.len() {
        raw_bounds.push((seg_start, b.len()));
    }
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(raw_bounds.len());
    for (s, e) in raw_bounds {
        let mut cs = s;
        let mut ce = e;
        while cs < ce && !text.is_char_boundary(cs) {
            cs += 1;
        }
        while ce > cs && !text.is_char_boundary(ce) {
            ce -= 1;
        }
        if ce.saturating_sub(cs) >= 16 {
            push_subdivided_segment(text, cs, ce, &mut out);
        }
    }
    if out.is_empty() && !text.is_empty() {
        out.push((0, text.len()));
    }
    out
}

fn has_first_person_statement(seg_low: &str) -> bool {
    seg_low
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .any(|w| {
            matches!(
                w,
                "i" | "i'm" | "i've" | "i'd" | "i'll" | "my" | "mine" | "myself"
            )
        })
}

fn is_advisory_or_list_heavy(seg_low: &str) -> bool {
    let has_numbered_list = (seg_low.contains("1. ") && seg_low.contains("2. "))
        || (seg_low.contains("1) ") && seg_low.contains("2) "));
    if has_numbered_list {
        return true;
    }
    if has_first_person_statement(seg_low) {
        return false;
    }
    const ADVISORY: &[&str] = &[
        "here are ",
        "you can ",
        "you could ",
        "you might ",
        "consider ",
        "make sure you ",
        "some options ",
        "some ideas ",
    ];
    ADVISORY.iter().any(|a| seg_low.contains(a))
}

fn score_segment_focus(
    seg_low: &str,
    base_focus: &[String],
    expanded_terms: &[String],
) -> (u32, u32, bool, bool) {
    let q_hits = base_focus
        .iter()
        .filter(|w| seg_low.contains(w.as_str()))
        .count() as u32;
    let exp_hits = expanded_terms
        .iter()
        .filter(|w| seg_low.contains(w.as_str()))
        .count() as u32;
    let fp = has_first_person_statement(seg_low);
    let adv = is_advisory_or_list_heavy(seg_low);
    (q_hits, exp_hits, fp, adv)
}

pub(super) fn tile_first_person_focus_hits(tile_text: &str, focus_words: &[String]) -> (u32, bool) {
    if focus_words.is_empty() {
        return (0, false);
    }
    let mut max_hits = 0u32;
    let mut has_fp = false;
    for (s, e) in split_text_segments(tile_text) {
        let seg = tile_text.get(s..e).unwrap_or("");
        let low = seg.to_ascii_lowercase();
        if !has_first_person_statement(&low) || is_advisory_or_list_heavy(&low) {
            continue;
        }
        has_fp = true;
        let mut seg_hits = 0u32;
        for w in focus_words {
            if low.contains(w.as_str()) {
                seg_hits = seg_hits.saturating_add(1);
            }
        }
        max_hits = max_hits.max(seg_hits);
    }
    (max_hits, has_fp)
}

pub(super) fn tile_consultation_grounding_bonus(
    tile_text: &str,
    base_focus: &[String],
    expanded_terms: &[String],
) -> (u32, bool, bool) {
    let mut best = 0u32;
    let mut has_fp = false;
    let mut all_advisory = true;
    for (s, e) in split_text_segments(tile_text) {
        let seg = tile_text.get(s..e).unwrap_or("");
        let low = seg.to_ascii_lowercase();
        let (q_hits, exp_hits, fp, adv) = score_segment_focus(&low, base_focus, expanded_terms);
        if !adv {
            all_advisory = false;
        }
        if fp && !adv {
            has_fp = true;
            if q_hits > 0 || exp_hits > 0 {
                let sc = q_hits
                    .min(3)
                    .saturating_mul(360)
                    .saturating_add(exp_hits.min(4).saturating_mul(210))
                    .saturating_add(180);
                best = best.max(sc);
            }
        }
    }
    (best, has_fp, all_advisory)
}

pub(super) fn extract_best_focused_segment<'a>(
    tile_text: &'a str,
    base_focus: &[String],
    expanded_terms: &[String],
) -> Option<(&'a str, usize)> {
    let mut best: Option<(u32, usize, usize)> = None;
    for (s, e) in split_text_segments(tile_text) {
        let seg = tile_text.get(s..e).unwrap_or("");
        let low = seg.to_ascii_lowercase();
        let (q_hits, exp_hits, fp, adv) = score_segment_focus(&low, base_focus, expanded_terms);
        if q_hits == 0 && exp_hits == 0 {
            continue;
        }
        let mut sc = q_hits
            .saturating_mul(6)
            .saturating_add(exp_hits.saturating_mul(4))
            .saturating_add(u32::from(fp).saturating_mul(5));
        if adv {
            sc /= 3;
        }
        if sc > 0 && best.is_none_or(|(bs, _, _)| sc > bs) {
            best = Some((sc, s, e));
        }
    }
    let (_, s, e) = best?;
    let raw = tile_text.get(s..e)?;
    let trimmed = raw.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\'' | '"' | '{' | '}' | '[' | ']' | ',' | '\\')
    });
    let off = trimmed.as_ptr() as usize - tile_text.as_ptr() as usize;
    (!trimmed.is_empty()).then_some((trimmed, off))
}

pub(super) fn focus_numeric_window<'a>(tile_text: &'a str, focus_q: &str) -> (&'a str, usize) {
    let q_words: Vec<String> = focus_q
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|w| w.len() >= 3 && !is_blob_boilerplate(w))
        .map(|w| {
            let lem = lemmatize_english_token(w);
            if lem.len() >= 3 { lem } else { w.to_owned() }
        })
        .collect();
    if q_words.is_empty() {
        return (tile_text, 0);
    }
    const UNITS: &[&str] = &[
        "hour", "page", "$", "%", "week", "day", "min", "year", "month",
    ];
    let bytes = tile_text.as_bytes();
    let mut splits: Vec<usize> = vec![0];
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            splits.push(i + 1);
            i += 1;
        } else if i + 1 < bytes.len()
            && ((bytes[i] == b'\\' && bytes[i + 1] == b'n')
                || (bytes[i] == b'.' && bytes[i + 1] == b' '))
        {
            splits.push(i + 2);
            i += 2;
        } else {
            i += 1;
        }
    }
    splits.push(tile_text.len());
    let mut best: Option<(u32, usize, usize)> = None;
    for w in splits.windows(2) {
        let (s, e) = (w[0], w[1]);
        if e <= s {
            continue;
        }
        let seg = tile_text.get(s..e).unwrap_or("");
        let low = seg.to_ascii_lowercase();
        let has_digit = low.bytes().any(|b| b.is_ascii_digit());
        if !has_digit {
            continue;
        }
        let hits = q_words
            .iter()
            .filter(|kw| low.contains(kw.as_str()))
            .count() as u32;
        if hits == 0 {
            continue;
        }
        let has_unit = UNITS.iter().any(|u| low.contains(u));
        let sc = hits
            .saturating_mul(4)
            .saturating_add(if has_unit { 10 } else { 3 });
        if best.is_none_or(|(bs, _, _)| sc > bs) {
            best = Some((sc, s, e));
        }
    }
    if let Some((sc, s, e)) = best
        && sc >= 10
    {
        let mut ws = s;
        let mut we = e.saturating_add(160).min(tile_text.len());
        while ws < tile_text.len() && !tile_text.is_char_boundary(ws) {
            ws += 1;
        }
        while we > ws && !tile_text.is_char_boundary(we) {
            we -= 1;
        }
        if let Some(slice) = tile_text.get(ws..we) {
            return (slice, ws);
        }
    }
    (tile_text, 0)
}

pub(super) fn find_snippet_offset(tile_text: &str, base_off: usize, trimmed: &str) -> usize {
    let mut p_end = trimmed.len().min(36);
    while p_end > 0 && !trimmed.is_char_boundary(p_end) {
        p_end -= 1;
    }
    let needle = trimmed.get(..p_end).unwrap_or(trimmed);
    tile_text
        .get(base_off..)
        .and_then(|s| s.find(needle))
        .map_or(base_off, |r| base_off.saturating_add(r))
}
