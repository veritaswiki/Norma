use super::parse_code::{build_line_starts, byte_to_line};
use super::parse_text::{DocBuildInput, RawSection, build_document_from_sections};
use super::types::{DocFormat, DocNodeKind, DocParseError, DocSpan, DocTreeDocument};

fn extract_python_symbol_heading(trimmed: &str) -> Option<(String, bool)> {
    let (is_container, valid) = if trimmed.starts_with("class ") {
        (true, true)
    } else if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
        (false, true)
    } else {
        (false, false)
    };
    if !valid {
        return None;
    }
    let head = trimmed.trim_end_matches(':').trim();
    Some((head.to_owned(), is_container))
}

fn strip_python_comments_strings(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut is_code = vec![true; n];
    let mut i = 0usize;
    while i < n {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'#' {
            while i < n && bytes.get(i) != Some(&b'\n') {
                if let Some(slot) = is_code.get_mut(i) {
                    *slot = false;
                }
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let is_triple = bytes.get(i + 1) == Some(&b) && bytes.get(i + 2) == Some(&b);
            if is_triple {
                for j in i..=(i + 2).min(n - 1) {
                    if let Some(slot) = is_code.get_mut(j) {
                        *slot = false;
                    }
                }
                i += 3;
                while i < n {
                    if let Some(slot) = is_code.get_mut(i) {
                        *slot = false;
                    }
                    if bytes.get(i) == Some(&b'\\') {
                        if let Some(slot) = is_code.get_mut(i + 1) {
                            *slot = false;
                        }
                        i += 2;
                        continue;
                    }
                    if bytes.get(i) == Some(&b)
                        && bytes.get(i + 1) == Some(&b)
                        && bytes.get(i + 2) == Some(&b)
                    {
                        for j in (i + 1)..=(i + 2).min(n - 1) {
                            if let Some(slot) = is_code.get_mut(j) {
                                *slot = false;
                            }
                        }
                        i += 3;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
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
                if c == b || c == b'\n' {
                    break;
                }
            }
            continue;
        }
        i += 1;
    }
    is_code
}

pub fn parse_python(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let is_code = strip_python_comments_strings(text);
    let line_starts = build_line_starts(text);
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for (line_no, raw_line) in (1u32..).zip(text.split('\n')) {
        let len_with_nl = raw_line.len() + usize::from(offset + raw_line.len() < text.len());
        let indent = raw_line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        lines.push((offset, offset + raw_line.len(), line_no, indent, raw_line));
        offset += len_with_nl;
    }

    let mut markers: Vec<(usize, usize, usize, u8, String, bool)> = Vec::new();
    for (idx, &(bs, be, _lno, indent, line)) in lines.iter().enumerate() {
        if !is_code.get(bs).copied().unwrap_or(false) && !line.trim_start().is_empty() {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((heading, is_container)) = extract_python_symbol_heading(trimmed) {
            let mut end_byte = text.len();
            for &(nbs, _nbe, _nlno, nindent, nline) in lines.iter().skip(idx + 1) {
                let ntrim = nline.trim();
                if ntrim.is_empty() || ntrim.starts_with('#') {
                    continue;
                }
                if !is_code.get(nbs).copied().unwrap_or(false) {
                    continue;
                }
                if nindent <= indent {
                    end_byte = nbs;
                    break;
                }
            }
            let lvl = if indent == 0 { 1 } else { 2 };
            markers.push((bs, end_byte.max(be), indent, lvl, heading, is_container));
        }
    }

    let mut sections: Vec<RawSection> = Vec::with_capacity(markers.len());
    for (idx, (bs, be, _indent, lvl, heading, is_container)) in markers.iter().enumerate() {
        let next_nested = markers
            .get(idx + 1)
            .filter(|next| next.0 < *be && next.3 > *lvl)
            .map(|next| next.0);
        let body_end = next_nested.unwrap_or(*be);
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
        format: DocFormat::CodePython,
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
