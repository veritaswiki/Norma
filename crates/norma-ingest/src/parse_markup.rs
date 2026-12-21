use super::extract::{collapse_ws, decode_xml_entities};
use super::parse_text::{
    DocBuildInput, RawSection, build_document_from_sections, build_line_starts, byte_to_line_at,
};
use super::types::{DocFormat, DocNodeKind, DocParseError, DocSpan, DocTreeDocument};

pub fn parse_html(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let lower = text.to_ascii_lowercase();
    let line_starts = build_line_starts(text);
    let mut resolved_title = String::new();
    let mut sections: Vec<RawSection> = Vec::new();
    let mut cur_heading = String::from("Document");
    let mut cur_level = 1u8;
    let mut cur_kind = DocNodeKind::Paragraph;
    let mut cur_byte_start = 0usize;
    let mut cur_text = String::new();
    let mut has_heading = false;
    let mut skip_until: Option<&'static str> = None;
    let mut capture_title = false;
    let mut title_buf = String::new();
    let mut capture_heading: Option<u8> = None;
    let mut heading_buf = String::new();
    let mut section_depth = 0u8;

    let mut pos = 0usize;
    while pos < text.len() {
        if let Some(end_tag) = skip_until {
            if let Some(rel) = lower.get(pos..).and_then(|s| s.find(end_tag)) {
                pos += rel + end_tag.len();
                skip_until = None;
            } else {
                break;
            }
            continue;
        }
        let rest = text.get(pos..).unwrap_or("");
        let Some(lt_rel) = rest.find('<') else {
            let decoded = decode_xml_entities(rest);
            if capture_title {
                title_buf.push_str(&decoded);
            } else if capture_heading.is_some() {
                heading_buf.push_str(&decoded);
            } else {
                cur_text.push_str(&decoded);
            }
            break;
        };
        if lt_rel > 0 {
            let chunk = rest.get(..lt_rel).unwrap_or("");
            let decoded = decode_xml_entities(chunk);
            if capture_title {
                title_buf.push_str(&decoded);
            } else if capture_heading.is_some() {
                heading_buf.push_str(&decoded);
            } else {
                cur_text.push_str(&decoded);
            }
            pos += lt_rel;
        }
        if lower.get(pos..).is_some_and(|s| s.starts_with("<!--")) {
            if let Some(end_rel) = lower.get(pos + 4..).and_then(|s| s.find("-->")) {
                pos += 4 + end_rel + 3;
            } else {
                break;
            }
            continue;
        }
        let Some(gt_rel) = text.get(pos..).and_then(|s| s.find('>')) else {
            break;
        };
        let tag_inner = lower.get(pos + 1..pos + gt_rel).unwrap_or("").trim();
        let tag_end_pos = pos + gt_rel + 1;
        let is_closing = tag_inner.starts_with('/');
        let name_part = tag_inner
            .trim_start_matches('/')
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");

        if !is_closing {
            match name_part {
                "script" => {
                    skip_until = Some("</script>");
                    pos = tag_end_pos;
                    continue;
                }
                "style" => {
                    skip_until = Some("</style>");
                    pos = tag_end_pos;
                    continue;
                }
                "noscript" => {
                    skip_until = Some("</noscript>");
                    pos = tag_end_pos;
                    continue;
                }
                "title" => {
                    capture_title = true;
                    title_buf.clear();
                }
                "section" | "article" => {
                    section_depth = section_depth.saturating_add(1).min(6);
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let h_lvl = name_part
                        .as_bytes()
                        .get(1)
                        .and_then(|b| b.checked_sub(b'0'))
                        .unwrap_or(1)
                        .clamp(1, 6);
                    let clean_body = collapse_ws(&cur_text);
                    if has_heading || !clean_body.is_empty() {
                        let raw_slice = text.get(cur_byte_start..pos).map(str::to_owned);
                        sections.push(RawSection {
                            level: cur_level,
                            kind: cur_kind,
                            heading: cur_heading.clone(),
                            body: clean_body,
                            table_source: raw_slice,
                            span: DocSpan {
                                byte_start: cur_byte_start as u32,
                                byte_end: pos as u32,
                                line_start: byte_to_line_at(&line_starts, cur_byte_start),
                                line_end: byte_to_line_at(&line_starts, pos),
                                page_start: 0,
                                page_end: 0,
                            },
                        });
                    }
                    cur_text.clear();
                    cur_byte_start = pos;
                    cur_level = h_lvl.max(section_depth.min(2));
                    cur_kind = if h_lvl <= 2 {
                        DocNodeKind::Section
                    } else {
                        DocNodeKind::SubSection
                    };
                    capture_heading = Some(h_lvl);
                    heading_buf.clear();
                    has_heading = true;
                }
                "p" | "div" | "li" | "tr" | "br" | "td" | "th" | "blockquote" | "pre"
                    if capture_heading.is_none()
                        && !cur_text.ends_with('\n')
                        && !cur_text.is_empty() =>
                {
                    cur_text.push('\n');
                }
                _ => {}
            }
        } else {
            match name_part {
                "title" => {
                    capture_title = false;
                    let t = collapse_ws(&title_buf);
                    if resolved_title.is_empty() && !t.is_empty() {
                        resolved_title = t;
                    }
                }
                "section" | "article" => {
                    section_depth = section_depth.saturating_sub(1);
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    if capture_heading.take().is_some() {
                        let h = collapse_ws(&heading_buf);
                        cur_heading = if h.is_empty() {
                            String::from("Section")
                        } else {
                            h
                        };
                        if resolved_title.is_empty() && name_part == "h1" {
                            resolved_title = cur_heading.clone();
                        }
                    }
                }
                "p" | "div" | "li" | "tr" | "pre" | "blockquote"
                    if !cur_text.ends_with('\n') && !cur_text.is_empty() =>
                {
                    cur_text.push('\n');
                }
                _ => {}
            }
        }
        pos = tag_end_pos;
    }

    let clean_tail = collapse_ws(&cur_text);
    if has_heading || !clean_tail.is_empty() {
        let raw_slice = text.get(cur_byte_start..text.len()).map(str::to_owned);
        sections.push(RawSection {
            level: cur_level,
            kind: cur_kind,
            heading: cur_heading,
            body: clean_tail,
            table_source: raw_slice,
            span: DocSpan {
                byte_start: cur_byte_start as u32,
                byte_end: text.len() as u32,
                line_start: byte_to_line_at(&line_starts, cur_byte_start),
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
        format: DocFormat::Html,
        raw_bytes,
        resolved_title,
        sections,
        full_span,
        page_count: 0,
        scan_requires_external_ocr: false,
        scanned_pages: Vec::new(),
        warnings: Vec::new(),
    })
}

fn strip_latex_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut cut = line.len();
        while i < bytes.len() {
            let b = bytes.get(i).copied().unwrap_or(0);
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'%' {
                cut = i;
                break;
            }
            i += 1;
        }
        out.push_str(line.get(..cut).unwrap_or(""));
        if cut < line.len() && line.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

fn extract_balanced_braces(src: &str, open_idx: usize) -> Option<(String, usize)> {
    if src.as_bytes().get(open_idx) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < src.len() {
        let b = src.as_bytes().get(i).copied().unwrap_or(0);
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'{' {
            depth += 1;
            if depth > 16 {
                return None;
            }
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                let inner = src.get(open_idx + 1..i).unwrap_or("");
                return Some((collapse_ws(inner), i + 1));
            }
        }
        i += 1;
    }
    None
}

pub fn parse_latex(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let cleaned = strip_latex_comments(text);
    let line_starts = build_line_starts(&cleaned);
    let commands: [(&str, u8, DocNodeKind); 6] = [
        ("\\part", 1, DocNodeKind::Section),
        ("\\chapter", 1, DocNodeKind::Section),
        ("\\section", 2, DocNodeKind::Section),
        ("\\subsection", 3, DocNodeKind::SubSection),
        ("\\subsubsection", 4, DocNodeKind::SubSection),
        ("\\paragraph", 5, DocNodeKind::Paragraph),
    ];

    let mut resolved_title = String::new();
    let mut markers: Vec<(usize, usize, u8, DocNodeKind, String)> = Vec::new();
    let mut pos = 0usize;
    while pos < cleaned.len() {
        let Some(rel_bs) = cleaned.get(pos..).and_then(|s| s.find('\\')) else {
            break;
        };
        let cmd_start = pos + rel_bs;
        let rest = cleaned.get(cmd_start..).unwrap_or("");
        if rest.starts_with("\\title") {
            let mut cursor = cmd_start + "\\title".len();
            if cleaned.as_bytes().get(cursor) == Some(&b'*') {
                cursor += 1;
            }
            while cleaned
                .as_bytes()
                .get(cursor)
                .is_some_and(u8::is_ascii_whitespace)
            {
                cursor += 1;
            }
            if let Some((t, next_pos)) = extract_balanced_braces(&cleaned, cursor) {
                if resolved_title.is_empty() {
                    resolved_title = t;
                }
                pos = next_pos;
                continue;
            }
        }
        let mut matched = false;
        for &(cmd, lvl, kind) in &commands {
            if let Some(after_cmd) = rest.strip_prefix(cmd) {
                let next_b = after_cmd.as_bytes().first().copied().unwrap_or(0);
                if next_b.is_ascii_alphabetic() {
                    continue;
                }
                let mut cursor = cmd_start + cmd.len();
                if cleaned.as_bytes().get(cursor) == Some(&b'*') {
                    cursor += 1;
                }
                while cleaned
                    .as_bytes()
                    .get(cursor)
                    .is_some_and(u8::is_ascii_whitespace)
                {
                    cursor += 1;
                }
                if cleaned.as_bytes().get(cursor) == Some(&b'[')
                    && let Some(rel_rb) = cleaned.get(cursor..).and_then(|s| s.find(']'))
                {
                    cursor += rel_rb + 1;
                }
                while cleaned
                    .as_bytes()
                    .get(cursor)
                    .is_some_and(u8::is_ascii_whitespace)
                {
                    cursor += 1;
                }
                if let Some((heading, next_pos)) = extract_balanced_braces(&cleaned, cursor) {
                    markers.push((cmd_start, next_pos, lvl, kind, heading));
                    pos = next_pos;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            pos = cmd_start + 1;
        }
    }

    let mut sections: Vec<RawSection> = Vec::new();
    let first_start = markers.first().map_or(cleaned.len(), |m| m.0);
    let preamble = cleaned.get(..first_start).unwrap_or("").trim();
    if !preamble.is_empty() {
        sections.push(RawSection {
            level: 1,
            kind: DocNodeKind::Paragraph,
            heading: String::from("Preamble"),
            body: preamble.to_owned(),
            table_source: None,
            span: DocSpan {
                byte_start: 0,
                byte_end: first_start as u32,
                line_start: 1,
                line_end: byte_to_line_at(&line_starts, first_start),
                page_start: 0,
                page_end: 0,
            },
        });
    }

    for (idx, (cmd_start, hdr_end, lvl, kind, heading)) in markers.iter().enumerate() {
        let next_start = markers.get(idx + 1).map_or(cleaned.len(), |m| m.0);
        let body = cleaned
            .get(*hdr_end..next_start)
            .unwrap_or("")
            .trim()
            .to_owned();
        sections.push(RawSection {
            level: *lvl,
            kind: *kind,
            heading: heading.clone(),
            body,
            table_source: None,
            span: DocSpan {
                byte_start: *cmd_start as u32,
                byte_end: next_start as u32,
                line_start: byte_to_line_at(&line_starts, *cmd_start),
                line_end: byte_to_line_at(&line_starts, next_start),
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
        format: DocFormat::Latex,
        raw_bytes,
        resolved_title,
        sections,
        full_span,
        page_count: 0,
        scan_requires_external_ocr: false,
        scanned_pages: Vec::new(),
        warnings: Vec::new(),
    })
}
