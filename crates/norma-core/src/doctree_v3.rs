use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::budget::estimate_tokens;
use crate::doctree_v3_lex::{
    SETTING_REL_CUES, TURNING_CUES, clean_slice_lines, compute_global_entities, extract_heading,
    floor_char, sanitize_sentence, snap_end, split_sentences, tokenize_content_terms,
};
pub(crate) use crate::doctree_v3_lex::{
    analyze_subquery_coverage_impl, slice_blob_tiles_4mib_impl,
};
pub(crate) use crate::doctree_v3_render::{
    build_pyramid_header, render_act_band, render_doctree_all_arcs_impl,
};
use crate::narrative_slice_engine::{
    DOCTREE_L3_MAX_BYTES, DOCTREE_L3_MAX_TOKENS, DOCTREE_L3_PLUS_L2_MAX_BYTES, DocTreeV3ChapterArc,
    DocTreeV3Pyramid, THREE_ACT_ACT1_BYTE_END_PCT, THREE_ACT_ACT1_QUOTA_PCT,
    THREE_ACT_ACT2_BYTE_END_PCT, THREE_ACT_ACT2_QUOTA_PCT,
};

const L2_CHAPTER_MAX_TOKENS: u32 = 180;
const L2_MAX_SENTENCES: usize = 4;
const L2_MIN_SENTENCES: usize = 2;
const MAX_PYRAMID_CHAPTERS: usize = 32;

fn partition_three_act_chapters(text: &str) -> Vec<(u8, usize, usize)> {
    let total = text.len();
    if total == 0 {
        return Vec::new();
    }
    let act1_end = snap_end(
        text,
        0,
        total.saturating_mul(usize::from(THREE_ACT_ACT1_BYTE_END_PCT)) / 100,
    )
    .clamp(1, total);
    let act2_end = snap_end(
        text,
        act1_end,
        total.saturating_mul(usize::from(THREE_ACT_ACT2_BYTE_END_PCT)) / 100,
    )
    .clamp(act1_end, total);

    let (n1, n2, n3) = if total >= 256 * 1024 {
        (6usize, 18usize, 6usize)
    } else if total >= 64 * 1024 {
        (4usize, 12usize, 4usize)
    } else {
        (2usize, 6usize, 2usize)
    };

    let mut ranges = Vec::with_capacity((n1 + n2 + n3).min(MAX_PYRAMID_CHAPTERS));
    let mut split_band = |act: u8, band_start: usize, band_end: usize, count: usize| {
        if band_end <= band_start || count == 0 {
            return;
        }
        let span = band_end.saturating_sub(band_start);
        let pieces = count.min((span / 320).max(1));
        let mut cur = band_start;
        for i in 1..pieces {
            let target = band_start.saturating_add((span.saturating_mul(i)) / pieces);
            let next = snap_end(text, cur, target).min(band_end);
            if next > cur && next < band_end {
                ranges.push((act, cur, next));
                cur = next;
            }
        }
        if cur < band_end {
            ranges.push((act, cur, band_end));
        }
    };

    split_band(1, 0, act1_end, n1);
    split_band(2, act1_end, act2_end, n2);
    split_band(3, act2_end, total, n3);
    ranges.truncate(MAX_PYRAMID_CHAPTERS);
    ranges
}

fn sentence_dialogue_penalty(sent: &str) -> i64 {
    let dq = sent.bytes().filter(|&b| b == b'"').count();
    let unbalanced = dq % 2 == 1;
    let starts_q = sent.starts_with(['"', '“', '\'', '‘']);
    let low = sent.to_ascii_lowercase();
    let speech_tag = [
        "\" said ",
        "\" replied ",
        "\" asked ",
        "” said ",
        "” asked ",
    ]
    .iter()
    .any(|m| low.contains(m));
    if unbalanced || speech_tag {
        -150
    } else if starts_q && sent.len() < 120 {
        -110
    } else if starts_q {
        -60
    } else {
        0
    }
}

fn compute_chapter_term_df(chapter_texts: &[(u8, String)]) -> BTreeMap<String, usize> {
    let mut df: BTreeMap<String, usize> = BTreeMap::new();
    for (_, text) in chapter_texts {
        for term in tokenize_content_terms(text) {
            if term.chars().count() >= 4 {
                *df.entry(term).or_insert(0) += 1;
            }
        }
    }
    df
}

type SentFeat = (usize, String, Vec<String>, Vec<String>, i64);

#[allow(clippy::too_many_arguments)]
fn select_chapter_arc_sentences(
    cleaned: &str,
    act: u8,
    ch_idx: usize,
    total_ch: usize,
    global_entities: &[(String, usize, u8)],
    chapter_entities: &[String],
    global_seen: &BTreeMap<String, usize>,
    term_df: &BTreeMap<String, usize>,
) -> (Vec<String>, i64, Vec<String>) {
    let sents = split_sentences(cleaned);
    if sents.is_empty() {
        let fb = sanitize_sentence(cleaned, 200);
        return if fb.is_empty() {
            (Vec::new(), 0, Vec::new())
        } else {
            (vec![fb], 1, Vec::new())
        };
    }

    let top_global: Vec<&str> = global_entities
        .iter()
        .take(10)
        .map(|(n, _, _)| n.as_str())
        .collect();
    let max_informative_df = (total_ch / 3).max(2);
    let mut feats: Vec<SentFeat> = Vec::new();
    let total_sents = sents.len();
    for (idx, sent) in sents.into_iter().enumerate() {
        let low = sent.to_ascii_lowercase();
        if low.starts_with("chapter ") && sent.len() < 60 {
            continue;
        }
        let mut hits: Vec<String> = Vec::new();
        for &g in &top_global {
            if sent.contains(g) {
                hits.push(g.to_owned());
            }
        }
        for ce in chapter_entities {
            if sent.contains(ce.as_str()) && !hits.iter().any(|h| h == ce) {
                hits.push(ce.clone());
            }
        }
        let ent_sc = (hits.len().min(4) as i64).saturating_mul(42);
        let cooccur_bonus = if hits.len() >= 2 { 55 } else { 0 };
        let novel_global: i64 = hits
            .iter()
            .filter(|h| global_seen.get(*h).copied().unwrap_or(0) == 0)
            .count()
            .min(3) as i64
            * 36;
        let mut high_idf_terms: Vec<String> = Vec::new();
        let mut idf_sc = 0i64;
        for t in tokenize_content_terms(&sent) {
            if t.chars().count() < 4 {
                continue;
            }
            let df = term_df.get(&t).copied().unwrap_or(1);
            if df <= max_informative_df {
                let w = ((total_ch.saturating_add(1) / df.max(1)).min(8) as i64) * 6;
                idf_sc = idf_sc.saturating_add(w);
                if high_idf_terms.len() < 6 {
                    high_idf_terms.push(t);
                }
            }
        }
        idf_sc = idf_sc.min(120);
        let turn_hits = TURNING_CUES
            .iter()
            .filter(|&&c| low.contains(c) || sent.contains(c))
            .take(3)
            .count() as i64;
        let setting_hits = SETTING_REL_CUES
            .iter()
            .filter(|&&c| low.contains(c))
            .take(2)
            .count() as i64;
        let act_bonus = match act {
            1 => {
                let open_b = if ch_idx == 0 && idx < 4 && !hits.is_empty() {
                    150
                } else if ch_idx == 0 && idx < 18 {
                    85
                } else {
                    0
                };
                setting_hits.saturating_mul(60).saturating_add(open_b)
            }
            2 => turn_hits.saturating_mul(60).saturating_add(cooccur_bonus),
            _ => {
                let end_b = if ch_idx + 1 == total_ch && idx.saturating_add(4) >= total_sents {
                    130
                } else if ch_idx + 1 == total_ch {
                    45
                } else {
                    0
                };
                turn_hits.saturating_mul(55).saturating_add(end_b)
            }
        };
        let len_sc = if (60..=240).contains(&sent.len()) {
            35
        } else if (40..=320).contains(&sent.len()) {
            12
        } else {
            -25
        };
        let diag_pen = sentence_dialogue_penalty(&sent);
        let base = ent_sc
            + novel_global
            + idf_sc
            + turn_hits * 45
            + setting_hits * 30
            + act_bonus
            + len_sc
            + diag_pen;
        feats.push((idx, sent, hits, high_idf_terms, base));
    }

    if feats.is_empty() {
        return (Vec::new(), 0, Vec::new());
    }

    let mut picked: Vec<(usize, String, i64)> = Vec::with_capacity(L2_MAX_SENTENCES);
    let mut used_idx: BTreeSet<usize> = BTreeSet::new();
    let mut covered: BTreeSet<String> = BTreeSet::new();
    let mut covered_terms: BTreeSet<String> = BTreeSet::new();
    let mut used_toks = 0u32;

    for _ in 0..L2_MAX_SENTENCES {
        let mut best: Option<(i64, usize)> = None;
        for (fi, (orig_idx, sent, hits, hi_terms, base)) in feats.iter().enumerate() {
            if used_idx.contains(orig_idx) {
                continue;
            }
            let stok = estimate_tokens(sent);
            if !picked.is_empty() && used_toks.saturating_add(stok) > L2_CHAPTER_MAX_TOKENS {
                continue;
            }
            let novel = hits.iter().filter(|h| !covered.contains(*h)).count() as i64;
            let novel_t = hi_terms
                .iter()
                .filter(|t| !covered_terms.contains(*t))
                .count()
                .min(4) as i64;
            let adj_pen = if picked.iter().any(|&(p, _, _)| p.abs_diff(*orig_idx) <= 1) {
                -25
            } else {
                0
            };
            let sc = *base + novel * 40 + novel_t * 14 + adj_pen;
            if best.is_none_or(|(bs, _)| sc > bs) {
                best = Some((sc, fi));
            }
        }
        let Some((sc, fi)) = best else {
            break;
        };
        let (orig_idx, sent, hits, hi_terms, _) = &feats[fi];
        used_idx.insert(*orig_idx);
        used_toks = used_toks.saturating_add(estimate_tokens(sent));
        for h in hits {
            covered.insert(h.clone());
        }
        for t in hi_terms {
            covered_terms.insert(t.clone());
        }
        picked.push((*orig_idx, sent.clone(), sc));
        if picked.len() >= L2_MIN_SENTENCES && used_toks >= L2_CHAPTER_MAX_TOKENS.saturating_sub(24)
        {
            break;
        }
    }

    let total_sal = picked.iter().map(|&(_, _, s)| s).sum::<i64>();
    picked.sort_by_key(|&(i, _, _)| i);
    let out_sents: Vec<String> = picked.into_iter().map(|(_, s, _)| s).collect();
    (out_sents, total_sal, covered.into_iter().collect())
}

fn select_stratified_chapters_for_act(
    indices: &[usize],
    saliences: &[i64],
    want: usize,
    pin_first: bool,
    pin_last: bool,
) -> Vec<usize> {
    if indices.len() <= want {
        return indices.to_vec();
    }
    let mut chosen: BTreeSet<usize> = BTreeSet::new();
    if pin_first && let Some(&first) = indices.first() {
        chosen.insert(first);
    }
    if pin_last && let Some(&last) = indices.last() {
        chosen.insert(last);
    }
    let slots = want.saturating_sub(chosen.len());
    if slots > 0 {
        let buckets = slots.min(indices.len());
        for b in 0..buckets {
            let lo = (b * indices.len()) / buckets;
            let hi = (((b + 1) * indices.len()) / buckets)
                .max(lo + 1)
                .min(indices.len());
            let best = indices
                .get(lo..hi)
                .unwrap_or(&[])
                .iter()
                .copied()
                .filter(|idx| !chosen.contains(idx))
                .max_by_key(|&idx| saliences.get(idx).copied().unwrap_or(0));
            if let Some(pick) = best {
                chosen.insert(pick);
            }
        }
    }
    let mut ranked: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|idx| !chosen.contains(idx))
        .collect();
    ranked.sort_by_key(|&idx| Reverse(saliences.get(idx).copied().unwrap_or(0)));
    for idx in ranked {
        if chosen.len() >= want {
            break;
        }
        chosen.insert(idx);
    }
    chosen.into_iter().collect()
}

pub(crate) fn build_doctree_v3_pyramid_impl(
    doc_id: &str,
    blob_id: &str,
    text: &str,
    l3_budget_tokens: u32,
) -> DocTreeV3Pyramid {
    let total_bytes = text.len();
    let effective_l3_tok = l3_budget_tokens.clamp(96, DOCTREE_L3_MAX_TOKENS);
    if text.trim().is_empty() {
        let empty = format!("[SYNOPSIS doc={doc_id} bytes=0 chapters=0 quota=35/40/25]");
        let l3_bytes = empty.len();
        return DocTreeV3Pyramid {
            doc_id: doc_id.to_owned(),
            blob_id: blob_id.to_owned(),
            total_bytes: 0,
            l3_synopsis: empty,
            l3_bytes,
            l2_arcs: Vec::new(),
            l3_plus_l2_bytes: l3_bytes,
            act1_bytes: 0,
            act2_bytes: 0,
            act3_bytes: 0,
        };
    }

    let raw_ranges = partition_three_act_chapters(text);
    let chapter_texts: Vec<(u8, String)> = raw_ranges
        .iter()
        .map(|&(act, s, e)| (act, clean_slice_lines(text.get(s..e).unwrap_or(""))))
        .collect();
    let (global_entities, per_ch_entities) = compute_global_entities(&chapter_texts);
    let term_df = compute_chapter_term_df(&chapter_texts);

    let total_ch = raw_ranges.len();
    let mut l2_arcs = Vec::with_capacity(total_ch);
    let mut saliences = Vec::with_capacity(total_ch);
    let mut global_seen: BTreeMap<String, usize> = BTreeMap::new();

    for (idx, &(act, bs, be)) in raw_ranges.iter().enumerate() {
        let cleaned = &chapter_texts[idx].1;
        let ch_ents = per_ch_entities.get(idx).cloned().unwrap_or_default();
        let heading = extract_heading(text.get(bs..be).unwrap_or(""), idx, act);
        let (arc_sentences, sal, covered) = select_chapter_arc_sentences(
            cleaned,
            act,
            idx,
            total_ch,
            &global_entities,
            &ch_ents,
            &global_seen,
            &term_df,
        );
        for ent in covered {
            *global_seen.entry(ent).or_insert(0) += 1;
        }
        l2_arcs.push(DocTreeV3ChapterArc {
            chapter_id: format!("ch_{idx:02}"),
            heading,
            act,
            key_entities: ch_ents,
            arc_sentences,
            blob_id: blob_id.to_owned(),
            byte_start: u32::try_from(bs).unwrap_or(u32::MAX),
            byte_end: u32::try_from(be).unwrap_or(u32::MAX),
        });
        saliences.push(sal);
    }

    let act1_idx: Vec<usize> = l2_arcs
        .iter()
        .enumerate()
        .filter_map(|(i, a)| (a.act == 1).then_some(i))
        .collect();
    let act2_idx: Vec<usize> = l2_arcs
        .iter()
        .enumerate()
        .filter_map(|(i, a)| (a.act == 2).then_some(i))
        .collect();
    let act3_idx: Vec<usize> = l2_arcs
        .iter()
        .enumerate()
        .filter_map(|(i, a)| (a.act == 3).then_some(i))
        .collect();

    let (w1, w2, w3) = if effective_l3_tok >= 700 {
        (2usize, 6usize, 2usize)
    } else if effective_l3_tok >= 420 {
        (2usize, 4usize, 2usize)
    } else {
        (2usize, 3usize, 2usize)
    };
    let pick1 = select_stratified_chapters_for_act(&act1_idx, &saliences, w1, true, false);
    let pick2 = select_stratified_chapters_for_act(&act2_idx, &saliences, w2, false, false);
    let pick3 = select_stratified_chapters_for_act(&act3_idx, &saliences, w3, false, true);
    let total_picked = pick1
        .len()
        .saturating_add(pick2.len())
        .saturating_add(pick3.len())
        .max(1);

    let hdr = build_pyramid_header(
        doc_id,
        total_bytes,
        total_ch,
        effective_l3_tok,
        &global_entities,
        &l2_arcs,
    );
    let dir_line = if effective_l3_tok >= 1_050 && !l2_arcs.is_empty() {
        let entries: Vec<String> = l2_arcs
            .iter()
            .take(16)
            .map(|a| {
                format!(
                    "{}:A{}[{}..{}]",
                    a.chapter_id, a.act, a.byte_start, a.byte_end
                )
            })
            .collect();
        format!("\n[CHAPTER_DIR]: {}", entries.join(" "))
    } else {
        String::new()
    };

    let assemble = |body_bytes: usize| -> (String, usize, usize, usize) {
        let b1 = (body_bytes.saturating_mul(usize::from(THREE_ACT_ACT1_QUOTA_PCT))) / 100;
        let b2 = (body_bytes.saturating_mul(usize::from(THREE_ACT_ACT2_QUOTA_PCT))) / 100;
        let b3 = body_bytes.saturating_sub(b1).saturating_sub(b2);
        let s1 = render_act_band(
            "[ACT_I 0%..20% | 35%]",
            &l2_arcs,
            &pick1,
            0,
            total_picked,
            b1,
        );
        let s2 = render_act_band(
            "[ACT_II 20%..80% | 40%]",
            &l2_arcs,
            &pick2,
            pick1.len(),
            total_picked,
            b2,
        );
        let s3 = render_act_band(
            "[ACT_III 80%..100% | 25%]",
            &l2_arcs,
            &pick3,
            pick1.len().saturating_add(pick2.len()),
            total_picked,
            b3,
        );
        let mut full = hdr.clone();
        for part in [&s1, &s2, &s3] {
            if !part.is_empty() {
                full.push('\n');
                full.push_str(part);
            }
        }
        if !dir_line.is_empty() && full.len().saturating_add(dir_line.len()) <= DOCTREE_L3_MAX_BYTES
        {
            full.push_str(&dir_line);
        }
        (full, s1.len(), s2.len(), s3.len())
    };

    let max_body = DOCTREE_L3_MAX_BYTES
        .saturating_sub(hdr.len())
        .saturating_sub(dir_line.len())
        .min((effective_l3_tok as usize).saturating_mul(5));
    let mut lo = 0usize;
    let mut hi = max_body;
    let mut best = assemble(0);
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let cand = assemble(mid);
        if cand.0.len() <= DOCTREE_L3_MAX_BYTES && estimate_tokens(&cand.0) <= effective_l3_tok {
            best = cand;
            lo = mid.saturating_add(1);
        } else if mid == 0 {
            break;
        } else {
            hi = mid.saturating_sub(1);
        }
    }

    let (mut l3_synopsis, act1_bytes, act2_bytes, act3_bytes) = best;
    if l3_synopsis.len() > DOCTREE_L3_MAX_BYTES || estimate_tokens(&l3_synopsis) > effective_l3_tok
    {
        let mut c_lo = 0usize;
        let mut c_hi = floor_char(&l3_synopsis, DOCTREE_L3_MAX_BYTES);
        let mut c_best = 0usize;
        while c_lo <= c_hi {
            let mid = floor_char(&l3_synopsis, c_lo + (c_hi - c_lo) / 2);
            let sub = l3_synopsis.get(..mid).unwrap_or("");
            if estimate_tokens(sub) <= effective_l3_tok {
                c_best = mid;
                c_lo = mid.saturating_add(1);
            } else if mid == 0 {
                break;
            } else {
                c_hi = mid.saturating_sub(1);
            }
        }
        l3_synopsis.truncate(c_best);
    }
    let l3_bytes = l3_synopsis.len();
    let mut pyramid = DocTreeV3Pyramid {
        doc_id: doc_id.to_owned(),
        blob_id: blob_id.to_owned(),
        total_bytes,
        l3_synopsis,
        l3_bytes,
        l2_arcs,
        l3_plus_l2_bytes: l3_bytes,
        act1_bytes,
        act2_bytes,
        act3_bytes,
    };
    let combined_all = render_doctree_all_arcs_impl(&pyramid, DOCTREE_L3_PLUS_L2_MAX_BYTES);
    pyramid.l3_plus_l2_bytes = combined_all.len();
    pyramid
}

#[cfg(test)]
#[path = "doctree_v3_test.rs"]
mod tests;
