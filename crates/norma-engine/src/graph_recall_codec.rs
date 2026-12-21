use norma_core::compact_codec::{read_u64_leb128, write_u64_leb128};
use norma_core::fxhash::FxHashMap;

use super::NativeGraphRecall;
use crate::bitemporal::BitemporalIntervalTree;
use crate::bm25f::{
    BM25F_DEFAULT_AVG_Q8, BM25F_DEFAULT_INV_AVG_Q16, NUM_BM25F_FIELDS, compute_avg_field_lens_q8,
    compute_inv_avg_field_lens_q16, compute_norm_teb_q8,
};
use crate::error::{EngineError, EngineResult};
use crate::hyperedge::{HyperEdgeCsr, HyperEdgeRecord};
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::postings::PostingsIndex;
use crate::relation_state::RelationStateIndex;
use crate::sym_table::{SymId, SymTable};
use crate::turn_chain::TurnAdjacencyIndex;

impl NativeGraphRecall {
    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(512);
        w.write_bytes(&self.sym.encode()?)?;
        w.write_bytes(&self.relation_state.encode()?)?;
        w.write_bytes(&self.turn_chain.encode()?)?;
        w.write_bytes(&self.fwd_csr.encode()?)?;
        w.write_bytes(&self.rev_csr.encode()?)?;
        w.write_bytes(&self.postings.encode()?)?;
        w.write_len(self.raw_edges.len())?;
        let mut eb = Vec::with_capacity(self.raw_edges.len().saturating_mul(16));
        for edge in &self.raw_edges {
            edge.encode_into(&mut eb);
        }
        w.write_bytes(&eb)?;
        w.write_len(self.doc_lengths.len())?;
        for &dl in &self.doc_lengths {
            w.write_u32(dl);
        }
        w.write_u32(self.avg_doc_len_q8);
        w.write_len(self.node_degree.len())?;
        for &deg in &self.node_degree {
            w.write_u32(deg);
        }
        match &self.active_bits {
            Some(bits) => {
                w.write_u8(1);
                w.write_len(bits.len())?;
                for &word in bits {
                    w.write_u64(word);
                }
            }
            None => w.write_u8(0),
        }
        w.write_len(self.indexed_terms.len())?;
        for &tid in &self.indexed_terms {
            w.write_u32(tid.0);
        }
        w.write_len(self.term_max_q16.len())?;
        for (&tid, &mx) in &self.term_max_q16 {
            w.write_u32(tid);
            w.write_u32(mx);
        }
        w.write_bytes(&self.bitemporal.encode()?)?;
        w.write_bytes(&encode_field_lens(&self.field_lens))?;
        Ok(w.into_bytes())
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        let mut r = BinaryReader::new(bytes);
        let sym = SymTable::decode(&r.read_bytes()?)?;
        let relation_state = RelationStateIndex::decode(&r.read_bytes()?)?;
        let turn_chain = TurnAdjacencyIndex::decode(&r.read_bytes()?)?;
        let fwd_csr = HyperEdgeCsr::decode(&r.read_bytes()?)?;
        let rev_csr = HyperEdgeCsr::decode(&r.read_bytes()?)?;
        let mut postings = PostingsIndex::decode(&r.read_bytes()?)?;
        let raw_count = r.read_len(0)?;
        let raw_bytes = r.read_bytes()?;
        let mut raw_edges = Vec::with_capacity(raw_count);
        for i in 0..raw_count {
            raw_edges.push(HyperEdgeRecord::decode_at(&raw_bytes, i * 16)?);
        }
        let dl_len = r.read_len(1)?;
        let mut doc_lengths = Vec::with_capacity(dl_len);
        for _ in 0..dl_len {
            doc_lengths.push(r.read_u32()?);
        }
        let avg_doc_len_q8 = r.read_u32()?;
        let deg_len = r.read_len(1)?;
        let mut node_degree = Vec::with_capacity(deg_len);
        for _ in 0..deg_len {
            node_degree.push(r.read_u32()?);
        }
        let active_bits = match r.read_u8()? {
            0 => None,
            1 => {
                let n = r.read_len(1)?;
                let mut bits = Vec::with_capacity(n);
                for _ in 0..n {
                    bits.push(r.read_u64()?);
                }
                Some(bits)
            }
            other => {
                return Err(crate::error::EngineError::Codec(format!(
                    "invalid active_bits tag {other}"
                )));
            }
        };
        let it_len = r.read_len(1)?;
        let mut indexed_terms = Vec::with_capacity(it_len);
        for _ in 0..it_len {
            indexed_terms.push(SymId(r.read_u32()?));
        }
        let tm_len = r.read_len(2)?;
        let mut term_max_q16 = FxHashMap::with_capacity_and_hasher(tm_len, Default::default());
        for _ in 0..tm_len {
            term_max_q16.insert(r.read_u32()?, r.read_u32()?);
        }
        let bitemporal = if r.remaining() > 0 {
            BitemporalIntervalTree::decode(&r.read_bytes()?)?
        } else {
            BitemporalIntervalTree::new()
        };
        let field_lens = if r.remaining() > 0 {
            decode_field_lens(&r.read_bytes()?)?
        } else {
            Vec::new()
        };
        r.finish()?;
        let (avg_field_len_q8, inv_avg_field_len_q16, norm_teb) = if !field_lens.is_empty() {
            let avg = compute_avg_field_lens_q8(&field_lens);
            let inv = compute_inv_avg_field_lens_q16(&avg);
            let teb = compute_norm_teb_q8(&field_lens, &inv);
            postings.recompute_block_max_scores_with_fields(
                &doc_lengths,
                avg_doc_len_q8,
                &field_lens,
                &avg,
            );
            (avg, inv, teb)
        } else {
            if !doc_lengths.is_empty() {
                postings.recompute_block_max_scores(&doc_lengths, avg_doc_len_q8);
            }
            (BM25F_DEFAULT_AVG_Q8, BM25F_DEFAULT_INV_AVG_Q16, Vec::new())
        };
        Ok(Self {
            sym,
            relation_state,
            turn_chain,
            bitemporal,
            fwd_csr,
            rev_csr,
            postings,
            raw_edges,
            doc_lengths,
            avg_doc_len_q8,
            field_lens,
            norm_teb,
            avg_field_len_q8,
            inv_avg_field_len_q16,
            node_degree,
            active_bits,
            indexed_terms,
            term_max_q16,
            delta_postings: FxHashMap::default(),
            delta_docs: Vec::new(),
            delta_override_docs: Vec::new(),
            lex_canon_cache: Vec::new(),
        })
    }
}

fn encode_field_lens(field_lens: &[[u16; NUM_BM25F_FIELDS]]) -> Vec<u8> {
    if field_lens.is_empty() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(field_lens.len().saturating_mul(6).saturating_add(8));
    write_u64_leb128(&mut buf, field_lens.len() as u64);
    for row in field_lens {
        let mut mask = 0u16;
        for (f, &len) in row.iter().enumerate() {
            if len > 0 {
                mask |= 1u16 << f;
            }
        }
        write_u64_leb128(&mut buf, u64::from(mask));
        let mut m = mask;
        while m != 0 {
            let f = m.trailing_zeros() as usize;
            m &= m - 1;
            write_u64_leb128(&mut buf, u64::from(row[f]));
        }
    }
    buf
}

fn decode_field_lens(bytes: &[u8]) -> EngineResult<Vec<[u16; NUM_BM25F_FIELDS]>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut off = 0usize;
    let count_u64 = read_u64_leb128(bytes, &mut off)
        .ok_or_else(|| EngineError::Codec("truncated field_lens count".to_string()))?;
    let count = usize::try_from(count_u64)
        .map_err(|_| EngineError::Codec("field_lens count exceeds usize".to_string()))?;
    if count > bytes.len().saturating_sub(off) {
        return Err(EngineError::Codec(
            "field_lens count exceeds payload length".to_string(),
        ));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let mask_u64 = read_u64_leb128(bytes, &mut off)
            .ok_or_else(|| EngineError::Codec("truncated field_lens mask".to_string()))?;
        let mask = u16::try_from(mask_u64)
            .map_err(|_| EngineError::Codec("field_lens mask exceeds u16".to_string()))?;
        if (mask >> NUM_BM25F_FIELDS) != 0 {
            return Err(EngineError::Codec("invalid field_lens bitmask".to_string()));
        }
        let mut row = [0u16; NUM_BM25F_FIELDS];
        let mut m = mask;
        while m != 0 {
            let f = m.trailing_zeros() as usize;
            m &= m - 1;
            let len_u64 = read_u64_leb128(bytes, &mut off)
                .ok_or_else(|| EngineError::Codec("truncated field_lens value".to_string()))?;
            row[f] = u16::try_from(len_u64)
                .map_err(|_| EngineError::Codec("field_lens value exceeds u16".to_string()))?;
        }
        out.push(row);
    }
    if off != bytes.len() {
        return Err(EngineError::Codec(
            "trailing bytes in field_lens payload".to_string(),
        ));
    }
    Ok(out)
}

pub(super) fn for_each_token(
    text: &str,
    mut f: impl FnMut(&str, bool) -> EngineResult<()>,
) -> EngineResult<()> {
    for_each_token_with_case(text, |tok, tri, _| f(tok, tri))
}

pub(super) fn for_each_token_with_case(
    text: &str,
    mut f: impl FnMut(&str, bool, bool) -> EngineResult<()>,
) -> EngineResult<()> {
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut i = 0usize;
        let mut word_buf = [0u8; 64];
        let mut tri_buf = [b'3', b'g', b':', 0, 0, 0];
        let mut overflow = String::new();
        while i < bytes.len() {
            while bytes.get(i).is_some_and(|b| !b.is_ascii_alphanumeric()) {
                i += 1;
            }
            let start = i;
            while bytes.get(i).is_some_and(u8::is_ascii_alphanumeric) {
                i += 1;
            }
            let len = i.saturating_sub(start);
            if len < 2 {
                continue;
            }
            let capitalized = bytes.get(start).is_some_and(u8::is_ascii_uppercase);
            if len <= word_buf.len() {
                for (k, &b) in bytes.get(start..i).unwrap_or(&[]).iter().enumerate() {
                    if let Some(dst) = word_buf.get_mut(k) {
                        *dst = b.to_ascii_lowercase();
                    }
                }
                if let Some(wb) = word_buf.get(..len)
                    && let Ok(word) = std::str::from_utf8(wb)
                {
                    f(word, false, capitalized)?;
                    if len >= 3 {
                        for w in wb.windows(3) {
                            if let [a, b, c] = *w {
                                tri_buf[3] = a;
                                tri_buf[4] = b;
                                tri_buf[5] = c;
                                if let Ok(tri) = std::str::from_utf8(&tri_buf) {
                                    f(tri, true, false)?;
                                }
                            }
                        }
                    }
                }
            } else {
                overflow.clear();
                for &b in bytes.get(start..i).unwrap_or(&[]) {
                    overflow.push(char::from(b.to_ascii_lowercase()));
                }
                f(&overflow, false, capitalized)?;
                for w in overflow.as_bytes().windows(3) {
                    if let [a, b, c] = *w {
                        tri_buf[3] = a;
                        tri_buf[4] = b;
                        tri_buf[5] = c;
                        if let Ok(tri) = std::str::from_utf8(&tri_buf) {
                            f(tri, true, false)?;
                        }
                    }
                }
            }
        }
        return Ok(());
    }
    let mut tri = String::with_capacity(16);
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        let capitalized = raw.chars().next().is_some_and(|c| c.is_ascii_uppercase());
        let lower = raw.to_lowercase();
        let chars: Vec<char> = lower.chars().collect();
        if chars.len() >= 2 {
            f(&lower, false, capitalized)?;
        }
        for w in chars.windows(3) {
            tri.clear();
            tri.push_str("3g:");
            tri.extend(w);
            f(&tri, true, false)?;
        }
    }
    Ok(())
}
