use norma_core::fxhash::{FxHashMap, FxHashSet};

const PDF_DOC_EXT_128_159: [char; 32] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}',
    '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}',
    '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{0141}', '\u{0152}', '\u{0160}',
    '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFD}',
];

pub fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let rest = bytes.get(2..).unwrap_or(&[]);
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(bytes.get(3..).unwrap_or(&[])).into_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(char::from(b));
        } else if b < 0xA0 {
            let idx = usize::from(b - 0x80);
            out.push(PDF_DOC_EXT_128_159.get(idx).copied().unwrap_or('\u{FFFD}'));
        } else {
            out.push(char::from(b));
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct ToUnicodeCMap {
    map_1: FxHashMap<u8, String>,
    map_2: FxHashMap<u16, String>,
}

impl ToUnicodeCMap {
    pub fn is_empty(&self) -> bool {
        self.map_1.is_empty() && self.map_2.is_empty()
    }

    pub fn decode_bytes(&self, raw: &[u8]) -> String {
        if self.is_empty() {
            return decode_pdf_string_bytes(raw);
        }
        let mut out = String::with_capacity(raw.len());
        let mut i = 0usize;
        while i < raw.len() {
            if !self.map_2.is_empty() && i + 1 < raw.len() {
                let b0 = raw.get(i).copied().unwrap_or(0);
                let b1 = raw.get(i + 1).copied().unwrap_or(0);
                let code16 = u16::from_be_bytes([b0, b1]);
                if let Some(s) = self.map_2.get(&code16) {
                    out.push_str(s);
                    i += 2;
                    continue;
                }
                if self.map_1.is_empty() {
                    if b0 == 0 && b1 >= 0x20 {
                        out.push(char::from(b1));
                    }
                    i += 2;
                    continue;
                }
            }
            let b = raw.get(i).copied().unwrap_or(0);
            if let Some(s) = self.map_1.get(&b) {
                out.push_str(s);
            } else if (b.is_ascii() && !b.is_ascii_control()) || b >= 0xA0 {
                out.push(char::from(b));
            }
            i += 1;
        }
        out
    }

    fn insert_mapping(&mut self, src_bytes: &[u8], dst: String) {
        if dst.is_empty() {
            return;
        }
        if src_bytes.len() == 1 {
            if let Some(&k) = src_bytes.first() {
                self.map_1.insert(k, dst);
            }
        } else if src_bytes.len() == 2 {
            let k = u16::from_be_bytes([
                src_bytes.first().copied().unwrap_or(0),
                src_bytes.get(1).copied().unwrap_or(0),
            ]);
            self.map_2.insert(k, dst);
        }
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode_hex_token(raw_hex: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw_hex.len() / 2 + 1);
    let mut hi: Option<u8> = None;
    for &b in raw_hex {
        let Some(nib) = hex_nibble(b) else {
            continue;
        };
        if let Some(h) = hi.take() {
            out.push((h << 4) | nib);
        } else {
            hi = Some(nib);
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    out
}

fn decode_cmap_unicode_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.len() == 1 {
        return String::from(char::from(bytes.first().copied().unwrap_or(0)));
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

#[derive(Clone, Debug)]
enum CMapTok {
    Hex(Vec<u8>),
    LBracket,
    RBracket,
    Word(String),
}

fn tokenize_cmap(data: &[u8]) -> Vec<CMapTok> {
    let mut toks = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let b = data.get(i).copied().unwrap_or(0);
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < data.len() && data.get(i) != Some(&b'\n') {
                i += 1;
            }
            continue;
        }
        if b == b'<' {
            i += 1;
            let start = i;
            while i < data.len() && data.get(i) != Some(&b'>') {
                i += 1;
            }
            let hex = decode_hex_token(data.get(start..i).unwrap_or(&[]));
            toks.push(CMapTok::Hex(hex));
            if i < data.len() {
                i += 1;
            }
            continue;
        }
        if b == b'[' {
            toks.push(CMapTok::LBracket);
            i += 1;
            continue;
        }
        if b == b']' {
            toks.push(CMapTok::RBracket);
            i += 1;
            continue;
        }
        let start = i;
        while i < data.len() {
            let c = data.get(i).copied().unwrap_or(0);
            if c.is_ascii_whitespace() || matches!(c, b'<' | b'>' | b'[' | b']' | b'%') {
                break;
            }
            i += 1;
        }
        if let Some(word) = data.get(start..i) {
            toks.push(CMapTok::Word(String::from_utf8_lossy(word).into_owned()));
        }
    }
    toks
}

fn bytes_to_u32_be(bytes: &[u8]) -> u32 {
    let mut val = 0u32;
    for &b in bytes.iter().take(4) {
        val = (val << 8) | u32::from(b);
    }
    val
}

pub fn parse_tounicode_cmap(data: &[u8]) -> ToUnicodeCMap {
    let mut cmap = ToUnicodeCMap::default();
    let toks = tokenize_cmap(data);
    let mut i = 0usize;
    while i < toks.len() {
        match toks.get(i) {
            Some(CMapTok::Word(w)) if w == "beginbfchar" => {
                i += 1;
                while i + 1 < toks.len() {
                    if matches!(toks.get(i), Some(CMapTok::Word(end)) if end == "endbfchar") {
                        i += 1;
                        break;
                    }
                    if let (Some(CMapTok::Hex(src)), Some(CMapTok::Hex(dst))) =
                        (toks.get(i), toks.get(i + 1))
                    {
                        cmap.insert_mapping(src, decode_cmap_unicode_bytes(dst));
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            Some(CMapTok::Word(w)) if w == "beginbfrange" => {
                i += 1;
                while i < toks.len() {
                    if matches!(toks.get(i), Some(CMapTok::Word(end)) if end == "endbfrange") {
                        i += 1;
                        break;
                    }
                    let (Some(CMapTok::Hex(lo)), Some(CMapTok::Hex(hi))) =
                        (toks.get(i), toks.get(i + 1))
                    else {
                        i += 1;
                        continue;
                    };
                    let src_len = lo.len();
                    let lo_val = bytes_to_u32_be(lo);
                    let hi_val = bytes_to_u32_be(hi);
                    if hi_val < lo_val || hi_val - lo_val > 65_535 || !(1..=2).contains(&src_len) {
                        i += 3;
                        continue;
                    }
                    match toks.get(i + 2) {
                        Some(CMapTok::Hex(dst_start)) => {
                            let mut dst_buf = dst_start.clone();
                            let count = hi_val - lo_val;
                            for offset in 0..=count {
                                let code = lo_val + offset;
                                let src_bytes: Vec<u8> = if src_len == 1 {
                                    vec![code as u8]
                                } else {
                                    (code as u16).to_be_bytes().to_vec()
                                };
                                cmap.insert_mapping(
                                    &src_bytes,
                                    decode_cmap_unicode_bytes(&dst_buf),
                                );
                                if let Some(last) = dst_buf.last_mut() {
                                    *last = last.wrapping_add(1);
                                    if *last == 0 && dst_buf.len() >= 2 {
                                        let idx = dst_buf.len() - 2;
                                        if let Some(prev) = dst_buf.get_mut(idx) {
                                            *prev = prev.wrapping_add(1);
                                        }
                                    }
                                }
                            }
                            i += 3;
                        }
                        Some(CMapTok::LBracket) => {
                            let mut j = i + 3;
                            let mut code = lo_val;
                            while j < toks.len() {
                                match toks.get(j) {
                                    Some(CMapTok::RBracket) => {
                                        j += 1;
                                        break;
                                    }
                                    Some(CMapTok::Hex(dst)) if code <= hi_val => {
                                        let src_bytes: Vec<u8> = if src_len == 1 {
                                            vec![code as u8]
                                        } else {
                                            (code as u16).to_be_bytes().to_vec()
                                        };
                                        cmap.insert_mapping(
                                            &src_bytes,
                                            decode_cmap_unicode_bytes(dst),
                                        );
                                        code += 1;
                                        j += 1;
                                    }
                                    _ => j += 1,
                                }
                            }
                            i = j;
                        }
                        _ => i += 3,
                    }
                }
            }
            _ => i += 1,
        }
    }
    cmap
}

#[derive(Clone, Debug)]
pub struct PdfTextLine {
    pub text: String,
    pub font_size: f32,
}

#[derive(Clone, Debug, Default)]
pub struct PageExtractResult {
    pub lines: Vec<PdfTextLine>,
    pub image_do_count: usize,
    pub inline_image_count: usize,
}

#[derive(Clone, Debug)]
enum ContentTok {
    Name(String),
    Str(Vec<u8>),
    Num(f32),
    Array(Vec<ContentTok>),
    Op(String),
}

fn parse_pdf_literal_string(data: &[u8], pos: &mut usize) -> Vec<u8> {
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

fn skip_ws_and_comments(data: &[u8], pos: &mut usize) {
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

fn read_content_token(data: &[u8], pos: &mut usize, depth: usize) -> Option<ContentTok> {
    skip_ws_and_comments(data, pos);
    let b = *data.get(*pos)?;
    if b == b'(' {
        return Some(ContentTok::Str(parse_pdf_literal_string(data, pos)));
    }
    if b == b'<' {
        if data.get(*pos + 1) == Some(&b'<') {
            *pos += 2;
            let mut d = 1usize;
            while *pos < data.len() && d > 0 {
                if data.get(*pos) == Some(&b'<') && data.get(*pos + 1) == Some(&b'<') {
                    d += 1;
                    *pos += 2;
                } else if data.get(*pos) == Some(&b'>') && data.get(*pos + 1) == Some(&b'>') {
                    d -= 1;
                    *pos += 2;
                } else {
                    *pos += 1;
                }
            }
            return Some(ContentTok::Op(String::from("<<>>")));
        }
        *pos += 1;
        let start = *pos;
        while *pos < data.len() && data.get(*pos) != Some(&b'>') {
            *pos += 1;
        }
        let hex = decode_hex_token(data.get(start..*pos).unwrap_or(&[]));
        if *pos < data.len() {
            *pos += 1;
        }
        return Some(ContentTok::Str(hex));
    }
    if b == b'[' {
        *pos += 1;
        if depth >= 16 {
            return Some(ContentTok::Array(Vec::new()));
        }
        let mut items = Vec::new();
        while *pos < data.len() {
            skip_ws_and_comments(data, pos);
            if data.get(*pos) == Some(&b']') {
                *pos += 1;
                break;
            }
            if let Some(item) = read_content_token(data, pos, depth + 1) {
                items.push(item);
            } else {
                break;
            }
        }
        return Some(ContentTok::Array(items));
    }
    if b == b'/' {
        *pos += 1;
        let start = *pos;
        while *pos < data.len() {
            let c = data.get(*pos).copied().unwrap_or(0);
            if c.is_ascii_whitespace()
                || matches!(
                    c,
                    b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'%' | b'{' | b'}'
                )
            {
                break;
            }
            *pos += 1;
        }
        let name = String::from_utf8_lossy(data.get(start..*pos).unwrap_or(&[])).into_owned();
        return Some(ContentTok::Name(name));
    }
    let start = *pos;
    while *pos < data.len() {
        let c = data.get(*pos).copied().unwrap_or(0);
        if c.is_ascii_whitespace()
            || matches!(
                c,
                b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'%' | b'{' | b'}'
            )
        {
            break;
        }
        *pos += 1;
    }
    let word = String::from_utf8_lossy(data.get(start..*pos).unwrap_or(&[])).into_owned();
    if let Ok(num) = word.parse::<f32>() {
        Some(ContentTok::Num(num))
    } else {
        Some(ContentTok::Op(word))
    }
}

pub fn extract_page_text_and_images(
    stream_bytes: &[u8],
    font_cmaps: &FxHashMap<String, ToUnicodeCMap>,
    image_xobjects: &FxHashSet<String>,
) -> PageExtractResult {
    let mut res = PageExtractResult::default();
    let mut stack: Vec<ContentTok> = Vec::new();
    let mut active_font = String::new();
    let mut active_font_size = 12.0f32;
    let mut cur_line = String::new();
    let mut cur_line_size = 12.0f32;
    let mut last_tm_y: Option<f32> = None;

    let flush_line = |line: &mut String, size: f32, out: &mut Vec<PdfTextLine>| {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            out.push(PdfTextLine {
                text: trimmed.to_owned(),
                font_size: size,
            });
        }
        line.clear();
    };

    let decode_with_active = |raw: &[u8], font: &str| -> String {
        if let Some(cmap) = font_cmaps.get(font) {
            cmap.decode_bytes(raw)
        } else {
            decode_pdf_string_bytes(raw)
        }
    };

    let mut pos = 0usize;
    while let Some(tok) = read_content_token(stream_bytes, &mut pos, 0) {
        match tok {
            ContentTok::Op(op) => {
                match op.as_str() {
                    "BI" => {
                        res.inline_image_count += 1;
                        if let Some(id_rel) = stream_bytes
                            .get(pos..)
                            .and_then(|s| s.windows(2).position(|w| w == b"EI"))
                        {
                            pos += id_rel + 2;
                        }
                    }
                    "BT" => {
                        flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                        last_tm_y = None;
                    }
                    "ET" => {
                        flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                        last_tm_y = None;
                    }
                    "Tf" => {
                        if stack.len() >= 2 {
                            let sz_tok = stack.pop();
                            let fn_tok = stack.pop();
                            if let Some(ContentTok::Name(fname)) = fn_tok {
                                active_font = fname;
                            }
                            if let Some(ContentTok::Num(sz)) = sz_tok
                                && sz > 0.0
                            {
                                active_font_size = sz;
                                if cur_line.is_empty() {
                                    cur_line_size = sz;
                                }
                            }
                        }
                    }
                    "Td" | "TD" => {
                        if stack.len() >= 2 {
                            let ty = match stack.pop() {
                                Some(ContentTok::Num(v)) => v,
                                _ => 0.0,
                            };
                            let tx = match stack.pop() {
                                Some(ContentTok::Num(v)) => v,
                                _ => 0.0,
                            };
                            if ty.abs() > 0.5 {
                                flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                                cur_line_size = active_font_size;
                            } else if tx > 2.0 && !cur_line.is_empty() && !cur_line.ends_with(' ') {
                                cur_line.push(' ');
                            }
                        }
                    }
                    "T*" => {
                        flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                        cur_line_size = active_font_size;
                    }
                    "Tm" => {
                        if stack.len() >= 6
                            && let Some(ContentTok::Num(ty)) = stack.last()
                        {
                            let ty_val = *ty;
                            if let Some(prev_y) = last_tm_y
                                && (ty_val - prev_y).abs() > 1.5
                            {
                                flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                                cur_line_size = active_font_size;
                            }
                            last_tm_y = Some(ty_val);
                        }
                    }
                    "Tj" => {
                        if let Some(ContentTok::Str(raw)) = stack.pop() {
                            if cur_line.is_empty() {
                                cur_line_size = active_font_size;
                            }
                            cur_line.push_str(&decode_with_active(&raw, &active_font));
                        }
                    }
                    "'" => {
                        flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                        cur_line_size = active_font_size;
                        if let Some(ContentTok::Str(raw)) = stack.pop() {
                            cur_line.push_str(&decode_with_active(&raw, &active_font));
                        }
                    }
                    "\"" => {
                        flush_line(&mut cur_line, cur_line_size, &mut res.lines);
                        cur_line_size = active_font_size;
                        if let Some(ContentTok::Str(raw)) = stack.pop() {
                            cur_line.push_str(&decode_with_active(&raw, &active_font));
                        }
                    }
                    "TJ" => {
                        if let Some(ContentTok::Array(arr)) = stack.pop() {
                            if cur_line.is_empty() {
                                cur_line_size = active_font_size;
                            }
                            for item in arr {
                                match item {
                                    ContentTok::Str(raw) => {
                                        cur_line.push_str(&decode_with_active(&raw, &active_font));
                                    }
                                    ContentTok::Num(n)
                                        if n < -120.0
                                            && !cur_line.is_empty()
                                            && !cur_line.ends_with(' ') =>
                                    {
                                        cur_line.push(' ');
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "Do" => {
                        if let Some(ContentTok::Name(xname)) = stack.pop()
                            && image_xobjects.contains(&xname)
                        {
                            res.image_do_count += 1;
                        }
                    }
                    _ => {}
                }
                stack.clear();
            }
            other => {
                if stack.len() >= 64 {
                    stack.remove(0);
                }
                stack.push(other);
            }
        }
    }
    flush_line(&mut cur_line, cur_line_size, &mut res.lines);
    res
}
