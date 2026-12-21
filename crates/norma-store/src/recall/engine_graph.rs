use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::query_planner::has_relational_hop_cues;
use norma_core::{
    Atom, AtomKind, AtomValue, LifecycleState, QueryIntent, extract_declarative_triples,
    hash_term_u64, normalize_entity_alias,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_E0, clause_body_slice,
};

use super::engine_helpers::{collect_soa_turn_neighbors, is_conv_turn_atom};
use super::score_table::{CandScore, ScoreTable};
use super::types::{
    CH_ALIAS, CH_BLOB_HINT, CH_BM25, CH_EXACT, CH_GRAPH_NEIGHBOR, CH_REDIRECT, CH_SYMBOL,
    CH_TRIGGER, CH_TYPO,
};

const GROUNDED_GRAPH_SEED_MASK: u16 =
    CH_EXACT | CH_BM25 | CH_ALIAS | CH_TRIGGER | CH_SYMBOL | CH_REDIRECT | CH_BLOB_HINT;

const MAX_TURN_NEIGHBOR_SEEDS: usize = 6;

pub(super) const MAX_HUB_DEGREE: usize = 96;
const MAX_GRAPH_SEEDS_SPARSE: usize = 6;
const MAX_GRAPH_SEEDS_DENSE: usize = 3;
const MAX_DIFFUSION_VISITS_SPARSE: usize = 384;
const MAX_DIFFUSION_VISITS_DENSE: usize = 64;

#[derive(Default)]
pub(super) struct GraphScratch {
    expanded: FxHashSet<DocId>,
    next_map: FxHashMap<DocId, (u32, u32)>,
    frontier: Vec<(DocId, u32, u32)>,
    next_vec: Vec<(DocId, u32, u32)>,
}

#[derive(Default)]
pub(super) struct DedupScratch {
    seen_body: Vec<u64>,
    seen_val: Vec<u64>,
    slot_counts: Vec<(u64, u8)>,
}

#[inline]
fn is_live_non_e0(soa: &SpaceSoaArena, doc_id: DocId) -> bool {
    let f = soa.flag(doc_id as usize);
    (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0 && (f & SOA_FLAG_E0) == 0
}

#[inline]
fn state_slot_name(atom: &Atom) -> Option<&str> {
    match &atom.kind {
        AtomKind::State { slot, .. } if !slot.is_empty() => Some(slot.as_str()),
        _ => None,
    }
}

#[inline]
fn entity_hash(raw: &str) -> Option<u64> {
    let norm = normalize_entity_alias(raw);
    let key = if norm.is_empty() { raw.trim() } else { &norm };
    if key.is_empty() {
        None
    } else {
        Some(hash_term_u64(key))
    }
}

fn is_doctree_slot(slot: &str) -> bool {
    slot.starts_with("dt_sec_")
        || slot.starts_with("dt_sub_")
        || slot.starts_with("dt_leaf_")
        || slot.starts_with("dt_arc_")
        || slot == "doctree_root"
}

fn collect_atom_entity_hashes(atom: &Atom, clause: &str, out: &mut Vec<u64>) {
    out.clear();
    if let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = &atom.kind
        && is_doctree_slot(slot)
    {
        if slot == "doctree_root" {
            return;
        }
        if (slot.starts_with("dt_sec_") || slot.starts_with("dt_sub_"))
            && let Some(h) = entity_hash(subject)
        {
            out.push(h);
        }
        if let AtomValue::Tuple(items) = value
            && let Some(AtomValue::Sym(parent_subj)) = items.get(1)
            && parent_subj.contains("#n")
            && let Some(h) = entity_hash(parent_subj)
            && !out.contains(&h)
        {
            out.push(h);
        }
        return;
    }
    for s in &atom.subjects {
        if let Some(h) = entity_hash(s)
            && !out.contains(&h)
        {
            out.push(h);
        }
    }
    if let AtomKind::State {
        subject,
        value: AtomValue::Literal(txt) | AtomValue::Sym(txt),
        ..
    } = &atom.kind
    {
        if let Some(h) = entity_hash(subject)
            && !out.contains(&h)
        {
            out.push(h);
        }
        for tri in extract_declarative_triples(txt, &atom.atom_id, atom.origin_seq, None) {
            for cand in [tri.subject.as_str(), tri.object.as_str()] {
                if let Some(h) = entity_hash(cand)
                    && !out.contains(&h)
                {
                    out.push(h);
                }
            }
        }
    }
    for raw in
        clause_body_slice(clause).split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
    {
        if raw.len() >= 3
            && raw.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
            && let Some(h) = entity_hash(raw)
            && !out.contains(&h)
        {
            out.push(h);
            if out.len() >= 12 {
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_entity_peers(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    sh: u64,
    same_slot: Option<&str>,
    self_doc: DocId,
    dec_s: u32,
    dec_sem: u32,
    scores: &ScoreTable,
    expanded: &FxHashSet<DocId>,
    next_map: &mut FxHashMap<DocId, (u32, u32)>,
    visits: &mut usize,
    visit_limit: usize,
) {
    if *visits >= visit_limit {
        return;
    }
    let mut deg = 0usize;
    soa.visit_subject_docs(sh, |_| deg += 1);
    if deg == 0 || (same_slot.is_none() && deg == 1) {
        return;
    }
    let hub_mode = deg > MAX_HUB_DEGREE;
    if hub_mode && same_slot.is_none_or(str::is_empty) {
        return;
    }
    soa.visit_subject_docs(sh, |peer| {
        if *visits >= visit_limit {
            return;
        }
        if peer == self_doc {
            return;
        }
        *visits += 1;
        if let Some(cur) = scores.get(peer)
            && cur.struct_milli >= dec_s
            && cur.sem_milli >= dec_sem
            && expanded.contains(&peer)
        {
            return;
        }
        if !is_live_non_e0(soa, peer) {
            return;
        }
        if hub_mode {
            let Some(pe) = soa.atom_id_at(peer).and_then(|aid| ep.get_atom(aid)) else {
                return;
            };
            let Some(req_slot) = same_slot else {
                return;
            };
            if state_slot_name(pe) != Some(req_slot) {
                return;
            }
        }
        let slot = next_map.entry(peer).or_insert((0, 0));
        slot.0 = slot.0.max(dec_s);
        slot.1 = slot.1.max(dec_sem);
    });
}

pub(super) fn run_bounded_graph_diffusion(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    intent: QueryIntent,
    max_hops: usize,
    scores: &mut ScoreTable,
    gscratch: &mut GraphScratch,
) {
    if max_hops == 0 || scores.is_empty() || !soa.has_subject_docs() {
        return;
    }
    gscratch.frontier.clear();
    let mut min_seed_s = 0u32;
    let mut max_seed_s = 0u32;
    let mut high_score_count = 0usize;
    scores.for_each(|doc_id, sc| {
        let grounded = (sc.channels & GROUNDED_GRAPH_SEED_MASK) != 0
            || ((sc.channels & CH_TYPO) != 0 && (sc.trig_milli >= 800 || sc.lex_milli >= 1_200));
        if !grounded {
            return;
        }
        let base_s = sc
            .struct_milli
            .max(sc.lex_milli)
            .max(sc.sem_milli)
            .max(1_000);
        if base_s >= 1_800 {
            high_score_count += 1;
        }
        if gscratch.frontier.len() == MAX_GRAPH_SEEDS_SPARSE && base_s <= min_seed_s {
            return;
        }
        if !is_live_non_e0(soa, doc_id) {
            return;
        }
        let base_sem = sc.sem_milli.max(sc.lex_milli / 2).max(600);
        if base_s > max_seed_s {
            max_seed_s = base_s;
        }
        if gscratch.frontier.len() < MAX_GRAPH_SEEDS_SPARSE {
            gscratch.frontier.push((doc_id, base_s, base_sem));
            if gscratch.frontier.len() == MAX_GRAPH_SEEDS_SPARSE {
                min_seed_s = gscratch.frontier.iter().map(|s| s.1).min().unwrap_or(0);
            }
        } else if let Some((pos, _)) = gscratch
            .frontier
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| s.1)
        {
            gscratch.frontier[pos] = (doc_id, base_s, base_sem);
            min_seed_s = gscratch.frontier.iter().map(|s| s.1).min().unwrap_or(0);
        }
    });
    if gscratch.frontier.is_empty() {
        return;
    }
    let might_rel_hop = query.bytes().filter(|&b| b == b' ').count() >= 2
        || query.contains("'s")
        || !query.is_ascii();
    let is_multi_hop = matches!(intent, QueryIntent::MultiHopRelational)
        || (might_rel_hop && has_relational_hop_cues(query));
    if gscratch.frontier.len() > 2 && max_seed_s >= 3_000 {
        let floor = if is_multi_hop {
            max_seed_s / 3
        } else {
            max_seed_s / 2
        };
        gscratch.frontier.retain(|s| s.1 >= floor);
    }
    let is_dense = !is_multi_hop && high_score_count >= 6 && gscratch.frontier.len() > 2;
    let hop_cap = if is_dense {
        1
    } else if is_multi_hop {
        max_hops.clamp(2, 3)
    } else {
        max_hops.min(3)
    };
    let visit_limit = if is_dense {
        MAX_DIFFUSION_VISITS_DENSE
    } else {
        MAX_DIFFUSION_VISITS_SPARSE
    };
    if is_dense && gscratch.frontier.len() > MAX_GRAPH_SEEDS_DENSE {
        gscratch
            .frontier
            .sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
        gscratch.frontier.truncate(MAX_GRAPH_SEEDS_DENSE);
    }

    gscratch.expanded.clear();
    for &(d, _, _) in &gscratch.frontier {
        gscratch.expanded.insert(d);
    }

    let mut entity_hashes = Vec::with_capacity(12);
    let mut visits = 0usize;
    for hop in 1..=hop_cap {
        if visits >= visit_limit {
            break;
        }
        let hop_frontier_cap = if hop == 1 { 16 } else { 12 };
        gscratch.next_map.clear();
        let (s_floor, sem_floor) = match hop {
            1 => (1_400u32, 850u32),
            2 => (900u32, 520u32),
            _ => (500u32, 280u32),
        };
        for &(doc_id, p_struct, p_sem) in &gscratch.frontier {
            if visits >= visit_limit {
                break;
            }
            if !is_live_non_e0(soa, doc_id) {
                continue;
            }
            let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
                continue;
            };
            let capped_floor = s_floor.min(p_struct.saturating_sub(150));
            let dec_s = ((p_struct * 62) / 100)
                .max(capped_floor)
                .min(p_struct.saturating_sub(150));
            let dec_sem = ((p_sem * 62) / 100)
                .max(sem_floor.min(p_sem.saturating_sub(80)))
                .min(p_sem.saturating_sub(80));
            let slot_name = state_slot_name(atom);
            collect_atom_entity_hashes(atom, soa.clause_str(doc_id), &mut entity_hashes);
            for &sh in &entity_hashes {
                push_entity_peers(
                    soa,
                    ep,
                    sh,
                    slot_name,
                    doc_id,
                    dec_s,
                    dec_sem,
                    scores,
                    &gscratch.expanded,
                    &mut gscratch.next_map,
                    &mut visits,
                    visit_limit,
                );
            }
        }
        if gscratch.next_map.is_empty() {
            break;
        }
        gscratch.next_vec.clear();
        for (&peer, &(sv, semv)) in &gscratch.next_map {
            let e = scores.entry_mut(peer);
            e.struct_milli = e.struct_milli.max(sv);
            e.sem_milli = e.sem_milli.max(semv);
            e.channels |= CH_GRAPH_NEIGHBOR;
            if gscratch.expanded.insert(peer) {
                gscratch.next_vec.push((peer, sv, semv));
            }
        }
        if gscratch.next_vec.len() > hop_frontier_cap {
            gscratch.next_vec.sort_by_key(|a| std::cmp::Reverse(a.1));
            gscratch.next_vec.truncate(hop_frontier_cap);
        }
        std::mem::swap(&mut gscratch.frontier, &mut gscratch.next_vec);
    }
}

pub(super) fn dedup_ranked(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    ranked: &[(u64, u64, DocId, CandScore)],
    intent: QueryIntent,
    max_out: usize,
    dscratch: &mut DedupScratch,
) -> Vec<(DocId, CandScore)> {
    if matches!(
        intent,
        QueryIntent::MultiSessionEnumeration | QueryIntent::InContextClassification
    ) || ranked.len() <= 2
    {
        return ranked
            .iter()
            .take(max_out)
            .map(|&(_, _, d, s)| (d, s))
            .collect();
    }
    dscratch.seen_body.clear();
    dscratch.seen_val.clear();
    dscratch.slot_counts.clear();
    let mut kept = Vec::with_capacity(ranked.len().min(max_out));
    for &(_, _, doc_id, sc) in ranked {
        if kept.len() >= max_out {
            break;
        }
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            continue;
        };
        if atom.status == LifecycleState::Active {
            if !atom.body_hash.is_empty() {
                let bh = hash_term_u64(atom.body_hash.as_str());
                if dscratch.seen_body.contains(&bh) {
                    continue;
                }
                dscratch.seen_body.push(bh);
            }
            if atom.anchors.is_empty()
                && let AtomKind::State {
                    subject,
                    slot,
                    value,
                    ..
                } = &atom.kind
            {
                if let AtomValue::Literal(s) | AtomValue::Sym(s) = value
                    && s.len() >= 16
                {
                    let vh = hash_term_u64(s);
                    if dscratch.seen_val.contains(&vh) {
                        continue;
                    }
                    dscratch.seen_val.push(vh);
                }
                let sk = hash_term_u64(subject).rotate_left(17) ^ hash_term_u64(slot);
                if let Some(pair) = dscratch.slot_counts.iter_mut().find(|p| p.0 == sk) {
                    if pair.1 >= 2 {
                        continue;
                    }
                    pair.1 += 1;
                } else {
                    dscratch.slot_counts.push((sk, 1));
                }
            }
        }
        kept.push((doc_id, sc));
    }
    kept
}

#[allow(clippy::too_many_arguments)]
pub(super) fn expand_turn_neighbors_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    intent: QueryIntent,
    is_user_q: bool,
    is_mcq: bool,
    has_query_entities: bool,
    scores: &mut ScoreTable,
) {
    if scores.is_empty() {
        return;
    }
    let query_has_nl = query.len() >= 24 && query.bytes().filter(|&b| b == b' ').count() >= 3;
    let expand = matches!(
        intent,
        QueryIntent::MultiHopRelational
            | QueryIntent::MultiSessionEnumeration
            | QueryIntent::TemporalReasoning
    ) || (matches!(intent, QueryIntent::SingleFact)
        && (is_user_q || has_query_entities || query_has_nl || is_mcq));
    if !expand {
        return;
    }
    let seed_cap = if matches!(
        intent,
        QueryIntent::MultiHopRelational | QueryIntent::MultiSessionEnumeration
    ) || is_mcq
    {
        MAX_TURN_NEIGHBOR_SEEDS
    } else {
        3
    };
    let mut top_seeds: Vec<(DocId, u64)> = Vec::with_capacity(seed_cap);
    scores.for_each(|d, s| {
        let v = u64::from(s.lex_milli) + u64::from(s.struct_milli) + u64::from(s.sem_milli);
        if top_seeds.len() < seed_cap {
            top_seeds.push((d, v));
        } else if let Some((pos, &(_, mv))) = top_seeds.iter().enumerate().min_by_key(|(_, x)| x.1)
            && v > mv
        {
            top_seeds[pos] = (d, v);
        }
    });
    top_seeds.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
    let neighbor_window = if is_mcq { 2 } else { 1 };
    let mut neighbor_buf: Vec<DocId> = Vec::with_capacity(neighbor_window * 2);
    for (seed_doc, seed_sc) in top_seeds {
        if let Some(seed_atom) = soa.atom_id_at(seed_doc).and_then(|aid| ep.get_atom(aid))
            && (seed_atom.scope.session.is_some()
                || soa.session_str(seed_doc) != "default"
                || is_conv_turn_atom(seed_atom))
            && (is_user_q
                || !matches!(intent, QueryIntent::SingleFact)
                || is_conv_turn_atom(seed_atom))
        {
            collect_soa_turn_neighbors(
                soa,
                ep,
                seed_doc,
                seed_atom,
                neighbor_window,
                &mut neighbor_buf,
            );
            let boost = ((seed_sc / 3).clamp(300, 1_500)) as u32;
            for &ndoc in &neighbor_buf {
                let e = scores.entry_mut(ndoc);
                e.sem_milli = e.sem_milli.max(boost);
                e.channels |= CH_GRAPH_NEIGHBOR;
            }
        }
    }
}
