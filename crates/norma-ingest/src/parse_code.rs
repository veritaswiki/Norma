use super::parse_text::{DocBuildInput, RawSection, build_document_from_sections};
use super::types::{DocFormat, DocNodeKind, DocParseError, DocSpan, DocTreeDocument};

pub(super) fn build_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

pub(super) fn byte_to_line(line_starts: &[usize], byte_pos: usize) -> u32 {
    match line_starts.binary_search(&byte_pos) {
        Ok(idx) => (idx + 1) as u32,
        Err(idx) => idx.max(1) as u32,
    }
}

fn strip_rust_comments_strings(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut is_code = vec![true; n];
    let mut i = 0usize;
    while i < n {
        let b = bytes.get(i).copied().unwrap_or(0);
        let b1 = bytes.get(i + 1).copied().unwrap_or(0);
        if b == b'/' && b1 == b'/' {
            while i < n && bytes.get(i) != Some(&b'\n') {
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                i += 1;
            }
            continue;
        }
        if b == b'/' && b1 == b'*' {
            let mut depth = 1usize;
            for j in i..=(i + 1).min(n - 1) {
                if let Some(slot) = is_code.get_mut(j) {
                    *slot = false;
                }
            }
            i += 2;
            while i < n && depth > 0 {
                let c = bytes.get(i).copied().unwrap_or(0);
                let c1 = bytes.get(i + 1).copied().unwrap_or(0);
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                if c == b'/' && c1 == b'*' {
                    depth += 1;
                    if let Some(slot) = is_code.get_mut(i + 1) {
                        *slot = false;
                    }
                    i += 2;
                } else if c == b'*' && c1 == b'/' {
                    depth -= 1;
                    if let Some(slot) = is_code.get_mut(i + 1) {
                        *slot = false;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if (b == b'r' || b == b'b') && (b1 == b'"' || b1 == b'#') {
            let mut j = i + 1;
            if b == b'b' && bytes.get(j) == Some(&b'r') {
                j += 1;
            }
            let mut hashes = 0usize;
            while bytes.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                for k in i..=j {
                    if let Some(slot) = is_code.get_mut(k) {
                        *slot = false;
                    }
                }
                i = j + 1;
                while i < n {
                    if let Some(slot) = is_code.get_mut(i) {
                        *slot = false;
                    }
                    if bytes.get(i) == Some(&b'"') {
                        let mut h = 0usize;
                        while h < hashes && bytes.get(i + 1 + h) == Some(&b'#') {
                            h += 1;
                        }
                        if h == hashes {
                            for k in 1..=hashes {
                                if let Some(slot) = is_code.get_mut(i + k) {
                                    *slot = false;
                                }
                            }
                            i += 1 + hashes;
                            break;
                        }
                    }
                    i += 1;
                }
                continue;
            }
        }
        if b == b'"' {
            if let Some(slot) = is_code.get_mut(i) {
                *slot = false;
            }
            i += 1;
            while i < n {
                let c = bytes.get(i).copied().unwrap_or(0);
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                if c == b'\\' {
                    if let Some(slot) = is_code.get_mut(i + 1) {
                        *slot = false;
                    }
                    i += 2;
                    continue;
                }
                i += 1;
                if c == b'"' {
                    break;
                }
            }
            continue;
        }
        if b == b'\'' {
            let is_char_lit = if b1 == b'\\' {
                true
            } else {
                bytes.get(i + 2) == Some(&b'\'')
            };
            if is_char_lit {
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                i += 1;
                while i < n {
                    let c = bytes.get(i).copied().unwrap_or(0);
                    if let Some(slot) = is_code.get_mut(i) {
                        *slot = false;
                    }
                    if c == b'\\' {
                        if let Some(slot) = is_code.get_mut(i + 1) {
                            *slot = false;
                        }
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if c == b'\'' {
                        break;
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    is_code
}

fn strip_ts_comments_strings(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut is_code = vec![true; n];
    let mut i = 0usize;
    while i < n {
        let b = bytes.get(i).copied().unwrap_or(0);
        let b1 = bytes.get(i + 1).copied().unwrap_or(0);
        if b == b'/' && b1 == b'/' {
            while i < n && bytes.get(i) != Some(&b'\n') {
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                i += 1;
            }
            continue;
        }
        if b == b'/' && b1 == b'*' {
            for j in i..=(i + 1).min(n - 1) {
                if let Some(slot) = is_code.get_mut(j) {
                    *slot = false;
                }
            }
            i += 2;
            while i < n {
                let c = bytes.get(i).copied().unwrap_or(0);
                let c1 = bytes.get(i + 1).copied().unwrap_or(0);
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                if c == b'*' && c1 == b'/' {
                    if let Some(slot) = is_code.get_mut(i + 1) {
                        *slot = false;
                    }
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            let quote = b;
            if let Some(slot) = is_code.get_mut(i) {
                *slot = false;
            }
            i += 1;
            while i < n {
                let c = bytes.get(i).copied().unwrap_or(0);
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                if c == b'\\' {
                    if let Some(slot) = is_code.get_mut(i + 1) {
                        *slot = false;
                    }
                    i += 2;
                    continue;
                }
                i += 1;
                if c == quote {
                    break;
                }
            }
            continue;
        }
        i += 1;
    }
    is_code
}

fn find_matching_brace(text: &str, is_code: &[bool], open_brace_idx: usize) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open_brace_idx;
    while i < bytes.len() {
        if is_code.get(i).copied().unwrap_or(false) {
            match bytes.get(i).copied() {
                Some(b'{') => depth += 1,
                Some(b'}') => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    bytes.len()
}

fn extract_rust_symbol_heading(trimmed: &str) -> Option<(String, bool)> {
    let mut rest = trimmed;
    for kw in [
        "pub(crate)",
        "pub(super)",
        "pub(in",
        "pub",
        "async",
        "unsafe",
        "const",
        "extern",
    ] {
        if let Some(after) = rest.strip_prefix(kw) {
            if kw == "pub(in" {
                if let Some(close) = after.find(')') {
                    rest = after.get(close + 1..).unwrap_or("").trim_start();
                }
            } else if kw == "extern" {
                let trimmed_after = after.trim_start();
                if let Some(q) = trimmed_after.strip_prefix('"')
                    && let Some(end_q) = q.find('"')
                {
                    rest = q.get(end_q + 1..).unwrap_or("").trim_start();
                } else {
                    rest = trimmed_after;
                }
            } else if after.is_empty() || after.starts_with(char::is_whitespace) {
                rest = after.trim_start();
            }
        }
    }
    for (kw, is_container) in [
        ("mod ", true),
        ("struct ", false),
        ("enum ", false),
        ("trait ", true),
        ("impl ", true),
        ("impl<", true),
        ("fn ", false),
    ] {
        if rest.starts_with(kw) {
            let head = trimmed
                .split('{')
                .next()
                .unwrap_or(trimmed)
                .trim_end_matches(';')
                .trim();
            return Some((head.to_owned(), is_container));
        }
    }
    None
}

fn find_block_open_brace(text: &str, is_code: &[bool], start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if is_code.get(i).copied().unwrap_or(false) {
            match bytes.get(i).copied() {
                Some(b'{') => return Some(i),
                Some(b';') => return None,
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn compute_brace_depths_per_line(text: &str, is_code: &[bool]) -> Vec<(usize, usize, u32, usize)> {
    let mut lines = Vec::new();
    let mut depth = 0usize;
    let mut offset = 0usize;
    for (line_no, raw_line) in (1u32..).zip(text.split('\n')) {
        let len_with_nl = raw_line.len() + usize::from(offset + raw_line.len() < text.len());
        let line_depth = depth;
        for j in offset..(offset + raw_line.len()) {
            if is_code.get(j).copied().unwrap_or(false) {
                match text.as_bytes().get(j).copied() {
                    Some(b'{') => depth += 1,
                    Some(b'}') => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        lines.push((offset, offset + raw_line.len(), line_no, line_depth));
        offset += len_with_nl;
    }
    lines
}

fn parse_brace_language(
    doc_id: Option<&str>,
    title: &str,
    format: DocFormat,
    raw_bytes: &[u8],
    text: &str,
    is_code: &[bool],
    extract_fn: fn(&str) -> Option<(String, bool)>,
) -> Result<DocTreeDocument, DocParseError> {
    let line_starts = build_line_starts(text);
    let line_info = compute_brace_depths_per_line(text, is_code);
    let mut candidates: Vec<(usize, usize, u8, String, bool)> = Vec::new();

    for &(bs, be, _lno, depth) in &line_info {
        let line = text.get(bs..be).unwrap_or("");
        let first_code_idx = (bs..be).find(|&idx| is_code.get(idx).copied().unwrap_or(false));
        if first_code_idx.is_none() {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }
        if let Some((heading, is_container)) = extract_fn(trimmed) {
            let end_byte = if let Some(brace_idx) = find_block_open_brace(text, is_code, bs) {
                find_matching_brace(text, is_code, brace_idx)
            } else {
                be
            };
            let lvl = (depth as u8).saturating_add(1).clamp(1, 6);
            candidates.push((bs, end_byte.max(be), lvl, heading, is_container));
        }
    }

    let mut sections: Vec<RawSection> = Vec::with_capacity(candidates.len());
    for (idx, (bs, be, lvl, heading, is_container)) in candidates.iter().enumerate() {
        let next_nested_start = candidates
            .get(idx + 1)
            .filter(|next| next.0 < *be && next.2 > *lvl)
            .map(|next| next.0);
        let body_end = next_nested_start.unwrap_or(*be);
        let body = text.get(*bs..body_end).unwrap_or("").trim().to_owned();
        sections.push(RawSection {
            level: *lvl,
            kind: if *is_container && *lvl == 1 {
                DocNodeKind::Section
            } else {
                DocNodeKind::Symbol
            },
            heading: heading.clone(),
            body,
            table_source: None,
            span: DocSpan {
                byte_start: *bs as u32,
                byte_end: *be as u32,
                line_start: byte_to_line(&line_starts, *bs),
                line_end: byte_to_line(&line_starts, (*be).saturating_sub(1).max(*bs)),
                page_start: 0,
                page_end: 0,
            },
        });
    }

    if sections.is_empty() && !text.trim().is_empty() {
        sections.push(RawSection {
            level: 1,
            kind: DocNodeKind::CodeBlock,
            heading: String::from("Source"),
            body: text.trim().to_owned(),
            table_source: None,
            span: DocSpan {
                byte_start: 0,
                byte_end: raw_bytes.len() as u32,
                line_start: 1,
                line_end: line_starts.len().max(1) as u32,
                page_start: 0,
                page_end: 0,
            },
        });
    }

    let full_span = DocSpan {
        byte_start: 0,
        byte_end: raw_bytes.len() as u32,
        line_start: 1,
        line_end: line_starts.len().max(1) as u32,
        page_start: 0,
        page_end: 0,
    };
    build_document_from_sections(DocBuildInput {
        doc_id,
        title,
        format,
        raw_bytes,
        resolved_title: String::new(),
        sections,
        full_span,
        page_count: 0,
        scan_requires_external_ocr: false,
        scanned_pages: Vec::new(),
        warnings: Vec::new(),
    })
}

fn extract_ts_symbol_heading(trimmed: &str) -> Option<(String, bool)> {
    let mut rest = trimmed;
    for kw in ["export ", "default ", "declare ", "abstract ", "async "] {
        if let Some(after) = rest.strip_prefix(kw) {
            rest = after.trim_start();
        }
    }
    for (kw, is_container) in [
        ("class ", true),
        ("interface ", true),
        ("namespace ", true),
        ("enum ", false),
        ("type ", false),
        ("function ", false),
    ] {
        if rest.starts_with(kw) {
            let head = trimmed
                .split('{')
                .next()
                .unwrap_or(trimmed)
                .trim_end_matches(';')
                .trim();
            return Some((head.to_owned(), is_container));
        }
    }
    None
}

pub fn parse_rust(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let is_code = strip_rust_comments_strings(text);
    parse_brace_language(
        doc_id,
        title,
        DocFormat::CodeRust,
        raw_bytes,
        text,
        &is_code,
        extract_rust_symbol_heading,
    )
}

pub fn parse_typescript(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let is_code = strip_ts_comments_strings(text);
    parse_brace_language(
        doc_id,
        title,
        DocFormat::CodeTypeScript,
        raw_bytes,
        text,
        &is_code,
        extract_ts_symbol_heading,
    )
}
