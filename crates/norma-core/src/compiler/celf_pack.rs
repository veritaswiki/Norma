use std::cell::RefCell;

use crate::budget::{
    CelfLegHint, KnapsackItem, SubmodularItem, select_knapsack, select_submodular_celfpp_with_legs,
};
use crate::fxhash::FxHashMap;
use crate::tokenize::hash_term_u64;
use crate::types::{Atom, AtomKind};

#[derive(Default)]
struct CelfPackScratch {
    sess_ids: FxHashMap<u64, u32>,
    unit_sess_idx: Vec<u32>,
    facet_pool: Vec<u64>,
    facet_ranges: Vec<(usize, usize)>,
    df_map: FxHashMap<u64, u32>,
    facet_weights: FxHashMap<u64, u64>,
    bridge_keys: Vec<u64>,
    knap_items: Vec<KnapsackItem>,
}

thread_local! {
    static CELF_PACK_SCRATCH: RefCell<CelfPackScratch> = RefCell::new(CelfPackScratch::default());
}

#[inline]
pub fn gain_micro_with_utility(
    utility: u64,
    scope_spec: u8,
    [struct_s, trig_s, lex_s, sem_s]: [u64; 4],
    has_query: bool,
) -> u64 {
    let u = u128::from(utility);
    let spec = 1_000_u128 + 150_u128 * u128::from(scope_spec);
    let (u_eff, w) = if !has_query {
        (u, (20 * u128::from(struct_s)) / 10)
    } else if trig_s > 0 || lex_s > 0 || sem_s > 0 {
        let q = (45 * u128::from(trig_s) + 50 * u128::from(lex_s) + 25 * u128::from(sem_s)) / 10;
        (1_000 + u / 4, u128::from(struct_s) + q + (q * q) / 100)
    } else if struct_s >= 1_000 {
        (u, (12 * u128::from(struct_s)) / 10)
    } else if struct_s >= 400 {
        (u, u128::from(struct_s))
    } else {
        (u, (4 * u128::from(struct_s)) / 10)
    };
    u64::try_from(((u_eff * spec * (100 + w)) / 1_000).max(1)).unwrap_or(u64::MAX)
}

#[inline]
fn atom_session_hash(atom: &Atom) -> u64 {
    if let Some(ref s) = atom.scope.session {
        return hash_term_u64(s);
    }
    if let AtomKind::State { subject, .. } = &atom.kind {
        let b0 = subject.as_bytes().first().copied().unwrap_or(0);
        if (b0 == b's' || b0 == b't')
            && let Some(rest) = subject
                .strip_prefix("session:")
                .or_else(|| subject.strip_prefix("turn:"))
        {
            let sid = rest.split_once(':').map_or(rest, |(head, _)| head);
            return hash_term_u64(sid);
        }
    }
    0
}

#[inline]
fn atom_bridge_key(atom: &Atom) -> u64 {
    match &atom.kind {
        AtomKind::State { subject, slot, .. } => {
            hash_term_u64(subject).rotate_left(13) ^ hash_term_u64(slot)
        }
        _ => hash_term_u64(&atom.atom_id),
    }
}

#[inline]
fn hash_ascii_lower_term(raw: &str) -> u64 {
    let bytes = raw.as_bytes();
    if bytes.len() <= 64 && raw.is_ascii() {
        let mut buf = [0u8; 64];
        for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
            *dst = b.to_ascii_lowercase();
        }
        let s = buf
            .get(..bytes.len())
            .and_then(|sl| std::str::from_utf8(sl).ok())
            .unwrap_or(raw);
        hash_term_u64(s)
    } else {
        hash_term_u64(&raw.to_ascii_lowercase())
    }
}

fn extract_unit_facet_hashes_into(clause: &str, out: &mut Vec<u64>) {
    let body = clause
        .split_once(" = ")
        .or_else(|| clause.split_once(" += "))
        .map_or(clause, |(_, rhs)| rhs);
    let start = out.len();
    for raw in body.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        if raw.len() < 4 || raw.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let h = hash_ascii_lower_term(raw);
        if !out.get(start..).unwrap_or(&[]).contains(&h) {
            out.push(h);
            if out.len().saturating_sub(start) >= 8 {
                break;
            }
        }
    }
}

pub(super) struct CelfUnitMeta<'a> {
    pub(super) id: &'a str,
    pub(super) clause: &'a str,
    pub(super) gain: u64,
    pub(super) eff_tok: u32,
    pub(super) mandatory: bool,
    pub(super) atom: Option<&'a Atom>,
    pub(super) leg_hint: CelfLegHint,
}

pub(super) fn select_delta_units_celfpp(units: &[CelfUnitMeta<'_>], budget: u32) -> Vec<bool> {
    let mut max_opt_gain: u64 = 1;
    for u in units {
        if !u.mandatory && u.gain > max_opt_gain {
            max_opt_gain = u.gain;
        }
    }
    let strong_floor = max_opt_gain / 4;
    let mut strong_count: usize = 0;
    for u in units {
        if u.mandatory || u.gain >= strong_floor {
            strong_count += 1;
        }
    }

    CELF_PACK_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        let mut mask = vec![false; units.len()];
        let mut first_sess: Option<u64> = None;
        let mut multi_sess = false;
        if strong_count >= 2 {
            for u in units {
                if u.mandatory || u.gain >= strong_floor {
                    let sh = u.atom.map_or(0, atom_session_hash);
                    match first_sess {
                        None => first_sess = Some(sh),
                        Some(prev) if prev != sh => {
                            multi_sess = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        let has_leg_hints = units
            .iter()
            .any(|u| u.leg_hint.leg_mask != 0 || u.leg_hint.source_span_key != 0);
        if !has_leg_hints && (strong_count <= 1 || (!multi_sess && units.len() <= 32)) {
            sc.knap_items.clear();
            sc.knap_items.reserve(units.len());
            for (index, u) in units.iter().enumerate() {
                sc.knap_items.push(KnapsackItem {
                    index,
                    gain_micro: u.gain,
                    tokens: u.eff_tok,
                    mandatory: u.mandatory,
                });
            }
            for idx in select_knapsack(&sc.knap_items, budget) {
                if let Some(slot) = mask.get_mut(idx) {
                    *slot = true;
                }
            }
            return mask;
        }

        sc.sess_ids.clear();
        sc.unit_sess_idx.clear();
        sc.facet_pool.clear();
        sc.facet_ranges.clear();
        sc.df_map.clear();
        sc.facet_weights.clear();
        sc.bridge_keys.clear();

        sc.unit_sess_idx.reserve(units.len());
        sc.facet_ranges.reserve(units.len());
        sc.bridge_keys.reserve(units.len());

        let mut next_sess: u32 = 0;
        for u in units {
            let eligible = u.mandatory || u.gain >= strong_floor;
            if eligible {
                let (sess_h, bridge_h) = match u.atom {
                    Some(a) => (atom_session_hash(a), atom_bridge_key(a)),
                    None => (0, hash_term_u64(u.id)),
                };
                let s_idx = *sc.sess_ids.entry(sess_h).or_insert_with(|| {
                    let id = next_sess;
                    next_sess = next_sess.saturating_add(1);
                    id
                });
                sc.unit_sess_idx.push(s_idx);
                sc.bridge_keys.push(bridge_h);
                let start = sc.facet_pool.len();
                extract_unit_facet_hashes_into(u.clause, &mut sc.facet_pool);
                let end = sc.facet_pool.len();
                for fi in start..end {
                    let h = sc.facet_pool[fi];
                    *sc.df_map.entry(h).or_insert(0) += 1;
                }
                sc.facet_ranges.push((start, end));
            } else {
                sc.unit_sess_idx.push(u32::MAX);
                sc.bridge_keys.push(0);
                sc.facet_ranges.push((0, 0));
            }
        }

        let n_units = units.len().max(1) as u64;
        let facet_scale = (max_opt_gain / 64).max(1);
        let CelfPackScratch {
            sess_ids,
            unit_sess_idx,
            facet_pool,
            facet_ranges,
            df_map,
            facet_weights,
            bridge_keys,
            ..
        } = &mut *sc;

        for (&h, &df) in df_map.iter() {
            let rarity = n_units.saturating_sub(u64::from(df)).saturating_add(1);
            let w = (u128::from(facet_scale) * u128::from(rarity)) / u128::from(n_units);
            facet_weights.insert(h, u64::try_from(w).unwrap_or(facet_scale).max(1));
        }
        let session_bonus = if sess_ids.len() > 1 {
            (max_opt_gain / 20).max(1)
        } else {
            0
        };
        let bridge_bonus = (max_opt_gain / 32).max(1);

        let sub_items: Vec<SubmodularItem<'_>> = units
            .iter()
            .enumerate()
            .map(|(index, u)| {
                let (s, e) = facet_ranges[index];
                SubmodularItem {
                    index,
                    base_gain_micro: u.gain,
                    tokens: u.eff_tok,
                    session_idx: unit_sess_idx[index],
                    facet_hashes: facet_pool.get(s..e).unwrap_or(&[]),
                    bridge_key: bridge_keys[index],
                    mandatory: u.mandatory,
                }
            })
            .collect();
        let leg_hints: Vec<CelfLegHint> = if has_leg_hints {
            units.iter().map(|u| u.leg_hint).collect()
        } else {
            Vec::new()
        };
        for idx in select_submodular_celfpp_with_legs(
            &sub_items,
            &leg_hints,
            facet_weights,
            session_bonus,
            bridge_bonus,
            budget,
        ) {
            if let Some(slot) = mask.get_mut(idx) {
                *slot = true;
            }
        }
        mask
    })
}
