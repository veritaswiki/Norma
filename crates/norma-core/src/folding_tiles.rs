use crate::fxhash::{FxHashMap, FxHashSet};

use crate::budget::{MICRO_ATOM_MAX_TOKENS, MICRO_ATOM_MIN_TOKENS, estimate_tokens};
use crate::folding::{StructuralFoldIndex, fold_long_document};
use crate::tokenize::tokenize_document;

pub const DEFAULT_SKELETON_SECTIONS: usize = 40;
pub const LOSSLESS_TILE_CHARS: usize = 3_200;
pub const LOSSLESS_TILE_OVERLAP_CHARS: usize = 400;

const TILE_BM25_K1_MILLI: u64 = 1_200;
const TILE_BM25_B_MILLI: u64 = 750;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NarrativeTile {
    pub tile_index: u32,
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    pub excerpt: String,
}

#[must_use]
pub fn tile_document_lossless(
    text: &str,
    tile_chars: usize,
    overlap_chars: usize,
) -> Vec<NarrativeTile> {
    if text.is_empty() {
        return Vec::new();
    }

    let mut char_byte_offsets: Vec<usize> =
        text.char_indices().map(|(byte_idx, _)| byte_idx).collect();
    char_byte_offsets.push(text.len());
    let total_chars = char_byte_offsets.len().saturating_sub(1);

    let eff_tile = tile_chars.max(1);
    let eff_overlap = overlap_chars.min(eff_tile.saturating_sub(1));
    let step = eff_tile.saturating_sub(eff_overlap).max(1);

    let estimated = total_chars.div_ceil(step);
    let mut tiles = Vec::with_capacity(estimated);

    let mut char_start = 0usize;
    let mut tile_index = 0u32;

    while char_start < total_chars {
        let char_end = char_start.saturating_add(eff_tile).min(total_chars);
        let byte_start = char_byte_offsets[char_start];
        let byte_end = char_byte_offsets[char_end];

        tiles.push(NarrativeTile {
            tile_index,
            byte_start,
            byte_end,
            char_start,
            char_end,
            excerpt: text.get(byte_start..byte_end).unwrap_or("").to_string(),
        });

        if char_end >= total_chars {
            break;
        }
        char_start = char_start.saturating_add(step);
        tile_index = tile_index.saturating_add(1);
    }

    tiles
}

#[must_use]
pub fn bm25_search_tiles(tiles: &[NarrativeTile], query: &str, top_k: usize) -> Vec<(u32, u64)> {
    let doc_count = tiles.len();
    if doc_count == 0 || top_k == 0 {
        return Vec::new();
    }

    let mut query_terms: Vec<u64> = Vec::new();
    let mut query_set: FxHashSet<u64> = FxHashSet::default();
    for tok in tokenize_document(query) {
        if query_set.insert(tok.hash) {
            query_terms.push(tok.hash);
        }
    }
    if query_terms.is_empty() {
        return Vec::new();
    }

    let mut tile_tfs: Vec<FxHashMap<u64, u32>> = Vec::with_capacity(doc_count);
    let mut tile_lens: Vec<u64> = Vec::with_capacity(doc_count);
    let mut df_map: FxHashMap<u64, usize> = FxHashMap::default();
    let mut total_len: u64 = 0;

    for tile in tiles {
        let tokens = tokenize_document(&tile.excerpt);
        let dl = tokens.len() as u64;
        tile_lens.push(dl);
        total_len = total_len.saturating_add(dl);

        let mut tf_map: FxHashMap<u64, u32> = FxHashMap::default();
        for tok in tokens {
            if query_set.contains(&tok.hash) {
                let entry = tf_map.entry(tok.hash).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }
        for &term_hash in tf_map.keys() {
            let df_entry = df_map.entry(term_hash).or_insert(0);
            *df_entry = df_entry.saturating_add(1);
        }
        tile_tfs.push(tf_map);
    }

    let avg_dl_milli = total_len
        .saturating_mul(1_000)
        .checked_div(doc_count as u64)
        .unwrap_or(1_000)
        .max(1);

    let mut scored: Vec<(u32, u64)> = Vec::new();
    for (idx, tile) in tiles.iter().enumerate() {
        let tf_map = &tile_tfs[idx];
        if tf_map.is_empty() {
            continue;
        }
        let dl_milli = tile_lens[idx].saturating_mul(1_000);
        let len_norm = (1_000 - TILE_BM25_B_MILLI).saturating_add(
            TILE_BM25_B_MILLI
                .saturating_mul(dl_milli)
                .checked_div(avg_dl_milli)
                .unwrap_or(1_000),
        );

        let mut score_milli: u64 = 0;
        for &term_hash in &query_terms {
            let Some(&tf_u32) = tf_map.get(&term_hash) else {
                continue;
            };
            let df = df_map.get(&term_hash).copied().unwrap_or(1);
            let idf_milli = tile_idf_milli(doc_count, df);
            let tf = u64::from(tf_u32);
            let num = tf.saturating_mul(TILE_BM25_K1_MILLI + 1_000);
            let denom = tf
                .saturating_mul(1_000)
                .saturating_add(TILE_BM25_K1_MILLI.saturating_mul(len_norm) / 1_000)
                .max(1);
            let tf_norm = num.saturating_mul(1_000) / denom;
            let contrib = idf_milli.saturating_mul(tf_norm) / 1_000;
            score_milli = score_milli.saturating_add(contrib.max(1));
        }

        if score_milli > 0 {
            scored.push((tile.tile_index, score_milli));
        }
    }

    scored.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(top_k);
    scored
}

#[must_use]
pub fn fold_long_document_dual_track(
    doc_id: &str,
    text: &str,
    target_sections: usize,
) -> (StructuralFoldIndex, Vec<NarrativeTile>) {
    let sections = target_sections.max(1);
    let max_section_bytes = text.len().div_ceil(sections).clamp(512, 16_384);
    let skeleton = fold_long_document(doc_id, text, max_section_bytes);
    let tiles = tile_document_lossless(text, LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS);
    (skeleton, tiles)
}

fn tile_idf_milli(doc_count: usize, df: usize) -> u64 {
    let n = doc_count as f64;
    let d = df as f64;
    let idf = ((n - d + 0.5) / (d + 0.5) + 1.0).ln();
    let scaled = (idf * 1_000.0).round();
    if scaled <= 1.0 { 1 } else { scaled as u64 }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicroAtomSlice {
    pub slice_index: u32,
    pub byte_start: usize,
    pub byte_end: usize,
    pub token_len: u32,
    pub text: String,
}

fn is_sentence_break(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | ';' | '。' | '！' | '？' | '；')
}

fn snap_micro_slice_end(rest: &str, max_rel: usize, min_tokens: u32) -> usize {
    let window = rest.get(..max_rel).unwrap_or("");
    let mut best_newline: Option<usize> = None;
    let mut best_sentence: Option<usize> = None;
    let mut best_ws: Option<usize> = None;
    for (idx, ch) in window.char_indices() {
        let end = idx.saturating_add(ch.len_utf8());
        if ch == '\n' {
            best_newline = Some(end);
        } else if is_sentence_break(ch) {
            best_sentence = Some(end);
        } else if ch.is_whitespace() {
            best_ws = Some(end);
        }
    }
    for cand in [best_newline, best_sentence, best_ws].into_iter().flatten() {
        if cand > 0
            && cand < max_rel
            && estimate_tokens(rest.get(..cand).unwrap_or("")) >= min_tokens
        {
            return cand;
        }
    }
    max_rel
}

#[must_use]
pub fn slice_text_micro_atoms(text: &str, min_tokens: u16, max_tokens: u16) -> Vec<MicroAtomSlice> {
    if text.is_empty() {
        return Vec::new();
    }
    let hi = u32::from(max_tokens.max(1));
    let lo = u32::from(min_tokens.min(max_tokens).max(1));
    let mut slices = Vec::new();
    let mut pos = 0usize;
    let mut slice_index = 0u32;

    while pos < text.len() {
        let rest = text.get(pos..).unwrap_or("");
        let rest_tokens = estimate_tokens(rest);
        if rest_tokens <= hi {
            slices.push(MicroAtomSlice {
                slice_index,
                byte_start: pos,
                byte_end: text.len(),
                token_len: rest_tokens,
                text: rest.to_owned(),
            });
            break;
        }

        let mut bounds: Vec<usize> = rest.char_indices().map(|(i, _)| i).collect();
        bounds.push(rest.len());

        let mut lo_idx = 1usize;
        let mut hi_idx = bounds.len().saturating_sub(1);
        let mut best_rel = bounds.get(1).copied().unwrap_or(rest.len());

        while lo_idx <= hi_idx {
            let mid = lo_idx + (hi_idx - lo_idx) / 2;
            let cand_rel = bounds.get(mid).copied().unwrap_or(rest.len());
            let tok = estimate_tokens(rest.get(..cand_rel).unwrap_or(""));
            if tok <= hi {
                best_rel = cand_rel;
                lo_idx = mid.saturating_add(1);
            } else {
                if mid == 0 {
                    break;
                }
                hi_idx = mid.saturating_sub(1);
            }
        }

        let chosen_rel = snap_micro_slice_end(rest, best_rel, lo);
        let seg = rest.get(..chosen_rel).unwrap_or("");
        let tok_len = estimate_tokens(seg);
        let byte_end = pos.saturating_add(chosen_rel);
        slices.push(MicroAtomSlice {
            slice_index,
            byte_start: pos,
            byte_end,
            token_len: tok_len,
            text: seg.to_owned(),
        });
        pos = byte_end;
        slice_index = slice_index.saturating_add(1);
    }

    slices
}

#[must_use]
pub fn slice_text_micro_atoms_default(text: &str) -> Vec<MicroAtomSlice> {
    slice_text_micro_atoms(text, MICRO_ATOM_MIN_TOKENS, MICRO_ATOM_MAX_TOKENS)
}

fn find_char_index_for_byte(offsets: &[usize], target_byte: usize) -> usize {
    offsets.partition_point(|&b| b < target_byte)
}

#[must_use]
pub fn tile_document_lossless_tokens(
    text: &str,
    target_tokens: u16,
    overlap_tokens: u16,
) -> Vec<NarrativeTile> {
    if text.is_empty() {
        return Vec::new();
    }
    let hi_tokens = u32::from(target_tokens.clamp(32, 512));
    let lo_tokens = hi_tokens.saturating_mul(75) / 100;
    let ov_tokens = u32::from(overlap_tokens).min(hi_tokens / 2);

    let mut char_byte_offsets: Vec<usize> =
        text.char_indices().map(|(byte_idx, _)| byte_idx).collect();
    char_byte_offsets.push(text.len());

    let mut tiles = Vec::new();
    let mut byte_pos = 0usize;
    let mut tile_index = 0u32;

    while byte_pos < text.len() {
        let rest = text.get(byte_pos..).unwrap_or("");
        let rest_tokens = estimate_tokens(rest);
        let byte_end = if rest_tokens <= hi_tokens {
            text.len()
        } else {
            let mut bounds: Vec<usize> = rest.char_indices().map(|(i, _)| i).collect();
            bounds.push(rest.len());
            let mut lo_idx = 1usize;
            let mut hi_idx = bounds.len().saturating_sub(1);
            let mut best_rel = bounds.get(1).copied().unwrap_or(rest.len());
            while lo_idx <= hi_idx {
                let mid = lo_idx + (hi_idx - lo_idx) / 2;
                let cand_rel = bounds.get(mid).copied().unwrap_or(rest.len());
                let tok = estimate_tokens(rest.get(..cand_rel).unwrap_or(""));
                if tok <= hi_tokens {
                    best_rel = cand_rel;
                    lo_idx = mid.saturating_add(1);
                } else {
                    if mid == 0 {
                        break;
                    }
                    hi_idx = mid.saturating_sub(1);
                }
            }
            let chosen_rel = snap_micro_slice_end(rest, best_rel, lo_tokens.max(1));
            byte_pos.saturating_add(chosen_rel.max(1)).min(text.len())
        };

        let char_start = find_char_index_for_byte(&char_byte_offsets, byte_pos);
        let char_end = find_char_index_for_byte(&char_byte_offsets, byte_end);
        tiles.push(NarrativeTile {
            tile_index,
            byte_start: byte_pos,
            byte_end,
            char_start,
            char_end,
            excerpt: text.get(byte_pos..byte_end).unwrap_or("").to_owned(),
        });

        if byte_end >= text.len() {
            break;
        }

        let mut next_pos = byte_end;
        if ov_tokens > 0 {
            let seg = text.get(byte_pos..byte_end).unwrap_or("");
            let seg_bounds: Vec<usize> = seg.char_indices().map(|(i, _)| i).collect();
            let mut back_rel = seg.len();
            for &rel in seg_bounds.iter().rev() {
                let tail = seg.get(rel..).unwrap_or("");
                if estimate_tokens(tail) >= ov_tokens {
                    back_rel = rel;
                    break;
                }
            }
            let candidate = byte_pos.saturating_add(back_rel);
            if candidate > byte_pos && candidate < byte_end {
                let snapped_tail = text.get(candidate..byte_end).unwrap_or("");
                let snap_shift = snapped_tail
                    .char_indices()
                    .find(|&(_, ch)| ch.is_whitespace())
                    .map(|(i, ch)| i.saturating_add(ch.len_utf8()))
                    .unwrap_or(0);
                let snapped = candidate.saturating_add(snap_shift);
                if snapped > byte_pos && snapped < byte_end {
                    next_pos = snapped;
                } else {
                    next_pos = candidate;
                }
            }
        }
        if next_pos <= byte_pos {
            next_pos = byte_end;
        }
        byte_pos = next_pos;
        tile_index = tile_index.saturating_add(1);
    }

    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_tiling_covers_utf8_with_zero_gaps() {
        let text = "Alpha-Beta-Test-Sample ".repeat(40);
        let tiles = tile_document_lossless(&text, 64, 16);
        assert!(!tiles.is_empty());
        assert_eq!(tiles[0].byte_start, 0);
        for pair in tiles.windows(2) {
            assert!(pair[1].byte_start < pair[0].byte_end);
            assert_eq!(pair[0].char_end - pair[1].char_start, 16);
        }
        assert_eq!(tiles.last().map(|t| t.byte_end), Some(text.len()));
    }

    #[test]
    fn micro_atom_slicer_is_lossless_and_bounded_220_256() {
        let para = "Telemetry checkpoint verified on cluster node alpha-07 with latency 4.2ms and throughput 18500 ops/sec. ";
        let text = para.repeat(60);
        let slices = slice_text_micro_atoms_default(&text);
        assert!(slices.len() >= 3);
        let mut rebuilt = String::new();
        let mut prev_end = 0usize;
        for (idx, s) in slices.iter().enumerate() {
            assert_eq!(s.slice_index as usize, idx);
            assert_eq!(s.byte_start, prev_end);
            assert!(s.token_len <= u32::from(MICRO_ATOM_MAX_TOKENS));
            if idx + 1 < slices.len() {
                assert!(s.token_len >= u32::from(MICRO_ATOM_MIN_TOKENS));
            }
            rebuilt.push_str(&s.text);
            prev_end = s.byte_end;
        }
        assert_eq!(prev_end, text.len());
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn micro_atom_slicer_handles_cjk_utf8_boundaries() {
        let unit = "系统在2026年03月14日完成无损压缩校验，延迟稳定且哈希链完全一致。";
        let text = unit.repeat(40);
        let slices = slice_text_micro_atoms_default(&text);
        assert!(slices.len() >= 2);
        let rebuilt: String = slices.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(rebuilt, text);
        for (idx, s) in slices.iter().enumerate() {
            assert!(s.token_len <= u32::from(MICRO_ATOM_MAX_TOKENS));
            if idx + 1 < slices.len() {
                assert!(s.token_len >= u32::from(MICRO_ATOM_MIN_TOKENS));
            }
        }
    }
}
