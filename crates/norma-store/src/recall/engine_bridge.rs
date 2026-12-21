use norma_core::fxhash::FxHashSet;
use norma_core::{QueryIntent, lemmatize_english_token};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;
use norma_engine::{HypergraphPprConfig, Q16_ONE, SpaceRecallView};

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice};

use super::score_table::ScoreTable;
use super::turn_role::atom_session_key;
use super::types::CH_GRAPH_NEIGHBOR;

const MAX_BRIDGE_TERMS: usize = 4;
const BRIDGE_CANDIDATE_SCAN_DOCS: usize = 4;
const BRIDGE_APPLY_TOP_BMP: usize = 8;
const BRIDGE_APPLY_TOP_PPR: usize = 10;
const BRIDGE_PPR_MAX_SEEDS: usize = 4;
const BRIDGE_PPR_ALPHA_Q16: u32 = 13_107;
const BRIDGE_PPR_EPSILON_Q16: u32 = 1_024;
const BRIDGE_PPR_MAX_PUSHES: usize = 96;
const FACET_GATE_SCAN_DOCS: usize = 3;
const MULTI_INTENT_SINGLE_UNCOVERED_FLOOR_MILLI: u32 = 200;
const SINGLE_INTENT_UNION_UNCOVERED_FLOOR_MILLI: u32 = 250;
const SINGLE_INTENT_SINGLE_UNCOVERED_FLOOR_MILLI: u32 = 400;

pub(super) struct BridgeExpansion {
    r1_sessions: FxHashSet<String>,
    bmp_hits: Vec<(u32, u32)>,
    ppr_hits: Vec<(DocId, u32)>,
    sheaf_peers: Vec<DocId>,
}

fn build_ppr_seeds(r1_bmp: &[(u32, u32)], bridge_bmp: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let top_score = r1_bmp
        .iter()
        .take(BRIDGE_PPR_MAX_SEEDS)
        .map(|&(_, s)| s)
        .max()
        .unwrap_or(1)
        .max(1);
    let mut seeds = Vec::with_capacity(BRIDGE_PPR_MAX_SEEDS.saturating_add(4));
    for &(doc_id, sc) in r1_bmp.iter().take(BRIDGE_PPR_MAX_SEEDS) {
        let scaled = (u64::from(sc.max(1)) * u64::from(Q16_ONE)) / u64::from(top_score);
        seeds.push((doc_id, scaled.clamp(4_096, u64::from(Q16_ONE)) as u32));
    }
    let top_br = bridge_bmp
        .iter()
        .take(4)
        .map(|&(_, s)| s)
        .max()
        .unwrap_or(1)
        .max(1);
    for &(doc_id, sc) in bridge_bmp.iter().take(4) {
        if !seeds.iter().any(|&(d, _)| d == doc_id) {
            let scaled = (u64::from(sc.max(1)) * u64::from(Q16_ONE * 3 / 4)) / u64::from(top_br);
            seeds.push((doc_id, scaled.clamp(4_096, u64::from(Q16_ONE)) as u32));
        }
    }
    seeds
}

fn bridge_ppr_config() -> HypergraphPprConfig {
    HypergraphPprConfig {
        alpha_q16: BRIDGE_PPR_ALPHA_Q16,
        epsilon_q16: BRIDGE_PPR_EPSILON_Q16,
        max_pushes: BRIDGE_PPR_MAX_PUSHES,
        exclude_self_loop: true,
        ..HypergraphPprConfig::default()
    }
}

fn collect_r1_sessions_in_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    r1_bmp: &[(u32, u32)],
) -> FxHashSet<String> {
    let mut sessions = FxHashSet::default();
    for &(doc_id, _) in r1_bmp.iter().take(BRIDGE_CANDIDATE_SCAN_DOCS) {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            sessions.insert(atom_session_key(soa, doc_id, atom).to_owned());
        }
    }
    sessions
}

fn collect_observed_sheaf_docs(r1_bmp: &[(u32, u32)], ppr_hits: &[(DocId, u32)]) -> Vec<u32> {
    let mut observed =
        Vec::with_capacity(r1_bmp.len().min(12) + ppr_hits.len().min(BRIDGE_APPLY_TOP_PPR));
    for &(doc_id, _) in r1_bmp.iter().take(12) {
        if !observed.contains(&doc_id) {
            observed.push(doc_id);
        }
    }
    for &(doc_id, _) in ppr_hits.iter().take(BRIDGE_APPLY_TOP_PPR) {
        if !observed.contains(&doc_id) {
            observed.push(doc_id);
        }
    }
    observed
}

fn is_bridge_stopword(low: &str) -> bool {
    const STOP: &str = " the and for with from into onto about after before between during since until while this that these those there their they them your you our out her his him she its was were are been being have has had did does done can could would should will shall may might must what when where which who whom whose how why many much years months weeks days time user assistant session turn yesterday today tomorrow last next ago just very also really actually maybe probably still even back going went said told asked yeah yes well hey hello sure okay thanks thank please super lucky amazing great good nice awesome definitely because though through everything something anything nothing everyone someone anyone around already always never often sometimes usually here without among under over above below ";
    low.len() < 3
        || low.bytes().all(|b| b.is_ascii_digit())
        || STOP.split_ascii_whitespace().any(|s| s == low)
}

fn strip_meta_prefix(body: &str) -> &str {
    let mut s = body.trim();
    if let Some((lhs, rhs)) = s.split_once(" = ") {
        let _ = lhs;
        s = rhs.trim().trim_matches('"');
    }
    while let Some((bracket, rest)) = s.strip_prefix('[').and_then(|t| t.split_once(']')) {
        if bracket.len() > 128 {
            break;
        }
        s = rest.trim_start();
    }
    s
}

fn collect_query_token_set(query: &str) -> FxHashSet<String> {
    let mut set = FxHashSet::default();
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        if raw.len() >= 2 {
            let low = raw.to_ascii_lowercase();
            let lem = lemmatize_english_token(&low);
            set.insert(low);
            if !lem.is_empty() {
                set.insert(lem);
            }
        }
    }
    set
}

fn clean_bridge_tok(raw: &str) -> &str {
    raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
}

fn extract_bridge_candidates_from_text(
    text: &str,
    q_tokens: &FxHashSet<String>,
    np_heads: &mut Vec<String>,
    bigrams: &mut Vec<String>,
) {
    let clean = strip_meta_prefix(text);
    let words: Vec<&str> = clean.split_whitespace().collect();
    let q_pos: Vec<bool> = words
        .iter()
        .map(|w| {
            let tok = clean_bridge_tok(w).to_ascii_lowercase();
            let lem = lemmatize_english_token(&tok);
            !is_bridge_stopword(&tok) && (q_tokens.contains(&tok) || q_tokens.contains(&lem))
        })
        .collect();
    let mut near_bigrams: Vec<String> = Vec::new();
    let mut far_bigrams: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < words.len() {
        let cur = clean_bridge_tok(words[idx]);
        let cur_low = cur.to_ascii_lowercase();
        let cur_lem = lemmatize_english_token(&cur_low);
        let cur_in_q = q_tokens.contains(&cur_low) || q_tokens.contains(&cur_lem);
        let is_sent_start = idx == 0
            || words
                .get(idx - 1)
                .is_some_and(|w| w.ends_with(['.', '!', '?']));
        let cur_upper = cur.len() >= 3
            && cur.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
            && cur.bytes().any(|b| b.is_ascii_lowercase());

        if cur_upper && !is_bridge_stopword(&cur_low) && !cur_in_q {
            if let Some(next_raw) = words.get(idx + 1)
                && !words[idx].ends_with(['.', '!', '?', ',', ';', ':'])
            {
                let nxt = clean_bridge_tok(next_raw);
                let nxt_low = nxt.to_ascii_lowercase();
                let nxt_upper =
                    nxt.len() >= 2 && nxt.bytes().next().is_some_and(|b| b.is_ascii_uppercase());
                if nxt_upper && !is_bridge_stopword(&nxt_low) && !q_tokens.contains(&nxt_low) {
                    let phrase = format!("{cur} {nxt}");
                    if !np_heads.iter().any(|p| p.eq_ignore_ascii_case(&phrase)) {
                        np_heads.push(phrase);
                    }
                    idx += 2;
                    continue;
                }
            }
            if !is_sent_start && !np_heads.iter().any(|p| p.eq_ignore_ascii_case(cur)) {
                np_heads.push(cur.to_owned());
            }
        }

        if let Some(next_raw) = words.get(idx + 1)
            && !words[idx].ends_with(['.', '!', '?', ';', ':'])
        {
            let nxt = clean_bridge_tok(next_raw);
            let nxt_low = nxt.to_ascii_lowercase();
            let nxt_lem = lemmatize_english_token(&nxt_low);
            let nxt_in_q = q_tokens.contains(&nxt_low) || q_tokens.contains(&nxt_lem);
            if cur.len() >= 3
                && nxt.len() >= 3
                && !is_bridge_stopword(&cur_low)
                && !is_bridge_stopword(&nxt_low)
                && (!cur_in_q || !nxt_in_q)
            {
                let lo = idx.saturating_sub(6);
                let hi = (idx + 7).min(q_pos.len());
                let is_near = q_pos.get(lo..hi).is_some_and(|sl| sl.iter().any(|&b| b));
                let bg = format!("{cur_low} {nxt_low}");
                if is_near {
                    if !near_bigrams.contains(&bg) {
                        near_bigrams.push(bg);
                    }
                } else if !far_bigrams.contains(&bg) {
                    far_bigrams.push(bg);
                }
            }
        }
        idx += 1;
    }
    for bg in near_bigrams.into_iter().chain(far_bigrams) {
        if !bigrams.contains(&bg) {
            bigrams.push(bg);
        }
    }
}

fn collect_query_facets(query: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: FxHashSet<String> = FxHashSet::default();
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let low = raw.to_ascii_lowercase();
        if is_bridge_stopword(&low) {
            continue;
        }
        let lem = lemmatize_english_token(&low);
        let key = if lem.is_empty() {
            low.clone()
        } else {
            lem.clone()
        };
        if seen.insert(key) {
            out.push((low, lem));
        }
    }
    out
}

fn doc_contains_facet(body_lower: &str, low: &str, lem: &str) -> bool {
    body_lower.contains(low) || (!lem.is_empty() && lem != low && body_lower.contains(lem))
}

fn query_uncovered_facet_ratios_milli(
    soa: &SpaceSoaArena,
    facets: &[(String, String)],
    r1_bmp: &[(u32, u32)],
) -> (u32, u32) {
    let total = facets.len();
    if total == 0 {
        return (0, 0);
    }
    let mut union_hit = vec![false; total];
    let mut best_single = 0usize;
    for &(doc_id, _) in r1_bmp.iter().take(FACET_GATE_SCAN_DOCS) {
        let body_lower =
            strip_meta_prefix(clause_body_slice(soa.clause_str(doc_id))).to_ascii_lowercase();
        let mut doc_hits = 0usize;
        for (idx, (low, lem)) in facets.iter().enumerate() {
            if doc_contains_facet(&body_lower, low, lem) {
                doc_hits += 1;
                if let Some(slot) = union_hit.get_mut(idx) {
                    *slot = true;
                }
            }
        }
        if doc_hits > best_single {
            best_single = doc_hits;
        }
    }
    let union_covered = union_hit.iter().filter(|&&h| h).count();
    let single_uncovered = total.saturating_sub(best_single);
    let union_uncovered = total.saturating_sub(union_covered);
    let single_milli = u32::try_from((single_uncovered * 1_000) / total).unwrap_or(1_000);
    let union_milli = u32::try_from((union_uncovered * 1_000) / total).unwrap_or(1_000);
    (single_milli, union_milli)
}

fn should_fire_bridge_gate(
    intent: QueryIntent,
    is_rel_hop: bool,
    is_mcq: bool,
    r1_session_count: usize,
    facet_count: usize,
    single_uncovered_milli: u32,
    union_uncovered_milli: u32,
) -> bool {
    if r1_session_count <= 1 || facet_count <= 3 {
        return true;
    }
    let multi_intent = matches!(
        intent,
        QueryIntent::MultiHopRelational | QueryIntent::MultiSessionEnumeration
    ) || is_rel_hop
        || is_mcq;
    if multi_intent {
        single_uncovered_milli >= MULTI_INTENT_SINGLE_UNCOVERED_FLOOR_MILLI
            || union_uncovered_milli > 0
    } else {
        union_uncovered_milli >= SINGLE_INTENT_UNION_UNCOVERED_FLOOR_MILLI
            || single_uncovered_milli >= SINGLE_INTENT_SINGLE_UNCOVERED_FLOOR_MILLI
    }
}

fn extract_bridge_plan_in_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    query: &str,
    intent: QueryIntent,
    is_rel_hop: bool,
    is_mcq: bool,
    r1_bmp: &[(u32, u32)],
) -> Option<(FxHashSet<String>, Vec<String>)> {
    let max_r1 = r1_bmp.iter().map(|&(_, s)| s).max().unwrap_or(0);
    let hi_floor = (max_r1.saturating_mul(55) / 100).max(300);
    let mut r1_sessions: FxHashSet<String> = FxHashSet::default();
    let mut hi_sessions: FxHashSet<String> = FxHashSet::default();
    for &(doc_id, sc) in r1_bmp.iter().take(6) {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            let sk = atom_session_key(soa, doc_id, atom).to_owned();
            if sc >= hi_floor {
                hi_sessions.insert(sk.clone());
            }
            r1_sessions.insert(sk);
        }
    }

    let facets = collect_query_facets(query);
    let (single_uncovered, union_uncovered) =
        query_uncovered_facet_ratios_milli(soa, &facets, r1_bmp);
    if !should_fire_bridge_gate(
        intent,
        is_rel_hop,
        is_mcq,
        hi_sessions.len(),
        facets.len(),
        single_uncovered,
        union_uncovered,
    ) {
        return None;
    }

    let q_tokens = collect_query_token_set(query);

    let mut np_heads: Vec<String> = Vec::new();
    let mut bigrams: Vec<String> = Vec::new();
    for &(doc_id, _) in r1_bmp.iter().take(BRIDGE_CANDIDATE_SCAN_DOCS) {
        let body = clause_body_slice(soa.clause_str(doc_id));
        extract_bridge_candidates_from_text(body, &q_tokens, &mut np_heads, &mut bigrams);
    }

    let mut bridge_terms: Vec<String> = Vec::with_capacity(MAX_BRIDGE_TERMS);
    for np in np_heads.iter().take(3) {
        if bridge_terms.len() >= MAX_BRIDGE_TERMS {
            break;
        }
        if !bridge_terms.iter().any(|x| x.eq_ignore_ascii_case(np)) {
            bridge_terms.push(np.clone());
        }
    }
    for bg in &bigrams {
        if bridge_terms.len() >= MAX_BRIDGE_TERMS {
            break;
        }
        if !bridge_terms.iter().any(|x| x.eq_ignore_ascii_case(bg)) {
            bridge_terms.push(bg.clone());
        }
    }
    for np in np_heads.into_iter().skip(3) {
        if bridge_terms.len() >= MAX_BRIDGE_TERMS {
            break;
        }
        if !bridge_terms.iter().any(|x| x.eq_ignore_ascii_case(&np)) {
            bridge_terms.push(np);
        }
    }
    if bridge_terms.is_empty() {
        None
    } else {
        Some((r1_sessions, bridge_terms))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_bridge_expansion_in_view(
    view: &SpaceRecallView<'_>,
    query: &str,
    intent: QueryIntent,
    is_rel_hop: bool,
    is_mcq: bool,
    is_nl_question: bool,
    r1_bmp: &[(u32, u32)],
) -> Option<BridgeExpansion> {
    let eligible_intent = matches!(
        intent,
        QueryIntent::MultiHopRelational
            | QueryIntent::MultiSessionEnumeration
            | QueryIntent::TemporalReasoning
            | QueryIntent::SingleFact
    ) || is_rel_hop
        || is_mcq;
    if !eligible_intent || !is_nl_question || r1_bmp.is_empty() {
        return None;
    }

    let force_graph_ppr = (matches!(
        intent,
        QueryIntent::MultiHopRelational | QueryIntent::MultiSessionEnumeration
    ) || is_rel_hop)
        && view.doc_count() <= 8_192;
    let (r1_sessions, bmp_hits) = match extract_bridge_plan_in_soa(
        view.soa, view.ep, query, intent, is_rel_hop, is_mcq, r1_bmp,
    ) {
        Some((sessions, bridge_terms)) => {
            let refs: Vec<&str> = bridge_terms.iter().map(String::as_str).collect();
            let syms = view.intern_terms(&refs);
            let hits = if syms.is_empty() {
                Vec::new()
            } else {
                view.query_bmp(&syms, 48, true)
            };
            (sessions, hits)
        }
        None if force_graph_ppr => (
            collect_r1_sessions_in_soa(view.soa, view.ep, r1_bmp),
            Vec::new(),
        ),
        None => return None,
    };

    let run_ppr = force_graph_ppr
        || is_mcq
        || !matches!(intent, QueryIntent::SingleFact)
        || view.doc_count() <= 8_192;
    let ppr_hits: Vec<(DocId, u32)> = if run_ppr {
        let ppr_seeds = build_ppr_seeds(r1_bmp, &bmp_hits);
        let ppr_cfg = bridge_ppr_config();
        view.local_hypergraph_ppr(
            &ppr_seeds,
            &ppr_cfg,
            BRIDGE_APPLY_TOP_PPR.saturating_add(ppr_seeds.len()),
        )
        .into_iter()
        .filter(|&(doc_id, _)| !ppr_seeds.iter().any(|&(s, _)| s == doc_id))
        .take(BRIDGE_APPLY_TOP_PPR)
        .collect()
    } else {
        Vec::new()
    };

    let observed_docs = collect_observed_sheaf_docs(r1_bmp, &ppr_hits);
    let sheaf_peers = view.sheaf_conflict_peers(&observed_docs);

    if bmp_hits.is_empty() && ppr_hits.is_empty() && sheaf_peers.is_empty() {
        return None;
    }
    Some(BridgeExpansion {
        r1_sessions,
        bmp_hits,
        ppr_hits,
        sheaf_peers,
    })
}

pub(super) fn apply_bridge_expansion(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    bridge: &BridgeExpansion,
    scores: &mut ScoreTable,
) {
    let mut boost_bmp_doc = |doc_id: DocId, raw_sc: u32| {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            return;
        }
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            return;
        };
        let sess = atom_session_key(soa, doc_id, atom);
        if !bridge.r1_sessions.contains(sess) {
            let lex_pts = raw_sc.clamp(1_100, 2_200);
            let sc = scores.entry_mut(doc_id);
            sc.lex_milli = sc.lex_milli.max(lex_pts);
            sc.sem_milli = sc.sem_milli.saturating_add(900);
            sc.channels |= CH_GRAPH_NEIGHBOR;
        } else if scores.get(doc_id).is_some() {
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.saturating_add(200);
        }
    };

    for &(doc_id, raw_sc) in bridge.bmp_hits.iter().take(BRIDGE_APPLY_TOP_BMP) {
        boost_bmp_doc(doc_id, raw_sc);
    }

    let max_ppr = bridge
        .ppr_hits
        .iter()
        .map(|&(_, m)| m)
        .max()
        .unwrap_or(1)
        .max(1);
    for &(doc_id, mass) in bridge.ppr_hits.iter().take(BRIDGE_APPLY_TOP_PPR) {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            continue;
        };
        let norm_milli = ((u64::from(mass) * 1_600) / u64::from(max_ppr)).clamp(350, 1_600) as u32;
        let sess = atom_session_key(soa, doc_id, atom);
        if !bridge.r1_sessions.contains(sess) {
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(norm_milli.saturating_add(300));
            sc.channels |= CH_GRAPH_NEIGHBOR;
        } else {
            let sc = scores.entry_mut(doc_id);
            sc.sem_milli = sc.sem_milli.max(norm_milli);
            sc.channels |= CH_GRAPH_NEIGHBOR;
        }
    }

    for &doc_id in &bridge.sheaf_peers {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let sc = scores.entry_mut(doc_id);
        sc.struct_milli = sc.struct_milli.max(1_200);
        sc.channels |= CH_GRAPH_NEIGHBOR;
    }
}
