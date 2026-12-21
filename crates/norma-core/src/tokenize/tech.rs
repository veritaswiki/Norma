use super::types::{NO_PARENT_IDX, QueryAcc, TechScratch, TokenKind};

#[inline]
#[must_use]
pub const fn normalize_fullwidth_char(ch: char) -> char {
    match ch {
        '\u{3000}' => ' ',
        '\u{FF01}'..='\u{FF5E}' => match char::from_u32((ch as u32) - 0xFEE0) {
            Some(ascii) => ascii,
            None => ch,
        },
        _ => ch,
    }
}

#[inline]
#[must_use]
pub const fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2EBEF}'
    )
}

#[inline]
pub(super) const fn is_tech_span_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b':' | b'/' | b'\\' | b'_' | b'-' | b'@' | b'*' | b'+' | b'#' | b'~'
        )
}

#[inline]
pub(super) const fn is_tech_span_char(ch: char) -> bool {
    ch.is_ascii() && is_tech_span_byte(ch as u8)
}

#[inline]
fn is_pure_hex_hash(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 7
        && b.iter().all(u8::is_ascii_hexdigit)
        && b.iter().any(u8::is_ascii_digit)
        && b.iter().any(u8::is_ascii_alphabetic)
}

#[inline]
fn is_camel_boundary(b: &[u8], i: usize) -> bool {
    let (prev, cur) = (b[i - 1], b[i]);
    (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
        || (i + 1 < b.len()
            && prev.is_ascii_uppercase()
            && cur.is_ascii_uppercase()
            && b[i + 1].is_ascii_lowercase())
}

#[inline]
fn ascii_lower_into<'a>(raw: &'a str, has_upper: bool, buf: &'a mut String) -> &'a str {
    if !has_upper {
        return raw;
    }
    buf.clear();
    buf.reserve(raw.len());
    for &b in raw.as_bytes() {
        buf.push(char::from(b.to_ascii_lowercase()));
    }
    buf.as_str()
}

fn trim_tech_span(raw: &str) -> &str {
    let b = raw.as_bytes();
    let mut start = 0;
    while start < b.len() {
        let keep_prefix = matches!(b[start], b'/' | b'@')
            && b.get(start + 1)
                .is_some_and(|&n| n.is_ascii_alphanumeric() || n == b'.');
        if b[start].is_ascii_alphanumeric() || keep_prefix {
            break;
        }
        start += 1;
    }
    let mut end = b.len();
    while end > start
        && !b[end - 1].is_ascii_alphanumeric()
        && !(b[end - 1] == b'*' && end >= start + 2)
    {
        end -= 1;
    }
    raw.get(start..end).unwrap_or("")
}

fn fold_kebab_to_snake_into(s: &str, out: &mut String) -> bool {
    if !s.bytes().any(|b| matches!(b, b'-' | b'_')) {
        return false;
    }
    out.clear();
    let mut prev_u = false;
    for b in s.bytes() {
        if matches!(b, b'-' | b'_') {
            if !prev_u && !out.is_empty() {
                out.push('_');
                prev_u = true;
            }
        } else {
            out.push(char::from(b));
            prev_u = false;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    !out.is_empty() && out.as_str() != s
}

fn emit_sep_folded(
    acc: &mut QueryAcc,
    fold_buf: &mut String,
    span_id: u32,
    seg: &str,
    parent: u16,
) {
    if fold_kebab_to_snake_into(seg, fold_buf) {
        acc.emit_default(span_id, fold_buf.as_str(), TokenKind::SepFolded, parent);
    }
}

fn emit_sub_compound(
    acc: &mut QueryAcc,
    fold_buf: &mut String,
    span_id: u32,
    seg: &str,
    parent: u16,
) {
    let b = seg.as_bytes();
    let keep = |x: u8| x.is_ascii_alphanumeric() || x == b'*';
    let mut start = 0;
    while start < b.len() && !keep(b[start]) {
        start += 1;
    }
    let mut end = b.len();
    while end > start && !keep(b[end - 1]) {
        end -= 1;
    }
    let trimmed = seg.get(start..end).unwrap_or("");
    if trimmed.is_empty() {
        return;
    }
    let (mut has_alnum, mut has_conn, mut has_digit, mut has_du) = (false, false, false, false);
    for &x in trimmed.as_bytes() {
        if x.is_ascii_digit() {
            (has_alnum, has_digit) = (true, true);
        } else if x.is_ascii_alphabetic() {
            has_alnum = true;
        } else {
            has_conn = true;
            has_du |= matches!(x, b'-' | b'_');
        }
    }
    if !has_alnum {
        return;
    }
    let kind = if has_conn || (has_digit && trimmed.len() >= 2) {
        TokenKind::SubCompound
    } else {
        TokenKind::SubToken
    };
    acc.emit_default(span_id, trimmed, kind, parent);
    if has_du {
        emit_sep_folded(acc, fold_buf, span_id, trimmed, parent);
    }
}

fn emit_dot_subs(
    acc: &mut QueryAcc,
    fold_buf: &mut String,
    span_id: u32,
    seg: &str,
    parent: u16,
    has_du: bool,
) {
    if !has_du {
        return;
    }
    for dot in seg.split('.') {
        if dot.contains('_') || dot.contains('-') {
            emit_sub_compound(acc, fold_buf, span_id, dot, parent);
        }
    }
}

fn emit_camel_and_alnum_splits(
    acc: &mut QueryAcc,
    span_id: u32,
    raw: &str,
    lower: &str,
    has_upper: bool,
    has_alnum_mix: bool,
    parent: u16,
) {
    if is_pure_hex_hash(lower) {
        return;
    }
    if has_upper {
        let b = raw.as_bytes();
        let mut start = 0;
        for i in 1..b.len() {
            if is_camel_boundary(b, i) {
                if let Some(p) = lower.get(start..i) {
                    acc.emit_default(span_id, p, TokenKind::SubToken, parent);
                }
                start = i;
            }
        }
        if start > 0
            && let Some(tail) = lower.get(start..)
        {
            acc.emit_default(span_id, tail, TokenKind::SubToken, parent);
        }
    }
    if has_alnum_mix {
        let lb = lower.as_bytes();
        let mut start = 0;
        for i in 1..lb.len() {
            if lb[i - 1].is_ascii_digit() != lb[i].is_ascii_digit() {
                if let Some(s) = lower.get(start..i)
                    && s.len() >= 2
                {
                    acc.emit_default(span_id, s, TokenKind::SubToken, parent);
                }
                start = i;
            }
        }
        if start > 0
            && let Some(tail) = lower.get(start..)
            && tail.len() >= 2
        {
            acc.emit_default(span_id, tail, TokenKind::SubToken, parent);
        }
    }
}

fn emit_camel_and_alnum_parts(
    acc: &mut QueryAcc,
    buf: &mut String,
    span_id: u32,
    raw: &str,
    parent: u16,
) {
    if raw.is_empty() {
        return;
    }
    let (mut has_upper, mut has_alpha, mut has_digit) = (false, false, false);
    for &b in raw.as_bytes() {
        has_alpha |= b.is_ascii_alphabetic();
        has_upper |= b.is_ascii_uppercase();
        has_digit |= b.is_ascii_digit();
    }
    let lower = ascii_lower_into(raw, has_upper, buf);
    acc.emit_default(span_id, lower, TokenKind::SubToken, parent);
    let mix = has_alpha && has_digit;
    if has_upper || mix {
        emit_camel_and_alnum_splits(acc, span_id, raw, lower, has_upper, mix, parent);
    }
}

pub(super) fn process_tech_span_into(
    acc: &mut QueryAcc,
    scratch: &mut TechScratch,
    span_id: u32,
    raw_span: &str,
) {
    let trimmed = trim_tech_span(raw_span);
    if trimmed.is_empty() {
        return;
    }
    let (mut has_alpha, mut has_digit, mut has_upper, mut has_conn) = (false, false, false, false);
    let (mut has_path, mut has_colon, mut has_dot, mut has_du) = (false, false, false, false);
    for &b in trimmed.as_bytes() {
        if b.is_ascii_alphabetic() {
            has_alpha = true;
            has_upper |= b.is_ascii_uppercase();
        } else if b.is_ascii_digit() {
            has_digit = true;
        } else {
            has_conn = true;
            has_path |= matches!(b, b'/' | b'\\');
            has_colon |= b == b':';
            has_dot |= b == b'.';
            has_du |= matches!(b, b'-' | b'_');
        }
    }
    if !has_alpha && !has_digit {
        return;
    }
    let lower = ascii_lower_into(trimmed, has_upper, &mut scratch.lower_buf);

    if !has_conn {
        let tb = trimmed.as_bytes();
        let has_camel = has_upper && (1..tb.len()).any(|i| is_camel_boundary(tb, i));
        let mix = has_alpha && has_digit;
        let kind = if (has_digit && lower.len() >= 2) || mix || has_camel {
            TokenKind::ExactCompound
        } else {
            TokenKind::SubToken
        };
        let top = acc.emit_default(span_id, lower, kind, NO_PARENT_IDX);
        if has_camel || mix {
            let parent = if kind == TokenKind::ExactCompound && top < 64 {
                top
            } else {
                NO_PARENT_IDX
            };
            emit_camel_and_alnum_splits(acc, span_id, trimmed, lower, has_camel, mix, parent);
        }
        return;
    }

    let top = acc.emit_default(span_id, lower, TokenKind::ExactCompound, NO_PARENT_IDX);
    let parent = if top < 64 { top } else { NO_PARENT_IDX };
    if has_du {
        emit_sep_folded(acc, &mut scratch.fold_buf, span_id, lower, parent);
    }
    let no_at = lower.strip_prefix('@').unwrap_or(lower);
    if no_at.len() != lower.len() {
        emit_sub_compound(acc, &mut scratch.fold_buf, span_id, no_at, parent);
    }

    let emit_colon_or_dot = |acc: &mut QueryAcc, fb: &mut String, seg: &str| {
        if has_colon && seg.contains(':') {
            for col in seg.split(':') {
                emit_sub_compound(acc, fb, span_id, col, parent);
                if has_dot && col.contains('.') {
                    emit_dot_subs(acc, fb, span_id, col, parent, has_du);
                }
            }
        } else if has_dot && seg.contains('.') {
            emit_dot_subs(acc, fb, span_id, seg, parent, has_du);
        }
    };
    if has_path {
        for seg in no_at.split(['/', '\\']).filter(|s| !s.is_empty()) {
            emit_sub_compound(acc, &mut scratch.fold_buf, span_id, seg, parent);
            emit_colon_or_dot(acc, &mut scratch.fold_buf, seg);
        }
    } else {
        emit_colon_or_dot(acc, &mut scratch.fold_buf, no_at);
    }

    let tb = trimmed.as_bytes();
    let mut i = 0;
    while i < tb.len() {
        while i < tb.len() && !tb[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let s = i;
        while i < tb.len() && tb[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i > s
            && let Some(piece) = trimmed.get(s..i)
        {
            emit_camel_and_alnum_parts(acc, &mut scratch.piece_lower_buf, span_id, piece, parent);
        }
    }
}

#[inline]
const fn is_ascii_vowel_or_y(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

#[inline]
fn has_ascii_vowel(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| is_ascii_vowel_or_y(b))
}

#[inline]
fn dedup_trailing_double_consonant(base: &[u8]) -> &[u8] {
    let len = base.len();
    if len >= 4 {
        let last = base[len - 1];
        if last == base[len - 2]
            && !is_ascii_vowel_or_y(last)
            && !matches!(last, b'l' | b's' | b'z' | b'f')
        {
            return base.get(..len - 1).unwrap_or(base);
        }
    }
    base
}

const STEM_STOPWORDS: [&str; 32] = [
    "this",
    "does",
    "goes",
    "less",
    "more",
    "need",
    "seed",
    "feed",
    "speed",
    "thing",
    "bring",
    "string",
    "spring",
    "during",
    "being",
    "nothing",
    "something",
    "everything",
    "anything",
    "morning",
    "evening",
    "building",
    "meeting",
    "setting",
    "status",
    "redis",
    "class",
    "process",
    "address",
    "always",
    "series",
    "species",
];

#[must_use]
pub fn stem_english_inflection<'a>(word: &'a str, buf: &'a mut [u8; 40]) -> Option<&'a str> {
    let bytes = word.as_bytes();
    let len = bytes.len();
    if !(4..=32).contains(&len)
        || !bytes.iter().all(u8::is_ascii_lowercase)
        || STEM_STOPWORDS.contains(&word)
    {
        return None;
    }
    if len >= 5 && (word.ends_with("ies") || word.ends_with("ied")) {
        let base = bytes.get(..len - 3)?;
        if base.len() >= 2
            && has_ascii_vowel(base)
            && let Some(dst) = buf.get_mut(..base.len())
        {
            dst.copy_from_slice(base);
            if let Some(slot) = buf.get_mut(base.len()) {
                *slot = b'y';
            }
            return std::str::from_utf8(buf.get(..base.len() + 1)?).ok();
        }
        return None;
    }
    let stem = if len >= 6 && word.ends_with("ing") {
        dedup_trailing_double_consonant(bytes.get(..len - 3)?)
    } else if len >= 5 && word.ends_with("ed") && !word.ends_with("eed") {
        dedup_trailing_double_consonant(bytes.get(..len - 2)?)
    } else if len >= 5 && word.ends_with("es") {
        let drop = if ["shes", "ches", "xes", "zes", "sses"]
            .iter()
            .any(|s| word.ends_with(s))
        {
            2
        } else {
            1
        };
        bytes.get(..len - drop)?
    } else if len >= 4
        && word.ends_with('s')
        && !["ss", "us", "is", "os"].iter().any(|s| word.ends_with(s))
    {
        bytes.get(..len - 1)?
    } else {
        return None;
    };
    (stem.len() >= 3 && has_ascii_vowel(stem))
        .then(|| std::str::from_utf8(stem).ok())
        .flatten()
}
