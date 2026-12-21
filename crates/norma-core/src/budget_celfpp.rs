use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::fxhash::{FxHashMap, FxHashSet};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CelfLegHint {
    pub leg_mask: u8,
    pub source_span_key: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct SubmodularItem<'a> {
    pub index: usize,
    pub base_gain_micro: u64,
    pub tokens: u32,
    pub session_idx: u32,
    pub facet_hashes: &'a [u64],
    pub bridge_key: u64,
    pub mandatory: bool,
}

#[derive(Default)]
struct SubmodularState {
    covered_facets: FxHashSet<u64>,
    covered_sessions: FxHashSet<u32>,
    covered_bridges: FxHashSet<u64>,
    covered_legs: u8,
    covered_spans: FxHashSet<u64>,
}

impl SubmodularState {
    fn insert_item(&mut self, item: &SubmodularItem<'_>, hint: CelfLegHint) {
        for &h in item.facet_hashes {
            self.covered_facets.insert(h);
        }
        self.covered_sessions.insert(item.session_idx);
        self.covered_bridges.insert(item.bridge_key);
        self.covered_legs |= hint.leg_mask;
        if hint.source_span_key != 0 {
            self.covered_spans.insert(hint.source_span_key);
        }
    }

    fn marginal_gain(
        &self,
        item: &SubmodularItem<'_>,
        hint: CelfLegHint,
        facet_weights: &FxHashMap<u64, u64>,
        session_bonus: u64,
        bridge_bonus: u64,
    ) -> u64 {
        if hint.source_span_key != 0 && self.covered_spans.contains(&hint.source_span_key) {
            return 0;
        }
        let mut gain = item.base_gain_micro;
        let uncovered_legs = hint.leg_mask & !self.covered_legs;
        if uncovered_legs != 0 {
            let mult = u64::from(uncovered_legs.count_ones()).min(3);
            gain = gain.saturating_add(item.base_gain_micro.saturating_mul(3).saturating_mul(mult));
        }
        for (pos, &h) in item.facet_hashes.iter().enumerate() {
            if !self.covered_facets.contains(&h)
                && !item
                    .facet_hashes
                    .get(..pos)
                    .is_some_and(|prev| prev.contains(&h))
            {
                gain = gain.saturating_add(facet_weights.get(&h).copied().unwrap_or(0));
            }
        }
        if !self.covered_sessions.contains(&item.session_idx) {
            gain = gain.saturating_add(session_bonus);
        }
        if !self.covered_bridges.contains(&item.bridge_key) {
            gain = gain.saturating_add(bridge_bonus);
        }
        gain
    }

    #[allow(clippy::too_many_arguments)]
    fn marginal_gain_with_extra(
        &self,
        item: &SubmodularItem<'_>,
        hint: CelfLegHint,
        extra: &SubmodularItem<'_>,
        extra_hint: CelfLegHint,
        facet_weights: &FxHashMap<u64, u64>,
        session_bonus: u64,
        bridge_bonus: u64,
    ) -> u64 {
        if hint.source_span_key != 0
            && (hint.source_span_key == extra_hint.source_span_key
                || self.covered_spans.contains(&hint.source_span_key))
        {
            return 0;
        }
        let mut gain = item.base_gain_micro;
        let uncovered_legs = hint.leg_mask & !(self.covered_legs | extra_hint.leg_mask);
        if uncovered_legs != 0 {
            let mult = u64::from(uncovered_legs.count_ones()).min(3);
            gain = gain.saturating_add(item.base_gain_micro.saturating_mul(3).saturating_mul(mult));
        }
        for (pos, &h) in item.facet_hashes.iter().enumerate() {
            if !self.covered_facets.contains(&h)
                && !extra.facet_hashes.contains(&h)
                && !item
                    .facet_hashes
                    .get(..pos)
                    .is_some_and(|prev| prev.contains(&h))
            {
                gain = gain.saturating_add(facet_weights.get(&h).copied().unwrap_or(0));
            }
        }
        if item.session_idx != extra.session_idx
            && !self.covered_sessions.contains(&item.session_idx)
        {
            gain = gain.saturating_add(session_bonus);
        }
        if item.bridge_key != extra.bridge_key && !self.covered_bridges.contains(&item.bridge_key) {
            gain = gain.saturating_add(bridge_bonus);
        }
        gain
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CelfNode {
    pool_idx: usize,
    item_index: usize,
    tokens: u32,
    mg1: u64,
    mg2: u64,
    prev_best: Option<usize>,
    flag: usize,
}

impl Ord for CelfNode {
    fn cmp(&self, other: &Self) -> Ordering {
        let a_tok = u128::from(self.tokens.max(1));
        let b_tok = u128::from(other.tokens.max(1));
        let lhs = u128::from(self.mg1) * b_tok;
        let rhs = u128::from(other.mg1) * a_tok;
        lhs.cmp(&rhs)
            .then_with(|| self.mg1.cmp(&other.mg1))
            .then_with(|| other.tokens.cmp(&self.tokens))
            .then_with(|| other.item_index.cmp(&self.item_index))
            .then_with(|| other.pool_idx.cmp(&self.pool_idx))
    }
}

impl PartialOrd for CelfNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn cmp_submodular_density_desc(
    a_idx: usize,
    a_tok: u32,
    a_gain: u64,
    b_idx: usize,
    b_tok: u32,
    b_gain: u64,
) -> Ordering {
    let lhs = u128::from(a_gain) * u128::from(b_tok.max(1));
    let rhs = u128::from(b_gain) * u128::from(a_tok.max(1));
    rhs.cmp(&lhs)
        .then_with(|| b_gain.cmp(&a_gain))
        .then_with(|| a_tok.cmp(&b_tok))
        .then_with(|| a_idx.cmp(&b_idx))
}

#[must_use]
pub fn select_submodular_celfpp(
    items: &[SubmodularItem<'_>],
    facet_weights: &FxHashMap<u64, u64>,
    session_bonus: u64,
    bridge_bonus: u64,
    budget: u32,
) -> Vec<usize> {
    select_submodular_celfpp_with_legs(
        items,
        &[],
        facet_weights,
        session_bonus,
        bridge_bonus,
        budget,
    )
}

#[must_use]
pub fn select_submodular_celfpp_with_legs(
    items: &[SubmodularItem<'_>],
    leg_hints: &[CelfLegHint],
    facet_weights: &FxHashMap<u64, u64>,
    session_bonus: u64,
    bridge_bonus: u64,
    budget: u32,
) -> Vec<usize> {
    if items.is_empty() || budget == 0 {
        if budget == 0 {
            let mut zero_mandatory: Vec<usize> = items
                .iter()
                .filter(|it| it.mandatory && it.tokens == 0)
                .map(|it| it.index)
                .collect();
            zero_mandatory.sort_unstable();
            zero_mandatory.dedup();
            return zero_mandatory;
        }
        return Vec::new();
    }

    let mut base_state = SubmodularState::default();
    let mut selected_indices: Vec<usize> = Vec::new();
    let mut used_tokens: u32 = 0;

    let hint_of = |pos: usize| leg_hints.get(pos).copied().unwrap_or_default();

    let mut mandatory_pool: Vec<(usize, &SubmodularItem<'_>)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.mandatory && it.tokens <= budget)
        .collect();
    mandatory_pool.sort_by(|&(pa, a), &(pb, b)| {
        let ga =
            base_state.marginal_gain(a, hint_of(pa), facet_weights, session_bonus, bridge_bonus);
        let gb =
            base_state.marginal_gain(b, hint_of(pb), facet_weights, session_bonus, bridge_bonus);
        cmp_submodular_density_desc(a.index, a.tokens, ga, b.index, b.tokens, gb)
    });
    for (orig_pos, it) in mandatory_pool {
        if let Some(next_used) = used_tokens.checked_add(it.tokens)
            && next_used <= budget
        {
            used_tokens = next_used;
            base_state.insert_item(it, hint_of(orig_pos));
            selected_indices.push(it.index);
        }
    }

    let rem_budget = budget.saturating_sub(used_tokens);
    let optional_pool: Vec<(usize, &SubmodularItem<'_>)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| !it.mandatory && it.tokens <= rem_budget)
        .collect();

    if !optional_pool.is_empty() {
        let mut heap: BinaryHeap<CelfNode> = BinaryHeap::with_capacity(optional_pool.len());
        let mut best_single: Option<(usize, u32, u64)> = None;

        for (pool_idx, &(orig_pos, it)) in optional_pool.iter().enumerate() {
            let mg1 = base_state.marginal_gain(
                it,
                hint_of(orig_pos),
                facet_weights,
                session_bonus,
                bridge_bonus,
            );
            if mg1 == 0 {
                continue;
            }
            let replace_single = match best_single {
                None => true,
                Some((b_idx, b_tok, b_gain)) => {
                    mg1.cmp(&b_gain)
                        .then_with(|| b_tok.cmp(&it.tokens))
                        .then_with(|| b_idx.cmp(&it.index))
                        == Ordering::Greater
                }
            };
            if replace_single {
                best_single = Some((it.index, it.tokens, mg1));
            }
            heap.push(CelfNode {
                pool_idx,
                item_index: it.index,
                tokens: it.tokens,
                mg1,
                mg2: mg1,
                prev_best: None,
                flag: 0,
            });
        }

        let mut greedy_state = base_state;
        let mut greedy_set: Vec<usize> = Vec::new();
        let mut greedy_tokens: u32 = 0;
        let mut greedy_gain: u128 = 0;
        let mut cur_step: usize = 0;
        let mut last_seed: Option<usize> = None;
        let mut cur_best: Option<CelfNode> = None;

        while let Some(mut node) = heap.pop() {
            let avail = rem_budget.saturating_sub(greedy_tokens);
            if node.tokens > avail {
                continue;
            }
            if node.flag == cur_step {
                let (orig_pos, item) = optional_pool[node.pool_idx];
                greedy_tokens = greedy_tokens.saturating_add(node.tokens);
                greedy_gain = greedy_gain.saturating_add(u128::from(node.mg1));
                greedy_state.insert_item(item, hint_of(orig_pos));
                greedy_set.push(node.item_index);
                last_seed = Some(node.pool_idx);
                cur_step += 1;
                cur_best = None;
                continue;
            }
            if node.prev_best == last_seed && node.flag + 1 == cur_step {
                node.mg1 = node.mg2;
                node.flag = cur_step;
                node.prev_best = None;
                if node.mg1 == 0 {
                    continue;
                }
                if cur_best.is_none_or(|b| node > b) {
                    cur_best = Some(node);
                }
                heap.push(node);
                continue;
            }

            let (orig_pos, item) = optional_pool[node.pool_idx];
            let mg1 = greedy_state.marginal_gain(
                item,
                hint_of(orig_pos),
                facet_weights,
                session_bonus,
                bridge_bonus,
            );
            if mg1 == 0 {
                continue;
            }
            node.mg1 = mg1;
            node.flag = cur_step;
            if let Some(best) = cur_best {
                let (best_orig_pos, best_item) = optional_pool[best.pool_idx];
                node.mg2 = greedy_state.marginal_gain_with_extra(
                    item,
                    hint_of(orig_pos),
                    best_item,
                    hint_of(best_orig_pos),
                    facet_weights,
                    session_bonus,
                    bridge_bonus,
                );
                node.prev_best = Some(best.pool_idx);
            } else {
                node.mg2 = mg1;
                node.prev_best = None;
            }
            if cur_best.is_none_or(|b| node > b) {
                cur_best = Some(node);
            }
            heap.push(node);
        }

        greedy_set.sort_unstable();
        if let Some((s_idx, s_tok, s_gain)) = best_single {
            let s_gain_128 = u128::from(s_gain);
            let choose_single = match s_gain_128.cmp(&greedy_gain) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match s_tok.cmp(&greedy_tokens) {
                    Ordering::Less => true,
                    Ordering::Greater => false,
                    Ordering::Equal => [s_idx].as_slice() < greedy_set.as_slice(),
                },
            };
            if choose_single {
                selected_indices.push(s_idx);
            } else {
                selected_indices.extend(greedy_set);
            }
        } else {
            selected_indices.extend(greedy_set);
        }
    }

    selected_indices.sort_unstable();
    selected_indices.dedup();
    selected_indices
}
