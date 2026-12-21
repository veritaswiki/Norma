use std::cell::RefCell;

use norma_core::fxhash::FxHashMap;
use norma_core::query_planner::{extract_mcq_option_facets, strip_few_shot_wrapper};
use norma_core::{
    AtomKind, AtomValue, NO_PARENT_IDX, QueryTerm, TokenKind, expand_query_with_concepts,
    hash_term_u64, lemmatize_english_token, normalize_entity_alias,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{
    BlobTokenCache, DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_HAS_BLOBS,
    clause_body_slice,
};

use super::score_table::{CandScore, ScoreTable};
use super::turn_role::{TurnRole, atom_session_key, query_targets_assistant, resolve_atom_role};
use super::types::{CH_BLOB_HINT, CH_CONCEPT};

const MAX_ENTITY_TOKENS: usize = 4;
const MAX_BLOB_TILE_DOCS: usize = 16;

#[derive(Default)]
struct TileScoreScratch {
    tile_counts: FxHashMap<u32, u16>,
    doc_best: FxHashMap<DocId, usize>,
    ranked: Vec<(DocId, usize)>,
}

thread_local! {
    static TILE_SCORE_SCRATCH: RefCell<TileScoreScratch> = RefCell::new(TileScoreScratch::default());
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn contains_bounded_icase(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + nb.len() <= hb.len() {
        if let Some(win) = hb.get(i..i + nb.len())
            && win.eq_ignore_ascii_case(nb)
        {
            let left_ok = i == 0 || !hb[i - 1].is_ascii_alphanumeric();
            let right_ok = i + nb.len() == hb.len() || !hb[i + nb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_common_capitalized_word(lower: &str) -> bool {
    const COMMON: &str = " what when where who whom whose which how why did does are was were has have had can could would should will the this that these those and for with from into about after before monday tuesday wednesday thursday friday saturday sunday january february march april may june july august september october november december write give list name tell summarize summary explain describe please country city state region continent capital ";
    COMMON.split_ascii_whitespace().any(|w| w == lower)
}

fn is_query_glue_word(lower: &str) -> bool {
    const GLUE: &str = " what when where who whom whose which how why did does do done are was were has have had can could would should will shall may might must the this that these those and for with from into onto about after before during since until while kind type sort located country city state region place live lived lives work worked works moved move born ";
    GLUE.split_ascii_whitespace().any(|w| w == lower)
}

pub(super) fn detect_user_and_entity_focus(query: &str) -> (bool, Vec<String>) {
    let clean = strip_few_shot_wrapper(query);
    let mut is_user_q = false;
    let mut prev_was_how = false;
    let mut prev_roman_prefix = false;
    let mut entities: Vec<String> = Vec::new();
    for raw_w in clean.split_whitespace() {
        let trimmed =
            raw_w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}');
        if !is_user_q {
            if (prev_was_how && trimmed.eq_ignore_ascii_case("many"))
                || trimmed.eq_ignore_ascii_case("my")
                || trimmed.eq_ignore_ascii_case("me")
                || trimmed.eq_ignore_ascii_case("mine")
                || trimmed.eq_ignore_ascii_case("myself")
                || trimmed.eq_ignore_ascii_case("i've")
                || trimmed.eq_ignore_ascii_case("i'm")
                || trimmed.eq_ignore_ascii_case("i'd")
                || trimmed.eq_ignore_ascii_case("i'll")
                || (!prev_roman_prefix && trimmed.eq_ignore_ascii_case("i"))
            {
                is_user_q = true;
            } else {
                prev_was_how = trimmed.eq_ignore_ascii_case("how");
                prev_roman_prefix = trimmed.eq_ignore_ascii_case("war")
                    || trimmed.eq_ignore_ascii_case("part")
                    || trimmed.eq_ignore_ascii_case("chapter")
                    || trimmed.eq_ignore_ascii_case("phase")
                    || trimmed.eq_ignore_ascii_case("tier")
                    || trimmed.eq_ignore_ascii_case("act")
                    || trimmed.eq_ignore_ascii_case("king")
                    || trimmed.eq_ignore_ascii_case("queen")
                    || trimmed.eq_ignore_ascii_case("pope");
            }
        }
        if entities.len() >= MAX_ENTITY_TOKENS {
            if is_user_q {
                break;
            }
            continue;
        }
        let base = trimmed
            .strip_suffix("'s")
            .or_else(|| trimmed.strip_suffix("\u{2019}s"))
            .unwrap_or(trimmed);
        if base.len() >= 3 && base.is_ascii() {
            let mut chars = base.chars();
            let first_upper = chars.next().is_some_and(|c| c.is_ascii_uppercase());
            if first_upper
                && base.bytes().any(|b| b.is_ascii_lowercase())
                && base
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                let lower = base.to_ascii_lowercase();
                if !is_common_capitalized_word(&lower) && !entities.contains(&lower) {
                    entities.push(lower);
                }
            }
        }
    }
    let is_user_q = is_user_q && !query_targets_assistant(query);
    (is_user_q, entities)
}

pub(super) fn collect_lemma_and_concept_queries(
    query: &str,
    terms: &[QueryTerm],
    arena: &str,
    bmp_count: usize,
    max_bmp: u32,
    has_term: impl Fn(&str) -> bool,
) -> Vec<String> {
    let clean = strip_few_shot_wrapper(query);
    let eff_q = clean.as_ref();
    let mcq_opts = extract_mcq_option_facets(eff_q);
    let sparse = (bmp_count < 4 && max_bmp < 800) || max_bmp < 150;
    let is_question = eff_q.ends_with('?') || eff_q.ends_with('？');
    if !sparse && !is_question && mcq_opts.is_empty() {
        return Vec::new();
    }
    if !is_question
        && mcq_opts.is_empty()
        && bmp_count > 0
        && max_bmp >= 200
        && terms.iter().any(|t| {
            t.kind == TokenKind::ExactCompound
                && t.text(arena)
                    .bytes()
                    .any(|b| matches!(b, b'/' | b':' | b'_' | b'=' | b'.'))
        })
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for opt in mcq_opts {
        if !out.contains(&opt) {
            out.push(opt);
        }
    }
    for qt in terms {
        if qt.parent_exact_idx != NO_PARENT_IDX {
            continue;
        }
        let txt = qt.text(arena);
        if txt.len() < 4 || !txt.is_ascii() || !txt.bytes().all(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let lemma = lemmatize_english_token(txt);
        if lemma.len() >= 3 && lemma != txt && !out.contains(&lemma) {
            out.push(lemma);
        }
    }
    let sparse_hit = bmp_count == 0 || (bmp_count < 4 && max_bmp < 800);
    if sparse_hit || is_question {
        let q_lower = eff_q.to_ascii_lowercase();
        if is_question && sparse_hit {
            for target in norma_lexicon::detect_wh_targets(&q_lower) {
                let tag = target.tag().to_string();
                if !out.contains(&tag) {
                    out.push(tag);
                }
            }
        }
        let mut gap_toks: Vec<&str> = Vec::with_capacity(terms.len());
        for qt in terms {
            if qt.parent_exact_idx != NO_PARENT_IDX {
                continue;
            }
            let txt = qt.text(arena);
            let is_gap = if bmp_count == 0 {
                true
            } else {
                !has_term(txt)
                    && (sparse_hit
                        || (txt.len() >= 4
                            && !matches!(
                                txt,
                                "type"
                                    | "kind"
                                    | "make"
                                    | "broke"
                                    | "went"
                                    | "first"
                                    | "find"
                                    | "more"
                                    | "other"
                                    | "others"
                                    | "based"
                                    | "likely"
                                    | "might"
                                    | "want"
                                    | "work"
                                    | "prefer"
                                    | "enjoy"
                                    | "during"
                                    | "after"
                                    | "before"
                                    | "start"
                                    | "pursue"
                                    | "eating"
                                    | "having"
                                    | "getting"
                            )))
            };
            if txt.len() >= 3
                && txt.is_ascii()
                && txt.bytes().all(|b| b.is_ascii_alphabetic())
                && !is_query_glue_word(txt)
                && is_gap
            {
                gap_toks.push(txt);
            }
        }
        if !gap_toks.is_empty()
            && let Some(lex) = norma_lexicon::default_lexicon()
        {
            let mut expanded = lex.expand_query_sense_gated(&q_lower, &gap_toks);
            if bmp_count > 0 {
                let min_w = if sparse_hit { 180 } else { 192 };
                expanded.retain(|e| e.weight_q8 >= min_w && has_term(&e.term));
            }
            expanded.sort_unstable_by(|a, b| {
                b.weight_q8
                    .cmp(&a.weight_q8)
                    .then_with(|| a.term.cmp(&b.term))
            });
            let cap = if bmp_count == 0 {
                24
            } else if sparse_hit {
                12
            } else {
                6
            };
            for exp in expanded.into_iter().take(cap) {
                if !out.contains(&exp.term) {
                    out.push(exp.term);
                }
            }
        }
    }
    if (sparse || (is_question && max_bmp < 600))
        && !(bmp_count > 0 && max_bmp >= 1_200 && !is_question)
    {
        for term in expand_query_with_concepts(eff_q, 12) {
            if !out.contains(&term) {
                out.push(term);
            }
        }
    }
    out
}

pub(super) fn apply_concept_bmp_hits(
    soa: &SpaceSoaArena,
    bmp_hits: &[(u32, u32)],
    scores: &mut ScoreTable,
) {
    for &(doc_id, raw_sc) in bmp_hits {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let sc = scores.entry_mut(doc_id);
        let pts = raw_sc.clamp(250, 1_800);
        sc.sem_milli = sc.sem_milli.max(pts);
        sc.channels |= CH_CONCEPT;
    }
}

fn boost_rare_entity_anchors(
    soa: &SpaceSoaArena,
    query_entities: &[String],
    scores: &mut ScoreTable,
) {
    if query_entities.is_empty() {
        return;
    }
    for ent in query_entities {
        if is_query_glue_word(ent) {
            continue;
        }
        let norm = normalize_entity_alias(ent);
        let key = if norm.is_empty() { ent.as_str() } else { &norm };
        let eh = hash_term_u64(key);
        let mut live_cnt = 0usize;
        soa.visit_subject_docs(eh, |d| {
            let f = soa.flag(d as usize);
            if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0 {
                live_cnt += 1;
            }
        });
        if live_cnt > 0 && live_cnt <= 5 {
            soa.visit_subject_docs(eh, |doc_id| {
                let f = soa.flag(doc_id as usize);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0 {
                    let sc = scores.entry_mut(doc_id);
                    sc.struct_milli = sc.struct_milli.max(1_800);
                    sc.lex_milli = sc.lex_milli.saturating_add(1_000);
                    sc.sem_milli = sc.sem_milli.saturating_add(1_400);
                    sc.channels |= CH_CONCEPT;
                }
            });
        }
    }
}

pub(super) fn apply_role_entity_and_blob_tile_adjustments(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    blob_overlaps: &[(DocId, usize)],
    is_user_q: bool,
    query_entities: &[String],
    scores: &mut ScoreTable,
) {
    boost_rare_entity_anchors(soa, query_entities, scores);
    if scores.is_empty() {
        return;
    }
    let do_role_entity = (is_user_q && scores.len() <= 2_048)
        || (!query_entities.is_empty() && scores.len() <= 2_048);
    let has_blob_tiles = !blob_overlaps.is_empty();
    if !do_role_entity && !has_blob_tiles {
        return;
    }

    let mut updates: Vec<(DocId, u32, u32)> = Vec::new();
    let mut blob_cands: Vec<(DocId, u64)> = Vec::new();
    let mut entity_hits: Vec<(DocId, usize, bool)> = Vec::new();
    let mut entity_doc_counts: Vec<usize> = vec![0; query_entities.len()];

    scores.for_each(|doc_id, sc| {
        let flags = soa.flag(doc_id as usize);
        let check_blob = has_blob_tiles && (flags & SOA_FLAG_HAS_BLOBS) != 0;
        if !do_role_entity && !check_blob {
            return;
        }
        let mut add_sem = 0u32;
        let mut sub_lex = 0u32;

        if do_role_entity
            && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State {
                subject,
                value: AtomValue::Literal(text),
                ..
            } = &atom.kind
        {
            if is_user_q {
                let dl = soa.doc_len(doc_id as usize);
                match resolve_atom_role(soa, ep, atom) {
                    TurnRole::User => {
                        add_sem = add_sem.saturating_add(850);
                    }
                    TurnRole::Assistant if dl >= 80 => {
                        sub_lex = sc.lex_milli.min(260);
                    }
                    _ => {}
                }
            }
            if !query_entities.is_empty() {
                let head_end = floor_char_boundary(text, 96);
                let head = text.get(..head_end).unwrap_or("");
                for (e_idx, e) in query_entities.iter().enumerate() {
                    let in_head =
                        contains_bounded_icase(head, e) || contains_bounded_icase(subject, e);
                    if in_head || contains_bounded_icase(text, e) {
                        entity_doc_counts[e_idx] += 1;
                        entity_hits.push((doc_id, e_idx, in_head));
                    }
                }
            }
        }

        if check_blob {
            let rank_key = u64::from(sc.lex_milli)
                .saturating_add(u64::from(sc.struct_milli))
                .saturating_add(u64::from(sc.sem_milli))
                .saturating_add(u64::from(add_sem));
            blob_cands.push((doc_id, rank_key));
        }

        if add_sem > 0 || sub_lex > 0 {
            updates.push((doc_id, add_sem, sub_lex));
        }
    });

    if !blob_cands.is_empty() {
        const TOP_BLOB_DOCS: usize = 8;
        if blob_cands.len() > TOP_BLOB_DOCS {
            blob_cands.select_nth_unstable_by(TOP_BLOB_DOCS, |a, b| b.1.cmp(&a.1));
            blob_cands.truncate(TOP_BLOB_DOCS);
        }
        for (doc_id, _) in blob_cands {
            if let Some(&(_, best_overlap)) = blob_overlaps.iter().find(|&&(d, _)| d == doc_id)
                && best_overlap >= 2
            {
                let tile_boost = u32::try_from(best_overlap.saturating_mul(550))
                    .unwrap_or(2_600)
                    .min(2_600);
                let sc = scores.entry_mut(doc_id);
                sc.sem_milli = sc.sem_milli.saturating_add(tile_boost);
                sc.channels |= CH_BLOB_HINT;
            }
        }
    }

    for (doc_id, e_idx, in_head) in entity_hits {
        let rare = entity_doc_counts.get(e_idx).copied().unwrap_or(0) <= 3;
        let boost = match (rare, in_head) {
            (true, true) => 2_200,
            (true, false) => 1_200,
            (false, true) => 420,
            (false, false) => 240,
        };
        let sc = scores.entry_mut(doc_id);
        sc.sem_milli = sc.sem_milli.saturating_add(boost);
    }
    for (doc_id, add_sem, sub_lex) in updates {
        let sc = scores.entry_mut(doc_id);
        if add_sem > 0 {
            sc.sem_milli = sc.sem_milli.saturating_add(add_sem);
        }
        if sub_lex > 0 {
            sc.lex_milli = sc.lex_milli.saturating_sub(sub_lex);
        }
    }
}

pub(super) fn score_blob_docs_via_tiles(
    soa: &SpaceSoaArena,
    blob_tiles: &BlobTokenCache,
    blob_tile_4mib_active: bool,
    q_hashes: &[u64],
    scores: &mut ScoreTable,
    blob_overlaps: &mut Vec<(DocId, usize)>,
) {
    blob_overlaps.clear();
    if (!blob_tiles.has_any_tiles && blob_tiles.postings_4mib.is_none()) || q_hashes.is_empty() {
        return;
    }
    let min_overlap: usize = if !scores.is_empty() && q_hashes.len() >= 2 {
        2
    } else {
        1
    };
    if blob_tile_4mib_active && blob_tiles.postings_4mib.is_some() {
        let mut ranked = crate::blob_tile_postings::score_blob_tiles_bm25(
            blob_tiles,
            q_hashes,
            soa.flags_slice(),
        );
        ranked.retain(|&(_, _, ov)| ov >= min_overlap);
        for &(doc_id, _, ov) in &ranked {
            if ov >= 2 {
                blob_overlaps.push((doc_id, ov));
            }
        }
        ranked.truncate(MAX_BLOB_TILE_DOCS);
        for (doc_id, bm25_milli, ov) in ranked {
            let lex = bm25_milli.min(3_000);
            let sem = u32::try_from(ov.saturating_mul(550))
                .unwrap_or(2_600)
                .min(2_600)
                .max(bm25_milli / 2);
            scores.max_lex_at(doc_id, lex, CH_BLOB_HINT);
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(sem);
        }
    }
    if !blob_tiles.has_any_tiles {
        return;
    }
    TILE_SCORE_SCRATCH.with(|cell| {
        let mut sc_buf = cell.borrow_mut();
        let TileScoreScratch {
            tile_counts,
            doc_best,
            ranked,
        } = &mut *sc_buf;
        tile_counts.clear();
        for &h in q_hashes {
            if let Some(tidxs) = blob_tiles.tok_to_tiles.get(&h) {
                for &tidx in tidxs {
                    let c = tile_counts.entry(tidx).or_insert(0);
                    *c = c.saturating_add(1);
                }
            }
        }
        if tile_counts.is_empty() {
            return;
        }
        doc_best.clear();
        for (&tidx, &cnt) in tile_counts.iter() {
            let ov = usize::from(cnt);
            if ov >= min_overlap
                && let Some(&doc_id) = blob_tiles.tile_docs.get(tidx as usize)
            {
                let flags = soa.flag(doc_id as usize);
                if (flags & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0 {
                    let best = doc_best.entry(doc_id).or_insert(0);
                    *best = (*best).max(ov);
                }
            }
        }
        if doc_best.is_empty() {
            return;
        }
        for (&doc_id, &ov) in doc_best.iter() {
            if ov >= 2 {
                blob_overlaps.push((doc_id, ov));
            }
        }
        ranked.clear();
        ranked.extend(doc_best.iter().map(|(&d, &ov)| (d, ov)));
        if ranked.len() > MAX_BLOB_TILE_DOCS {
            ranked.select_nth_unstable_by(MAX_BLOB_TILE_DOCS, |a, b| b.1.cmp(&a.1));
            ranked.truncate(MAX_BLOB_TILE_DOCS);
        }
        for &(doc_id, best_overlap) in ranked.iter() {
            let lex = u32::try_from(best_overlap.saturating_mul(900))
                .unwrap_or(2_800)
                .min(2_800);
            let sem = u32::try_from(best_overlap.saturating_mul(550))
                .unwrap_or(2_600)
                .min(2_600);
            scores.max_lex_at(doc_id, lex, CH_BLOB_HINT);
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(sem);
        }
    });
}

fn body_has_numeric_or_currency(clause: &str) -> bool {
    let mut body = clause_body_slice(clause);
    if let Some((_, rhs)) = body.split_once(" = ") {
        body = rhs.trim().trim_matches('"');
    }
    if let Some((bracket, rest)) = body.strip_prefix('[').and_then(|s| s.split_once(']'))
        && bracket.len() <= 128
    {
        body = rest.trim_start();
    }
    body.bytes().any(|b| b.is_ascii_digit() || b == b'$') || body.contains(['€', '£', '¥'])
}

pub(super) fn boost_multi_session_numeric_turns(soa: &SpaceSoaArena, scores: &mut ScoreTable) {
    if scores.is_empty() {
        return;
    }
    let mut boosts: Vec<DocId> = Vec::new();
    scores.for_each(|doc_id, _| {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0
            && body_has_numeric_or_currency(soa.clause_str(doc_id))
        {
            boosts.push(doc_id);
        }
    });
    for doc_id in boosts {
        let sc = scores.entry_mut(doc_id);
        sc.sem_milli = sc.sem_milli.saturating_add(750);
    }
}

pub(super) fn reorder_round_robin_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    ranked: Vec<(DocId, CandScore)>,
    max_per_session: usize,
    limit: usize,
    is_user_q: bool,
) -> Vec<(DocId, CandScore)> {
    if ranked.len() <= 2 || max_per_session == 0 {
        return ranked;
    }
    let mut sess_to_idx: FxHashMap<&str, usize> = FxHashMap::default();
    let mut buckets: Vec<Vec<usize>> = Vec::new();
    for (idx, &(doc_id, _)) in ranked.iter().enumerate() {
        let skey = soa
            .atom_id_at(doc_id)
            .and_then(|aid| ep.get_atom(aid))
            .map_or("default", |atom| atom_session_key(soa, doc_id, atom));
        let b_idx = if let Some(&existing) = sess_to_idx.get(skey) {
            existing
        } else {
            let next = buckets.len();
            sess_to_idx.insert(skey, next);
            buckets.push(Vec::new());
            next
        };
        if let Some(b) = buckets.get_mut(b_idx) {
            b.push(idx);
        }
    }
    if buckets.len() <= 1 {
        return ranked;
    }
    if is_user_q {
        for bucket in &mut buckets {
            if bucket.len() > 1 {
                bucket.sort_by_key(|&orig_idx| {
                    let doc_opt = ranked.get(orig_idx).map(|&(d, _)| d);
                    let role = doc_opt
                        .and_then(|d| soa.atom_id_at(d).and_then(|aid| ep.get_atom(aid)))
                        .map_or(TurnRole::Other, |a| resolve_atom_role(soa, ep, a));
                    let role_rank = match role {
                        TurnRole::User => 0u8,
                        TurnRole::Other => 1u8,
                        TurnRole::Assistant => 2u8,
                    };
                    let no_num =
                        !doc_opt.is_some_and(|d| body_has_numeric_or_currency(soa.clause_str(d)));
                    (role_rank, no_num)
                });
            }
        }
    }

    let target_len = limit.max(ranked.len());
    let mut picked = vec![false; ranked.len()];
    let mut reordered = Vec::with_capacity(ranked.len());

    for round in 0..max_per_session {
        for bucket in &buckets {
            if reordered.len() >= target_len {
                break;
            }
            if let Some(&orig_idx) = bucket.get(round)
                && let Some(flag) = picked.get_mut(orig_idx)
                && !*flag
            {
                *flag = true;
                let mut item = ranked[orig_idx];
                if round == 0 {
                    item.1.sem_milli = item.1.sem_milli.saturating_add(600);
                }
                reordered.push(item);
            }
        }
    }
    for (idx, item) in ranked.into_iter().enumerate() {
        if !picked.get(idx).copied().unwrap_or(false) {
            reordered.push(item);
        }
    }
    reordered
}
