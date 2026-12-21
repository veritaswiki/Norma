use super::super::celf_pack::{CelfUnitMeta, select_delta_units_celfpp};
use super::{CompileCoreParams, DeltaUnit, MAX_COMPILE_BYTES, TokenCounter, measure_wire_envelope};

pub(super) fn select_delta<'a>(
    mut units: Vec<DeltaUnit<'a>>,
    rem: u32,
    params: &CompileCoreParams<'_>,
    prefix_hash: &str,
    epoch_num: u32,
    prefix_counter: TokenCounter,
) -> (Vec<DeltaUnit<'a>>, Vec<DeltaUnit<'a>>) {
    let total = units.iter().fold(0_u32, |a, u| a.saturating_add(u.eff_tok));
    let ascending =
        |a: &DeltaUnit<'_>, b: &DeltaUnit<'_>| (a.rho, a.tie, &a.id).cmp(&(b.rho, b.tie, &b.id));
    if total <= rem {
        units.sort_unstable_by(ascending);
        return (units, Vec::new());
    }
    let raw_ovf = if rem >= 110 {
        (rem / 20).clamp(24, 48)
    } else {
        0
    };
    let top_fit = units
        .iter()
        .filter(|u| u.eff_tok <= rem)
        .max_by_key(|u| u.gain)
        .map_or(0, |u| u.eff_tok);
    let ks_budget = rem.saturating_sub(raw_ovf.min(rem.saturating_sub(top_fit)));
    let meta: Vec<_> = units
        .iter()
        .map(|u| CelfUnitMeta {
            id: u.id.as_ref(),
            clause: u.clause.as_ref(),
            gain: u.gain,
            eff_tok: u.eff_tok,
            mandatory: u.mandatory,
            atom: u.ovf.map(|(a, _)| a),
            leg_hint: u.hint,
        })
        .collect();
    let mask = select_delta_units_celfpp(&meta, ks_budget);
    let required_fit = units
        .iter()
        .zip(&mask)
        .any(|(u, chosen)| u.mandatory && !chosen)
        && {
            let (tokens, bytes) = measure_wire_envelope(
                prefix_hash,
                epoch_num,
                params.head_seq,
                params.budget_tokens,
                prefix_counter,
                std::iter::empty(),
                units.iter().filter(|u| u.mandatory).map(|u| u.cc),
            );
            tokens <= params.budget_tokens && bytes <= MAX_COMPILE_BYTES
        };
    let mut selected = Vec::with_capacity(units.len());
    let mut unselected = Vec::new();
    for (u, chosen) in units.into_iter().zip(mask) {
        if chosen || (required_fit && u.mandatory) {
            selected.push(u);
        } else {
            unselected.push(u);
        }
    }
    selected.sort_unstable_by(ascending);
    unselected.sort_unstable_by(|a, b| {
        (std::cmp::Reverse(a.rho), a.tie, &a.id).cmp(&(std::cmp::Reverse(b.rho), b.tie, &b.id))
    });
    (selected, unselected)
}
