use norma_core::fxhash::FxHashMap;
use norma_core::{
    DeterministicSubqueryDecomposer, MultiHopSubEngineConfig, QueryIntent, SubqueryMode,
    SubqueryPlan, SubqueryPlanner,
};
use norma_engine::{HypergraphPprConfig, Q16_ONE, SpaceRecallView};

use super::entity_state_table::{
    EntityStateTable, build_entity_state_table, query_entity_state_table,
};
use super::multihop_legs::{
    MAX_LEG_BMP_HITS, MAX_LEG_KEEP_HITS, collect_time_entity_coactivated_docs, doc_matches_ym,
    execute_single_allmatch_raw, expand_leg_synset_terms, filter_comparative_leg_hits,
    is_numeric_aggregation_query, parse_ym_tuple, refine_multileg_raw_scores,
};
use super::multihop_rm3::compute_rm3_npmi_feedback_terms;
use super::turn_role::query_targets_assistant;

const MAX_RM3_TERMS: usize = 8;
const MAX_RM3_BMP_HITS: usize = 48;
const MAX_PPR_SEEDS: usize = 8;
const MAX_PPR_HITS: usize = 18;
const MAX_PPR_PUSHES: usize = 192;
const PPR_HUB_SOFT_LIMIT: u32 = 512;
const MAX_PROFILE_HITS: usize = 6;

#[derive(Clone, Debug)]
pub struct LegRecallHits {
    pub leg_id: u8,
    pub hits: Vec<(u32, u32)>,
}

#[derive(Clone, Debug)]
pub struct MultiHopPrepared {
    pub plan: SubqueryPlan,
    pub leg_hits: Vec<LegRecallHits>,
    pub rm3_terms: Vec<(String, u16)>,
    pub rm3_hits: Vec<(u32, u32)>,
    pub ppr_hits: Vec<(u32, u32)>,
    pub sheaf_peers: Vec<u32>,
    pub coactivated_hits: Vec<(u32, u32)>,
    pub profile_hits: Vec<(u32, u32)>,
    pub enable_celf_leg_quota_and_dedup: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MultiHopAppliedHints {
    pub doc_leg_masks: FxHashMap<u32, u8>,
    pub max_per_session: Option<usize>,
    pub is_open_consultation: bool,
    pub enable_celf_leg_quota_and_dedup: bool,
}

pub trait MultiHopRecallSubEngine: Send + Sync {
    fn config(&self) -> MultiHopSubEngineConfig;
    fn plan_query(&self, raw_query: &str, question_date: Option<&str>) -> SubqueryPlan;
    fn execute_recall(
        &self,
        view: &SpaceRecallView<'_>,
        plan: &SubqueryPlan,
        intent: QueryIntent,
        is_rel_hop: bool,
        is_mcq: bool,
        r1_bmp: &[(u32, u32)],
    ) -> Option<MultiHopPrepared>;
    #[allow(clippy::too_many_arguments)]
    fn execute_recall_with_profile_table(
        &self,
        view: &SpaceRecallView<'_>,
        _cached_table: Option<&EntityStateTable>,
        plan: &SubqueryPlan,
        intent: QueryIntent,
        is_rel_hop: bool,
        is_mcq: bool,
        r1_bmp: &[(u32, u32)],
    ) -> Option<MultiHopPrepared> {
        self.execute_recall(view, plan, intent, is_rel_hop, is_mcq, r1_bmp)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DefaultMultiHopSubEngine {
    config: MultiHopSubEngineConfig,
    planner: DeterministicSubqueryDecomposer,
}

impl Default for DefaultMultiHopSubEngine {
    fn default() -> Self {
        Self::new(MultiHopSubEngineConfig::all_enabled())
    }
}

impl DefaultMultiHopSubEngine {
    #[must_use]
    pub const fn new(config: MultiHopSubEngineConfig) -> Self {
        Self {
            config,
            planner: DeterministicSubqueryDecomposer,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_with_cached_profile(
        &self,
        view: &SpaceRecallView<'_>,
        cached_table: Option<&EntityStateTable>,
        plan: &SubqueryPlan,
        intent: QueryIntent,
        is_rel_hop: bool,
        is_mcq: bool,
        r1_bmp: &[(u32, u32)],
    ) -> Option<MultiHopPrepared> {
        execute_multihop_recall_core(
            self.config,
            view,
            cached_table,
            plan,
            intent,
            is_rel_hop,
            is_mcq,
            r1_bmp,
        )
    }
}

impl MultiHopRecallSubEngine for DefaultMultiHopSubEngine {
    #[inline]
    fn config(&self) -> MultiHopSubEngineConfig {
        self.config
    }

    #[inline]
    fn plan_query(&self, raw_query: &str, question_date: Option<&str>) -> SubqueryPlan {
        self.planner.decompose(raw_query, question_date)
    }

    fn execute_recall(
        &self,
        view: &SpaceRecallView<'_>,
        plan: &SubqueryPlan,
        intent: QueryIntent,
        is_rel_hop: bool,
        is_mcq: bool,
        r1_bmp: &[(u32, u32)],
    ) -> Option<MultiHopPrepared> {
        execute_multihop_recall_core(
            self.config,
            view,
            None,
            plan,
            intent,
            is_rel_hop,
            is_mcq,
            r1_bmp,
        )
    }

    fn execute_recall_with_profile_table(
        &self,
        view: &SpaceRecallView<'_>,
        cached_table: Option<&EntityStateTable>,
        plan: &SubqueryPlan,
        intent: QueryIntent,
        is_rel_hop: bool,
        is_mcq: bool,
        r1_bmp: &[(u32, u32)],
    ) -> Option<MultiHopPrepared> {
        self.execute_with_cached_profile(
            view,
            cached_table,
            plan,
            intent,
            is_rel_hop,
            is_mcq,
            r1_bmp,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_multihop_recall_core(
    config: MultiHopSubEngineConfig,
    view: &SpaceRecallView<'_>,
    cached_table: Option<&EntityStateTable>,
    plan: &SubqueryPlan,
    intent: QueryIntent,
    is_rel_hop: bool,
    is_mcq: bool,
    r1_bmp: &[(u32, u32)],
) -> Option<MultiHopPrepared> {
    if !config.enabled || view.doc_count() == 0 || is_mcq {
        return None;
    }
    let is_pure_kg_chain = is_rel_hop
        && plan.mode == SubqueryMode::Standard
        && !plan.is_open_consultation
        && plan.negated_terms.is_empty()
        && !matches!(intent, QueryIntent::MultiSessionEnumeration);
    if is_pure_kg_chain {
        return None;
    }
    let is_complex = plan.mode != SubqueryMode::Standard
        || plan.is_open_consultation
        || !plan.negated_terms.is_empty()
        || matches!(
            intent,
            QueryIntent::MultiHopRelational | QueryIntent::MultiSessionEnumeration
        );
    if !is_complex {
        return None;
    }
    if matches!(
        intent,
        QueryIntent::InContextClassification | QueryIntent::LongDocumentSummary
    ) {
        return None;
    }

    let clean_lower = plan.clean_query.to_ascii_lowercase();
    let prefer_user = !query_targets_assistant(&plan.clean_query);
    let is_numeric = is_numeric_aggregation_query(&clean_lower);
    let mut leg_hits: Vec<LegRecallHits> = Vec::new();
    let mut coactivated_hits: Vec<(u32, u32)> = Vec::new();

    if config.enable_subquery_routing && !plan.legs.is_empty() {
        let is_single_allmatch =
            plan.legs.len() == 1 && plan.mode == SubqueryMode::MultiSessionAllMatch;
        for (idx, leg) in plan.legs.iter().take(4).enumerate() {
            let mut combined: Vec<String> =
                Vec::with_capacity(leg.focus_terms.len() + leg.shared_terms.len() + 8);
            for t in leg.focus_terms.iter().chain(leg.shared_terms.iter()) {
                if !plan.negated_terms.iter().any(|n| n == t) && !combined.iter().any(|x| x == t) {
                    combined.push(t.clone());
                }
            }
            let syn_extra = expand_leg_synset_terms(&clean_lower, &combined);
            let mut raw = if is_single_allmatch {
                execute_single_allmatch_raw(
                    view,
                    &combined,
                    r1_bmp,
                    prefer_user,
                    is_numeric,
                    leg.time_filter_ym.is_some(),
                )
            } else {
                let mut query_terms: Vec<String> = combined.clone();
                for s in &syn_extra {
                    if !query_terms.iter().any(|x| x == s) {
                        query_terms.push(s.clone());
                    }
                }
                let refs: Vec<&str> = query_terms.iter().map(String::as_str).collect();
                let syms = view.intern_terms(&refs);
                let mut leg_raw = if syms.is_empty() {
                    Vec::new()
                } else {
                    view.query_bmp(&syms, MAX_LEG_BMP_HITS, true)
                };
                refine_multileg_raw_scores(view, leg, &mut leg_raw, prefer_user, is_numeric);
                leg_raw
            };
            if let Some(ref ym) = leg.time_filter_ym
                && let Some(ym_tuple) = parse_ym_tuple(ym)
            {
                for (doc_id, sc) in &mut raw {
                    if doc_matches_ym(view.soa, *doc_id, ym_tuple) {
                        *sc = sc.saturating_add(750);
                    }
                }
                let time_coact = collect_time_entity_coactivated_docs(
                    view,
                    ym_tuple,
                    &leg.focus_terms,
                    &syn_extra,
                );
                for (d, sc) in time_coact {
                    if let Some(slot) = raw.iter_mut().find(|(ed, _)| *ed == d) {
                        slot.1 = slot.1.max(sc).saturating_add(350);
                    } else {
                        raw.push((d, sc));
                    }
                    if let Some(cs) = coactivated_hits.iter_mut().find(|(ed, _)| *ed == d) {
                        cs.1 = cs.1.max(sc);
                    } else {
                        coactivated_hits.push((d, sc));
                    }
                }
            }
            raw.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            raw.truncate(if is_single_allmatch {
                24
            } else {
                MAX_LEG_KEEP_HITS
            });
            let filtered = filter_comparative_leg_hits(view, plan, idx, raw);
            if !filtered.is_empty() {
                leg_hits.push(LegRecallHits {
                    leg_id: leg.leg_id,
                    hits: filtered,
                });
            }
        }
    }

    let mut rm3_seed_pool: Vec<(u32, u32)> = Vec::with_capacity(24);
    for &(d, sc) in r1_bmp.iter().take(8) {
        rm3_seed_pool.push((d, sc));
    }
    for lh in &leg_hits {
        for &(d, sc) in lh.hits.iter().take(3) {
            if !rm3_seed_pool.iter().any(|&(ed, _)| ed == d) {
                rm3_seed_pool.push((d, sc));
            }
        }
    }

    let mut rm3_terms: Vec<(String, u16)> = Vec::new();
    let mut rm3_hits: Vec<(u32, u32)> = Vec::new();
    if config.enable_rm3_feedback && !rm3_seed_pool.is_empty() && !plan.is_open_consultation {
        let q_terms: Vec<String> = clean_lower
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
            .filter(|w| w.len() >= 3)
            .map(ToOwned::to_owned)
            .collect();
        rm3_terms = compute_rm3_npmi_feedback_terms(
            view,
            &rm3_seed_pool,
            &q_terms,
            &plan.negated_terms,
            MAX_RM3_TERMS,
        );
        if !rm3_terms.is_empty() {
            let orig_refs: Vec<&str> = q_terms
                .iter()
                .map(String::as_str)
                .filter(|w| !plan.negated_terms.iter().any(|n| n == w))
                .collect();
            let fb_refs: Vec<&str> = rm3_terms.iter().map(|(t, _)| t.as_str()).collect();
            let mut interp_syms = view.intern_terms(&orig_refs);
            for &mut (_, ref mut w) in &mut interp_syms {
                *w = ((*w as u32 * 7) / 10).max(1) as u16;
            }
            for (sym, w) in view.intern_terms(&fb_refs) {
                let fb_w = ((w as u32 * 3) / 10).max(1) as u16;
                if let Some(slot) = interp_syms.iter_mut().find(|(s, _)| *s == sym) {
                    slot.1 = slot.1.saturating_add(fb_w);
                } else {
                    interp_syms.push((sym, fb_w));
                }
            }
            if !interp_syms.is_empty() {
                rm3_hits = view.query_bmp(&interp_syms, MAX_RM3_BMP_HITS, true);
            }
        }
    }

    let mut ppr_hits: Vec<(u32, u32)> = Vec::new();
    if config.enable_quad_hypergraph_ppr && view.doc_count() <= 16_384 {
        let mut seeds: Vec<(u32, u32)> = Vec::with_capacity(MAX_PPR_SEEDS);
        let mut push_seed = |doc_id: u32, mass: u32| {
            if let Some(slot) = seeds.iter_mut().find(|(d, _)| *d == doc_id) {
                slot.1 = slot.1.saturating_add(mass).min(Q16_ONE);
            } else if seeds.len() < MAX_PPR_SEEDS {
                seeds.push((doc_id, mass.min(Q16_ONE)));
            }
        };
        for &(d, _) in r1_bmp.iter().take(3) {
            push_seed(d, Q16_ONE / 4);
        }
        for lh in &leg_hits {
            if let Some(&(d, _)) = lh.hits.first() {
                push_seed(d, Q16_ONE / 3);
            }
        }
        for &(d, _) in coactivated_hits.iter().take(2) {
            push_seed(d, Q16_ONE / 3);
        }
        for &(d, _) in rm3_hits.iter().take(2) {
            push_seed(d, Q16_ONE / 5);
        }
        if !seeds.is_empty() {
            let ppr_cfg = HypergraphPprConfig {
                alpha_q16: 13_107,
                epsilon_q16: 48,
                max_pushes: MAX_PPR_PUSHES,
                hub_degree_limit: PPR_HUB_SOFT_LIMIT,
                rel_filter: None,
                exclude_self_loop: true,
                hub_damping_enabled: true,
            };
            ppr_hits = view
                .local_hypergraph_ppr(&seeds, &ppr_cfg, MAX_PPR_HITS.saturating_add(seeds.len()))
                .into_iter()
                .filter(|&(d, _)| !seeds.iter().any(|&(sd, _)| sd == d))
                .take(MAX_PPR_HITS)
                .collect();
        }
    }

    let mut strata_count: FxHashMap<u32, u8> = FxHashMap::default();
    for &(d, _) in r1_bmp.iter().take(16) {
        *strata_count.entry(d).or_insert(0) |= 1 << 0;
    }
    if plan.legs.len() >= 2 {
        for lh in &leg_hits {
            for &(d, _) in lh.hits.iter().take(8) {
                *strata_count.entry(d).or_insert(0) |= 1 << 1;
            }
        }
    }
    for &(d, _) in rm3_hits.iter().take(16) {
        *strata_count.entry(d).or_insert(0) |= 1 << 2;
    }
    for &(d, _) in ppr_hits.iter().take(12) {
        *strata_count.entry(d).or_insert(0) |= 1 << 3;
    }
    for (d, mask) in strata_count {
        let bits = mask.count_ones();
        if bits >= 2 {
            let bonus = if bits >= 3 { 1_350 } else { 750 };
            if let Some(slot) = coactivated_hits.iter_mut().find(|(ed, _)| *ed == d) {
                slot.1 = slot.1.saturating_add(bonus);
            } else {
                coactivated_hits.push((d, bonus));
            }
        }
    }
    coactivated_hits.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    coactivated_hits.truncate(24);

    let profile_hits = if config.enable_entity_state_table && plan.is_open_consultation {
        let owned_table;
        let table_ref = match cached_table {
            Some(t) => t,
            None => {
                owned_table = build_entity_state_table(view.soa, view.ep, view.head_seq());
                &owned_table
            }
        };
        query_entity_state_table(table_ref, &plan.clean_query, MAX_PROFILE_HITS)
    } else {
        Vec::new()
    };

    let mut observed: Vec<u32> = Vec::with_capacity(12);
    for &(d, _) in r1_bmp.iter().take(6).chain(ppr_hits.iter().take(6)) {
        if !observed.contains(&d) {
            observed.push(d);
        }
    }
    let sheaf_peers = if observed.is_empty() {
        Vec::new()
    } else {
        view.sheaf_conflict_peers(&observed)
    };

    if leg_hits.is_empty()
        && rm3_hits.is_empty()
        && ppr_hits.is_empty()
        && sheaf_peers.is_empty()
        && coactivated_hits.is_empty()
        && profile_hits.is_empty()
    {
        return None;
    }

    Some(MultiHopPrepared {
        plan: plan.clone(),
        leg_hits,
        rm3_terms,
        rm3_hits,
        ppr_hits,
        sheaf_peers,
        coactivated_hits,
        profile_hits,
        enable_celf_leg_quota_and_dedup: config.enable_celf_leg_quota_and_dedup,
    })
}
