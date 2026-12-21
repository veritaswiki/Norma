use norma_core::blake3;

use super::extract::{
    build_node_synopsis, extract_entity_signatures, extract_numeric_anchors, extract_table_headers,
    split_oversized_leaf,
};
use super::parse_heading::detect_bilingual_heading;
use super::types::{
    DocFormat, DocNode, DocNodeKind, DocParseError, DocSpan, DocTreeDocument, MAX_LEAF_BODY_CHARS,
    MAX_TREE_DEPTH, MAX_TREE_NODES, build_node_path, finalize_doctree_nodes,
    validate_or_mint_doc_id,
};

pub(super) struct RawSection {
    pub level: u8,
    pub kind: DocNodeKind,
    pub heading: String,
    pub body: String,
    pub table_source: Option<String>,
    pub span: DocSpan,
}

pub(super) struct DocBuildInput<'a> {
    pub doc_id: Option<&'a str>,
    pub title: &'a str,
    pub format: DocFormat,
    pub raw_bytes: &'a [u8],
    pub resolved_title: String,
    pub sections: Vec<RawSection>,
    pub full_span: DocSpan,
    pub page_count: u16,
    pub scan_requires_external_ocr: bool,
    pub scanned_pages: Vec<u16>,
    pub warnings: Vec<String>,
}

struct NodeInit {
    node_id: u32,
    parent_id: Option<u32>,
    depth: u8,
    order_idx: u32,
    kind: DocNodeKind,
    heading: String,
    body: String,
    span: DocSpan,
}

fn make_empty_node(init: NodeInit) -> DocNode {
    DocNode {
        node_id: init.node_id,
        parent_id: init.parent_id,
        depth: init.depth,
        order_idx: init.order_idx,
        kind: init.kind,
        heading: init.heading,
        path: String::new(),
        synopsis: String::new(),
        body: init.body,
        table_headers: Vec::new(),
        numeric_anchors: Vec::new(),
        entity_signatures: Vec::new(),
        span: init.span,
        node_hash: [0u8; 32],
        subtree_hash: [0u8; 32],
    }
}

pub(super) fn populate_node_metadata(
    node: &mut DocNode,
    format: DocFormat,
    table_src: Option<&str>,
) {
    let hdr_src = table_src.unwrap_or(&node.body);
    node.table_headers = extract_table_headers(hdr_src, format);
    let mut combined = String::with_capacity(node.heading.len() + node.body.len() + 1);
    combined.push_str(&node.heading);
    if !node.body.is_empty() {
        combined.push('\n');
        combined.push_str(&node.body);
    }
    node.numeric_anchors = extract_numeric_anchors(&combined);
    node.entity_signatures = extract_entity_signatures(&combined);
    node.synopsis = build_node_synopsis(&node.heading, &node.body, &node.table_headers);
}

pub(super) fn propagate_parent_spans(nodes: &mut [DocNode]) {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(pid) = node.parent_id
            && let Some(pidx) = nodes.iter().position(|n| n.node_id == pid)
            && let Some(list) = children.get_mut(pidx)
        {
            list.push(idx);
        }
    }
    for idx in (0..nodes.len()).rev() {
        let Some(c_list) = children.get(idx) else {
            continue;
        };
        if c_list.is_empty() {
            continue;
        }
        let mut min_bs = nodes.get(idx).map_or(u32::MAX, |n| n.span.byte_start);
        let mut max_be = nodes.get(idx).map_or(0, |n| n.span.byte_end);
        let mut min_ls = nodes.get(idx).map_or(u32::MAX, |n| n.span.line_start);
        let mut max_le = nodes.get(idx).map_or(0, |n| n.span.line_end);
        let mut min_ps = nodes.get(idx).map_or(0, |n| n.span.page_start);
        let mut max_pe = nodes.get(idx).map_or(0, |n| n.span.page_end);
        for &cidx in c_list {
            if let Some(c) = nodes.get(cidx) {
                min_bs = min_bs.min(c.span.byte_start);
                max_be = max_be.max(c.span.byte_end);
                if c.span.line_start > 0 {
                    min_ls = if min_ls == 0 {
                        c.span.line_start
                    } else {
                        min_ls.min(c.span.line_start)
                    };
                }
                max_le = max_le.max(c.span.line_end);
                if c.span.page_start > 0 {
                    min_ps = if min_ps == 0 {
                        c.span.page_start
                    } else {
                        min_ps.min(c.span.page_start)
                    };
                }
                max_pe = max_pe.max(c.span.page_end);
            }
        }
        if let Some(n) = nodes.get_mut(idx) {
            n.span.byte_start = min_bs;
            n.span.byte_end = max_be;
            n.span.line_start = min_ls;
            n.span.line_end = max_le;
            n.span.page_start = min_ps;
            n.span.page_end = max_pe;
        }
    }
}

pub(super) fn build_document_from_sections(
    input: DocBuildInput<'_>,
) -> Result<DocTreeDocument, DocParseError> {
    let DocBuildInput {
        doc_id,
        title,
        format,
        raw_bytes,
        resolved_title,
        sections,
        full_span,
        page_count,
        scan_requires_external_ocr,
        scanned_pages,
        warnings,
    } = input;
    let final_title = if !title.trim().is_empty() {
        title.trim().to_owned()
    } else if !resolved_title.trim().is_empty() {
        resolved_title.trim().to_owned()
    } else {
        String::from("Untitled Document")
    };
    let minted_id = validate_or_mint_doc_id(doc_id, format, &final_title, raw_bytes)?;
    let source_hash = *blake3::hash(raw_bytes).as_bytes();

    let mut nodes: Vec<DocNode> = Vec::with_capacity(sections.len() + 1);
    let mut root = make_empty_node(NodeInit {
        node_id: 0,
        parent_id: None,
        depth: 0,
        order_idx: 0,
        kind: DocNodeKind::Root,
        heading: final_title.clone(),
        body: String::new(),
        span: full_span,
    });
    root.path = final_title.clone();
    nodes.push(root);

    let mut stack: Vec<(u8, usize)> = vec![(0, 0)];
    let mut next_id = 1u32;
    let mut order_idx = 1u32;

    for sec in sections {
        while stack.len() > 1 && stack.last().is_some_and(|&(lvl, _)| lvl >= sec.level) {
            stack.pop();
        }
        let parent_idx = stack.last().map_or(0, |&(_, idx)| idx);
        let parent_id = nodes.get(parent_idx).map(|n| n.node_id);
        let parent_depth = nodes.get(parent_idx).map_or(0, |n| n.depth);
        let depth = parent_depth.saturating_add(1).min(MAX_TREE_DEPTH as u8);

        if nodes.len() >= MAX_TREE_NODES {
            return Err(DocParseError::NodeLimitExceeded {
                nodes: nodes.len() + 1,
                max: MAX_TREE_NODES,
            });
        }
        let sec_idx = nodes.len();
        let sec_id = next_id;
        next_id += 1;
        let need_split = sec.body.chars().count() > MAX_LEAF_BODY_CHARS;
        let mut node = make_empty_node(NodeInit {
            node_id: sec_id,
            parent_id,
            depth,
            order_idx,
            kind: sec.kind,
            heading: sec.heading,
            body: if need_split {
                String::new()
            } else {
                sec.body.clone()
            },
            span: sec.span,
        });
        order_idx += 1;
        if need_split {
            let chunks = split_oversized_leaf(
                &sec.body,
                sec.span.byte_start as usize,
                sec.span.line_start,
                MAX_LEAF_BODY_CHARS,
            );
            populate_node_metadata(&mut node, format, sec.table_source.as_deref());
            if node.synopsis.is_empty() {
                node.synopsis = build_node_synopsis(&node.heading, &sec.body, &node.table_headers);
            }
            nodes.push(node);
            stack.push((sec.level, sec_idx));
            let child_depth = depth.saturating_add(1).min(MAX_TREE_DEPTH as u8);
            for (c_idx, (bs, be, ls, le, chunk_text)) in chunks.into_iter().enumerate() {
                if nodes.len() >= MAX_TREE_NODES {
                    return Err(DocParseError::NodeLimitExceeded {
                        nodes: nodes.len() + 1,
                        max: MAX_TREE_NODES,
                    });
                }
                let child_span = DocSpan {
                    byte_start: bs,
                    byte_end: be,
                    line_start: ls,
                    line_end: le,
                    page_start: sec.span.page_start,
                    page_end: sec.span.page_end,
                };
                let mut child = make_empty_node(NodeInit {
                    node_id: next_id,
                    parent_id: Some(sec_id),
                    depth: child_depth,
                    order_idx,
                    kind: DocNodeKind::Paragraph,
                    heading: format!("Part {}", c_idx + 1),
                    body: chunk_text,
                    span: child_span,
                });
                next_id += 1;
                order_idx += 1;
                populate_node_metadata(&mut child, format, None);
                nodes.push(child);
            }
        } else {
            populate_node_metadata(&mut node, format, sec.table_source.as_deref());
            nodes.push(node);
            stack.push((sec.level, sec_idx));
        }
    }

    propagate_parent_spans(&mut nodes);
    for idx in 1..nodes.len() {
        let path = build_node_path(&nodes, idx);
        if let Some(n) = nodes.get_mut(idx) {
            n.path = path;
        }
    }
    let sec_count = nodes.len().saturating_sub(1);
    if let Some(root_mut) = nodes.get_mut(0) {
        let root_desc = format!("{final_title} ({sec_count} sections)");
        root_mut.synopsis = root_desc;
    }
    finalize_doctree_nodes(&mut nodes)?;

    Ok(DocTreeDocument {
        doc_id: minted_id,
        title: final_title,
        format,
        source_hash,
        nodes,
        page_count,
        scan_requires_external_ocr,
        scanned_pages,
        warnings,
    })
}

fn line_byte_ranges(text: &str) -> Vec<(usize, usize, u32, &str)> {
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for (line_no, raw_line) in (1u32..).zip(text.split('\n')) {
        let len_with_nl = raw_line.len() + usize::from(offset + raw_line.len() < text.len());
        let trimmed = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        lines.push((offset, offset + raw_line.len(), line_no, trimmed));
        offset += len_with_nl;
    }
    lines
}

fn parse_fence_open(trimmed: &str) -> Option<(u8, usize)> {
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    if count >= 3 {
        if first == b'`' && trimmed.get(count..).is_some_and(|rest| rest.contains('`')) {
            return None;
        }
        Some((first, count))
    } else {
        None
    }
}

fn is_fence_close(trimmed: &str, ch: u8, min_len: usize) -> bool {
    let count = trimmed.bytes().take_while(|&b| b == ch).count();
    count >= min_len
        && trimmed
            .get(count..)
            .is_some_and(|rest| rest.trim().is_empty())
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, String)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = rest.trim();
    if let Some(stripped) = text.strip_suffix('#') {
        let without_hashes = stripped.trim_end_matches('#');
        if without_hashes.is_empty() || without_hashes.ends_with([' ', '\t']) {
            text = without_hashes.trim();
        }
    }
    Some((hashes as u8, text.to_owned()))
}

fn parse_setext_underline(trimmed: &str) -> Option<u8> {
    if trimmed.is_empty() {
        return None;
    }
    let first = *trimmed.as_bytes().first()?;
    if first != b'=' && first != b'-' {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b == first || b == b' ' || b == b'\t')
        && trimmed.bytes().filter(|&b| b == first).count() >= 2
    {
        Some(if first == b'=' { 1 } else { 2 })
    } else {
        None
    }
}

pub fn parse_markdown(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let lines = line_byte_ranges(text);
    let mut sections: Vec<RawSection> = Vec::new();
    let mut resolved_title = String::new();
    let mut fence: Option<(u8, usize)> = None;

    struct Pending {
        level: u8,
        kind: DocNodeKind,
        heading: String,
        body_lines: Vec<String>,
        byte_start: usize,
        byte_end: usize,
        line_start: u32,
        line_end: u32,
    }
    let mut cur: Option<Pending> = None;

    let flush_pending = |pending: Option<Pending>, out: &mut Vec<RawSection>| {
        if let Some(p) = pending {
            let body = p.body_lines.join("\n").trim().to_owned();
            if !p.heading.is_empty() || !body.is_empty() {
                out.push(RawSection {
                    level: p.level,
                    kind: p.kind,
                    heading: p.heading,
                    body,
                    table_source: None,
                    span: DocSpan {
                        byte_start: p.byte_start as u32,
                        byte_end: p.byte_end as u32,
                        line_start: p.line_start,
                        line_end: p.line_end,
                        page_start: 0,
                        page_end: 0,
                    },
                });
            }
        }
    };

    let mut i = 0usize;
    let mut prev_blank = true;
    let mut active_atx_level: u8 = 0;
    while i < lines.len() {
        let Some(&(b_start, b_end, l_no, line_str)) = lines.get(i) else {
            break;
        };
        let trimmed = line_str.trim();
        if let Some((f_ch, f_len)) = fence {
            if is_fence_close(trimmed, f_ch, f_len) {
                fence = None;
            }
            if let Some(ref mut p) = cur {
                p.body_lines.push(line_str.to_owned());
                p.byte_end = b_end;
                p.line_end = l_no;
            } else {
                cur = Some(Pending {
                    level: 1,
                    kind: DocNodeKind::CodeBlock,
                    heading: String::from("Code Block"),
                    body_lines: vec![line_str.to_owned()],
                    byte_start: b_start,
                    byte_end: b_end,
                    line_start: l_no,
                    line_end: l_no,
                });
            }
            prev_blank = false;
            i += 1;
            continue;
        }
        if let Some((f_ch, f_len)) = parse_fence_open(trimmed) {
            fence = Some((f_ch, f_len));
            if let Some(ref mut p) = cur {
                p.body_lines.push(line_str.to_owned());
                p.byte_end = b_end;
                p.line_end = l_no;
            } else {
                cur = Some(Pending {
                    level: 1,
                    kind: DocNodeKind::CodeBlock,
                    heading: String::from("Code Block"),
                    body_lines: vec![line_str.to_owned()],
                    byte_start: b_start,
                    byte_end: b_end,
                    line_start: l_no,
                    line_end: l_no,
                });
            }
            prev_blank = false;
            i += 1;
            continue;
        }
        if let Some((lvl, heading)) = parse_atx_heading(trimmed) {
            if resolved_title.is_empty() && lvl == 1 {
                resolved_title = heading.clone();
            }
            active_atx_level = lvl;
            flush_pending(cur.take(), &mut sections);
            cur = Some(Pending {
                level: lvl,
                kind: if lvl <= 2 {
                    DocNodeKind::Section
                } else {
                    DocNodeKind::SubSection
                },
                heading,
                body_lines: Vec::new(),
                byte_start: b_start,
                byte_end: b_end,
                line_start: l_no,
                line_end: l_no,
            });
            prev_blank = true;
            i += 1;
            continue;
        }
        if !trimmed.is_empty()
            && let Some(&(next_bs, next_be, next_lno, next_str)) = lines.get(i + 1)
            && let Some(lvl) = parse_setext_underline(next_str.trim())
            && !trimmed.starts_with(['>', '-', '*', '+'])
        {
            let _ = next_bs;
            let heading = trimmed.to_owned();
            if resolved_title.is_empty() && lvl == 1 {
                resolved_title = heading.clone();
            }
            active_atx_level = lvl;
            flush_pending(cur.take(), &mut sections);
            cur = Some(Pending {
                level: lvl,
                kind: if lvl <= 2 {
                    DocNodeKind::Section
                } else {
                    DocNodeKind::SubSection
                },
                heading,
                body_lines: Vec::new(),
                byte_start: b_start,
                byte_end: next_be,
                line_start: l_no,
                line_end: next_lno,
            });
            prev_blank = true;
            i += 2;
            continue;
        }
        if prev_blank
            && let Some((h_lvl, h_kind, heading)) = detect_bilingual_heading(trimmed, false)
        {
            let eff_lvl = if active_atx_level > 0 {
                active_atx_level
                    .saturating_add(h_lvl.saturating_sub(1).max(1))
                    .min(6)
            } else {
                h_lvl
            };
            let eff_kind = if active_atx_level > 0 {
                DocNodeKind::SubSection
            } else {
                h_kind
            };
            flush_pending(cur.take(), &mut sections);
            cur = Some(Pending {
                level: eff_lvl,
                kind: eff_kind,
                heading,
                body_lines: Vec::new(),
                byte_start: b_start,
                byte_end: b_end,
                line_start: l_no,
                line_end: l_no,
            });
            prev_blank = true;
            i += 1;
            continue;
        }
        if let Some(ref mut p) = cur {
            p.body_lines.push(line_str.to_owned());
            p.byte_end = b_end;
            p.line_end = l_no;
        } else if !trimmed.is_empty() {
            cur = Some(Pending {
                level: 1,
                kind: DocNodeKind::Paragraph,
                heading: String::from("Preamble"),
                body_lines: vec![line_str.to_owned()],
                byte_start: b_start,
                byte_end: b_end,
                line_start: l_no,
                line_end: l_no,
            });
        }
        prev_blank = trimmed.is_empty();
        i += 1;
    }
    flush_pending(cur.take(), &mut sections);

    let total_lines = lines.len().max(1) as u32;
    let full_span = DocSpan {
        byte_start: 0,
        byte_end: raw_bytes.len() as u32,
        line_start: 1,
        line_end: total_lines,
        page_start: 0,
        page_end: 0,
    };
    build_document_from_sections(DocBuildInput {
        doc_id,
        title,
        format: DocFormat::Markdown,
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

pub(super) fn byte_to_line_at(line_starts: &[usize], byte_pos: usize) -> u32 {
    match line_starts.binary_search(&byte_pos) {
        Ok(idx) => (idx + 1) as u32,
        Err(idx) => idx.max(1) as u32,
    }
}

pub(super) fn build_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

pub fn parse_plain_text(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
    text: &str,
) -> Result<DocTreeDocument, DocParseError> {
    let lines = line_byte_ranges(text);
    let heading_hits = lines
        .iter()
        .filter(|&&(_, _, _, l)| detect_bilingual_heading(l.trim(), true).is_some())
        .count();

    let mut sections: Vec<RawSection> = Vec::new();
    let mut resolved_title = String::new();
    if heading_hits >= 2 {
        struct PendingPlain {
            level: u8,
            kind: DocNodeKind,
            heading: String,
            body_lines: Vec<String>,
            byte_start: usize,
            byte_end: usize,
            line_start: u32,
            line_end: u32,
        }
        let mut cur: Option<PendingPlain> = None;
        let flush = |pending: Option<PendingPlain>, out: &mut Vec<RawSection>| {
            if let Some(p) = pending {
                let body = p.body_lines.join("\n").trim().to_owned();
                if !p.heading.is_empty() || !body.is_empty() {
                    out.push(RawSection {
                        level: p.level,
                        kind: p.kind,
                        heading: p.heading,
                        body,
                        table_source: None,
                        span: DocSpan {
                            byte_start: p.byte_start as u32,
                            byte_end: p.byte_end as u32,
                            line_start: p.line_start,
                            line_end: p.line_end,
                            page_start: 0,
                            page_end: 0,
                        },
                    });
                }
            }
        };
        for &(b_start, b_end, l_no, line_str) in &lines {
            let trimmed = line_str.trim();
            if let Some((lvl, kind, heading)) = detect_bilingual_heading(trimmed, true) {
                if resolved_title.is_empty() && lvl == 1 {
                    resolved_title = heading.clone();
                }
                flush(cur.take(), &mut sections);
                cur = Some(PendingPlain {
                    level: lvl,
                    kind,
                    heading,
                    body_lines: Vec::new(),
                    byte_start: b_start,
                    byte_end: b_end,
                    line_start: l_no,
                    line_end: l_no,
                });
            } else if let Some(ref mut p) = cur {
                p.body_lines.push(line_str.to_owned());
                p.byte_end = b_end;
                p.line_end = l_no;
            } else if !trimmed.is_empty() {
                cur = Some(PendingPlain {
                    level: 1,
                    kind: DocNodeKind::Paragraph,
                    heading: String::from("Preamble"),
                    body_lines: vec![line_str.to_owned()],
                    byte_start: b_start,
                    byte_end: b_end,
                    line_start: l_no,
                    line_end: l_no,
                });
            }
        }
        flush(cur.take(), &mut sections);
    } else {
        let chunks = split_oversized_leaf(text, 0, 1, MAX_LEAF_BODY_CHARS);
        sections.reserve(chunks.len());
        for (idx, (bs, be, ls, le, body)) in chunks.into_iter().enumerate() {
            sections.push(RawSection {
                level: 1,
                kind: DocNodeKind::Paragraph,
                heading: format!("Paragraph {}", idx + 1),
                body,
                table_source: None,
                span: DocSpan {
                    byte_start: bs,
                    byte_end: be,
                    line_start: ls,
                    line_end: le,
                    page_start: 0,
                    page_end: 0,
                },
            });
        }
    }
    let total_lines = text.bytes().filter(|&b| b == b'\n').count() as u32 + 1;
    let full_span = DocSpan {
        byte_start: 0,
        byte_end: raw_bytes.len() as u32,
        line_start: 1,
        line_end: total_lines,
        page_start: 0,
        page_end: 0,
    };
    build_document_from_sections(DocBuildInput {
        doc_id,
        title,
        format: DocFormat::PlainText,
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
