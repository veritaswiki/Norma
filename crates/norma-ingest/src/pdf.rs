use norma_core::fxhash::{FxHashMap, FxHashSet};

use super::parse_text::{DocBuildInput, RawSection, build_document_from_sections};
use super::pdf_cmap::{
    PdfTextLine, ToUnicodeCMap, decode_pdf_string_bytes, extract_page_text_and_images,
    parse_tounicode_cmap,
};
use super::pdf_obj::{PdfContext, PdfObj, dict_get};
use super::types::{
    DocFormat, DocNodeKind, DocParseError, DocSpan, DocTreeDocument, MAX_PDF_OBJ_DEPTH,
    MAX_PDF_PAGES,
};

struct PageCollected {
    page_num: u16,
    lines: Vec<PdfTextLine>,
    text: String,
    byte_start: usize,
    byte_end: usize,
    line_start: u32,
    line_end: u32,
    image_xobjects: usize,
    extracted_chars: usize,
}

struct OutlineEntry {
    level: u8,
    title: String,
    page_num: u16,
}

fn resolve_dict(
    ctx: &mut PdfContext<'_>,
    obj: PdfObj,
) -> Result<Option<Vec<(String, PdfObj)>>, DocParseError> {
    match ctx.resolve(obj, 0)? {
        PdfObj::Dict(d) => Ok(Some(d)),
        PdfObj::Stream { dict, .. } => Ok(Some(dict)),
        _ => Ok(None),
    }
}

type PdfDict = Vec<(String, PdfObj)>;
type RawPageEntry = ((u32, u16), PdfDict, Option<PdfDict>);

struct PageResources {
    font_cmaps: FxHashMap<String, ToUnicodeCMap>,
    image_xobjects: FxHashSet<String>,
    declared_images: usize,
}

fn collect_pages_recursive(
    ctx: &mut PdfContext<'_>,
    node_ref: (u32, u16),
    inherited_res: Option<PdfDict>,
    visited: &mut FxHashSet<(u32, u16)>,
    out: &mut Vec<RawPageEntry>,
    page_ref_map: &mut FxHashMap<(u32, u16), u16>,
    depth: usize,
) -> Result<(), DocParseError> {
    if depth > MAX_PDF_OBJ_DEPTH {
        return Err(DocParseError::MalformedPdf(String::from(
            "PDF /Pages tree depth exceeded",
        )));
    }
    if !visited.insert(node_ref) {
        return Err(DocParseError::MalformedPdf(String::from(
            "cycle detected in PDF /Pages /Kids",
        )));
    }
    let obj = ctx.get_obj(node_ref, 0)?;
    let PdfObj::Dict(dict) = obj else {
        return Ok(());
    };
    let res = if let Some(r) = dict_get(&dict, "Resources").cloned() {
        resolve_dict(ctx, r)?.or(inherited_res)
    } else {
        inherited_res
    };
    let node_type = match dict_get(&dict, "Type") {
        Some(PdfObj::Name(t)) => t.as_str(),
        _ => "",
    };
    if node_type == "Pages" || dict_get(&dict, "Kids").is_some() {
        if let Some(kids_obj) = dict_get(&dict, "Kids").cloned()
            && let PdfObj::Array(kids) = ctx.resolve(kids_obj, 0)?
        {
            for kid in kids {
                if let PdfObj::Ref(num, gen_num) = kid {
                    collect_pages_recursive(
                        ctx,
                        (num, gen_num),
                        res.clone(),
                        visited,
                        out,
                        page_ref_map,
                        depth + 1,
                    )?;
                }
            }
        }
    } else {
        let next_page = out.len() + 1;
        if next_page > MAX_PDF_PAGES {
            return Err(DocParseError::PageLimitExceeded {
                pages: next_page,
                max: MAX_PDF_PAGES,
            });
        }
        let page_num = next_page as u16;
        page_ref_map.insert(node_ref, page_num);
        out.push((node_ref, dict, res));
    }
    Ok(())
}

fn resolve_dest_page(
    ctx: &mut PdfContext<'_>,
    dest: PdfObj,
    page_ref_map: &FxHashMap<(u32, u16), u16>,
) -> Result<Option<u16>, DocParseError> {
    let resolved = ctx.resolve(dest, 0)?;
    if let PdfObj::Array(arr) = resolved
        && let Some(PdfObj::Ref(num, gen_num)) = arr.first()
    {
        return Ok(page_ref_map.get(&(*num, *gen_num)).copied());
    }
    Ok(None)
}

fn collect_outlines_recursive(
    ctx: &mut PdfContext<'_>,
    first_ref: (u32, u16),
    level: u8,
    visited: &mut FxHashSet<(u32, u16)>,
    page_ref_map: &FxHashMap<(u32, u16), u16>,
    out: &mut Vec<OutlineEntry>,
) -> Result<(), DocParseError> {
    if level > 6 {
        return Ok(());
    }
    let mut cur = Some(first_ref);
    while let Some(item_ref) = cur {
        if !visited.insert(item_ref) {
            return Err(DocParseError::MalformedPdf(String::from(
                "cycle detected in PDF /Outlines",
            )));
        }
        let PdfObj::Dict(dict) = ctx.get_obj(item_ref, 0)? else {
            break;
        };
        let title = match dict_get(&dict, "Title").cloned() {
            Some(t_obj) => match ctx.resolve(t_obj, 0)? {
                PdfObj::Str(bytes) => decode_pdf_string_bytes(&bytes),
                _ => String::new(),
            },
            None => String::new(),
        };
        let mut page_num: Option<u16> = None;
        if let Some(dest) = dict_get(&dict, "Dest").cloned() {
            page_num = resolve_dest_page(ctx, dest, page_ref_map)?;
        } else if let Some(act_obj) = dict_get(&dict, "A").cloned()
            && let Some(act_dict) = resolve_dict(ctx, act_obj)?
            && let Some(dest) = dict_get(&act_dict, "D").cloned()
        {
            page_num = resolve_dest_page(ctx, dest, page_ref_map)?;
        }
        if !title.trim().is_empty()
            && let Some(p) = page_num
        {
            out.push(OutlineEntry {
                level,
                title: title.trim().to_owned(),
                page_num: p,
            });
        }
        if let Some(PdfObj::Ref(fnum, fgen)) = dict_get(&dict, "First") {
            collect_outlines_recursive(ctx, (*fnum, *fgen), level + 1, visited, page_ref_map, out)?;
        }
        cur = match dict_get(&dict, "Next") {
            Some(PdfObj::Ref(nnum, ngen)) => Some((*nnum, *ngen)),
            _ => None,
        };
    }
    Ok(())
}

fn extract_page_resources(
    ctx: &mut PdfContext<'_>,
    res_dict: Option<&[(String, PdfObj)]>,
) -> Result<PageResources, DocParseError> {
    let mut font_cmaps = FxHashMap::default();
    let mut image_xobjects = FxHashSet::default();
    let mut declared_images = 0usize;

    let Some(res) = res_dict else {
        return Ok(PageResources {
            font_cmaps,
            image_xobjects,
            declared_images,
        });
    };

    if let Some(font_obj) = dict_get(res, "Font").cloned()
        && let Some(fonts) = resolve_dict(ctx, font_obj)?
    {
        for (fname, fref) in fonts {
            if let Some(fdict) = resolve_dict(ctx, fref)?
                && let Some(tu_obj) = dict_get(&fdict, "ToUnicode").cloned()
                && let PdfObj::Stream { dict, raw } = ctx.resolve(tu_obj, 0)?
                && let Ok(decoded) = ctx.decode_stream(&dict, &raw)
            {
                font_cmaps.insert(fname, parse_tounicode_cmap(&decoded));
            }
        }
    }

    if let Some(xobj_val) = dict_get(res, "XObject").cloned()
        && let Some(xobjs) = resolve_dict(ctx, xobj_val)?
    {
        for (xname, xref_obj) in xobjs {
            if let Some(xdict) = resolve_dict(ctx, xref_obj)?
                && matches!(dict_get(&xdict, "Subtype"), Some(PdfObj::Name(s)) if s == "Image")
            {
                image_xobjects.insert(xname);
                declared_images += 1;
            }
        }
    }

    Ok(PageResources {
        font_cmaps,
        image_xobjects,
        declared_images,
    })
}

fn decode_page_contents(
    ctx: &mut PdfContext<'_>,
    page_dict: &[(String, PdfObj)],
) -> Result<Vec<u8>, DocParseError> {
    let Some(contents_obj) = dict_get(page_dict, "Contents").cloned() else {
        return Ok(Vec::new());
    };
    let resolved = ctx.resolve(contents_obj, 0)?;
    let mut combined = Vec::new();
    match resolved {
        PdfObj::Stream { dict, raw } => {
            let decoded = ctx.decode_stream(&dict, &raw)?;
            combined.extend_from_slice(&decoded);
        }
        PdfObj::Array(arr) => {
            for item in arr {
                if let PdfObj::Stream { dict, raw } = ctx.resolve(item, 0)? {
                    if !combined.is_empty() {
                        combined.push(b'\n');
                    }
                    let decoded = ctx.decode_stream(&dict, &raw)?;
                    combined.extend_from_slice(&decoded);
                }
            }
        }
        _ => {}
    }
    Ok(combined)
}

fn median_font_size(pages: &[PageCollected]) -> f32 {
    let mut sizes: Vec<f32> = Vec::new();
    for p in pages {
        for line in &p.lines {
            if !line.text.trim().is_empty() && line.font_size > 0.0 {
                sizes.push(line.font_size);
            }
        }
    }
    if sizes.is_empty() {
        return 12.0;
    }
    sizes.sort_by(|a, b| a.total_cmp(b));
    sizes.get(sizes.len() / 2).copied().unwrap_or(12.0)
}

fn build_sections_from_outlines(
    pages: &[PageCollected],
    outlines: &[OutlineEntry],
) -> Vec<RawSection> {
    let mut sections = Vec::new();
    let total_pages = pages.len() as u16;
    let first_outline_page = outlines.first().map_or(total_pages + 1, |o| o.page_num);
    for p in pages {
        if p.page_num < first_outline_page {
            sections.push(RawSection {
                level: 1,
                kind: DocNodeKind::Page,
                heading: format!("Page {}", p.page_num),
                body: p.text.clone(),
                table_source: None,
                span: DocSpan {
                    byte_start: p.byte_start as u32,
                    byte_end: p.byte_end as u32,
                    line_start: p.line_start,
                    line_end: p.line_end,
                    page_start: p.page_num,
                    page_end: p.page_num,
                },
            });
        }
    }

    for (idx, ent) in outlines.iter().enumerate() {
        let end_page = outlines.get(idx + 1).map_or(total_pages, |next| {
            next.page_num.saturating_sub(1).max(ent.page_num)
        });
        let start_idx = usize::from(ent.page_num.saturating_sub(1));
        let end_idx = usize::from(end_page.saturating_sub(1)).min(pages.len().saturating_sub(1));
        let slice_pages = pages.get(start_idx..=end_idx).unwrap_or(&[]);
        let bs = slice_pages.first().map_or(0, |p| p.byte_start) as u32;
        let be = slice_pages.last().map_or(bs as usize, |p| p.byte_end) as u32;
        let ls = slice_pages.first().map_or(1, |p| p.line_start);
        let le = slice_pages.last().map_or(ls, |p| p.line_end);

        let is_sub = ent.level >= 2;
        sections.push(RawSection {
            level: ent.level.clamp(1, 6),
            kind: if is_sub {
                DocNodeKind::SubSection
            } else {
                DocNodeKind::Section
            },
            heading: ent.title.clone(),
            body: String::new(),
            table_source: None,
            span: DocSpan {
                byte_start: bs,
                byte_end: be,
                line_start: ls,
                line_end: le,
                page_start: ent.page_num,
                page_end: end_page.max(ent.page_num),
            },
        });

        let has_next_same_page = outlines
            .get(idx + 1)
            .is_some_and(|next| next.page_num == ent.page_num);
        if !has_next_same_page {
            for p in slice_pages {
                sections.push(RawSection {
                    level: ent.level.saturating_add(1).clamp(2, 6),
                    kind: DocNodeKind::Page,
                    heading: format!("Page {}", p.page_num),
                    body: p.text.clone(),
                    table_source: None,
                    span: DocSpan {
                        byte_start: p.byte_start as u32,
                        byte_end: p.byte_end as u32,
                        line_start: p.line_start,
                        line_end: p.line_end,
                        page_start: p.page_num,
                        page_end: p.page_num,
                    },
                });
            }
        }
    }
    sections
}

fn build_sections_from_font_heuristics(pages: &[PageCollected]) -> Vec<RawSection> {
    let median = median_font_size(pages);
    let h2_thresh = (median * 1.25).max(13.5);
    let h1_thresh = (median * 1.50).max(16.0);

    let mut has_any_heading = false;
    for p in pages {
        for line in &p.lines {
            let trimmed = line.text.trim();
            if trimmed.len() >= 2 && trimmed.len() <= 120 && line.font_size >= h2_thresh {
                has_any_heading = true;
                break;
            }
        }
        if has_any_heading {
            break;
        }
    }

    if !has_any_heading {
        return pages
            .iter()
            .map(|p| RawSection {
                level: 1,
                kind: DocNodeKind::Page,
                heading: if p.extracted_chars < 24 && p.image_xobjects >= 1 {
                    format!("Page {} (Scanned)", p.page_num)
                } else {
                    format!("Page {}", p.page_num)
                },
                body: p.text.clone(),
                table_source: None,
                span: DocSpan {
                    byte_start: p.byte_start as u32,
                    byte_end: p.byte_end as u32,
                    line_start: p.line_start,
                    line_end: p.line_end,
                    page_start: p.page_num,
                    page_end: p.page_num,
                },
            })
            .collect();
    }

    let mut sections = Vec::new();
    for p in pages {
        let mut cur_heading: Option<(u8, String, Vec<String>, usize, u32)> = None;
        let mut cur_byte = p.byte_start;
        for (cur_line, line) in (p.line_start..).zip(p.lines.iter()) {
            let trimmed = line.text.trim();
            let line_bytes = line.text.len() + 1;
            if trimmed.len() >= 2 && trimmed.len() <= 120 && line.font_size >= h2_thresh {
                if let Some((lvl, head, body_lines, bs, ls)) = cur_heading.take() {
                    let body = body_lines.join("\n");
                    sections.push(RawSection {
                        level: lvl,
                        kind: if lvl == 1 {
                            DocNodeKind::Section
                        } else {
                            DocNodeKind::SubSection
                        },
                        heading: head,
                        body,
                        table_source: None,
                        span: DocSpan {
                            byte_start: bs as u32,
                            byte_end: cur_byte as u32,
                            line_start: ls,
                            line_end: cur_line.saturating_sub(1).max(ls),
                            page_start: p.page_num,
                            page_end: p.page_num,
                        },
                    });
                }
                let lvl = if line.font_size >= h1_thresh { 1 } else { 2 };
                cur_heading = Some((lvl, trimmed.to_owned(), Vec::new(), cur_byte, cur_line));
            } else if let Some((_, _, ref mut body_lines, _, _)) = cur_heading {
                body_lines.push(line.text.clone());
            } else {
                cur_heading = Some((
                    2,
                    format!("Page {}", p.page_num),
                    vec![line.text.clone()],
                    cur_byte,
                    cur_line,
                ));
            }
            cur_byte = (cur_byte + line_bytes).min(p.byte_end);
        }
        if let Some((lvl, head, body_lines, bs, ls)) = cur_heading.take() {
            sections.push(RawSection {
                level: lvl,
                kind: if lvl == 1 {
                    DocNodeKind::Section
                } else {
                    DocNodeKind::SubSection
                },
                heading: head,
                body: body_lines.join("\n"),
                table_source: None,
                span: DocSpan {
                    byte_start: bs as u32,
                    byte_end: p.byte_end as u32,
                    line_start: ls,
                    line_end: p.line_end,
                    page_start: p.page_num,
                    page_end: p.page_num,
                },
            });
        } else if p.lines.is_empty() {
            sections.push(RawSection {
                level: 1,
                kind: DocNodeKind::Page,
                heading: if p.image_xobjects >= 1 {
                    format!("Page {} (Scanned)", p.page_num)
                } else {
                    format!("Page {}", p.page_num)
                },
                body: String::new(),
                table_source: None,
                span: DocSpan {
                    byte_start: p.byte_start as u32,
                    byte_end: p.byte_end as u32,
                    line_start: p.line_start,
                    line_end: p.line_end,
                    page_start: p.page_num,
                    page_end: p.page_num,
                },
            });
        }
    }
    sections
}

pub fn parse_pdf(
    doc_id: Option<&str>,
    title: &str,
    raw_bytes: &[u8],
) -> Result<DocTreeDocument, DocParseError> {
    let mut ctx = PdfContext::open(raw_bytes)?;
    let catalog_obj = ctx.get_obj(ctx.root_ref, 0)?;
    let PdfObj::Dict(catalog) = catalog_obj else {
        return Err(DocParseError::MalformedPdf(String::from(
            "PDF /Root catalog is not a dictionary",
        )));
    };
    if let Some(enc) = dict_get(&catalog, "Encrypt")
        && !matches!(enc, PdfObj::Null)
    {
        return Err(DocParseError::EncryptedPdf);
    }

    let mut pdf_title = String::new();
    if let Some(info_ref) = ctx.info_ref
        && let PdfObj::Dict(info) = ctx.get_obj(info_ref, 0)?
        && let Some(t_obj) = dict_get(&info, "Title").cloned()
        && let PdfObj::Str(bytes) = ctx.resolve(t_obj, 0)?
    {
        pdf_title = decode_pdf_string_bytes(&bytes).trim().to_owned();
    }

    let pages_ref = match dict_get(&catalog, "Pages") {
        Some(PdfObj::Ref(n, g)) => (*n, *g),
        _ => {
            return Err(DocParseError::MalformedPdf(String::from(
                "PDF catalog missing /Pages reference",
            )));
        }
    };
    let mut pages_visited = FxHashSet::default();
    let mut raw_pages = Vec::new();
    let mut page_ref_map = FxHashMap::default();
    collect_pages_recursive(
        &mut ctx,
        pages_ref,
        None,
        &mut pages_visited,
        &mut raw_pages,
        &mut page_ref_map,
        0,
    )?;

    let mut outlines = Vec::new();
    if let Some(outlines_ref) = dict_get(&catalog, "Outlines").and_then(|o| match o {
        PdfObj::Ref(n, g) => Some((*n, *g)),
        _ => None,
    }) && let PdfObj::Dict(odict) = ctx.get_obj(outlines_ref, 0)?
        && let Some(PdfObj::Ref(fnum, fgen)) = dict_get(&odict, "First")
    {
        let mut out_visited = FxHashSet::default();
        collect_outlines_recursive(
            &mut ctx,
            (*fnum, *fgen),
            1,
            &mut out_visited,
            &page_ref_map,
            &mut outlines,
        )?;
    }

    let mut collected_pages = Vec::with_capacity(raw_pages.len());
    let mut cur_byte_offset = 0usize;
    let mut cur_line_offset = 1u32;
    let mut scanned_pages = Vec::new();
    let mut total_extracted_chars = 0usize;
    let mut total_image_xobjects = 0usize;

    for (idx, (_pref, pdict, pres)) in raw_pages.iter().enumerate() {
        let page_num = (idx + 1) as u16;
        let res = extract_page_resources(&mut ctx, pres.as_deref())?;
        let content_bytes = decode_page_contents(&mut ctx, pdict)?;
        let extracted =
            extract_page_text_and_images(&content_bytes, &res.font_cmaps, &res.image_xobjects);
        let page_text: String = extracted
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<&str>>()
            .join("\n");
        let char_count = page_text.chars().filter(|c| !c.is_whitespace()).count();
        let img_count = extracted
            .image_do_count
            .max(res.declared_images)
            .saturating_add(extracted.inline_image_count);

        total_extracted_chars = total_extracted_chars.saturating_add(char_count);
        total_image_xobjects = total_image_xobjects.saturating_add(img_count);
        if char_count < 24 && img_count >= 1 {
            scanned_pages.push(page_num);
        }

        let line_count = extracted.lines.len().max(1) as u32;
        let byte_start = cur_byte_offset;
        let byte_end = byte_start + page_text.len();
        let line_start = cur_line_offset;
        let line_end = line_start + line_count - 1;
        cur_byte_offset = byte_end + 1;
        cur_line_offset = line_end + 1;

        collected_pages.push(PageCollected {
            page_num,
            lines: extracted.lines,
            text: page_text,
            byte_start,
            byte_end,
            line_start,
            line_end,
            image_xobjects: img_count,
            extracted_chars: char_count,
        });
    }

    let total_pages = collected_pages.len();
    let scan_requires_external_ocr = (scanned_pages.len() * 2 >= total_pages.max(1)
        && !scanned_pages.is_empty())
        || (total_extracted_chars < 32 && total_image_xobjects >= 1);

    let mut warnings = Vec::new();
    if scan_requires_external_ocr {
        warnings.push(String::from(
            "bitmap or scanned PDF detected; external OCR required",
        ));
    }

    let sections = if !outlines.is_empty() {
        build_sections_from_outlines(&collected_pages, &outlines)
    } else {
        build_sections_from_font_heuristics(&collected_pages)
    };

    let full_span = DocSpan {
        byte_start: 0,
        byte_end: cur_byte_offset.max(1) as u32,
        line_start: 1,
        line_end: cur_line_offset.saturating_sub(1).max(1),
        page_start: if total_pages > 0 { 1 } else { 0 },
        page_end: total_pages as u16,
    };
    build_document_from_sections(DocBuildInput {
        doc_id,
        title,
        format: DocFormat::Pdf,
        raw_bytes,
        resolved_title: pdf_title,
        sections,
        full_span,
        page_count: total_pages as u16,
        scan_requires_external_ocr,
        scanned_pages,
        warnings,
    })
}
