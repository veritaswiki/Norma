use norma_core::fxhash::{FxHashMap, FxHashSet};

use super::pdf_cmap::decode_hex_token;
use super::pdf_xref::{load_objstm, parse_xref_at};
use super::pdf_zlib::{PngPredictorParams, decode_pdf_stream_filters};
use super::types::{
    DocParseError, MAX_PDF_OBJ_DEPTH, MAX_PDF_STREAM_RAW_BYTES, MAX_PDF_TOTAL_DECOMPRESSED_BYTES,
    MAX_PDF_XREF_HOPS,
};

#[derive(Clone, Debug)]
pub enum PdfObj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<PdfObj>),
    Dict(Vec<(String, PdfObj)>),
    Ref(u32, u16),
    Stream {
        dict: Vec<(String, PdfObj)>,
        raw: Vec<u8>,
    },
}

pub fn dict_get<'a>(dict: &'a [(String, PdfObj)], key: &str) -> Option<&'a PdfObj> {
    dict.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

#[derive(Clone, Copy, Debug)]
pub(super) enum XrefEntry {
    Direct { offset: usize },
    Compressed { objstm_num: u32, index: usize },
}

pub struct PdfContext<'a> {
    pub(super) data: &'a [u8],
    pub(super) xref: FxHashMap<(u32, u16), XrefEntry>,
    pub(super) objstm_cache: FxHashMap<u32, Vec<(u32, PdfObj)>>,
    pub root_ref: (u32, u16),
    pub info_ref: Option<(u32, u16)>,
    total_decompressed: usize,
}

pub(super) fn skip_ws(data: &[u8], pos: &mut usize) {
    while *pos < data.len() {
        let b = data.get(*pos).copied().unwrap_or(0);
        if b.is_ascii_whitespace() || b == 0 {
            *pos += 1;
        } else if b == b'%' {
            while *pos < data.len() && !matches!(data.get(*pos), Some(&b'\n' | &b'\r')) {
                *pos += 1;
            }
        } else {
            break;
        }
    }
}

fn is_delim(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

pub(super) fn read_word(data: &[u8], pos: &mut usize) -> String {
    skip_ws(data, pos);
    let start = *pos;
    while *pos < data.len() && !is_delim(data.get(*pos).copied().unwrap_or(0)) {
        *pos += 1;
    }
    String::from_utf8_lossy(data.get(start..*pos).unwrap_or(&[])).into_owned()
}

fn parse_literal_str(data: &[u8], pos: &mut usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut depth = 1usize;
    *pos += 1;
    while *pos < data.len() && depth > 0 {
        let b = data.get(*pos).copied().unwrap_or(0);
        *pos += 1;
        match b {
            b'(' => {
                depth += 1;
                out.push(b);
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(b);
                }
            }
            b'\\' => {
                let esc = data.get(*pos).copied().unwrap_or(0);
                *pos += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    b'(' | b')' | b'\\' => out.push(esc),
                    b'\r' => {
                        if data.get(*pos) == Some(&b'\n') {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut oct = esc - b'0';
                        for _ in 0..2 {
                            if let Some(&d) = data.get(*pos)
                                && (b'0'..=b'7').contains(&d)
                            {
                                oct = oct.wrapping_mul(8).wrapping_add(d - b'0');
                                *pos += 1;
                            } else {
                                break;
                            }
                        }
                        out.push(oct);
                    }
                    _ => out.push(esc),
                }
            }
            _ => out.push(b),
        }
    }
    out
}

fn parse_name(data: &[u8], pos: &mut usize) -> String {
    *pos += 1;
    let mut out = Vec::new();
    while *pos < data.len() && !is_delim(data.get(*pos).copied().unwrap_or(0)) {
        let b = data.get(*pos).copied().unwrap_or(0);
        if b == b'#'
            && let Some(hslice) = data.get(*pos + 1..*pos + 3)
            && let Some(&decoded) = decode_hex_token(hslice).first()
        {
            out.push(decoded);
            *pos += 3;
            continue;
        }
        out.push(b);
        *pos += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_pdf_obj(data: &[u8], pos: &mut usize, depth: usize) -> Result<PdfObj, DocParseError> {
    if depth > MAX_PDF_OBJ_DEPTH {
        return Err(DocParseError::MalformedPdf(String::from(
            "PDF object nesting depth exceeded",
        )));
    }
    skip_ws(data, pos);
    let b = *data
        .get(*pos)
        .ok_or_else(|| DocParseError::MalformedPdf(String::from("unexpected EOF in PDF object")))?;
    match b {
        b'(' => Ok(PdfObj::Str(parse_literal_str(data, pos))),
        b'/' => Ok(PdfObj::Name(parse_name(data, pos))),
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws(data, pos);
                if *pos >= data.len() {
                    return Err(DocParseError::MalformedPdf(String::from(
                        "unterminated array",
                    )));
                }
                if data.get(*pos) == Some(&b']') {
                    *pos += 1;
                    break;
                }
                items.push(parse_pdf_obj(data, pos, depth + 1)?);
            }
            Ok(PdfObj::Array(items))
        }
        b'<' => {
            if data.get(*pos + 1) == Some(&b'<') {
                *pos += 2;
                let mut pairs = Vec::new();
                loop {
                    skip_ws(data, pos);
                    if *pos >= data.len() {
                        return Err(DocParseError::MalformedPdf(String::from(
                            "unterminated dictionary",
                        )));
                    }
                    if data.get(*pos) == Some(&b'>') && data.get(*pos + 1) == Some(&b'>') {
                        *pos += 2;
                        break;
                    }
                    if data.get(*pos) != Some(&b'/') {
                        return Err(DocParseError::MalformedPdf(String::from(
                            "expected /Key in PDF dictionary",
                        )));
                    }
                    let key = parse_name(data, pos);
                    let val = parse_pdf_obj(data, pos, depth + 1)?;
                    pairs.push((key, val));
                }
                Ok(PdfObj::Dict(pairs))
            } else {
                *pos += 1;
                let start = *pos;
                while *pos < data.len() && data.get(*pos) != Some(&b'>') {
                    *pos += 1;
                }
                let hex = decode_hex_token(data.get(start..*pos).unwrap_or(&[]));
                if *pos < data.len() {
                    *pos += 1;
                }
                Ok(PdfObj::Str(hex))
            }
        }
        _ => {
            let word = read_word(data, pos);
            match word.as_str() {
                "null" => Ok(PdfObj::Null),
                "true" => Ok(PdfObj::Bool(true)),
                "false" => Ok(PdfObj::Bool(false)),
                _ => {
                    if let Ok(num) = word.parse::<i64>() {
                        if num >= 0 {
                            let saved = *pos;
                            let gen_word = read_word(data, pos);
                            let r_word = read_word(data, pos);
                            if r_word == "R"
                                && let Ok(gen_num) = gen_word.parse::<u16>()
                                && let Ok(obj_num) = u32::try_from(num)
                            {
                                return Ok(PdfObj::Ref(obj_num, gen_num));
                            }
                            *pos = saved;
                        }
                        Ok(PdfObj::Int(num))
                    } else if let Ok(real) = word.parse::<f64>() {
                        Ok(PdfObj::Real(real))
                    } else {
                        Err(DocParseError::MalformedPdf(format!(
                            "unexpected PDF token '{word}'"
                        )))
                    }
                }
            }
        }
    }
}

fn find_last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn find_first_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub(super) fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in bytes {
        val = (val << 8) | u64::from(b);
    }
    val
}

pub(super) fn parse_indirect_obj_at(data: &[u8], offset: usize) -> Result<PdfObj, DocParseError> {
    let mut pos = offset;
    let _obj_num = read_word(data, &mut pos);
    let _gen_num = read_word(data, &mut pos);
    let kw = read_word(data, &mut pos);
    if kw != "obj" {
        return Err(DocParseError::MalformedPdf(format!(
            "expected 'obj' at offset {offset}, got '{kw}'"
        )));
    }
    let val = parse_pdf_obj(data, &mut pos, 0)?;
    if let PdfObj::Dict(dict) = val {
        let saved = pos;
        let maybe_stream = read_word(data, &mut pos);
        if maybe_stream == "stream" {
            if data.get(pos) == Some(&b'\r') && data.get(pos + 1) == Some(&b'\n') {
                pos += 2;
            } else if matches!(data.get(pos), Some(&b'\n' | &b'\r')) {
                pos += 1;
            }
            let stream_start = pos;
            let raw_slice = if let Some(PdfObj::Int(len_i)) = dict_get(&dict, "Length")
                && *len_i >= 0
                && let Ok(len_u) = usize::try_from(*len_i)
                && stream_start.saturating_add(len_u) <= data.len()
            {
                data.get(stream_start..stream_start + len_u).unwrap_or(&[])
            } else if let Some(end_rel) =
                find_first_subslice(data.get(stream_start..).unwrap_or(&[]), b"endstream")
            {
                let mut slice = data
                    .get(stream_start..stream_start + end_rel)
                    .unwrap_or(&[]);
                if let Some(s) = slice.strip_suffix(b"\r\n") {
                    slice = s;
                } else if let Some(s) = slice.strip_suffix(b"\n") {
                    slice = s;
                } else if let Some(s) = slice.strip_suffix(b"\r") {
                    slice = s;
                }
                slice
            } else {
                return Err(DocParseError::MalformedPdf(String::from(
                    "unterminated PDF stream",
                )));
            };
            if raw_slice.len() > MAX_PDF_STREAM_RAW_BYTES {
                return Err(DocParseError::DecompressLimitExceeded {
                    max: MAX_PDF_STREAM_RAW_BYTES,
                });
            }
            return Ok(PdfObj::Stream {
                dict,
                raw: raw_slice.to_vec(),
            });
        }
        let _ = saved;
        return Ok(PdfObj::Dict(dict));
    }
    Ok(val)
}

pub(super) fn check_trailer_encrypt(dict: &[(String, PdfObj)]) -> Result<(), DocParseError> {
    if let Some(enc) = dict_get(dict, "Encrypt")
        && !matches!(enc, PdfObj::Null)
    {
        return Err(DocParseError::EncryptedPdf);
    }
    Ok(())
}

fn extract_filter_list(dict: &[(String, PdfObj)]) -> Vec<String> {
    match dict_get(dict, "Filter") {
        Some(PdfObj::Name(n)) => vec![n.clone()],
        Some(PdfObj::Array(arr)) => arr
            .iter()
            .filter_map(|item| match item {
                PdfObj::Name(n) => Some(n.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_predictor_params(dict: &[(String, PdfObj)]) -> Option<PngPredictorParams> {
    let parms = match dict_get(dict, "DecodeParms") {
        Some(PdfObj::Dict(d)) => Some(d),
        Some(PdfObj::Array(arr)) => arr.iter().find_map(|item| match item {
            PdfObj::Dict(d) => Some(d),
            _ => None,
        }),
        _ => None,
    }?;
    let predictor = match dict_get(parms, "Predictor") {
        Some(PdfObj::Int(v)) => u16::try_from(*v).unwrap_or(1),
        _ => 1,
    };
    if predictor <= 1 {
        return None;
    }
    let columns = match dict_get(parms, "Columns") {
        Some(PdfObj::Int(v)) if *v > 0 => *v as usize,
        _ => 1,
    };
    let colors = match dict_get(parms, "Colors") {
        Some(PdfObj::Int(v)) if *v > 0 => *v as usize,
        _ => 1,
    };
    let bpc = match dict_get(parms, "BitsPerComponent") {
        Some(PdfObj::Int(v)) if *v > 0 => *v as usize,
        _ => 8,
    };
    Some(PngPredictorParams {
        predictor,
        columns,
        colors,
        bpc,
    })
}

impl<'a> PdfContext<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self, DocParseError> {
        let header_win = data.get(..data.len().min(1024)).unwrap_or(&[]);
        if find_first_subslice(header_win, b"%PDF-").is_none() {
            return Err(DocParseError::MalformedPdf(String::from(
                "missing %PDF- header within first 1024 bytes",
            )));
        }
        let tail_start = data.len().saturating_sub(1024);
        let tail = data.get(tail_start..).unwrap_or(&[]);
        let sx_rel = find_last_subslice(tail, b"startxref").ok_or_else(|| {
            DocParseError::MalformedPdf(String::from("missing startxref in trailing 1024 bytes"))
        })?;
        let mut sx_pos = tail_start + sx_rel + "startxref".len();
        let start_offset_str = read_word(data, &mut sx_pos);
        let start_offset = start_offset_str.parse::<usize>().map_err(|_| {
            DocParseError::MalformedPdf(format!("invalid startxref offset '{start_offset_str}'"))
        })?;

        let mut ctx = Self {
            data,
            xref: FxHashMap::default(),
            objstm_cache: FxHashMap::default(),
            root_ref: (0, 0),
            info_ref: None,
            total_decompressed: 0,
        };
        let mut visited_xrefs = FxHashSet::default();
        let mut cur_offset = Some(start_offset);
        let mut hops = 0usize;
        let mut root_found: Option<(u32, u16)> = None;

        while let Some(off) = cur_offset {
            hops += 1;
            if hops > MAX_PDF_XREF_HOPS {
                return Err(DocParseError::MalformedPdf(String::from(
                    "PDF /Prev xref chain exceeded limit",
                )));
            }
            if !visited_xrefs.insert(off) {
                return Err(DocParseError::MalformedPdf(String::from(
                    "cycle detected in PDF xref /Prev chain",
                )));
            }
            if off >= data.len() {
                return Err(DocParseError::MalformedPdf(String::from(
                    "xref offset out of bounds",
                )));
            }
            let (trailer_dict, prev_off) = parse_xref_at(&mut ctx, off)?;
            check_trailer_encrypt(&trailer_dict)?;
            if root_found.is_none()
                && let Some(PdfObj::Ref(num, gen_num)) = dict_get(&trailer_dict, "Root")
            {
                root_found = Some((*num, *gen_num));
            }
            if ctx.info_ref.is_none()
                && let Some(PdfObj::Ref(num, gen_num)) = dict_get(&trailer_dict, "Info")
            {
                ctx.info_ref = Some((*num, *gen_num));
            }
            cur_offset = prev_off;
        }

        ctx.root_ref = root_found.ok_or_else(|| {
            DocParseError::MalformedPdf(String::from("missing /Root in PDF trailer"))
        })?;
        Ok(ctx)
    }

    pub fn decode_stream(
        &mut self,
        dict: &[(String, PdfObj)],
        raw: &[u8],
    ) -> Result<Vec<u8>, DocParseError> {
        let remaining = MAX_PDF_TOTAL_DECOMPRESSED_BYTES.saturating_sub(self.total_decompressed);
        let max_out = remaining.min(MAX_PDF_STREAM_RAW_BYTES);
        if max_out == 0 {
            return Err(DocParseError::DecompressLimitExceeded {
                max: MAX_PDF_TOTAL_DECOMPRESSED_BYTES,
            });
        }
        let filters = extract_filter_list(dict);
        let predictor = extract_predictor_params(dict);
        let out = decode_pdf_stream_filters(raw, &filters, predictor, max_out)?;
        self.total_decompressed = self.total_decompressed.saturating_add(out.len());
        if self.total_decompressed > MAX_PDF_TOTAL_DECOMPRESSED_BYTES {
            return Err(DocParseError::DecompressLimitExceeded {
                max: MAX_PDF_TOTAL_DECOMPRESSED_BYTES,
            });
        }
        Ok(out)
    }

    pub fn get_obj(&mut self, id: (u32, u16), depth: usize) -> Result<PdfObj, DocParseError> {
        if depth > MAX_PDF_OBJ_DEPTH {
            return Err(DocParseError::MalformedPdf(String::from(
                "PDF indirect reference depth exceeded",
            )));
        }
        let Some(&entry) = self.xref.get(&id) else {
            return Ok(PdfObj::Null);
        };
        match entry {
            XrefEntry::Direct { offset } => parse_indirect_obj_at(self.data, offset),
            XrefEntry::Compressed { objstm_num, index } => {
                if !self.objstm_cache.contains_key(&objstm_num) {
                    let mut visited = FxHashSet::default();
                    load_objstm(self, objstm_num, &mut visited, depth + 1)?;
                }
                if let Some(entries) = self.objstm_cache.get(&objstm_num) {
                    if let Some((_, obj)) = entries.get(index) {
                        return Ok(obj.clone());
                    }
                    if let Some((_, obj)) = entries.iter().find(|(num, _)| *num == id.0) {
                        return Ok(obj.clone());
                    }
                }
                Ok(PdfObj::Null)
            }
        }
    }

    pub fn resolve(&mut self, obj: PdfObj, depth: usize) -> Result<PdfObj, DocParseError> {
        if depth > MAX_PDF_OBJ_DEPTH {
            return Err(DocParseError::MalformedPdf(String::from(
                "PDF resolve depth exceeded",
            )));
        }
        match obj {
            PdfObj::Ref(num, gen_num) => {
                let target = self.get_obj((num, gen_num), depth + 1)?;
                self.resolve(target, depth + 1)
            }
            other => Ok(other),
        }
    }
}
