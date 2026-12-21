use norma_core::{
    Atom, QueryTokenScratch, SubqueryPlan, collect_atom_blob_refs, estimate_tokens,
    extract_compact_evidence_snippet, hash_term_u64, lemmatize_english_token, tokenize_query_into,
};

use crate::derived_cache_types::{
    BlobTokenCache, CachedBlobIndex, IndexedBlobTile, SOA_FLAG_HAS_BLOBS, token_bloom_mask,
};
use crate::projection::normalize_blob_id;

use super::entity_state_table::expand_nlx1_consultation_terms;
use super::multihop_blob_focus::{
    DateStamp, extract_best_focused_segment, find_date_stamp_before_offset,
    find_nearest_date_stamp, find_snippet_offset, focus_numeric_window, is_blob_boilerplate,
    tile_consultation_grounding_bonus, tile_first_person_focus_hits,
};

const SINGLE_BLOB_EXCERPT_TOKENS: u32 = 120;
const MULTI_BLOB_MAX_EXCERPTS: usize = 3;

fn is_month_word(tok: &str) -> bool {
    matches!(
        tok,
        "january"
            | "february"
            | "march"
            | "april"
            | "may"
            | "june"
            | "july"
            | "august"
            | "september"
            | "october"
            | "november"
            | "december"
    )
}

#[inline]
fn log2_idf_q8(total_tiles: usize, df: usize) -> u32 {
    let ratio = (total_tiles / df.max(1)).saturating_add(1) as u32;
    let msb = 31u32.saturating_sub(ratio.leading_zeros());
    let frac = if msb >= 1 {
        ((ratio >> msb.saturating_sub(1)) & 1) * 128
    } else {
        0
    };
    msb.saturating_mul(256).saturating_add(frac).max(64)
}

fn push_weighted_term(
    term: &str,
    mult_q8: u32,
    total_tiles: usize,
    blob_tiles: &BlobTokenCache,
    out: &mut Vec<(u64, u32)>,
) {
    let low = term.trim().to_ascii_lowercase();
    if low.len() < 3 || is_blob_boilerplate(&low) {
        return;
    }
    let add_hash = |s: &str, m: u32, vec: &mut Vec<(u64, u32)>| {
        let h = hash_term_u64(s);
        let df = blob_tiles.tok_to_tiles.get(&h).map_or(0, |v| v.len());
        if df == 0 {
            return;
        }
        let idf = log2_idf_q8(total_tiles, df);
        let w = ((u64::from(idf) * u64::from(m)) >> 8).max(32) as u32;
        if let Some(existing) = vec.iter_mut().find(|(eh, _)| *eh == h) {
            existing.1 = existing.1.max(w);
        } else {
            vec.push((h, w));
        }
    };
    add_hash(&low, mult_q8, out);
    if low.len() >= 4 && low.is_ascii() {
        let lem = lemmatize_english_token(&low);
        if lem.len() >= 3 && lem != low {
            add_hash(&lem, mult_q8.saturating_mul(220) >> 8, out);
        }
        if !low.ends_with('s') {
            let plural = format!("{low}s");
            add_hash(&plural, mult_q8.saturating_mul(210) >> 8, out);
        }
    }
}

fn build_weighted_query_terms(
    query: &str,
    blob_tiles: &BlobTokenCache,
    include_lexicon: bool,
) -> (Vec<(u64, u32)>, u64) {
    let total_tiles = blob_tiles.tile_docs.len().max(1);
    let mut scratch = QueryTokenScratch::default();
    tokenize_query_into(query, &mut scratch);
    let arena = scratch.arena();
    let mut weights: Vec<(u64, u32)> = Vec::with_capacity(24);
    let mut raw_words: Vec<String> = Vec::with_capacity(16);
    for qt in scratch.terms() {
        let txt = qt.text(arena);
        if txt.len() >= 3 && !is_blob_boilerplate(txt) {
            push_weighted_term(txt, 256, total_tiles, blob_tiles, &mut weights);
            if txt.is_ascii()
                && txt.bytes().all(|b| b.is_ascii_alphabetic())
                && !raw_words.iter().any(|w| w == txt)
            {
                raw_words.push(txt.to_owned());
            }
        }
    }
    if include_lexicon
        && !raw_words.is_empty()
        && let Some(lex) = norma_lexicon::default_lexicon()
    {
        let lower = query.to_ascii_lowercase();
        let refs: Vec<&str> = raw_words.iter().map(String::as_str).collect();
        for exp in lex.expand_query_sense_gated(&lower, &refs) {
            if exp.weight_q8 >= 152 {
                push_weighted_term(
                    &exp.term,
                    u32::from(exp.weight_q8) / 2,
                    total_tiles,
                    blob_tiles,
                    &mut weights,
                );
            }
        }
    }
    let mut bloom = 0u64;
    for &(h, _) in &weights {
        bloom |= token_bloom_mask(h);
    }
    (weights, bloom)
}

fn is_numeric_blob_query(lower: &str) -> bool {
    if lower.contains("days ago")
        || lower.contains("weeks ago")
        || lower.contains("months ago")
        || lower.contains("years ago")
    {
        return false;
    }
    const CUES: &[&str] = &[
        "how many",
        "how much",
        "page count",
        "pages",
        "hours",
        "total",
        "cost",
        "price",
        "days",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

#[allow(clippy::too_many_arguments)]
fn score_tile_weighted(
    tile: &IndexedBlobTile,
    weights: &[(u64, u32)],
    focus_words: &[String],
    expanded_terms: &[String],
    bloom: u64,
    embedded_date_iso: Option<&str>,
    nearest_stamp: Option<&DateStamp<'_>>,
    time_ym: Option<&str>,
    is_numeric_q: bool,
    is_open_consult: bool,
) -> u32 {
    if (tile.bloom & bloom) == 0 {
        return 0;
    }
    let mut sum = 0u32;
    let mut distinct = 0u32;
    for &(h, w) in weights {
        if tile.hashes.binary_search(&h).is_ok() {
            sum = sum.saturating_add(w);
            distinct = distinct.saturating_add(1);
        }
    }
    if sum == 0 {
        return 0;
    }
    if distinct >= 2 {
        sum = sum.saturating_add(distinct.saturating_mul(160));
    }
    if is_open_consult {
        let (cb, has_fp, all_adv) =
            tile_consultation_grounding_bonus(tile.text.as_ref(), focus_words, expanded_terms);
        if cb > 0 {
            sum = sum.saturating_add(cb);
        } else if !has_fp || all_adv {
            sum /= 3;
        }
    } else {
        let (fp_hits, has_fp) = tile_first_person_focus_hits(tile.text.as_ref(), focus_words);
        if fp_hits > 0 {
            sum = sum
                .saturating_add(sum)
                .saturating_add(fp_hits.min(3).saturating_mul(320));
        } else if has_fp {
            sum = sum.saturating_add(sum / 6);
        }
    }
    if is_numeric_q && distinct >= 1 {
        let low = tile.text.to_ascii_lowercase();
        if low.contains("-page")
            || low.contains(" pages")
            || low.contains(" hours")
            || low.contains("hours/")
            || low.contains('$')
        {
            sum = sum.saturating_add(440);
        } else if tile.text.bytes().any(|b| b.is_ascii_digit()) {
            sum = sum.saturating_add(140);
        }
    }
    if distinct >= 2
        && let Some(ym) = time_ym
        && let Some(stamp) = nearest_stamp
    {
        let mm_only = ym.get(4..);
        if stamp.iso.starts_with(ym) {
            sum = sum.saturating_add(260);
        } else if let Some(mm) = mm_only
            && stamp.iso.get(4..7) == Some(mm)
        {
            sum = sum.saturating_add(160);
        }
    }
    if let Some(ref_iso) = embedded_date_iso
        && let Some(stamp) = nearest_stamp
    {
        if stamp.iso.as_str() > ref_iso {
            sum /= 6;
        } else {
            sum = sum.saturating_add(160);
        }
    }
    sum
}

pub(super) fn best_matching_blob_excerpt_multihop(
    blob_tiles: &BlobTokenCache,
    flags: u16,
    atom: &Atom,
    raw_len: usize,
    plan: &SubqueryPlan,
    delta_budget: u32,
) -> Option<String> {
    if (flags & SOA_FLAG_HAS_BLOBS) == 0 {
        return None;
    }
    let clean_q = plan.clean_query.trim();
    if clean_q.is_empty() {
        return None;
    }
    let mut entries: Vec<&CachedBlobIndex> = Vec::new();
    for bid in collect_atom_blob_refs(atom) {
        let norm = normalize_blob_id(&bid);
        if let Some(entry) = blob_tiles.get(norm.as_str())
            && entry.byte_len > raw_len
            && !entry.tiles.is_empty()
        {
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        return None;
    }

    let clean_low = clean_q.to_ascii_lowercase();
    let is_numeric_q = is_numeric_blob_query(&clean_low);
    let base_focus: Vec<String> = clean_low
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|w| w.len() >= 3 && !is_blob_boilerplate(w) && !is_month_word(w))
        .map(|w| {
            let lem = lemmatize_english_token(w);
            if lem.len() >= 3 { lem } else { w.to_owned() }
        })
        .collect();
    let use_base_lex = base_focus.len() < 2 || plan.is_open_consultation;
    let expanded_terms = if plan.is_open_consultation {
        expand_nlx1_consultation_terms(&clean_low, &base_focus, 20)
    } else {
        Vec::new()
    };
    let (mut base_weights, mut base_bloom) =
        build_weighted_query_terms(clean_q, blob_tiles, use_base_lex);
    if !expanded_terms.is_empty() {
        let total_tiles = blob_tiles.tile_docs.len().max(1);
        for dt in &expanded_terms {
            push_weighted_term(dt, 140, total_tiles, blob_tiles, &mut base_weights);
        }
        for &(h, _) in &base_weights {
            base_bloom |= token_bloom_mask(h);
        }
    }
    if base_weights.is_empty() {
        return None;
    }
    let is_multi_excerpt = entries.len() >= 2 || plan.legs.len() >= 2;
    let max_excerpts = if !is_multi_excerpt {
        1
    } else {
        MULTI_BLOB_MAX_EXCERPTS
    };

    let mut chosen: Vec<(usize, usize, String)> = Vec::with_capacity(max_excerpts);
    let is_near_chosen = |bi: usize, ti: usize, list: &[(usize, usize, String)]| {
        list.iter()
            .any(|&(cbi, cti, _)| cbi == bi && cti.abs_diff(ti) <= 1)
    };

    if is_multi_excerpt && plan.legs.len() >= 2 {
        for leg in plan.legs.iter().take(3) {
            let leg_content: Vec<String> = leg
                .focus_terms
                .iter()
                .chain(leg.shared_terms.iter())
                .filter(|t| !is_blob_boilerplate(t) && !t.contains('-'))
                .cloned()
                .collect();
            let leg_q = if leg_content.is_empty() {
                clean_q.to_owned()
            } else {
                leg_content.join(" ")
            };
            let (lw, lb) = build_weighted_query_terms(&leg_q, blob_tiles, true);
            if lw.is_empty() {
                continue;
            }
            let leg_focus: Vec<String> = leg_content
                .iter()
                .filter(|t| !is_month_word(t))
                .map(|w| {
                    let lem = lemmatize_english_token(w);
                    if lem.len() >= 3 { lem } else { w.clone() }
                })
                .collect();
            let mut best: Option<(u32, usize, usize)> = None;
            for (bi, entry) in entries.iter().enumerate() {
                for (ti, tile) in entry.tiles.iter().enumerate() {
                    if is_near_chosen(bi, ti, &chosen) {
                        continue;
                    }
                    let stamp = find_nearest_date_stamp(&entries, bi, ti);
                    let sc = score_tile_weighted(
                        tile,
                        &lw,
                        &leg_focus,
                        &[],
                        lb,
                        plan.embedded_date_iso.as_deref(),
                        stamp.as_ref(),
                        leg.time_filter_ym.as_deref(),
                        is_numeric_q,
                        false,
                    );
                    if sc > 0 && best.is_none_or(|(bs, _, _)| sc > bs) {
                        best = Some((sc, bi, ti));
                    }
                }
            }
            if let Some((_, bi, ti)) = best {
                chosen.push((bi, ti, leg_q));
            }
        }
    }

    let mut global_scored: Vec<(u32, bool, usize, usize)> = Vec::new();
    let mut has_non_future = false;
    for (bi, entry) in entries.iter().enumerate() {
        for (ti, tile) in entry.tiles.iter().enumerate() {
            if (tile.bloom & base_bloom) == 0 {
                continue;
            }
            let stamp = find_nearest_date_stamp(&entries, bi, ti);
            let is_future = plan
                .embedded_date_iso
                .as_deref()
                .zip(stamp.as_ref())
                .is_some_and(|(ref_iso, st)| st.iso.as_str() > ref_iso);
            let sc = score_tile_weighted(
                tile,
                &base_weights,
                &base_focus,
                &expanded_terms,
                base_bloom,
                plan.embedded_date_iso.as_deref(),
                stamp.as_ref(),
                None,
                is_numeric_q,
                plan.is_open_consultation,
            );
            if sc > 0 {
                if !is_future {
                    has_non_future = true;
                }
                global_scored.push((sc, is_future, bi, ti));
            }
        }
    }
    global_scored.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    let top_global_sc = global_scored
        .iter()
        .find(|&&(_, is_future, _, _)| !has_non_future || !is_future)
        .map_or(0, |&(sc, _, _, _)| sc);
    for (sc, is_future, bi, ti) in global_scored {
        if chosen.len() >= max_excerpts {
            break;
        }
        if has_non_future && is_future {
            continue;
        }
        if !chosen.is_empty() && top_global_sc > 0 && sc.saturating_mul(2) < top_global_sc {
            continue;
        }
        if !is_near_chosen(bi, ti, &chosen) {
            chosen.push((bi, ti, clean_q.to_owned()));
        }
    }
    if chosen.is_empty() {
        return None;
    }

    let total_budget = if chosen.len() == 1 && !is_multi_excerpt {
        SINGLE_BLOB_EXCERPT_TOKENS
    } else {
        ((delta_budget.saturating_mul(44)) / 100).clamp(180, 310)
    };
    let per_slot = (total_budget / (chosen.len() as u32)).clamp(80, 125);
    let per_tok = per_slot.saturating_sub(16).max(64);
    let mut out = String::new();
    let mut used = 0u32;
    for (bi, ti, focus_q) in chosen {
        let Some(tile) = entries.get(bi).and_then(|e| e.tiles.get(ti)) else {
            continue;
        };
        let (focused_text, base_off) = if plan.is_open_consultation {
            extract_best_focused_segment(tile.text.as_ref(), &base_focus, &expanded_terms)
                .unwrap_or((tile.text.as_ref(), 0))
        } else if is_numeric_q {
            focus_numeric_window(tile.text.as_ref(), &focus_q)
        } else {
            (tile.text.as_ref(), 0)
        };
        let snip = extract_compact_evidence_snippet(focused_text, &focus_q, per_tok);
        let trimmed = snip.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() >= 24 && out.contains(trimmed) {
            continue;
        }
        let snip_rel = find_snippet_offset(tile.text.as_ref(), base_off, trimmed);
        let mut piece = String::with_capacity(trimmed.len().saturating_add(24));
        if let Some(stamp) = find_date_stamp_before_offset(&entries, bi, ti, snip_rel)
            && !trimmed.contains(stamp.raw)
            && !trimmed.contains(stamp.iso.as_str())
        {
            piece.push_str("[Date: ");
            piece.push_str(stamp.iso.as_str());
            piece.push_str("] ");
        }
        piece.push_str(trimmed);
        let piece_tok = estimate_tokens(&piece);
        if !out.is_empty() && used.saturating_add(piece_tok) > total_budget.saturating_add(24) {
            break;
        }
        if !out.is_empty() {
            out.push_str(" | ");
        }
        out.push_str(&piece);
        used = used.saturating_add(piece_tok);
    }
    (!out.is_empty()).then_some(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_multihop_clause_excerpt(
    blob_tiles: &BlobTokenCache,
    flags: u16,
    atom: &Atom,
    orig_text: &str,
    is_blob_ref: bool,
    plan: &SubqueryPlan,
    delta_budget: u32,
    working: &mut String,
    modified: &mut bool,
    leading_hdr: &str,
) -> bool {
    let raw_len = if is_blob_ref { 0 } else { orig_text.len() };
    let multi_blob = collect_atom_blob_refs(atom).len() >= 2;
    let Some(excerpt) =
        best_matching_blob_excerpt_multihop(blob_tiles, flags, atom, raw_len, plan, delta_budget)
    else {
        return false;
    };
    let cur = if *modified {
        working.as_str()
    } else {
        orig_text
    };
    if cur.contains(&excerpt) {
        return false;
    }
    *working = if is_blob_ref {
        format!("{orig_text} | {excerpt}")
    } else if multi_blob {
        if leading_hdr.is_empty() {
            excerpt
        } else {
            format!("{leading_hdr} {excerpt}")
        }
    } else {
        format!("{cur} | {excerpt}")
    };
    *modified = true;
    true
}

pub(super) fn apply_consultation_header(
    enabled: bool,
    orig_text: &str,
    working: &mut String,
    modified: &mut bool,
) {
    if !enabled {
        return;
    }
    let cur = if *modified {
        working.as_str()
    } else {
        orig_text
    };
    if !cur.starts_with("[VERIFIED_USER_BACKGROUND") {
        *working = format!("[VERIFIED_USER_BACKGROUND] {cur}");
        *modified = true;
    }
}
