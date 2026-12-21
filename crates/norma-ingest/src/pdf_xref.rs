use norma_core::fxhash::FxHashSet;

use super::pdf_obj::{
    PdfContext, PdfObj, XrefEntry, check_trailer_encrypt, dict_get, parse_indirect_obj_at,
    parse_pdf_obj, read_be_uint, read_word, skip_ws,
};
use super::types::{DocParseError, MAX_PDF_OBJ_DEPTH};

type XrefParseResult = (Vec<(String, PdfObj)>, Option<usize>);

pub(super) fn parse_xref_at(
    ctx: &mut PdfContext<'_>,
    offset: usize,
) -> Result<XrefParseResult, DocParseError> {
    let mut pos = offset;
    skip_ws(ctx.data, &mut pos);
    if ctx.data.get(pos..).is_some_and(|s| s.starts_with(b"xref")) {
        pos += 4;
        loop {
            skip_ws(ctx.data, &mut pos);
            if ctx
                .data
                .get(pos..)
                .is_some_and(|s| s.starts_with(b"trailer"))
            {
                pos += "trailer".len();
                break;
            }
            let start_s = read_word(ctx.data, &mut pos);
            let count_s = read_word(ctx.data, &mut pos);
            let start_num = start_s.parse::<u32>().map_err(|_| {
                DocParseError::MalformedPdf(format!("invalid xref start '{start_s}'"))
            })?;
            let count = count_s.parse::<usize>().map_err(|_| {
                DocParseError::MalformedPdf(format!("invalid xref count '{count_s}'"))
            })?;
            if count > 1_000_000 {
                return Err(DocParseError::MalformedPdf(String::from(
                    "xref subsection count too large",
                )));
            }
            for i in 0..count {
                let off_s = read_word(ctx.data, &mut pos);
                let gen_s = read_word(ctx.data, &mut pos);
                let flag_s = read_word(ctx.data, &mut pos);
                if flag_s == "n"
                    && let (Ok(ent_off), Ok(ent_gen)) =
                        (off_s.parse::<usize>(), gen_s.parse::<u16>())
                {
                    ctx.xref
                        .entry((start_num + i as u32, ent_gen))
                        .or_insert(XrefEntry::Direct { offset: ent_off });
                }
            }
        }
        let trailer_obj = parse_pdf_obj(ctx.data, &mut pos, 0)?;
        let PdfObj::Dict(dict) = trailer_obj else {
            return Err(DocParseError::MalformedPdf(String::from(
                "invalid PDF trailer dictionary",
            )));
        };
        let prev = match dict_get(&dict, "Prev") {
            Some(PdfObj::Int(v)) if *v >= 0 => usize::try_from(*v).ok(),
            _ => None,
        };
        return Ok((dict, prev));
    }

    let obj = parse_indirect_obj_at(ctx.data, offset)?;
    let PdfObj::Stream { dict, raw } = obj else {
        return Err(DocParseError::MalformedPdf(String::from(
            "expected xref table or /Type /XRef stream",
        )));
    };
    check_trailer_encrypt(&dict)?;
    let decoded = ctx.decode_stream(&dict, &raw)?;
    let w_arr = match dict_get(&dict, "W") {
        Some(PdfObj::Array(arr)) if arr.len() == 3 => arr,
        _ => {
            return Err(DocParseError::MalformedPdf(String::from(
                "invalid /W in /Type /XRef stream",
            )));
        }
    };
    let mut widths = [0usize; 3];
    for (idx, item) in w_arr.iter().enumerate() {
        let PdfObj::Int(w) = item else {
            return Err(DocParseError::MalformedPdf(String::from("non-int /W")));
        };
        if *w < 0 || *w > 8 {
            return Err(DocParseError::MalformedPdf(String::from(
                "invalid /W width",
            )));
        }
        if let Some(slot) = widths.get_mut(idx) {
            *slot = *w as usize;
        }
    }
    let stride = widths[0] + widths[1] + widths[2];
    if stride == 0 {
        return Err(DocParseError::MalformedPdf(String::from("zero /W stride")));
    }
    let size = match dict_get(&dict, "Size") {
        Some(PdfObj::Int(v)) if *v >= 0 => *v as u32,
        _ => 0,
    };
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    if let Some(PdfObj::Array(idx_arr)) = dict_get(&dict, "Index") {
        for pair in idx_arr.as_chunks::<2>().0 {
            if let (PdfObj::Int(s), PdfObj::Int(c)) = (&pair[0], &pair[1])
                && *s >= 0
                && *c >= 0
            {
                ranges.push((*s as u32, *c as u32));
            }
        }
    } else {
        ranges.push((0, size));
    }
    let mut cur = 0usize;
    for (start_num, count) in ranges {
        for i in 0..count {
            if cur + stride > decoded.len() {
                break;
            }
            let f0 = if widths[0] == 0 {
                1u64
            } else {
                read_be_uint(decoded.get(cur..cur + widths[0]).unwrap_or(&[]))
            };
            let f1 = read_be_uint(
                decoded
                    .get(cur + widths[0]..cur + widths[0] + widths[1])
                    .unwrap_or(&[]),
            );
            let f2 = read_be_uint(
                decoded
                    .get(cur + widths[0] + widths[1]..cur + stride)
                    .unwrap_or(&[]),
            );
            cur += stride;
            let obj_num = start_num + i;
            match f0 {
                1 => {
                    ctx.xref
                        .entry((obj_num, f2 as u16))
                        .or_insert(XrefEntry::Direct {
                            offset: f1 as usize,
                        });
                }
                2 => {
                    ctx.xref
                        .entry((obj_num, 0))
                        .or_insert(XrefEntry::Compressed {
                            objstm_num: f1 as u32,
                            index: f2 as usize,
                        });
                }
                _ => {}
            }
        }
    }
    let prev = match dict_get(&dict, "Prev") {
        Some(PdfObj::Int(v)) if *v >= 0 => usize::try_from(*v).ok(),
        _ => None,
    };
    Ok((dict, prev))
}

pub(super) fn load_objstm(
    ctx: &mut PdfContext<'_>,
    objstm_num: u32,
    visited: &mut FxHashSet<(u32, u16)>,
    depth: usize,
) -> Result<(), DocParseError> {
    if depth > MAX_PDF_OBJ_DEPTH {
        return Err(DocParseError::MalformedPdf(String::from(
            "PDF ObjStm depth exceeded",
        )));
    }
    if !visited.insert((objstm_num, 0)) {
        return Err(DocParseError::MalformedPdf(String::from(
            "cycle detected in PDF ObjStm /Extends",
        )));
    }
    let stm_obj = ctx.get_obj((objstm_num, 0), depth + 1)?;
    let PdfObj::Stream { dict, raw } = stm_obj else {
        return Err(DocParseError::MalformedPdf(String::from(
            "ObjStm is not a stream",
        )));
    };
    if let Some(PdfObj::Ref(ext_num, _)) = dict_get(&dict, "Extends") {
        let ext = *ext_num;
        if !ctx.objstm_cache.contains_key(&ext) {
            load_objstm(ctx, ext, visited, depth + 1)?;
        }
    }
    let n_objs = match dict_get(&dict, "N") {
        Some(PdfObj::Int(v)) if *v >= 0 => (*v as usize).min(65_536),
        _ => 0,
    };
    let first_off = match dict_get(&dict, "First") {
        Some(PdfObj::Int(v)) if *v >= 0 => *v as usize,
        _ => 0,
    };
    let decoded = ctx.decode_stream(&dict, &raw)?;
    let mut hpos = 0usize;
    let mut pairs = Vec::with_capacity(n_objs);
    for _ in 0..n_objs {
        let num_s = read_word(&decoded, &mut hpos);
        let off_s = read_word(&decoded, &mut hpos);
        if let (Ok(num), Ok(rel_off)) = (num_s.parse::<u32>(), off_s.parse::<usize>()) {
            pairs.push((num, rel_off));
        }
    }
    let mut entries = Vec::with_capacity(pairs.len());
    for (num, rel_off) in pairs {
        let mut opos = first_off.saturating_add(rel_off);
        let parsed = if opos < decoded.len() {
            parse_pdf_obj(&decoded, &mut opos, 0).unwrap_or(PdfObj::Null)
        } else {
            PdfObj::Null
        };
        entries.push((num, parsed));
    }
    ctx.objstm_cache.insert(objstm_num, entries);
    Ok(())
}
