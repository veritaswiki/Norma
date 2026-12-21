use norma_core::fxhash::FxHashSet;

use super::types::DocFormat;

const MAX_TABLE_HEADERS: usize = 32;
const MAX_NUMERIC_ANCHORS: usize = 48;
const MAX_ENTITY_SIGNATURES: usize = 48;
const MAX_SYNOPSIS_CHARS: usize = 240;

fn push_unique_capped(
    out: &mut Vec<String>,
    seen: &mut FxHashSet<String>,
    item: String,
    cap: usize,
) {
    if out.len() >= cap || item.is_empty() {
        return;
    }
    if seen.insert(item.clone()) {
        out.push(item);
    }
}

pub fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(rest.get(..amp_idx).unwrap_or(""));
        let after_amp = rest.get(amp_idx + 1..).unwrap_or("");
        if let Some(semi_idx) = after_amp.find(';')
            && semi_idx <= 12
        {
            let entity = after_amp.get(..semi_idx).unwrap_or("");
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(entity.get(2..).unwrap_or(""), 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity
                    .get(1..)
                    .unwrap_or("")
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = after_amp.get(semi_idx + 1..).unwrap_or("");
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn is_md_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let mut dash_runs = 0usize;
    let mut cur_dashes = 0usize;
    for ch in trimmed.chars() {
        match ch {
            '-' => cur_dashes += 1,
            '|' | ':' | ' ' | '\t' => {
                if cur_dashes > 0 {
                    dash_runs += 1;
                    cur_dashes = 0;
                }
            }
            _ => return false,
        }
    }
    if cur_dashes > 0 {
        dash_runs += 1;
    }
    dash_runs >= 1
}

fn parse_md_pipe_cells(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(stripped) = s.strip_prefix('|') {
        s = stripped;
    }
    if let Some(stripped) = s.strip_suffix('|') {
        s = stripped;
    }
    s.split('|')
        .map(|c| collapse_ws(c.trim()))
        .filter(|c| !c.is_empty())
        .collect()
}

pub fn collapse_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(256));
    let mut prev_ws = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
            out.push(' ');
        } else if !in_tag {
            out.push(ch);
        }
    }
    collapse_ws(&decode_xml_entities(&out))
}

fn extract_html_th_headers(body: &str, out: &mut Vec<String>, seen: &mut FxHashSet<String>) {
    let lower = body.to_ascii_lowercase();
    let mut pos = 0usize;
    while out.len() < MAX_TABLE_HEADERS {
        let Some(rel_start) = lower.get(pos..).and_then(|s| s.find("<th")) else {
            break;
        };
        let tag_start = pos + rel_start;
        let after_th = tag_start + 3;
        let next_ch = lower.as_bytes().get(after_th).copied().unwrap_or(0);
        if next_ch != b'>' && !next_ch.is_ascii_whitespace() {
            pos = after_th;
            continue;
        }
        let Some(rel_gt) = lower.get(after_th..).and_then(|s| s.find('>')) else {
            break;
        };
        let content_start = after_th + rel_gt + 1;
        let Some(rel_end) = lower.get(content_start..).and_then(|s| s.find("</th>")) else {
            break;
        };
        let content_end = content_start + rel_end;
        if let Some(raw_cell) = body.get(content_start..content_end) {
            let clean = strip_html_tags(raw_cell);
            push_unique_capped(out, seen, clean, MAX_TABLE_HEADERS);
        }
        pos = content_end + 5;
    }
}

fn strip_latex_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'\\' {
            i += 1;
            while i < bytes.len() && bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
                i += 1;
            }
            continue;
        }
        if b == b'{' || b == b'}' {
            i += 1;
            continue;
        }
        if let Some(ch) = raw.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    collapse_ws(&out)
}

fn extract_latex_tabular_headers(body: &str, out: &mut Vec<String>, seen: &mut FxHashSet<String>) {
    let mut pos = 0usize;
    while out.len() < MAX_TABLE_HEADERS {
        let Some(rel) = body.get(pos..).and_then(|s| s.find("\\begin{tabular}")) else {
            break;
        };
        let start = pos + rel + "\\begin{tabular}".len();
        let mut cursor = start;
        while body
            .get(cursor..)
            .and_then(|s| s.chars().next())
            .is_some_and(char::is_whitespace)
        {
            cursor += 1;
        }
        if body.as_bytes().get(cursor) == Some(&b'{') {
            let mut depth = 0usize;
            while cursor < body.len() {
                match body.as_bytes().get(cursor).copied() {
                    Some(b'{') => depth += 1,
                    Some(b'}') => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            cursor += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                cursor += 1;
            }
        }
        let Some(rel_end) = body.get(cursor..).and_then(|s| s.find("\\end{tabular}")) else {
            break;
        };
        let block = body.get(cursor..cursor + rel_end).unwrap_or("");
        for row in block.split("\\\\") {
            let cleaned_row = row
                .replace("\\hline", " ")
                .replace("\\toprule", " ")
                .replace("\\midrule", " ")
                .replace("\\bottomrule", " ");
            let trimmed = cleaned_row.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains('&') {
                for cell in trimmed.split('&') {
                    let clean = strip_latex_cell(cell);
                    push_unique_capped(out, seen, clean, MAX_TABLE_HEADERS);
                }
                break;
            }
        }
        pos = cursor + rel_end + "\\end{tabular}".len();
    }
}

pub fn extract_table_headers(body: &str, format: DocFormat) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    let lines: Vec<&str> = body.lines().collect();
    for idx in 0..lines.len().saturating_sub(1) {
        if out.len() >= MAX_TABLE_HEADERS {
            break;
        }
        let header_line = lines.get(idx).copied().unwrap_or("");
        let sep_line = lines.get(idx + 1).copied().unwrap_or("");
        if header_line.contains('|') && is_md_table_separator(sep_line) {
            for cell in parse_md_pipe_cells(header_line) {
                push_unique_capped(&mut out, &mut seen, cell, MAX_TABLE_HEADERS);
            }
        }
    }
    if matches!(format, DocFormat::Html) || body.contains("<th") || body.contains("<TH") {
        extract_html_th_headers(body, &mut out, &mut seen);
    }
    if matches!(format, DocFormat::Latex) || body.contains("\\begin{tabular}") {
        extract_latex_tabular_headers(body, &mut out, &mut seen);
    }
    out
}

fn trim_numeric_token(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '"' | '\'' | '`'
        )
    })
    .trim_end_matches('.')
}

fn is_numeric_anchor(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 40 {
        return false;
    }
    let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
    if !has_digit {
        return false;
    }
    let first = tok.chars().next().unwrap_or('\0');
    if matches!(first, '$' | '€' | '£' | '¥') {
        return tok.chars().skip(1).any(|c| c.is_ascii_digit());
    }
    if matches!(first, 'v' | 'V') {
        let rest = tok.get(1..).unwrap_or("");
        return rest.starts_with(|c: char| c.is_ascii_digit()) && rest.contains('.');
    }
    if first.is_ascii_digit() || first == '-' || first == '+' {
        return tok.chars().skip(1).any(|c| c.is_ascii_digit())
            || tok.ends_with('%')
            || tok.contains('.')
            || tok.contains('-')
            || tok.contains('/')
            || tok.len() >= 2;
    }
    false
}

pub fn extract_numeric_anchors(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    for raw_tok in text.split_whitespace() {
        if out.len() >= MAX_NUMERIC_ANCHORS {
            break;
        }
        let trimmed = trim_numeric_token(raw_tok);
        if is_numeric_anchor(trimmed) {
            push_unique_capped(&mut out, &mut seen, trimmed.to_owned(), MAX_NUMERIC_ANCHORS);
        }
    }
    out
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn trim_ident_punct(tok: &str) -> &str {
    tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
}

fn classify_entity_token(tok: &str) -> bool {
    if tok.len() < 2 || tok.len() > 80 {
        return false;
    }
    if tok.contains("::") {
        let valid = tok.split("::").all(|seg| {
            !seg.is_empty()
                && seg.chars().all(is_ident_char)
                && seg.bytes().any(|b| b.is_ascii_alphabetic())
        });
        if valid {
            return true;
        }
    }
    if !tok.chars().all(is_ident_char) {
        return false;
    }
    let upper_cnt = tok.bytes().filter(u8::is_ascii_uppercase).count();
    let lower_cnt = tok.bytes().filter(u8::is_ascii_lowercase).count();
    if upper_cnt >= 2 && lower_cnt == 0 && !tok.starts_with('_') && !tok.ends_with('_') {
        return true;
    }
    if tok.contains('_')
        && tok.len() >= 3
        && !tok.starts_with('_')
        && !tok.ends_with('_')
        && (upper_cnt + lower_cnt) > 0
    {
        return true;
    }
    let has_internal_upper = tok.bytes().skip(1).any(|b| b.is_ascii_uppercase());
    has_internal_upper && lower_cnt > 0
}

fn is_title_word(tok: &str) -> bool {
    if tok.len() < 2 || tok.len() > 32 {
        return false;
    }
    let mut chars = tok.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    let rest_has_lower = chars.clone().any(|c| c.is_ascii_lowercase());
    rest_has_lower && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '\'')
}

pub fn extract_entity_signatures(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    let mut title_run: Vec<String> = Vec::new();

    for raw_tok in text.split_whitespace() {
        if out.len() >= MAX_ENTITY_SIGNATURES {
            break;
        }
        let cleaned = trim_ident_punct(raw_tok);
        if classify_entity_token(cleaned) {
            push_unique_capped(
                &mut out,
                &mut seen,
                cleaned.to_owned(),
                MAX_ENTITY_SIGNATURES,
            );
        }
        let ends_sentence = raw_tok.ends_with(['.', '!', '?', ',', ';', ':']);
        if !cleaned.is_empty() && is_title_word(cleaned) {
            title_run.push(cleaned.to_owned());
            if ends_sentence || title_run.len() >= 5 {
                if title_run.len() >= 2 {
                    push_unique_capped(
                        &mut out,
                        &mut seen,
                        title_run.join(" "),
                        MAX_ENTITY_SIGNATURES,
                    );
                }
                title_run.clear();
            }
        } else {
            if title_run.len() >= 2 {
                push_unique_capped(
                    &mut out,
                    &mut seen,
                    title_run.join(" "),
                    MAX_ENTITY_SIGNATURES,
                );
            }
            title_run.clear();
        }
    }
    if title_run.len() >= 2 {
        push_unique_capped(
            &mut out,
            &mut seen,
            title_run.join(" "),
            MAX_ENTITY_SIGNATURES,
        );
    }
    out
}

pub fn truncate_chars_boundary(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s.get(..idx).unwrap_or(s),
        None => s,
    }
}

pub fn build_node_synopsis(heading: &str, body: &str, table_headers: &[String]) -> String {
    let collapsed = collapse_ws(body);
    let mut parts = Vec::new();
    if !heading.trim().is_empty() && collapsed.is_empty() {
        parts.push(heading.trim().to_owned());
    } else if !collapsed.is_empty() {
        parts.push(collapsed);
    }
    if !table_headers.is_empty() {
        let cols: Vec<&str> = table_headers.iter().take(6).map(String::as_str).collect();
        parts.push(format!("[cols: {}]", cols.join(", ")));
    }
    let joined = parts.join(" ");
    let truncated = truncate_chars_boundary(&joined, MAX_SYNOPSIS_CHARS);
    truncated.trim().to_owned()
}

pub fn split_oversized_leaf(
    text: &str,
    base_byte: usize,
    base_line: u32,
    max_chars: usize,
) -> Vec<(u32, u32, u32, u32, String)> {
    let mut chunks = Vec::new();
    if text.is_empty() {
        return chunks;
    }
    let mut cur_start = 0usize;
    let mut cur_line = base_line;
    let mut line_starts = Vec::new();
    line_starts.push(0usize);
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }

    while cur_start < text.len() {
        let rest = text.get(cur_start..).unwrap_or("");
        if rest.chars().count() <= max_chars {
            let chunk = rest.trim_matches('\r');
            if !chunk.is_empty() {
                let nl_count = rest.bytes().filter(|&b| b == b'\n').count() as u32;
                let end_line = cur_line + nl_count;
                chunks.push((
                    (base_byte + cur_start) as u32,
                    (base_byte + text.len()) as u32,
                    cur_line,
                    end_line,
                    chunk.to_owned(),
                ));
            }
            break;
        }
        let hard_end_rel = rest
            .char_indices()
            .nth(max_chars)
            .map_or(rest.len(), |(idx, _)| idx);
        let window = rest.get(..hard_end_rel).unwrap_or(rest);
        let split_rel = window
            .rfind("\n\n")
            .filter(|&p| p >= hard_end_rel / 3)
            .map(|p| p + 2)
            .or_else(|| {
                window
                    .rfind('\n')
                    .filter(|&p| p >= hard_end_rel / 3)
                    .map(|p| p + 1)
            })
            .or_else(|| {
                window
                    .rfind(' ')
                    .filter(|&p| p >= hard_end_rel / 2)
                    .map(|p| p + 1)
            })
            .unwrap_or(hard_end_rel)
            .max(1);
        let piece = rest.get(..split_rel).unwrap_or(rest);
        let nl_count = piece.bytes().filter(|&b| b == b'\n').count() as u32;
        let end_line =
            cur_line + nl_count.saturating_sub(if piece.ends_with('\n') { 1 } else { 0 });
        let trimmed = piece.trim();
        if !trimmed.is_empty() {
            chunks.push((
                (base_byte + cur_start) as u32,
                (base_byte + cur_start + split_rel) as u32,
                cur_line,
                end_line.max(cur_line),
                trimmed.to_owned(),
            ));
        }
        cur_start += split_rel;
        cur_line += nl_count;
    }
    chunks
}
