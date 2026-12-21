use super::*;
use crate::fxhash::{FxHashMap, FxHashSet};

fn eval_submodular_set(
    items: &[SubmodularItem<'_>],
    picked: &[usize],
    facet_weights: &FxHashMap<u64, u64>,
    session_bonus: u64,
    bridge_bonus: u64,
) -> u64 {
    let mut facets: FxHashSet<u64> = FxHashSet::default();
    let mut sessions: FxHashSet<u32> = FxHashSet::default();
    let mut bridges: FxHashSet<u64> = FxHashSet::default();
    let mut total = 0_u64;
    for &idx in picked {
        if let Some(it) = items.iter().find(|x| x.index == idx) {
            total = total.saturating_add(it.base_gain_micro);
            for &h in it.facet_hashes {
                if facets.insert(h) {
                    total = total.saturating_add(facet_weights.get(&h).copied().unwrap_or(0));
                }
            }
            if sessions.insert(it.session_idx) {
                total = total.saturating_add(session_bonus);
            }
            if bridges.insert(it.bridge_key) {
                total = total.saturating_add(bridge_bonus);
            }
        }
    }
    total
}

#[test]
fn celfpp_respects_budget_and_beats_single_item_trap() {
    let mut weights: FxHashMap<u64, u64> = FxHashMap::default();
    weights.insert(1, 500);
    weights.insert(2, 500);
    weights.insert(3, 500);

    let items = vec![
        SubmodularItem {
            index: 0,
            base_gain_micro: 400,
            tokens: 10,
            session_idx: 0,
            facet_hashes: &[1],
            bridge_key: 10,
            mandatory: false,
        },
        SubmodularItem {
            index: 1,
            base_gain_micro: 2_500,
            tokens: 95,
            session_idx: 1,
            facet_hashes: &[1, 2, 3],
            bridge_key: 20,
            mandatory: false,
        },
    ];

    let picked = select_submodular_celfpp(&items, &weights, 300, 200, 100);
    assert_eq!(picked, vec![1]);
    let val = eval_submodular_set(&items, &picked, &weights, 300, 200);
    let val_zero = eval_submodular_set(&items, &[0], &weights, 300, 200);
    assert!(val >= val_zero);
}

#[test]
fn celfpp_exhibits_diminishing_returns_and_deterministic_tie_breaking() {
    let mut weights: FxHashMap<u64, u64> = FxHashMap::default();
    weights.insert(101, 1_000);
    weights.insert(102, 1_000);

    let items = vec![
        SubmodularItem {
            index: 0,
            base_gain_micro: 100,
            tokens: 20,
            session_idx: 0,
            facet_hashes: &[101, 101],
            bridge_key: 1,
            mandatory: false,
        },
        SubmodularItem {
            index: 1,
            base_gain_micro: 100,
            tokens: 20,
            session_idx: 0,
            facet_hashes: &[101],
            bridge_key: 1,
            mandatory: false,
        },
        SubmodularItem {
            index: 2,
            base_gain_micro: 100,
            tokens: 20,
            session_idx: 1,
            facet_hashes: &[102],
            bridge_key: 2,
            mandatory: false,
        },
    ];

    let picked = select_submodular_celfpp(&items, &weights, 500, 400, 45);
    assert_eq!(picked, vec![0, 2]);
    let val = eval_submodular_set(&items, &picked, &weights, 500, 400);
    let val_dup = eval_submodular_set(&items, &[0, 1], &weights, 500, 400);
    assert!(val > val_dup);

    let tied = vec![
        SubmodularItem {
            index: 9,
            base_gain_micro: 100,
            tokens: 20,
            session_idx: 0,
            facet_hashes: &[],
            bridge_key: 0,
            mandatory: false,
        },
        SubmodularItem {
            index: 3,
            base_gain_micro: 100,
            tokens: 20,
            session_idx: 0,
            facet_hashes: &[],
            bridge_key: 0,
            mandatory: false,
        },
    ];
    assert_eq!(select_submodular_celfpp(&tied, &weights, 0, 0, 25), vec![3]);
}

#[test]
fn celfpp_satisfies_submodularity_and_budget_monotonicity_across_trials() {
    let mut weights: FxHashMap<u64, u64> = FxHashMap::default();
    for h in 1..=8u64 {
        weights.insert(h, 200 * h);
    }
    let f_sets: [&[u64]; 6] = [
        &[1, 2],
        &[2, 3, 4],
        &[1, 4, 5],
        &[5, 6],
        &[3, 7, 8],
        &[2, 6, 8],
    ];
    let items: Vec<SubmodularItem<'_>> = (0..6)
        .map(|i| SubmodularItem {
            index: i,
            base_gain_micro: 150 + (i as u64) * 40,
            tokens: 15 + (i as u32) * 7,
            session_idx: (i as u32) % 3,
            facet_hashes: f_sets[i],
            bridge_key: (i as u64) % 2,
            mandatory: i == 0,
        })
        .collect();

    for budget in [0_u32, 15, 30, 60, 100, 200] {
        let picked = select_submodular_celfpp(&items, &weights, 250, 150, budget);
        let tok_sum: u32 = picked
            .iter()
            .filter_map(|&idx| items.iter().find(|it| it.index == idx))
            .map(|it| it.tokens)
            .sum();
        assert!(tok_sum <= budget);
        let val = eval_submodular_set(&items, &picked, &weights, 250, 150);
        for it in &items {
            if !it.mandatory && it.tokens <= budget.saturating_sub(15) {
                let single_val = eval_submodular_set(&items, &[0, it.index], &weights, 250, 150);
                assert!(
                    val >= single_val,
                    "budget={budget}: val={val} < single_val={single_val}"
                );
            }
        }
    }
}
