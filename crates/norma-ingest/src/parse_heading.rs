use super::types::DocNodeKind;

const MAX_HEADING_CHARS: usize = 96;

fn is_cjk_numeral(ch: char) -> bool {
    matches!(
        ch,
        '零' | '〇'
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
    )
}

fn looks_like_heading_line(trimmed: &str) -> bool {
    let char_len = trimmed.chars().count();
    if !(2..=MAX_HEADING_CHARS).contains(&char_len) {
        return false;
    }
    if trimmed.starts_with(['|', '>', '-', '*', '+', '`', '{', '}', '[', ']']) {
        return false;
    }
    if trimmed.ends_with(['。', '；', ';', ',', '，', '！', '!', '？', '?']) {
        return false;
    }
    if trimmed.contains(" = ") || trimmed.contains(" := ") || trimmed.contains("->") {
        return false;
    }
    true
}

fn has_meaningful_title_tail(rest: &str) -> bool {
    let t = rest.trim_start_matches([' ', '\t', ':', '：', '-', '—', '–', '.', '、']);
    t.chars().filter(|c| !c.is_whitespace()).count() >= 2
}

fn parse_cjk_chapter_or_section(trimmed: &str) -> Option<(u8, DocNodeKind)> {
    let rest = trimmed.strip_prefix('第')?;
    let mut idx = 0usize;
    let mut has_num = false;
    for (byte_pos, ch) in rest.char_indices() {
        if ch.is_ascii_digit() || is_cjk_numeral(ch) || ch == ' ' {
            if ch != ' ' {
                has_num = true;
            }
            idx = byte_pos + ch.len_utf8();
        } else {
            break;
        }
    }
    if !has_num {
        return None;
    }
    let after_num = rest.get(idx..)?;
    if let Some(tail) = after_num
        .strip_prefix('章')
        .or_else(|| after_num.strip_prefix('篇'))
        .or_else(|| after_num.strip_prefix("部分"))
        && (tail.trim().is_empty() || has_meaningful_title_tail(tail))
    {
        return Some((1, DocNodeKind::Section));
    }
    if let Some(tail) = after_num
        .strip_prefix('节')
        .or_else(|| after_num.strip_prefix('条'))
        && (tail.trim().is_empty() || has_meaningful_title_tail(tail))
    {
        return Some((2, DocNodeKind::SubSection));
    }
    None
}

fn parse_cjk_enum_heading(trimmed: &str) -> Option<(u8, DocNodeKind)> {
    let mut idx = 0usize;
    let mut num_chars = 0usize;
    for (byte_pos, ch) in trimmed.char_indices() {
        if is_cjk_numeral(ch) && num_chars < 4 {
            num_chars += 1;
            idx = byte_pos + ch.len_utf8();
        } else {
            break;
        }
    }
    if num_chars > 0
        && let Some(tail) = trimmed.get(idx..).and_then(|s| s.strip_prefix('、'))
        && has_meaningful_title_tail(tail)
    {
        return Some((1, DocNodeKind::Section));
    }

    let inner_and_tail = trimmed
        .strip_prefix('（')
        .and_then(|s| s.split_once('）'))
        .or_else(|| trimmed.strip_prefix('(').and_then(|s| s.split_once(')')));
    if let Some((inner, tail)) = inner_and_tail
        && !inner.is_empty()
        && inner.chars().count() <= 4
        && (inner.chars().all(is_cjk_numeral) || inner.bytes().all(|b| b.is_ascii_digit()))
        && has_meaningful_title_tail(tail)
    {
        return Some((2, DocNodeKind::SubSection));
    }
    None
}

fn parse_english_keyword_heading(trimmed: &str) -> Option<(u8, DocNodeKind)> {
    let lower = trimmed.to_ascii_lowercase();
    for (prefix, lvl, kind) in [
        ("chapter ", 1u8, DocNodeKind::Section),
        ("part ", 1u8, DocNodeKind::Section),
        ("appendix ", 1u8, DocNodeKind::Section),
        ("section ", 2u8, DocNodeKind::SubSection),
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let first = rest.split_whitespace().next().unwrap_or("");
            let cleaned = first.trim_end_matches([':', '.', ')']);
            let valid_id = !cleaned.is_empty()
                && cleaned.len() <= 8
                && (cleaned.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    || cleaned
                        .bytes()
                        .all(|b| matches!(b, b'i' | b'v' | b'x' | b'a'..=b'z')));
            if valid_id {
                return Some((lvl, kind));
            }
        }
    }
    None
}

fn parse_decimal_heading(trimmed: &str, allow_single_level: bool) -> Option<(u8, DocNodeKind)> {
    let mut pos = 0usize;
    let bytes = trimmed.as_bytes();
    let mut segments = 0usize;
    let mut first_val = 0u32;
    while pos < bytes.len() && segments < 4 {
        let seg_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let seg_len = pos - seg_start;
        if seg_len == 0 || seg_len > 3 {
            return None;
        }
        if segments == 0 {
            first_val = trimmed.get(seg_start..pos)?.parse::<u32>().ok()?;
        }
        segments += 1;
        if pos < bytes.len() && bytes[pos] == b'.' {
            if pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit() {
                pos += 1;
                continue;
            }
            pos += 1;
            break;
        }
        break;
    }
    if segments == 0 || first_val == 0 || first_val > 99 {
        return None;
    }
    let rest = trimmed.get(pos..)?;
    if segments == 1 {
        if !allow_single_level {
            return None;
        }
        let ok_sep = rest.starts_with([' ', '\t'])
            || rest.starts_with('、')
            || (trimmed.as_bytes().get(pos.saturating_sub(1)) == Some(&b'.')
                && rest.starts_with([' ', '\t']));
        if !ok_sep {
            return None;
        }
        let after_sep = rest.trim_start_matches([' ', '\t', '、']);
        if !has_meaningful_title_tail(after_sep) {
            return None;
        }
        return Some((1, DocNodeKind::Section));
    }
    if !(rest.starts_with([' ', '\t']) || rest.starts_with('、') || rest.starts_with('：')) {
        return None;
    }
    if !has_meaningful_title_tail(rest) {
        return None;
    }
    let lvl = if segments == 2 { 2 } else { 3 };
    Some((lvl, DocNodeKind::SubSection))
}

pub(crate) fn detect_bilingual_heading(
    trimmed: &str,
    allow_single_decimal: bool,
) -> Option<(u8, DocNodeKind, String)> {
    if !looks_like_heading_line(trimmed) {
        return None;
    }
    if let Some((lvl, kind)) = parse_cjk_chapter_or_section(trimmed) {
        return Some((lvl, kind, trimmed.to_owned()));
    }
    if let Some((lvl, kind)) = parse_cjk_enum_heading(trimmed) {
        return Some((lvl, kind, trimmed.to_owned()));
    }
    if let Some((lvl, kind)) = parse_english_keyword_heading(trimmed) {
        return Some((lvl, kind, trimmed.to_owned()));
    }
    if trimmed.starts_with('【')
        && trimmed.ends_with('】')
        && trimmed.chars().count() <= 64
        && trimmed.matches('【').count() == 1
    {
        let inner = trimmed
            .trim_start_matches('【')
            .trim_end_matches('】')
            .trim();
        if inner.chars().count() >= 2 {
            return Some((1, DocNodeKind::Section, inner.to_owned()));
        }
    }
    if let Some((lvl, kind)) = parse_decimal_heading(trimmed, allow_single_decimal) {
        return Some((lvl, kind, trimmed.to_owned()));
    }
    None
}
