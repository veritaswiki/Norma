use std::borrow::Cow;

use super::contains_any;
use super::cues::{contains_bytes_icase, contains_phrase_bounded_icase};

fn is_ascii_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_ascii_keyword_prefix_digit(bytes: &[u8], keyword: &[u8]) -> bool {
    let klen = keyword.len();
    if klen == 0 || bytes.len() <= klen + 1 {
        return false;
    }
    let mut i = 0usize;
    while i + klen + 1 < bytes.len() {
        if let Some(win) = bytes.get(i..i + klen)
            && win.eq_ignore_ascii_case(keyword)
        {
            let left_ok = i == 0 || !bytes.get(i - 1).copied().is_some_and(is_ascii_word_char);
            let mut j = i + klen;
            let mut saw_space = false;
            while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
                saw_space = true;
                j += 1;
            }
            if left_ok && saw_space && bytes.get(j).is_some_and(u8::is_ascii_digit) {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn has_cjk_article_clause_ref(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    const LEGAL_CTX_ZH: &[&str] = &[
        "法律",
        "法规",
        "法典",
        "宪法",
        "刑法",
        "民法",
        "司法",
        "合同",
        "协议",
        "条例",
        "规定",
        "条款",
        "章程",
        "依法",
        "违约",
        "当事人",
        "甲方",
        "乙方",
    ];
    let has_legal_ctx = contains_any(text, LEGAL_CTX_ZH);
    let mut search = text;
    while let Some(pos) = search.find('第') {
        let rest = search.get(pos + '第'.len_utf8()..).unwrap_or("");
        let mut count = 0usize;
        let mut matched_unit: Option<(char, usize)> = None;
        for (idx, ch) in rest.char_indices() {
            if matches!(
                ch,
                '0'..='9'
                    | '零'
                    | '〇'
                    | '一'
                    | '二'
                    | '三'
                    | '四'
                    | '五'
                    | '六'
                    | '七'
                    | '八'
                    | '九'
                    | '十'
                    | '百'
                    | '千'
            ) {
                count += 1;
                if count > 6 {
                    break;
                }
            } else {
                if count > 0 && matches!(ch, '条' | '款' | '项') {
                    matched_unit = Some((ch, idx + ch.len_utf8()));
                }
                break;
            }
        }
        if let Some((unit, after_unit)) = matched_unit {
            if has_legal_ctx {
                return true;
            }
            // Compound statutory citation: 第<num>条第<num>[款|项]
            if unit == '条'
                && let Some(tail) = rest.get(after_unit..)
                && let Some(sub) = tail.trim_start().strip_prefix('第')
            {
                let mut sub_count = 0usize;
                for ch in sub.chars() {
                    if matches!(
                        ch,
                        '0'..='9'
                            | '零'
                            | '〇'
                            | '一'
                            | '二'
                            | '三'
                            | '四'
                            | '五'
                            | '六'
                            | '七'
                            | '八'
                            | '九'
                            | '十'
                            | '百'
                            | '千'
                    ) {
                        sub_count += 1;
                        if sub_count > 6 {
                            break;
                        }
                    } else {
                        if sub_count > 0 && matches!(ch, '款' | '项') {
                            return true;
                        }
                        break;
                    }
                }
            }
        }
        search = rest;
    }
    false
}

fn has_contextual_code_keyword(trimmed: &str) -> bool {
    for raw_line in trimmed.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let ends_q = line.ends_with('?') || line.ends_with('？');
        // import / from ... import
        if !ends_q
            && (lower.starts_with("import ")
                || (lower.starts_with("from ") && lower.contains(" import ")))
        {
            return true;
        }
        // class <Ident>[: | ( | { | extends | implements]
        if let Some(pos) = lower.find("class ") {
            let left_ok = pos == 0
                || lower.get(..pos).map(str::trim).is_some_and(|p| {
                    matches!(p, "pub" | "public" | "export" | "abstract" | "data")
                });
            let after = line.get(pos + 6..).unwrap_or("").trim_start();
            let ident_end = after
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(after.len());
            let ident = after.get(..ident_end).unwrap_or("");
            let tail = after.get(ident_end..).unwrap_or("").trim_start();
            let syntax_ok = !ident.is_empty()
                && (tail.starts_with(':')
                    || tail.starts_with('(')
                    || tail.starts_with('{')
                    || tail.to_ascii_lowercase().starts_with("extends ")
                    || tail.to_ascii_lowercase().starts_with("implements "));
            if (left_ok && !ends_q && !ident.is_empty() && ident.as_bytes()[0].is_ascii_uppercase())
                || syntax_ok
            {
                return true;
            }
        }
        // function <ident>( or function(
        if let Some(pos) = lower.find("function ") {
            let left_ok = pos == 0
                || lower.get(..pos).map(str::trim).is_some_and(|p| {
                    matches!(p, "async" | "export" | "export async" | "export default")
                });
            let after = line.get(pos + 9..).unwrap_or("").trim_start();
            let ident_end = after
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(after.len());
            let tail = after.get(ident_end..).unwrap_or("").trim_start();
            if tail.starts_with('(') && (left_ok || !ends_q) {
                return true;
            }
        }
        // return <expr> in code syntax (line-start without ?, or after :/;/{, or followed by code token)
        if let Some(pos) = lower.find("return ") {
            let left_boundary = pos == 0
                || !line.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && line.as_bytes()[pos - 1] != b'_';
            if left_boundary {
                let before_trim = line.get(..pos).unwrap_or("").trim_end();
                let after = line.get(pos + 7..).unwrap_or("").trim_start();
                let after_has_code_sym = after
                    .contains(['(', ')', '[', ']', '{', '}', ';', '=', '_'])
                    || after.contains('"')
                    || after.contains('\'')
                    || after
                        .split_whitespace()
                        .next()
                        .is_some_and(|w| w.contains('.') && !w.ends_with('.'));
                let preceded_by_code = before_trim.ends_with([':', ';', '{']);
                let line_start_stmt = pos == 0 && !ends_q && !after.is_empty();
                if preceded_by_code || line_start_stmt || (!ends_q && after_has_code_sym) {
                    return true;
                }
            }
        }
    }
    false
}

#[must_use]
pub fn looks_like_code_or_legal_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("```")
        || trimmed.contains("=>")
        || trimmed.contains("->")
        || trimmed.contains("::")
        || trimmed.contains("!=")
        || trimmed.contains("==")
        || trimmed.contains("&&")
        || trimmed.contains("||")
        || trimmed.contains("/*")
        || trimmed.contains("*/")
        || trimmed.contains("// ")
        || trimmed.contains("#include")
    {
        return true;
    }
    let has_braces = trimmed.contains('{') && trimmed.contains('}');
    let has_code_semi = trimmed.contains(';') && (trimmed.contains('=') || trimmed.contains('('));
    if has_braces || has_code_semi {
        return true;
    }
    let bytes = trimmed.as_bytes();
    const CODE_KW: &[&[u8]] = &[
        b"fn ",
        b"pub fn ",
        b"def ",
        b"async def ",
        b"const ",
        b"let mut ",
        b"struct ",
        b"impl ",
        b"enum ",
    ];
    for kw in CODE_KW {
        if contains_phrase_bounded_icase(bytes, kw.trim_ascii_end())
            && contains_bytes_icase(bytes, kw)
        {
            return true;
        }
    }
    if has_contextual_code_keyword(trimmed) {
        return true;
    }
    if contains_phrase_bounded_icase(bytes, b"select")
        && contains_phrase_bounded_icase(bytes, b"from")
        && (contains_phrase_bounded_icase(bytes, b"where") || trimmed.contains('*'))
    {
        return true;
    }

    if trimmed.contains('§')
        || has_ascii_keyword_prefix_digit(bytes, b"section")
        || has_ascii_keyword_prefix_digit(bytes, b"article")
        || has_ascii_keyword_prefix_digit(bytes, b"clause")
        || has_ascii_keyword_prefix_digit(bytes, b"subsection")
    {
        return true;
    }
    const LEGAL_EN: &[&[u8]] = &[
        b"pursuant to",
        b"hereinafter",
        b"notwithstanding",
        b"hereby",
        b"whereas",
        b"shall not",
        b"shall be",
        b"in accordance with",
        b"subject to liability",
        b"plaintiff",
        b"defendant",
        b"jurisdiction",
        b"indemnify",
        b"fiduciary",
        b"licensee",
        b"licensor",
        b"lessee",
        b"lessor",
        b"under section",
        b"under article",
        b"under clause",
    ];
    if LEGAL_EN
        .iter()
        .any(|pat| contains_phrase_bounded_icase(bytes, pat))
    {
        return true;
    }

    if !trimmed.is_ascii() {
        if has_cjk_article_clause_ref(trimmed) {
            return true;
        }
        const LEGAL_ZH: &[&str] = &[
            "民法典",
            "合同法",
            "刑法",
            "宪法",
            "司法解释",
            "行政法规",
            "法律规定",
            "条例规定",
            "本协议第",
            "本合同第",
            "甲方",
            "乙方",
            "违约责任",
            "法律责任",
            "民事主体",
            "应当承担",
            "依法享有",
            "依法承担",
        ];
        if contains_any(trimmed, LEGAL_ZH) {
            return true;
        }
    }
    false
}

#[must_use]
pub fn strip_quoted_segments(text: &str) -> Cow<'_, str> {
    if !text.contains(['"', '\'', '`', '“', '「', '『']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    let mut prev_ch: Option<char> = None;
    let mut stripped_any = false;

    while let Some((idx, ch)) = chars.next() {
        let close_delim = match ch {
            '"' => Some('"'),
            '`' => Some('`'),
            '“' => Some('”'),
            '「' => Some('」'),
            '『' => Some('』'),
            '\'' => {
                let left_alnum = prev_ch.is_some_and(|p| p.is_ascii_alphanumeric());
                if left_alnum { None } else { Some('\'') }
            }
            _ => None,
        };

        let Some(target_close) = close_delim else {
            out.push(ch);
            prev_ch = Some(ch);
            continue;
        };

        let after_open = idx + ch.len_utf8();
        let rest = text.get(after_open..).unwrap_or("");
        let mut found_end: Option<usize> = None;
        let mut inner_prev: Option<char> = None;
        let mut inner_iter = rest.char_indices().peekable();
        while let Some((r_idx, r_ch)) = inner_iter.next() {
            if target_close == '\'' && r_ch == '\'' {
                let next_alnum = inner_iter
                    .peek()
                    .is_some_and(|&(_, nc)| nc.is_ascii_alphanumeric());
                let prev_alnum = inner_prev.is_some_and(|pc| pc.is_ascii_alphanumeric());
                if prev_alnum && next_alnum {
                    inner_prev = Some(r_ch);
                    continue;
                }
                found_end = Some(after_open + r_idx + r_ch.len_utf8());
                break;
            }
            if r_ch == target_close {
                found_end = Some(after_open + r_idx + r_ch.len_utf8());
                break;
            }
            inner_prev = Some(r_ch);
        }

        if let Some(end_byte) = found_end {
            stripped_any = true;
            if !out.ends_with(' ') {
                out.push(' ');
            }
            while let Some(&(next_idx, _)) = chars.peek() {
                if next_idx < end_byte {
                    let _ = chars.next();
                } else {
                    break;
                }
            }
            prev_ch = Some(' ');
        } else {
            out.push(ch);
            prev_ch = Some(ch);
        }
    }

    if stripped_any {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

pub(super) fn has_third_person_for_target(query: &str) -> bool {
    let bytes = query.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let boundary_ok = i == 0 || bytes.get(i - 1).is_some_and(|b| !b.is_ascii_alphanumeric());
        let is_for = bytes
            .get(i..i + 3)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"for"))
            && bytes.get(i + 3).is_some_and(u8::is_ascii_whitespace);
        if boundary_ok && is_for {
            let mut ws = i + 4;
            while bytes.get(ws).is_some_and(u8::is_ascii_whitespace) {
                ws += 1;
            }
            let mut we = ws;
            while bytes.get(we).is_some_and(u8::is_ascii_alphanumeric) {
                we += 1;
            }
            if let Some(word) = query.get(ws..we)
                && !word.is_empty()
            {
                let third_pron = word.eq_ignore_ascii_case("him")
                    || word.eq_ignore_ascii_case("her")
                    || word.eq_ignore_ascii_case("them");
                if third_pron {
                    return true;
                }
                let starts_upper = word.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
                let generic_non_person = word.eq_ignore_ascii_case("i")
                    || word.eq_ignore_ascii_case("the")
                    || word.eq_ignore_ascii_case("a")
                    || word.eq_ignore_ascii_case("an")
                    || word.eq_ignore_ascii_case("my")
                    || word.eq_ignore_ascii_case("me")
                    || word.eq_ignore_ascii_case("our")
                    || word.eq_ignore_ascii_case("us")
                    || word.eq_ignore_ascii_case("your");
                if starts_upper && !generic_non_person {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

pub(super) fn has_first_person_user_voice(text: &str) -> bool {
    if !text.is_ascii() && text.contains('我') {
        return true;
    }
    let bytes = text.as_bytes();
    const FP_EN: &[&[u8]] = &[
        b"i", b"my", b"me", b"mine", b"myself", b"i'm", b"i've", b"i'd", b"i'll",
    ];
    FP_EN
        .iter()
        .any(|pat| contains_phrase_bounded_icase(bytes, pat))
}

pub(super) fn has_third_person_reference(text: &str) -> bool {
    let bytes = text.as_bytes();
    if contains_phrase_bounded_icase(bytes, b"does")
        || contains_phrase_bounded_icase(bytes, b"his")
        || contains_phrase_bounded_icase(bytes, b"her")
        || contains_phrase_bounded_icase(bytes, b"their")
        || has_third_person_for_target(text)
    {
        return true;
    }
    if !text.is_ascii() {
        const THIRD_ZH: &[&str] = &[
            "他喜欢",
            "她喜欢",
            "他偏好",
            "她偏好",
            "他的",
            "她的",
            "给他",
            "给她",
            "帮他",
            "帮她",
            "他为什么",
            "她为什么",
            "他以前",
            "她以前",
            "他不再",
            "她不再",
        ];
        if contains_any(text, THIRD_ZH) {
            return true;
        }
    }
    false
}
