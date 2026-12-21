use norma_core::CoreError;
use norma_core::compact_codec::inflate_deflate_bounded_prefix;

use super::types::{DocParseError, MAX_PDF_FILTER_CHAIN};

const MOD_ADLER: u32 = 65_521;

pub fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for chunk in data.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD_ADLER;
        s2 %= MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn decode_zlib_impl(
    src: &[u8],
    max_out: usize,
    allow_pdf_trailing_pad: bool,
) -> Result<Vec<u8>, DocParseError> {
    if src.len() < 6 {
        return Err(DocParseError::MalformedPdf(String::from(
            "truncated zlib stream",
        )));
    }
    let cmf = src.first().copied().unwrap_or(0);
    let flg = src.get(1).copied().unwrap_or(0);
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 {
        return Err(DocParseError::MalformedPdf(String::from(
            "unsupported zlib compression method or window",
        )));
    }
    let check = u16::from(cmf) * 256 + u16::from(flg);
    if !check.is_multiple_of(31) {
        return Err(DocParseError::MalformedPdf(String::from(
            "invalid zlib header checksum",
        )));
    }
    if (flg & 0x20) != 0 {
        return Err(DocParseError::MalformedPdf(String::from(
            "zlib preset dictionary FDICT is rejected",
        )));
    }
    let deflate_src = src
        .get(2..)
        .ok_or_else(|| DocParseError::MalformedPdf(String::from("invalid zlib slice")))?;

    let (out, consumed) = match inflate_deflate_bounded_prefix(deflate_src, max_out) {
        Ok(v) => v,
        Err(CoreError::InvalidInput(msg)) if msg.contains("max_out") => {
            return Err(DocParseError::DecompressLimitExceeded { max: max_out });
        }
        Err(err) => return Err(DocParseError::Codec(err)),
    };
    let adler_start = 2usize
        .checked_add(consumed)
        .ok_or_else(|| DocParseError::MalformedPdf(String::from("zlib adler32 offset overflow")))?;
    let adler_end = adler_start
        .checked_add(4)
        .ok_or_else(|| DocParseError::MalformedPdf(String::from("zlib adler32 end overflow")))?;
    let adler_slice = src
        .get(adler_start..adler_end)
        .ok_or_else(|| DocParseError::MalformedPdf(String::from("missing zlib adler32")))?;
    let expected_arr: [u8; 4] = adler_slice
        .try_into()
        .map_err(|_| DocParseError::MalformedPdf(String::from("invalid zlib adler32 length")))?;
    let expected_adler = u32::from_be_bytes(expected_arr);
    let trailing = src.get(adler_end..).unwrap_or(&[]);
    if !trailing.is_empty() {
        let valid_pad = allow_pdf_trailing_pad
            && trailing
                .iter()
                .all(|&b| matches!(b, b'\r' | b'\n' | b' ' | b'\t' | 0));
        if !valid_pad {
            return Err(DocParseError::MalformedPdf(String::from(
                "trailing data after zlib stream",
            )));
        }
    }
    let actual_adler = adler32(&out);
    if actual_adler != expected_adler {
        return Err(DocParseError::MalformedPdf(String::from(
            "zlib adler32 checksum mismatch",
        )));
    }
    Ok(out)
}

pub fn decode_zlib_bounded(src: &[u8], max_out: usize) -> Result<Vec<u8>, DocParseError> {
    decode_zlib_impl(src, max_out, false)
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode_ascii_hex(src: &[u8], max_out: usize) -> Result<Vec<u8>, DocParseError> {
    let mut out = Vec::with_capacity((src.len() / 2).min(max_out));
    let mut high: Option<u8> = None;
    for &b in src {
        if b == b'>' {
            break;
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        let nib = hex_val(b).ok_or_else(|| {
            DocParseError::MalformedPdf(String::from("invalid ASCIIHexDecode byte"))
        })?;
        if let Some(hi) = high.take() {
            if out.len() >= max_out {
                return Err(DocParseError::DecompressLimitExceeded { max: max_out });
            }
            out.push((hi << 4) | nib);
        } else {
            high = Some(nib);
        }
    }
    if let Some(hi) = high {
        if out.len() >= max_out {
            return Err(DocParseError::DecompressLimitExceeded { max: max_out });
        }
        out.push(hi << 4);
    }
    Ok(out)
}

pub fn decode_ascii85(src: &[u8], max_out: usize) -> Result<Vec<u8>, DocParseError> {
    let mut out = Vec::with_capacity(src.len().min(max_out));
    let mut tuple = [0u32; 5];
    let mut count = 0usize;
    let mut i = 0usize;
    if src.starts_with(b"<~") {
        i = 2;
    }
    while i < src.len() {
        let b = src.get(i).copied().unwrap_or(0);
        if b == b'~' && src.get(i + 1) == Some(&b'>') {
            break;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'z' {
            if count != 0 {
                return Err(DocParseError::MalformedPdf(String::from(
                    "misplaced z in ASCII85Decode",
                )));
            }
            if out.len().saturating_add(4) > max_out {
                return Err(DocParseError::DecompressLimitExceeded { max: max_out });
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            i += 1;
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(DocParseError::MalformedPdf(String::from(
                "invalid ASCII85Decode character",
            )));
        }
        if let Some(slot) = tuple.get_mut(count) {
            *slot = u32::from(b - b'!');
        }
        count += 1;
        if count == 5 {
            let mut acc = 0u64;
            for &d in &tuple {
                acc = acc * 85 + u64::from(d);
            }
            let word = u32::try_from(acc).map_err(|_| {
                DocParseError::MalformedPdf(String::from("ASCII85Decode tuple overflow"))
            })?;
            if out.len().saturating_add(4) > max_out {
                return Err(DocParseError::DecompressLimitExceeded { max: max_out });
            }
            out.extend_from_slice(&word.to_be_bytes());
            count = 0;
        }
        i += 1;
    }
    if count > 0 {
        if count == 1 {
            return Err(DocParseError::MalformedPdf(String::from(
                "truncated final ASCII85Decode tuple",
            )));
        }
        for j in count..5 {
            if let Some(slot) = tuple.get_mut(j) {
                *slot = 84;
            }
        }
        let mut acc = 0u64;
        for &d in &tuple {
            acc = acc * 85 + u64::from(d);
        }
        let word = u32::try_from(acc).map_err(|_| {
            DocParseError::MalformedPdf(String::from("ASCII85Decode final tuple overflow"))
        })?;
        let bytes = word.to_be_bytes();
        let take = count - 1;
        if out.len().saturating_add(take) > max_out {
            return Err(DocParseError::DecompressLimitExceeded { max: max_out });
        }
        if let Some(slice) = bytes.get(..take) {
            out.extend_from_slice(slice);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug)]
pub struct PngPredictorParams {
    pub predictor: u16,
    pub columns: usize,
    pub colors: usize,
    pub bpc: usize,
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a_i = i32::from(a);
    let b_i = i32::from(b);
    let c_i = i32::from(c);
    let p = a_i + b_i - c_i;
    let pa = (p - a_i).abs();
    let pb = (p - b_i).abs();
    let pc = (p - c_i).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

pub fn apply_png_predictor(
    data: &[u8],
    params: PngPredictorParams,
    max_out: usize,
) -> Result<Vec<u8>, DocParseError> {
    if params.predictor <= 1 {
        if data.len() > max_out {
            return Err(DocParseError::DecompressLimitExceeded { max: max_out });
        }
        return Ok(data.to_vec());
    }
    if !(10..=15).contains(&params.predictor) {
        return Err(DocParseError::MalformedPdf(format!(
            "unsupported PDF stream predictor {}",
            params.predictor
        )));
    }
    let colors = params.colors.max(1);
    let bpc = params.bpc.max(1);
    let columns = params.columns.max(1);
    let bits_per_pixel = colors.saturating_mul(bpc);
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    let row_bytes = columns.saturating_mul(bits_per_pixel).div_ceil(8);
    let stride = row_bytes.saturating_add(1);
    if row_bytes == 0 || !data.len().is_multiple_of(stride) {
        return Err(DocParseError::MalformedPdf(String::from(
            "PNG predictor stream length mismatch",
        )));
    }
    let rows = data.len() / stride;
    let total_out = rows.saturating_mul(row_bytes);
    if total_out > max_out {
        return Err(DocParseError::DecompressLimitExceeded { max: max_out });
    }
    let mut out = Vec::with_capacity(total_out);
    let mut prev_row = vec![0u8; row_bytes];
    let mut cur_row = vec![0u8; row_bytes];

    for r in 0..rows {
        let row_start = r * stride;
        let filter = data.get(row_start).copied().unwrap_or(0);
        let payload = data
            .get(row_start + 1..row_start + stride)
            .ok_or_else(|| DocParseError::MalformedPdf(String::from("truncated predictor row")))?;
        for x in 0..row_bytes {
            let raw = payload.get(x).copied().unwrap_or(0);
            let left = if x >= bpp {
                cur_row.get(x - bpp).copied().unwrap_or(0)
            } else {
                0
            };
            let up = prev_row.get(x).copied().unwrap_or(0);
            let up_left = if x >= bpp {
                prev_row.get(x - bpp).copied().unwrap_or(0)
            } else {
                0
            };
            let val = match filter {
                0 => raw,
                1 => raw.wrapping_add(left),
                2 => raw.wrapping_add(up),
                3 => raw.wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => raw.wrapping_add(paeth_predictor(left, up, up_left)),
                _ => {
                    return Err(DocParseError::MalformedPdf(format!(
                        "invalid PNG row filter {filter}"
                    )));
                }
            };
            if let Some(slot) = cur_row.get_mut(x) {
                *slot = val;
            }
        }
        out.extend_from_slice(&cur_row);
        std::mem::swap(&mut prev_row, &mut cur_row);
    }
    Ok(out)
}

pub fn decode_pdf_stream_filters(
    raw: &[u8],
    filters: &[String],
    predictor: Option<PngPredictorParams>,
    max_out: usize,
) -> Result<Vec<u8>, DocParseError> {
    if filters.len() > MAX_PDF_FILTER_CHAIN {
        return Err(DocParseError::MalformedPdf(format!(
            "PDF filter chain length {} exceeds max {}",
            filters.len(),
            MAX_PDF_FILTER_CHAIN
        )));
    }
    if raw.len() > max_out && filters.is_empty() {
        return Err(DocParseError::DecompressLimitExceeded { max: max_out });
    }
    let mut cur = raw.to_vec();
    for flt in filters {
        cur = match flt.as_str() {
            "FlateDecode" | "Fl" => decode_zlib_impl(&cur, max_out, true)?,
            "ASCIIHexDecode" | "AHx" => decode_ascii_hex(&cur, max_out)?,
            "ASCII85Decode" | "A85" => decode_ascii85(&cur, max_out)?,
            other => {
                return Err(DocParseError::MalformedPdf(format!(
                    "unsupported PDF stream filter /{other}"
                )));
            }
        };
    }
    if let Some(pred) = predictor {
        cur = apply_png_predictor(&cur, pred, max_out)?;
    }
    Ok(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_stored_zlib(payload: &[u8]) -> Vec<u8> {
        let len = u16::try_from(payload.len()).expect("test payload fits u16");
        let nlen = !len;
        let mut out = Vec::with_capacity(2 + 1 + 4 + payload.len() + 4);
        out.extend_from_slice(&[0x78, 0x01]);
        out.push(0x01);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(payload);
        out.extend_from_slice(&adler32(payload).to_be_bytes());
        out
    }

    #[test]
    fn decode_zlib_accepts_trailing_crlf_and_padding_bytes() {
        let payload = b"BT /F1 12 Tf (Norma PDF stream payload) Tj ET";
        let base = build_stored_zlib(payload);

        let exact = decode_zlib_bounded(&base, 1024).expect("exact zlib stream");
        assert_eq!(exact, payload);

        let mut with_crlf = base.clone();
        with_crlf.extend_from_slice(b"\r\n");
        let decoded_crlf =
            decode_pdf_stream_filters(&with_crlf, &[String::from("FlateDecode")], None, 1024)
                .expect("zlib stream with trailing CRLF");
        assert_eq!(decoded_crlf, payload);

        let mut with_padding = base.clone();
        with_padding.extend_from_slice(b"\r\n\0\0   \n");
        let decoded_pad =
            decode_pdf_stream_filters(&with_padding, &[String::from("FlateDecode")], None, 1024)
                .expect("PDF FlateDecode stream with trailing CRLF and padding bytes");
        assert_eq!(decoded_pad, payload);

        let mut with_garbage = base.clone();
        with_garbage.extend_from_slice(b"\r\nJUNK");
        assert!(matches!(
            decode_pdf_stream_filters(&with_garbage, &[String::from("FlateDecode")], None, 1024),
            Err(DocParseError::MalformedPdf(_))
        ));

        let mut bad_adler = base.clone();
        let last = bad_adler.len() - 1;
        bad_adler[last] ^= 0xFF;
        bad_adler.extend_from_slice(b"\r\n");
        assert!(matches!(
            decode_pdf_stream_filters(&bad_adler, &[String::from("FlateDecode")], None, 1024),
            Err(DocParseError::MalformedPdf(_))
        ));

        let truncated = &base[..base.len() - 1];
        assert!(matches!(
            decode_zlib_bounded(truncated, 1024),
            Err(DocParseError::MalformedPdf(_))
        ));
    }
}
