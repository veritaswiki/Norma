use std::cell::RefCell;

use norma_core::fxhash::FxHashSet;
use norma_core::{
    LifecycleState, NO_PARENT_IDX, QueryTerm, TokenKind, for_each_doc_token_hash_tf, hash_term_u64,
    is_cjk_char, normalize_entity_alias,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;
use norma_engine::native_db::soa_meta::SoaTriggerEntry;

use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice, normalize_alias_phrase,
};

pub(super) use super::channels_sem_intent::contains_ascii_ci;
use super::channels_sem_intent::is_facet_stop_word;
use super::score_table::{RecallParams, ScoreTable};
use super::types::{CH_BM25, CH_EXACT, CH_SYMBOL, CH_TRIGGER, CH_TYPO};

#[derive(Default)]
struct ChannelsScratch {
    active_syms_lower: Vec<String>,
    seen_t: Vec<u32>,
}

thread_local! {
    static CHANNELS_SCRATCH: RefCell<ChannelsScratch> = RefCell::new(ChannelsScratch::default());
}

#[inline]
pub(super) fn bm25_idf(live_n: f32, df: usize) -> f32 {
    let df_f = (df as f32).min(live_n);
    (((live_n - df_f + 0.5) / (df_f + 0.5)) + 1.0)
        .ln()
        .max(0.05)
}

#[inline]
fn byte_rarity_tier(b: u8) -> u8 {
    match b {
        b':' | b'_' | b'.' | b'-' | b'=' | b'0'..=b'9' => 0,
        b'q' | b'x' | b'z' | b'j' | b'k' | b'v' | b'w' | b'y' | b'f' | b'g' | b'b' | b'p' => 1,
        b'/' | b' ' => 4,
        _ => 2,
    }
}

#[inline]
fn rare_anchor_offset(nb: &[u8]) -> usize {
    let mut best_off = 0usize;
    let mut best_tier = byte_rarity_tier(nb[0]);
    for (idx, &b) in nb.iter().enumerate() {
        let t = byte_rarity_tier(b);
        if t < best_tier {
            best_tier = t;
            best_off = idx;
            if t == 0 {
                break;
            }
        }
    }
    best_off
}

#[inline]
fn contains_bounded_compound_ci(haystack: &str, needle_lower: &str) -> bool {
    let nb = needle_lower.as_bytes();
    let hb = haystack.as_bytes();
    let (Some(&b0_lo), Some(&bl_lo)) = (nb.first(), nb.last()) else {
        return false;
    };
    if hb.len() < nb.len() {
        return false;
    }
    let check_left = b0_lo.is_ascii_alphanumeric();
    let check_right = bl_lo.is_ascii_alphanumeric();
    if !nb.iter().any(u8::is_ascii_alphabetic) {
        let mut search_from = 0usize;
        while let Some(rel) = haystack
            .get(search_from..)
            .and_then(|s| s.find(needle_lower))
        {
            let i = search_from + rel;
            let end = i + nb.len();
            let left_ok = !check_left
                || i == 0
                || !hb
                    .get(i - 1)
                    .is_some_and(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'));
            let right_ok = !check_right
                || end == hb.len()
                || !hb.get(end).is_some_and(|&b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'-' | b':' | b'/')
                        || (b == b'.' && hb.get(end + 1).is_some_and(u8::is_ascii_alphanumeric))
                });
            if left_ok && right_ok {
                return true;
            }
            search_from = i + 1;
        }
        return false;
    }
    let anchor_off = rare_anchor_offset(nb);
    let ba_lo = nb.get(anchor_off).copied().unwrap_or(b0_lo);
    let ba_up = ba_lo.to_ascii_uppercase();
    let check_case = ba_lo != ba_up;
    let b0_up = b0_lo.to_ascii_uppercase();
    let bl_up = bl_lo.to_ascii_uppercase();
    let tail_off = nb.len() - 1;
    let max_i = hb.len() - nb.len();
    let Some(anchor_slice) = hb.get(anchor_off..=anchor_off + max_i) else {
        return false;
    };
    let mut i = 0usize;
    while let Some(rel) = anchor_slice.get(i..).and_then(|s| {
        if check_case {
            s.iter().position(|&b| b == ba_lo || b == ba_up)
        } else {
            s.iter().position(|&b| b == ba_lo)
        }
    }) {
        i += rel;
        let first_b = hb.get(i).copied().unwrap_or(0);
        let last_b = hb.get(i + tail_off).copied().unwrap_or(0);
        if (first_b == b0_lo || first_b == b0_up)
            && (last_b == bl_lo || last_b == bl_up)
            && let Some(win) = hb.get(i..i + nb.len())
            && win.eq_ignore_ascii_case(nb)
        {
            let left_ok = !check_left
                || i == 0
                || !hb
                    .get(i - 1)
                    .is_some_and(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'));
            let right_ok = !check_right
                || i + nb.len() == hb.len()
                || !hb.get(i + nb.len()).is_some_and(|&b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'-' | b':' | b'/')
                        || (b == b'.'
                            && hb
                                .get(i + nb.len() + 1)
                                .is_some_and(u8::is_ascii_alphanumeric))
                });
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn matches_bounded_pat(q_norm: &str, pat: &str) -> bool {
    let pb = pat.as_bytes();
    if pb.is_empty() || q_norm.len() < pb.len() {
        return false;
    }
    let ascii_start = pb.first().is_some_and(u8::is_ascii_alphanumeric);
    let ascii_end = pb.last().is_some_and(u8::is_ascii_alphanumeric);
    let qb = q_norm.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = q_norm.get(search_from..).and_then(|s| s.find(pat)) {
        let pos = search_from + rel;
        let end = pos + pat.len();
        let left_ok =
            !ascii_start || pos == 0 || !qb.get(pos - 1).is_some_and(u8::is_ascii_alphanumeric);
        let right_ok =
            !ascii_end || end == qb.len() || !qb.get(end).is_some_and(u8::is_ascii_alphanumeric);
        if left_ok && right_ok {
            return true;
        }
        search_from = end.max(pos + 1);
    }
    false
}

fn trigger_matches(te: &SoaTriggerEntry, q_norm: &str, active_syms_lower: &[String]) -> bool {
    if te.is_operator {
        if !q_norm.is_empty() {
            if te
                .terms_lower
                .iter()
                .any(|mt| matches_bounded_pat(q_norm, mt) || q_norm == mt.as_ref())
            {
                return true;
            }
            if !te.target_lower.is_empty()
                && (matches_bounded_pat(q_norm, &te.target_lower)
                    || te.target_lower.as_ref() == q_norm)
            {
                return true;
            }
        }
        return active_syms_lower
            .iter()
            .any(|sym| sym == te.target_lower.as_ref());
    }
    if active_syms_lower
        .iter()
        .any(|sym| sym == te.target_lower.as_ref())
    {
        return true;
    }
    if q_norm.is_empty() {
        return false;
    }
    if !te.target_lower.is_empty()
        && (matches_bounded_pat(q_norm, &te.target_lower) || te.target_lower.contains(q_norm))
    {
        return true;
    }
    !te.rule_lower.is_empty() && te.rule_lower.contains(q_norm)
}

#[inline]
fn damerau_levenshtein_le_1(a: &[u8], b: &[u8]) -> bool {
    let (al, bl) = (a.len(), b.len());
    if al.abs_diff(bl) > 1 {
        return false;
    }
    let mut i = 0usize;
    let min_l = al.min(bl);
    while i < min_l && a.get(i) == b.get(i) {
        i += 1;
    }
    if i == al && i == bl {
        return true;
    }
    if al == bl {
        if a.get(i + 1..) == b.get(i + 1..) {
            return true;
        }
        return i + 1 < al
            && a.get(i) == b.get(i + 1)
            && a.get(i + 1) == b.get(i)
            && a.get(i + 2..) == b.get(i + 2..);
    }
    if al > bl {
        a.get(i + 1..) == b.get(i..)
    } else {
        a.get(i..) == b.get(i + 1..)
    }
}

#[inline]
fn trigram_jaccard_grounded(a: &[u8], b: &[u8]) -> bool {
    if a.len() < 5 || b.len() < 5 || a.len() > 48 || b.len() > 48 {
        return false;
    }
    let a_tris = a.len() - 2;
    let b_tris = b.len() - 2;
    let mut shared = 0usize;
    for i in 0..a_tris {
        let Some(t) = a.get(i..i + 3) else {
            break;
        };
        let dup_in_a = (0..i).any(|p| a.get(p..p + 3) == Some(t));
        if dup_in_a {
            continue;
        }
        if b.windows(3).any(|w| w == t) {
            shared += 1;
        }
    }
    if shared < 3 {
        return false;
    }
    let union = a_tris.saturating_add(b_tris).saturating_sub(shared).max(1);
    shared.saturating_mul(2) >= union
}

fn has_grounded_typo_or_trigram_match(body: &str, terms: &[QueryTerm], arena: &str) -> bool {
    let mut q_buf = [0u8; 48];
    let mut w_buf = [0u8; 48];
    for qt in terms {
        if qt.parent_exact_idx != NO_PARENT_IDX {
            continue;
        }
        let q = qt.text(arena);
        if q.len() < 5 || q.len() > q_buf.len() || !q.is_ascii() || is_facet_stop_word(q) {
            continue;
        }
        if !q.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        for (i, b) in q.bytes().enumerate() {
            q_buf[i] = b.to_ascii_lowercase();
        }
        let q_lo = q_buf.get(..q.len()).unwrap_or(&[]);
        for raw_w in body.split(|c: char| !c.is_ascii_alphanumeric()) {
            if raw_w.len() < 5 || raw_w.len() > w_buf.len() || !raw_w.is_ascii() {
                continue;
            }
            for (i, b) in raw_w.bytes().enumerate() {
                w_buf[i] = b.to_ascii_lowercase();
            }
            let w_lo = w_buf.get(..raw_w.len()).unwrap_or(&[]);
            if damerau_levenshtein_le_1(q_lo, w_lo) || trigram_jaccard_grounded(q_lo, w_lo) {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn seed_bmp_and_refine_exact(
    soa: &SpaceSoaArena,
    bmp_scores: &[(u32, u32)],
    query: &str,
    q_norm: &str,
    terms: &[QueryTerm],
    arena: &str,
    has_word_or_cjk: bool,
    scores: &mut ScoreTable,
) {
    for &(doc_id, raw_score) in bmp_scores {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let lex = raw_score.max(120);
        if has_word_or_cjk {
            scores.add_lex(doc_id, lex, CH_BM25);
        } else {
            let body = clause_body_slice(soa.clause_str(doc_id));
            let direct_hit = terms.iter().any(|qt| {
                let s = qt.text(arena);
                s.len() >= 3 && contains_ascii_ci(body, s)
            });
            if direct_hit {
                scores.add_lex(doc_id, lex, CH_BM25);
            } else if raw_score >= 450 && has_grounded_typo_or_trigram_match(body, terms, arena) {
                let sc = scores.entry_mut(doc_id);
                sc.trig_milli = sc.trig_milli.saturating_add(lex);
                sc.channels |= CH_TYPO;
            }
        }
    }

    if has_word_or_cjk && !bmp_scores.is_empty() {
        let mut distinct_facets: [&str; 16] = [""; 16];
        let mut facet_count = 0usize;
        for qt in terms {
            if qt.parent_exact_idx != NO_PARENT_IDX {
                continue;
            }
            let s = qt.text(arena);
            if s.len() >= 3
                && facet_count < distinct_facets.len()
                && !is_facet_stop_word(s)
                && !distinct_facets
                    .get(..facet_count)
                    .unwrap_or(&[])
                    .iter()
                    .any(|&prev| prev.eq_ignore_ascii_case(s))
            {
                distinct_facets[facet_count] = s;
                facet_count += 1;
            }
        }
        if facet_count >= 2 {
            for &(doc_id, raw_score) in bmp_scores {
                let f = soa.flag(doc_id as usize);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
                    continue;
                }
                let body = clause_body_slice(soa.clause_str(doc_id));
                let mut matched = 0usize;
                for &facet in distinct_facets.get(..facet_count).unwrap_or(&[]) {
                    if contains_ascii_ci(body, facet) {
                        matched += 1;
                    }
                }
                if matched >= 2 {
                    let lift = raw_score.saturating_mul(u32::try_from(matched - 1).unwrap_or(1))
                        / u32::try_from(facet_count).unwrap_or(2);
                    let cov_bonus = lift.min(raw_score).min(1_600);
                    if cov_bonus > 0 {
                        scores.add_lex_if_present(doc_id, cov_bonus, CH_BM25);
                    }
                }
            }
        }
    }

    let has_exact_compound = terms.iter().any(|t| t.kind == TokenKind::ExactCompound);
    let has_cjk = query.chars().any(is_cjk_char);

    if has_exact_compound {
        let mut exact_needles: [&str; 8] = [""; 8];
        let mut needle_weights: [u32; 8] = [0; 8];
        let mut needle_count = 0usize;
        let mut needle_matched = [false; 8];
        for qt in terms {
            if qt.kind == TokenKind::ExactCompound {
                let needle = qt.text(arena);
                if needle.len() >= 4 && needle_count < exact_needles.len() {
                    exact_needles[needle_count] = needle;
                    needle_weights[needle_count] = if needle
                        .bytes()
                        .any(|b| matches!(b, b':' | b'/' | b'.' | b'-' | b'='))
                    {
                        4_800
                    } else {
                        1_800
                    };
                    needle_count += 1;
                }
            }
        }
        if needle_count > 0 {
            let bmp_max_lex = scores.max_lex();
            let mut needle_doc_hits = [0usize; 8];
            let mut doc_masks: Vec<(DocId, u8)> = Vec::new();
            for &(doc_id, _) in bmp_scores {
                let f = soa.flag(doc_id as usize);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
                    continue;
                }
                let clause = soa.clause_str(doc_id);
                let mut mask = 0u8;
                for i in 0..needle_count {
                    if contains_bounded_compound_ci(clause, exact_needles[i]) {
                        needle_matched[i] = true;
                        needle_doc_hits[i] = needle_doc_hits[i].saturating_add(1);
                        mask |= 1u8 << i;
                    }
                }
                if mask != 0 {
                    doc_masks.push((doc_id, mask));
                }
            }
            let multi_facet_large_space = soa.len() > 256
                && terms
                    .iter()
                    .filter(|qt| qt.parent_exact_idx == NO_PARENT_IDX && qt.text(arena).len() >= 3)
                    .count()
                    >= 4;
            for (doc_id, mask) in doc_masks {
                let mut boost = 0u32;
                let mut hits = 0usize;
                let mut any_selective = false;
                for i in 0..needle_count {
                    if (mask & (1u8 << i)) != 0 {
                        hits += 1;
                        let is_broad_entity = multi_facet_large_space && needle_doc_hits[i] >= 5;
                        if is_broad_entity {
                            boost = boost.saturating_add(450);
                        } else {
                            any_selective = true;
                            boost = boost.saturating_add(needle_weights[i]);
                        }
                    }
                }
                if hits > 0 {
                    if any_selective && (hits == needle_count || boost >= 4_800) {
                        boost = boost.max(bmp_max_lex.saturating_add(6_000));
                    }
                    scores.add_lex_if_present(doc_id, boost.min(120_000), CH_BM25);
                    scores.entry_mut(doc_id).channels |= CH_EXACT;
                }
            }
            let any_missed = (0..needle_count).any(|i| !needle_matched[i]);
            if any_missed && (bmp_scores.is_empty() || (bmp_scores.len() < 4 && soa.len() <= 256)) {
                for idx in 0..soa.len() {
                    let f = soa.flag(idx);
                    if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
                        continue;
                    }
                    let doc_id = idx as DocId;
                    let clause = soa.clause_str(doc_id);
                    let mut boost = 0u32;
                    let mut hits = 0usize;
                    for i in 0..needle_count {
                        if contains_bounded_compound_ci(clause, exact_needles[i]) {
                            boost = boost.saturating_add(needle_weights[i]);
                            hits += 1;
                        }
                    }
                    if hits > 0 {
                        let floor = if hits == needle_count || boost >= 4_800 {
                            bmp_max_lex.saturating_add(6_000)
                        } else {
                            bmp_max_lex.saturating_add(2_000)
                        };
                        scores.add_lex(doc_id, boost.max(floor).min(120_000), CH_BM25);
                        scores.entry_mut(doc_id).channels |= CH_EXACT;
                    }
                }
            }
        }
    }

    if has_cjk && (bmp_scores.is_empty() || (bmp_scores.len() < 4 && soa.len() <= 256)) {
        let cjk_chunks: Vec<&str> = query
            .split(|c: char| !is_cjk_char(c))
            .filter(|s| s.chars().count() >= 2)
            .collect();
        let mut bi_buf = [0u8; 16];
        let mut bigrams: Vec<String> = Vec::new();
        for ch_run in &cjk_chunks {
            let chars: Vec<char> = ch_run.chars().collect();
            for w in chars.windows(2) {
                let mut s = String::with_capacity(8);
                s.push(w[0]);
                s.push(w[1]);
                bigrams.push(s);
            }
        }
        let mut unigrams: Vec<String> = Vec::new();
        if bigrams.is_empty() {
            for ch in query.chars().filter(|c| is_cjk_char(*c)).take(8) {
                let s = ch.encode_utf8(&mut bi_buf);
                unigrams.push(s.to_owned());
            }
        }
        if !cjk_chunks.is_empty() || !bigrams.is_empty() || !unigrams.is_empty() {
            for idx in 0..soa.len() {
                let doc_id = idx as DocId;
                let f = soa.flag(idx);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
                    continue;
                }
                let body = clause_body_slice(soa.clause_str(doc_id));
                let mut boost = 0u32;
                for run in &cjk_chunks {
                    if body.contains(run) {
                        boost = boost.saturating_add(1_800);
                    }
                }
                if boost == 0 {
                    for bg in &bigrams {
                        if body.contains(bg.as_str()) {
                            boost = boost.saturating_add(750);
                        }
                    }
                }
                if boost == 0 {
                    for ug in &unigrams {
                        if body.contains(ug.as_str()) {
                            boost = boost.saturating_add(240);
                        }
                    }
                }
                if boost > 0 {
                    scores.add_lex(doc_id, boost.min(3_200), CH_BM25);
                }
            }
        }
    }
    let _ = q_norm;
}

pub(super) fn score_symbols_triggers_and_ext(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    req: &RecallParams<'_>,
    q_norm: &str,
    terms: &[QueryTerm],
    scores: &mut ScoreTable,
) {
    if !q_norm.is_empty() {
        let raw_q = req.query;
        let clean_id = raw_q.strip_prefix("@atom:").unwrap_or(raw_q);
        if (raw_q.starts_with("@atom:")
            || (!raw_q.contains(' ')
                && !raw_q.contains('/')
                && !raw_q.contains('.')
                && !raw_q.contains(':')
                && !raw_q.contains('_')
                && clean_id.len() >= 6))
            && ep.get_atom(clean_id).is_some()
            && let Some(doc_id) = soa.doc_id_of(clean_id)
        {
            let sc = scores.entry_mut(doc_id);
            sc.struct_milli = sc.struct_milli.max(3_200);
            sc.channels |= CH_EXACT;
        }
    }

    let meta = &soa.meta;
    let has_triggers = !meta.triggers.is_empty();
    if !req.active_symbols.is_empty() || has_triggers {
        CHANNELS_SCRATCH.with(|cell| {
            let mut sc_buf = cell.borrow_mut();
            let ChannelsScratch {
                active_syms_lower,
                seen_t,
            } = &mut *sc_buf;
            active_syms_lower.clear();
            for sym in req.active_symbols {
                let norm = normalize_alias_phrase(sym);
                if norm.is_empty() {
                    continue;
                }
                let h = hash_term_u64(&norm);
                let alt = normalize_entity_alias(&norm);
                let hashes = if alt.len() >= 2 && alt != norm {
                    [Some(h), Some(hash_term_u64(&alt))]
                } else {
                    [Some(h), None]
                };
                for sh in hashes.into_iter().flatten() {
                    soa.visit_subject_docs(sh, |doc_id| {
                        let f = soa.flag(doc_id as usize);
                        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0 {
                            let sc = scores.entry_mut(doc_id);
                            sc.struct_milli = sc.struct_milli.saturating_add(1_400);
                            sc.channels |= CH_SYMBOL;
                        }
                    });
                }
                active_syms_lower.push(norm);
            }

            if has_triggers {
                seen_t.clear();
                let mut check_tok = |h: u64| {
                    for &tidx in meta.trigger_indices_for_tok(h) {
                        if !seen_t.contains(&tidx) {
                            seen_t.push(tidx);
                            if let Some(te) = meta.triggers.get(tidx as usize) {
                                let f = soa.flag(te.doc_id as usize);
                                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0
                                    && trigger_matches(te, q_norm, active_syms_lower)
                                {
                                    let sc = scores.entry_mut(te.doc_id);
                                    sc.trig_milli = sc.trig_milli.max(if te.is_operator {
                                        1_600
                                    } else {
                                        1_400
                                    });
                                    sc.channels |= CH_TRIGGER;
                                }
                            }
                        }
                    }
                };
                for qt in terms {
                    if matches!(
                        qt.kind,
                        TokenKind::ExactCompound | TokenKind::SubCompound | TokenKind::CjkTrigram
                    ) || qt.parent_exact_idx == NO_PARENT_IDX
                    {
                        check_tok(qt.hash);
                    }
                }
                for sym in active_syms_lower.iter() {
                    check_tok(hash_term_u64(sym));
                }
            }
        });
    }

    if req.include_quarantine
        && (!q_norm.is_empty() || !terms.is_empty())
        && !meta.quarantine_docs.is_empty()
    {
        let q_hash_set: FxHashSet<u64> = terms.iter().map(|t| t.hash).collect();
        let q_ascii = q_norm.is_ascii();
        for &doc_id in &meta.quarantine_docs {
            if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
                && atom.status == LifecycleState::Quarantine
            {
                let body = clause_body_slice(soa.clause_str(doc_id));
                let matched_substr = if q_norm.is_empty() {
                    false
                } else if q_ascii {
                    contains_ascii_ci(body, q_norm)
                } else {
                    body.to_ascii_lowercase().contains(q_norm)
                };
                if matched_substr {
                    scores.max_lex_at(doc_id, 1_800, CH_BM25);
                } else if !q_hash_set.is_empty() {
                    let mut matched = 0u64;
                    for_each_doc_token_hash_tf(body, |h, _| {
                        if q_hash_set.contains(&h) {
                            matched = matched.saturating_add(1);
                        }
                    });
                    if matched > 0 {
                        scores.max_lex_at(doc_id, ((matched * 900).min(1_800)) as u32, CH_BM25);
                    }
                }
            }
        }
    }
}
