use norma_core::{
    Atom, AtomKind, AtomValue, NO_PARENT_IDX, QueryTerm, hash_term_u64, lemmatize_english_token,
    normalize_entity_alias,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, clause_body_slice};

use super::engine_helpers::collect_sibling_tile_docs;
use super::score_table::ScoreTable;
use super::turn_role::strip_tile_suffix;
use super::types::{CH_BM25, CH_GRAPH_NEIGHBOR};

const MAX_SEED_TILES: usize = 8;
const MAX_LEAD_HEADER_BYTES: usize = 140;
const MAX_DOCTREE_EXPAND_SKELETONS: usize = 4;
const MAX_DOCTREE_LEAVES_PER_SKELETON: usize = 2;

pub(super) fn is_doctree_skeleton_slot(slot: &str) -> bool {
    slot.starts_with("dt_sec_") || slot.starts_with("dt_sub_")
}

pub(super) fn is_doctree_leaf_slot(slot: &str) -> bool {
    slot.starts_with("dt_leaf_")
}

pub(super) fn doctree_subject_hash(raw: &str) -> Option<u64> {
    let norm = normalize_entity_alias(raw);
    let key = if norm.is_empty() { raw.trim() } else { &norm };
    (!key.is_empty()).then(|| hash_term_u64(key))
}

fn doctree_payload_text<'a>(
    soa: &'a SpaceSoaArena,
    ep: &'a EpistemicState,
    doc_id: DocId,
) -> &'a str {
    if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
        && let AtomKind::State { value, .. } = &atom.kind
    {
        match value {
            AtomValue::Literal(s) => return s.as_str(),
            AtomValue::Tuple(items) => {
                if let Some(AtomValue::Literal(s)) = items.first() {
                    return s.as_str();
                }
            }
            _ => {}
        }
    }
    clause_body_slice(soa.clause_str(doc_id))
}

pub(super) fn doctree_parent_subj(atom: &Atom) -> Option<&str> {
    if let AtomKind::State {
        value: AtomValue::Tuple(items),
        ..
    } = &atom.kind
        && let Some(AtomValue::Sym(p)) = items.get(1)
    {
        return Some(p.as_str());
    }
    None
}

fn extract_cjk_bigrams(query: &str) -> Vec<String> {
    let cjk: Vec<char> = query
        .chars()
        .filter(|&c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
        .collect();
    let mut out = Vec::new();
    for win in cjk.windows(2) {
        let s: String = win.iter().collect();
        if !out.contains(&s) {
            out.push(s);
            if out.len() >= 24 {
                break;
            }
        }
    }
    if out.is_empty() {
        for &ch in cjk.iter().take(12) {
            let s = ch.to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

fn score_doctree_bilingual(text: &str, facets: &[(String, u32)], cjk: &[String]) -> (u32, usize) {
    let (mut score, mut hits) = (0u32, 0usize);
    for (tok, wt) in facets {
        if contains_token_icase(text, tok) {
            score = score.saturating_add(*wt);
            hits += 1;
        }
    }
    for bg in cjk {
        if text.contains(bg.as_str()) {
            score = score.saturating_add(if bg.chars().count() >= 2 { 550 } else { 220 });
            hits += 1;
        }
    }
    if hits > 0 && has_currency_or_digit(text) {
        score = score.saturating_add(300);
    }
    (score, hits)
}

fn expand_doctree_skeleton_to_leaves(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    facets: &[(String, u32)],
    scores: &mut ScoreTable,
) {
    let cjk = extract_cjk_bigrams(query);
    if facets.is_empty() && cjk.is_empty() {
        return;
    }

    let mut skel_seeds: Vec<(DocId, String, bool, u64)> = Vec::new();
    let mut leaf_seeds: Vec<(u64, DocId, String)> = Vec::new();
    scores.for_each(|doc_id, sc| {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State { subject, slot, .. } = &atom.kind
        {
            let tot = sc.total_score_milli_bonus(0);
            if is_doctree_skeleton_slot(slot) {
                skel_seeds.push((doc_id, subject.clone(), slot.starts_with("dt_sub_"), tot));
            } else if is_doctree_leaf_slot(slot)
                && let Some(ps) = doctree_parent_subj(atom)
                && ps.contains("#n")
            {
                leaf_seeds.push((tot, doc_id, ps.to_owned()));
            }
        }
    });

    leaf_seeds.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (leaf_tot, _, parent_subj) in leaf_seeds.into_iter().take(8) {
        if let Some(ph) = doctree_subject_hash(&parent_subj) {
            soa.visit_subject_docs(ph, |cand| {
                if let Some(atom) = soa.atom_id_at(cand).and_then(|aid| ep.get_atom(aid))
                    && let AtomKind::State { subject, slot, .. } = &atom.kind
                    && subject == &parent_subj
                    && is_doctree_skeleton_slot(slot)
                {
                    let e = scores.entry_mut(cand);
                    e.struct_milli = e
                        .struct_milli
                        .max(u32::try_from((leaf_tot / 3).clamp(600, 3_200)).unwrap_or(1_200));
                    e.channels |= CH_GRAPH_NEIGHBOR;
                    let tot = e.total_score_milli_bonus(0);
                    if !skel_seeds.iter().any(|(d, _, _, _)| *d == cand) {
                        skel_seeds.push((cand, subject.clone(), slot.starts_with("dt_sub_"), tot));
                    }
                }
            });
        }
    }

    let mut sub_additions = Vec::new();
    skel_seeds.sort_unstable_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
    for &(_, ref sec_subj, is_sub, sec_tot) in skel_seeds.iter().take(6) {
        if is_sub {
            continue;
        }
        if let Some(sh) = doctree_subject_hash(sec_subj) {
            soa.visit_subject_docs(sh, |cand| {
                if let Some(atom) = soa.atom_id_at(cand).and_then(|aid| ep.get_atom(aid))
                    && let AtomKind::State { subject, slot, .. } = &atom.kind
                    && slot.starts_with("dt_sub_")
                    && doctree_parent_subj(atom) == Some(sec_subj.as_str())
                {
                    let (f_sc, f_hits) =
                        score_doctree_bilingual(doctree_payload_text(soa, ep, cand), facets, &cjk);
                    if f_hits > 0 {
                        let boost = u32::try_from(
                            ((sec_tot / 4).saturating_add(u64::from(f_sc))).clamp(500, 3_600),
                        )
                        .unwrap_or(1_800);
                        let e = scores.entry_mut(cand);
                        e.struct_milli = e.struct_milli.max(boost);
                        e.channels |= CH_GRAPH_NEIGHBOR | CH_BM25;
                        sub_additions.push((
                            cand,
                            subject.clone(),
                            true,
                            e.total_score_milli_bonus(0),
                        ));
                    }
                }
            });
        }
    }
    for item in sub_additions {
        if !skel_seeds.iter().any(|(d, _, _, _)| *d == item.0) {
            skel_seeds.push(item);
        }
    }

    let mut ranked: Vec<(u64, bool, DocId, String)> = skel_seeds
        .into_iter()
        .map(|(d, subj, is_sub, tot)| {
            let (f_sc, _) = score_doctree_bilingual(doctree_payload_text(soa, ep, d), facets, &cjk);
            (tot.saturating_add(u64::from(f_sc)), is_sub, d, subj)
        })
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    for (skel_rank, _, skel_doc, skel_subj) in ranked.into_iter().take(MAX_DOCTREE_EXPAND_SKELETONS)
    {
        let Some(sh) = doctree_subject_hash(&skel_subj) else {
            continue;
        };
        let skel_cur = scores
            .get(skel_doc)
            .map_or(0, |s| s.total_score_milli_bonus(0));
        let mut leaves = Vec::new();
        soa.visit_subject_docs(sh, |cand| {
            if let Some(atom) = soa.atom_id_at(cand).and_then(|aid| ep.get_atom(aid))
                && let AtomKind::State { slot, .. } = &atom.kind
                && is_doctree_leaf_slot(slot)
                && doctree_parent_subj(atom) == Some(skel_subj.as_str())
            {
                let (f_sc, f_hits) =
                    score_doctree_bilingual(doctree_payload_text(soa, ep, cand), facets, &cjk);
                leaves.push((f_sc, f_hits, cand));
            }
        });
        if leaves.is_empty() {
            continue;
        }
        leaves.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let take_n = if leaves[0].1 > 0 {
            MAX_DOCTREE_LEAVES_PER_SKELETON
        } else {
            1
        };
        for (expanded, (f_sc, f_hits, leaf_doc)) in leaves.into_iter().enumerate() {
            if expanded >= take_n || (expanded > 0 && f_hits == 0) {
                break;
            }
            let headroom = (skel_cur / 5).clamp(200, 1_400);
            let boost = u32::try_from(
                (skel_cur / 2)
                    .saturating_add(u64::from(f_sc).min(headroom))
                    .min(skel_rank.saturating_add(headroom))
                    .clamp(600, 4_800),
            )
            .unwrap_or(2_400);
            let e = scores.entry_mut(leaf_doc);
            e.sem_milli = e.sem_milli.max(boost);
            e.channels |= CH_GRAPH_NEIGHBOR | CH_BM25;
        }
    }
}

fn is_tile_stopword(w: &str) -> bool {
    const STOP: &str = " what when where which who whom whose how why many much did does do done was were are is be been being has have had can could would should will shall the and for with from into onto about after before between during since until while this that these those there their they them your you our out back remind previous earlier conversation chat ";
    w.len() < 3 || STOP.split_ascii_whitespace().any(|s| s == w)
}

fn contains_token_icase(haystack: &str, needle: &str) -> bool {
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

fn has_currency_or_digit(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_digit() || b == b'$') || s.contains(['€', '£', '¥'])
}

fn extract_tile_query_facets(query: &str, terms: &[QueryTerm], arena: &str) -> Vec<(String, u32)> {
    let mut facets: Vec<(String, u32)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut push_facet = |tok: &str, wt: u32| {
        let low = tok.to_ascii_lowercase();
        if low.is_empty() || seen.contains(&low) {
            return;
        }
        seen.push(low.clone());
        facets.push((low, wt));
    };

    for raw in query.split_whitespace() {
        let trimmed =
            raw.trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '$' | '€' | '£' | '¥'));
        if trimmed.is_empty() {
            continue;
        }
        if has_currency_or_digit(trimmed) {
            push_facet(trimmed, 900);
            let digits_only: String = trimmed.chars().filter(char::is_ascii_digit).collect();
            if !digits_only.is_empty() && digits_only != trimmed {
                push_facet(&digits_only, 800);
            }
        }
    }

    for qt in terms {
        if qt.parent_exact_idx != NO_PARENT_IDX {
            continue;
        }
        let txt = qt.text(arena);
        if is_tile_stopword(txt) {
            continue;
        }
        let wt = if has_currency_or_digit(txt) {
            900
        } else if txt.len() >= 5 {
            650
        } else {
            450
        };
        push_facet(txt, wt);
        if txt.len() >= 4 && txt.is_ascii() {
            let lem = lemmatize_english_token(txt);
            if lem.len() >= 3 && lem != txt {
                push_facet(&lem, wt.saturating_sub(100));
            }
        }
    }
    facets.truncate(16);
    facets
}

fn tile_body_text<'a>(soa: &'a SpaceSoaArena, ep: &'a EpistemicState, doc_id: DocId) -> &'a str {
    if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
        && let AtomKind::State {
            value: AtomValue::Literal(s),
            ..
        } = &atom.kind
    {
        return s.as_str();
    }
    clause_body_slice(soa.clause_str(doc_id))
}

pub(super) fn propagate_sibling_tile_scores(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    terms: &[QueryTerm],
    arena: &str,
    scores: &mut ScoreTable,
) {
    if scores.is_empty() || !soa.has_subject_docs() {
        return;
    }
    let facets = extract_tile_query_facets(query, terms, arena);
    let has_cjk = !query.is_ascii()
        && query
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    if facets.is_empty() && !has_cjk {
        return;
    }

    let mut top_tiled: Vec<(u64, DocId, u32)> = Vec::new();
    let mut has_doctree = false;
    scores.for_each(|doc_id, sc| {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State { slot, .. } = &atom.kind
        {
            if strip_tile_suffix(slot).is_some() {
                let total = u64::from(sc.lex_milli)
                    .saturating_add(u64::from(sc.struct_milli))
                    .saturating_add(u64::from(sc.sem_milli));
                top_tiled.push((total, doc_id, sc.lex_milli));
            } else if is_doctree_skeleton_slot(slot) || is_doctree_leaf_slot(slot) {
                has_doctree = true;
            }
        }
    });
    if has_doctree {
        expand_doctree_skeleton_to_leaves(soa, ep, query, &facets, scores);
    }
    if top_tiled.is_empty() {
        return;
    }
    top_tiled.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut groups: Vec<(String, String, u32)> = Vec::new();
    for (_, doc_id, seed_lex) in top_tiled {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State { subject, slot, .. } = &atom.kind
            && let Some(base_slot) = strip_tile_suffix(slot)
            && !groups
                .iter()
                .any(|(s, b, _)| s == subject && b == base_slot)
        {
            groups.push((subject.clone(), base_slot.to_owned(), seed_lex));
            if groups.len() >= MAX_SEED_TILES {
                break;
            }
        }
    }

    let mut initial_totals: Vec<(DocId, u64)> = Vec::new();
    scores.for_each(|doc_id, sc| {
        initial_totals.push((doc_id, sc.total_score_milli_bonus(0)));
    });

    const MAX_SIBLING_PROPAGATION_TILES: usize = 128;
    let mut sibs: Vec<(DocId, bool)> = Vec::new();
    for (subject, base_slot, seed_lex) in groups {
        collect_sibling_tile_docs(soa, ep, &subject, &base_slot, &mut sibs);
        if sibs.len() <= 1 || sibs.len() > MAX_SIBLING_PROPAGATION_TILES {
            continue;
        }
        let lead_doc = sibs.iter().find(|&&(_, is_lead)| is_lead).map(|&(d, _)| d);
        let lead_body = lead_doc.map_or("", |d| tile_body_text(soa, ep, d));
        let mut lead_covered = vec![false; facets.len()];
        for (i, (tok, _)) in facets.iter().enumerate() {
            if contains_token_icase(lead_body, tok) {
                lead_covered[i] = true;
            }
        }

        let mut best_sib: Option<(DocId, bool, u32, usize)> = None;
        for &(sib_doc, is_lead) in &sibs {
            let body = tile_body_text(soa, ep, sib_doc);
            let mut rem_score = 0u32;
            let mut rem_hits = 0usize;
            for (i, (tok, wt)) in facets.iter().enumerate() {
                if contains_token_icase(body, tok) {
                    let bonus = if !is_lead && !lead_covered[i] {
                        wt.saturating_add(700)
                    } else {
                        *wt / 2
                    };
                    rem_score = rem_score.saturating_add(bonus);
                    if !lead_covered[i] {
                        rem_hits += 1;
                    }
                }
            }
            if !is_lead && rem_hits > 0 && has_currency_or_digit(body) {
                rem_score = rem_score.saturating_add(450);
            }
            if best_sib.is_none_or(|(_, _, bs, bh)| (rem_score, rem_hits) > (bs, bh)) {
                best_sib = Some((sib_doc, is_lead, rem_score, rem_hits));
            }
        }

        if let Some((best_doc, is_lead, best_rem, rem_hits)) = best_sib
            && best_rem > 0
            && (!is_lead || rem_hits > 0)
        {
            let group_max_total = sibs
                .iter()
                .filter_map(|&(d, _)| scores.get(d).map(|s| s.total_score_milli_bonus(0)))
                .max()
                .unwrap_or(0);
            let next_higher_total = initial_totals
                .iter()
                .filter(|&&(d, t)| t > group_max_total && !sibs.iter().any(|&(sd, _)| sd == d))
                .map(|&(_, t)| t)
                .min();
            let rel_headroom = (group_max_total / 4).clamp(1, 1_500);
            let total_cap = match next_higher_total {
                Some(next_hi) => group_max_total
                    .saturating_add(rel_headroom)
                    .min(next_hi.saturating_sub(1)),
                None => group_max_total.saturating_add(rel_headroom),
            };
            let lead_lex = lead_doc
                .and_then(|d| scores.get(d).map(|s| s.lex_milli))
                .unwrap_or(seed_lex);
            let cur_total = scores
                .get(best_doc)
                .map_or(0, |s| s.total_score_milli_bonus(0));
            let desired_total = if !is_lead && rem_hits > 0 {
                total_cap
            } else {
                cur_total
                    .saturating_add(u64::from(best_rem).min(rel_headroom))
                    .min(total_cap)
            };
            let sc = scores.entry_mut(best_doc);
            sc.channels |= CH_GRAPH_NEIGHBOR | CH_BM25;
            if desired_total > cur_total {
                let delta = desired_total.saturating_sub(cur_total);
                let max_lex_target = lead_lex.max(seed_lex).saturating_add(700).min(24_000);
                let lex_room = u64::from(max_lex_target.saturating_sub(sc.lex_milli));
                let lex_add = (delta / 2).min(lex_room);
                let lex_add_u32 = u32::try_from(lex_add).unwrap_or(u32::MAX);
                sc.lex_milli = sc.lex_milli.saturating_add(lex_add_u32);
                let sem_rem = delta.saturating_sub(lex_add.saturating_mul(2));
                let sem_add_u32 = u32::try_from(sem_rem).unwrap_or(u32::MAX);
                sc.sem_milli = sc.sem_milli.saturating_add(sem_add_u32);
            }
        }
    }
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

pub(super) fn find_lead_tile_header(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    subject: &str,
    base_slot: &str,
) -> Option<String> {
    let mut sibs = Vec::new();
    collect_sibling_tile_docs(soa, ep, subject, base_slot, &mut sibs);
    let (lead_doc, _) = sibs.into_iter().find(|&(_, is_lead)| is_lead)?;
    let raw = tile_body_text(soa, ep, lead_doc).trim();
    if raw.is_empty() {
        return None;
    }
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(raw);
    let end = if first_line.len() <= MAX_LEAD_HEADER_BYTES {
        first_line.len()
    } else {
        let cap = floor_char_boundary(first_line, MAX_LEAD_HEADER_BYTES);
        let head = first_line.get(..cap).unwrap_or(first_line);
        head.rfind(char::is_whitespace)
            .filter(|&p| p >= MAX_LEAD_HEADER_BYTES / 2)
            .unwrap_or(cap)
    };
    let clipped = first_line.get(..end).unwrap_or("").trim();
    (!clipped.is_empty()).then(|| clipped.to_owned())
}

#[cfg(test)]
mod tests {
    use norma_core::{Cardinality, QueryTokenScratch, ScopeKey, WitnessKind, tokenize_query_into};

    use crate::bulk::{BulkAtomInput, BulkIngestItem};
    use crate::{NormaStore, StoreConfig, TempDirGuard};

    use super::*;

    #[test]
    fn sibling_tile_relative_cap_prevents_cross_session_rank_inversion() {
        let dir = TempDirGuard::new("norma-tiles-cap").expect("tempdir");
        let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");

        let make_tile = |sess: &str, slot: &str, body: &str| {
            let mut inp = BulkAtomInput::new(
                "sp_tile_cap",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("turn:{sess}:0"),
                    slot: slot.to_owned(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(body.to_owned()),
                },
                WitnessKind::ToolReceipt,
            );
            inp.session_id = sess.to_owned();
            BulkIngestItem::Atom(Box::new(inp))
        };

        store
            .ingest_batch(vec![
                make_tile(
                    "sess_high",
                    "content_t000",
                    "[2023-08-01 | sess_high | user] Primary deployment budget overview.",
                ),
                make_tile(
                    "sess_high",
                    "content_t001",
                    "Primary deployment uses standard staging cluster settings.",
                ),
                make_tile(
                    "sess_low",
                    "content_t000",
                    "[2023-08-02 | sess_low | user] Secondary archive notes overview.",
                ),
                make_tile(
                    "sess_low",
                    "content_t001",
                    "Invoice $9500 for 42 nodes across 7 regions with $1200 reserve and 88 cores.",
                ),
            ])
            .expect("ingest tiled sessions");

        let query = "deployment budget invoice $9500 42 nodes 7 regions $1200 reserve 88 cores";
        let mut scratch = QueryTokenScratch::default();
        tokenize_query_into(query, &mut scratch);

        store
            .db
            .with_space_soa("sp_tile_cap", |soa, ep| {
                let mut doc_high_lead = None;
                let mut doc_low_lead = None;
                let mut doc_low_detail = None;
                for doc_id in 0..soa.len() as DocId {
                    if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
                        && let AtomKind::State { subject, slot, .. } = &atom.kind
                    {
                        match (subject.as_str(), slot.as_str()) {
                            ("turn:sess_high:0", "content_t000") => doc_high_lead = Some(doc_id),
                            ("turn:sess_low:0", "content_t000") => doc_low_lead = Some(doc_id),
                            ("turn:sess_low:0", "content_t001") => doc_low_detail = Some(doc_id),
                            _ => {}
                        }
                    }
                }
                let d_hi = doc_high_lead.expect("sess_high lead doc");
                let d_lo0 = doc_low_lead.expect("sess_low lead doc");
                let d_lo1 = doc_low_detail.expect("sess_low detail doc");

                for (hi_lex, lo_lex) in [(3_500u32, 2_000u32), (2_050u32, 2_000u32)] {
                    let mut scores = ScoreTable::default();
                    scores.reset(soa.len());
                    scores.entry_mut(d_hi).lex_milli = hi_lex;
                    scores.entry_mut(d_lo0).lex_milli = lo_lex;

                    let hi_before = scores
                        .get(d_hi)
                        .expect("hi before")
                        .total_score_milli_bonus(0);
                    let lo_before = scores
                        .get(d_lo0)
                        .expect("lo before")
                        .total_score_milli_bonus(0);
                    assert!(hi_before > lo_before);

                    propagate_sibling_tile_scores(
                        soa,
                        ep,
                        query,
                        scratch.terms(),
                        scratch.arena(),
                        &mut scores,
                    );

                    let hi_after = scores
                        .get(d_hi)
                        .expect("hi after")
                        .total_score_milli_bonus(0);
                    let lo_lead_after = scores
                        .get(d_lo0)
                        .expect("lo lead after")
                        .total_score_milli_bonus(0);
                    let lo_detail_after = scores
                        .get(d_lo1)
                        .expect("lo detail after")
                        .total_score_milli_bonus(0);

                    assert!(
                        lo_detail_after > lo_lead_after,
                        "detail tile must outrank sibling lead within same session: detail={lo_detail_after} lead={lo_lead_after}"
                    );
                    assert!(
                        hi_after > lo_detail_after,
                        "relative cap must prevent cross-session inversion: hi={hi_after} lo_detail={lo_detail_after}"
                    );
                }
            })
            .expect("with_space_soa");
    }
}
