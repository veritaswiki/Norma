use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::budget::{
    CelfLegHint, MAX_BUDGET_TOKENS, MAX_COMPILE_BYTES, MIN_BUDGET_TOKENS, TokenCounter,
};
use crate::canonical::{
    format_atom_clause, format_atom_handle, format_blob_handle, format_conflict_clause,
    slot_label_for_atom,
};
use crate::epistemic::utility_milli;
use crate::redact::Redactor;
use crate::types::{
    Atom, AtomKind, Cardinality, CoreError, EpistemicTier, LifecycleState, ScopeKey,
};

pub use super::celf_pack::gain_micro_with_utility;
mod selection;

use super::prefix::{
    ResolvedPrefix, collect_atom_blob_refs, emit_wire_blocks, fixed_envelope_tokens,
    format_block_from_iter, is_stratum0_eligible, measure_wire_envelope, prefix_budget_tokens,
    resolve_prefix, wire_tag_counters,
};
use super::types::{
    CompileCoreParams, CompileInput, CompiledContext, MANDATORY_CONFLICT_GAIN_BOOST,
    MAX_OVERFLOW_ATOM_HANDLES, PreformattedAtomRef, PreformattedCompileInput, PreparedAtom,
};

struct CandEntry<'b, 'a> {
    atom: &'a Atom,
    pre: Option<PreformattedAtomRef<'a>>,
    prep: Option<&'b PreparedAtom<'a>>,
    scores: [u64; 4],
    hint: CelfLegHint,
}

enum UnitAtoms<'a> {
    One(&'a str, u64),
    Many(Vec<(&'a str, u64)>),
}

struct DeltaUnit<'a> {
    id: Cow<'a, str>,
    tie: (u64, &'a str),
    atoms: UnitAtoms<'a>,
    blobs: Vec<&'a str>,
    clause: Cow<'a, str>,
    cc: TokenCounter,
    c_tok: u32,
    eff_tok: u32,
    gain: u64,
    rho: u64,
    mandatory: bool,
    ovf: Option<(&'a Atom, Option<(&'a str, TokenCounter)>)>,
    hint: CelfLegHint,
}

#[inline]
fn maybe_redact(redact: bool, raw: String) -> String {
    if !redact {
        return raw;
    }
    match Redactor::global().redact_cow(&raw) {
        Cow::Borrowed(_) => raw,
        Cow::Owned(san) => san,
    }
}

#[inline]
pub fn validate_budget(budget: u32) -> Result<(), CoreError> {
    if budget < MIN_BUDGET_TOKENS {
        Err(CoreError::BudgetTooSmall {
            budget,
            min: MIN_BUDGET_TOKENS,
        })
    } else if budget > MAX_BUDGET_TOKENS {
        Err(CoreError::BudgetTooLarge {
            budget,
            max: MAX_BUDGET_TOKENS,
        })
    } else {
        Ok(())
    }
}

#[inline]
pub fn single_state_key(kind: &AtomKind) -> Option<(&str, &str)> {
    match kind {
        AtomKind::State {
            subject,
            slot,
            cardinality: Cardinality::Single,
            ..
        } => Some((subject.as_str(), slot.as_str())),
        _ => None,
    }
}

#[inline]
pub fn is_shadowed_by(atom: &Atom, oid: &str, oscope: &ScopeKey, otier: EpistemicTier) -> bool {
    oid != atom.atom_id
        && &atom.scope != oscope
        && atom.scope.subsumes(oscope)
        && otier >= atom.tier
}

pub fn compile_context(input: &CompileInput) -> Result<CompiledContext, CoreError> {
    compile_owned(input, true)
}

pub fn compile_context_pre_redacted(input: &CompileInput) -> Result<CompiledContext, CoreError> {
    compile_owned(input, false)
}

pub fn compile_context_preformatted(
    input: &PreformattedCompileInput<'_>,
) -> Result<CompiledContext, CoreError> {
    compile_context_preformatted_with_hints(input, &[])
}

pub fn compile_context_preformatted_with_hints(
    input: &PreformattedCompileInput<'_>,
    cand_hints: &[CelfLegHint],
) -> Result<CompiledContext, CoreError> {
    compile_preformatted(input, cand_hints, false)
}

pub fn compile_preformatted(
    input: &PreformattedCompileInput<'_>,
    cand_hints: &[CelfLegHint],
    value_free_conflicts: bool,
) -> Result<CompiledContext, CoreError> {
    let mut blobs =
        FxHashMap::with_capacity_and_hasher(input.referenced_blobs.len(), Default::default());
    for b in input.referenced_blobs {
        blobs.insert(b.blob_id, (Cow::Borrowed(b.handle_line), b.handle_counter));
    }
    let eligible = if input.precompiled_prefix.is_some() {
        FxHashMap::default()
    } else {
        let mut m =
            FxHashMap::with_capacity_and_hasher(input.prefix_eligible.len(), Default::default());
        for &v in input.prefix_eligible {
            if is_stratum0_eligible(v.atom, input.target_scope) {
                m.entry(v.atom.atom_id.as_str()).or_insert(PreparedAtom {
                    atom: v.atom,
                    clause: Cow::Borrowed(v.clause),
                    clause_counter: v.clause_counter,
                    handle: Some((Cow::Borrowed(v.handle), v.handle_counter)),
                });
            }
        }
        m
    };
    let cands = input.candidates.iter().enumerate().map(|(idx, c)| {
        let s = [
            c.struct_score_milli,
            c.trig_score_milli,
            c.lex_score_milli,
            c.sem_score_milli,
        ];
        let hint = cand_hints.get(idx).copied().unwrap_or_default();
        (c.view.atom, Some(c.view), s, hint)
    });
    compile_core(
        CompileCoreParams {
            space_id: input.space_id,
            target_scope: input.target_scope,
            head_seq: input.head_seq,
            budget_tokens: input.budget_tokens,
            prefix_ratio_milli: input.prefix_ratio_milli,
            prev_frame: input.prev_frame,
            known_prefix_hash: input.known_prefix_hash,
            include_quarantine: input.include_quarantine,
            redact_egress: false,
            value_free_conflicts,
            precompiled_prefix: input.precompiled_prefix,
        },
        blobs,
        eligible,
        cands,
    )
}

fn compile_owned(input: &CompileInput, redact: bool) -> Result<CompiledContext, CoreError> {
    let blobs = input
        .referenced_blobs
        .iter()
        .map(|b| {
            let line = maybe_redact(redact, format_blob_handle(b));
            (
                b.blob_id.as_str(),
                (Cow::Owned(line.clone()), TokenCounter::of(&line)),
            )
        })
        .collect();
    let eligible = input
        .prefix_eligible
        .iter()
        .filter(|a| is_stratum0_eligible(a, &input.target_scope))
        .fold(FxHashMap::default(), |mut m, atom| {
            m.entry(atom.atom_id.as_str()).or_insert_with(|| {
                let clause = maybe_redact(redact, format_atom_clause(atom));
                let clause_counter = TokenCounter::of(&clause);
                PreparedAtom {
                    atom,
                    clause: Cow::Owned(clause),
                    clause_counter,
                    handle: None,
                }
            });
            m
        });
    let cands = input.candidates.iter().map(|c| {
        let s = [
            c.struct_score_milli,
            c.trig_score_milli,
            c.lex_score_milli,
            c.sem_score_milli,
        ];
        (&c.atom, None, s, CelfLegHint::default())
    });
    compile_core(
        CompileCoreParams {
            space_id: input.space_id.as_str(),
            target_scope: &input.target_scope,
            head_seq: input.head_seq,
            budget_tokens: input.budget_tokens,
            prefix_ratio_milli: input.prefix_ratio_milli,
            prev_frame: input.prev_frame.as_ref(),
            known_prefix_hash: input.known_prefix_hash.as_deref(),
            include_quarantine: input.include_quarantine,
            redact_egress: redact,
            value_free_conflicts: false,
            precompiled_prefix: None,
        },
        blobs,
        eligible,
        cands,
    )
}

fn compile_core<'a>(
    params: CompileCoreParams<'a>,
    blob_map: FxHashMap<&'a str, (Cow<'a, str>, TokenCounter)>,
    eligible_by_id: FxHashMap<&'a str, PreparedAtom<'a>>,
    raw_cands: impl ExactSizeIterator<
        Item = (
            &'a Atom,
            Option<PreformattedAtomRef<'a>>,
            [u64; 4],
            CelfLegHint,
        ),
    >,
) -> Result<CompiledContext, CoreError> {
    validate_budget(params.budget_tokens)?;
    let t = wire_tag_counters();
    let pre_budget = prefix_budget_tokens(
        params.head_seq,
        params.budget_tokens,
        params.prefix_ratio_milli,
    );

    let ResolvedPrefix {
        epoch_num,
        epoch_base_seq,
        mut prefix_hash,
        mut wire_prefix_block,
        mut wire_prefix_counter,
        mut pinned_prefix,
        pinned_id_set,
        prefix_blob_ids,
        pinned_atoms_for_shadow,
    } = resolve_prefix(&params, pre_budget, t[0], t[1], &blob_map, &eligible_by_id);

    let mut deduped: FxHashMap<&'a str, CandEntry<'_, 'a>> = FxHashMap::with_capacity_and_hasher(
        eligible_by_id.len() + raw_cands.len(),
        Default::default(),
    );
    for (&aid, pa) in &eligible_by_id {
        if !pinned_id_set.contains(aid) {
            deduped.insert(
                aid,
                CandEntry {
                    atom: pa.atom,
                    pre: None,
                    prep: Some(pa),
                    scores: [1_000, 0, 0, 0],
                    hint: CelfLegHint::default(),
                },
            );
        }
    }
    for (a, pre, scores, hint) in raw_cands {
        let aid = a.atom_id.as_str();
        let ok = matches!(a.status, LifecycleState::Active | LifecycleState::Contested)
            || (a.status == LifecycleState::Quarantine && params.include_quarantine);
        if pinned_id_set.contains(aid) || !ok || !a.scope.subsumes(params.target_scope) {
            continue;
        }
        deduped
            .entry(aid)
            .and_modify(|e| {
                for i in 0..4 {
                    e.scores[i] = e.scores[i].max(scores[i]);
                }
                e.pre = e.pre.or(pre);
                e.hint.leg_mask |= hint.leg_mask;
                if e.hint.source_span_key == 0 {
                    e.hint.source_span_key = hint.source_span_key;
                }
            })
            .or_insert(CandEntry {
                atom: a,
                pre,
                prep: None,
                scores,
                hint,
            });
    }

    type SingleEntry<'s> = (&'s str, &'s ScopeKey, EpistemicTier);
    let need_shadow = params.target_scope.specificity() > 0
        || params
            .precompiled_prefix
            .is_some_and(|pp| !pp.single_states.is_empty());
    let mut single_states: FxHashMap<(&str, &str), Vec<SingleEntry<'_>>> = FxHashMap::default();
    if need_shadow {
        if let Some(pp) = params.precompiled_prefix {
            for ss in pp.single_states {
                single_states
                    .entry((ss.subject.as_ref(), ss.slot.as_ref()))
                    .or_default()
                    .push((ss.atom_id.as_ref(), &ss.scope, ss.tier));
            }
        }
        for a in pinned_atoms_for_shadow
            .into_iter()
            .chain(deduped.values().map(|e| e.atom))
        {
            if a.status == LifecycleState::Active
                && let Some(k) = single_state_key(&a.kind)
            {
                single_states
                    .entry(k)
                    .or_default()
                    .push((a.atom_id.as_str(), &a.scope, a.tier));
            }
        }
    }

    let (mut conflicts, mut regular, mut has_q): (
        BTreeMap<&'a str, Vec<CandEntry<'_, 'a>>>,
        Vec<_>,
        bool,
    ) = (BTreeMap::new(), Vec::with_capacity(deduped.len()), false);
    for (_, entry) in deduped {
        if need_shadow
            && matches!(
                entry.atom.status,
                LifecycleState::Active | LifecycleState::Contested
            )
            && let Some(k) = single_state_key(&entry.atom.kind)
            && let Some(b) = single_states.get(&k)
            && b.iter()
                .any(|&(oid, osc, ot)| is_shadowed_by(entry.atom, oid, osc, ot))
        {
            continue;
        }
        has_q |= entry.scores[1] > 0 || entry.scores[2] > 0 || entry.scores[3] > 0;
        if entry.atom.status == LifecycleState::Contested {
            let key = entry
                .atom
                .conflict_group
                .as_deref()
                .or(entry.atom.slot_key.as_deref())
                .unwrap_or(entry.atom.atom_id.as_str());
            conflicts.entry(key).or_default().push(entry);
        } else {
            regular.push(entry);
        }
    }

    let atom_gain = |a: &Atom, sc: [u64; 4]| {
        gain_micro_with_utility(
            utility_milli(&a.credit, a.tier),
            a.scope.specificity(),
            sc,
            has_q,
        )
    };
    let mut units = Vec::with_capacity(conflicts.len() + regular.len());
    for (gk, mut cands) in conflicts {
        cands.sort_by(|a, b| {
            (a.atom.origin_seq, &a.atom.atom_id).cmp(&(b.atom.origin_seq, &b.atom.atom_id))
        });
        let label = cands
            .first()
            .map_or(Cow::Borrowed(gk), |c| slot_label_for_atom(c.atom));
        let clause = if params.value_free_conflicts {
            format!(
                "[!CONFLICT slot={label} status=CONTESTED count={} => ARBITRATION_REQUIRED]",
                cands.len()
            )
        } else {
            let refs: Vec<&Atom> = cands.iter().map(|c| c.atom).collect();
            maybe_redact(params.redact_egress, format_conflict_clause(&label, &refs))
        };
        let cc = TokenCounter::of(&clause);
        let tok = cc.tokens().max(1);
        let gain = cands
            .iter()
            .map(|c| atom_gain(c.atom, c.scores))
            .max()
            .unwrap_or(1)
            .saturating_add(MANDATORY_CONFLICT_GAIN_BOOST);
        units.push(DeltaUnit {
            id: Cow::Owned(format!("!conflict:{gk}")),
            tie: (cands.first().map_or(0, |c| c.atom.origin_seq), gk),
            atoms: UnitAtoms::Many(
                cands
                    .iter()
                    .filter(|_| !params.value_free_conflicts)
                    .map(|c| (c.atom.atom_id.as_str(), c.atom.revision))
                    .collect(),
            ),
            blobs: Vec::new(),
            clause: Cow::Owned(clause),
            cc,
            c_tok: tok,
            eff_tok: tok,
            gain,
            rho: (gain / u64::from(tok)).max(1),
            mandatory: true,
            ovf: None,
            hint: CelfLegHint::default(),
        });
    }

    regular.sort_unstable_by(|a, b| {
        (a.atom.origin_seq, &a.atom.body_hash, &a.atom.atom_id).cmp(&(
            b.atom.origin_seq,
            &b.atom.body_hash,
            &b.atom.atom_id,
        ))
    });
    for entry in regular {
        let is_act = entry.atom.status == LifecycleState::Active;
        let (clause, cc, ovf_h) = if let Some(v) = entry.pre {
            (
                Cow::Borrowed(v.clause),
                v.clause_counter,
                Some((v.handle, v.handle_counter)),
            )
        } else if let Some(pa) = entry.prep {
            let h = match &pa.handle {
                Some((Cow::Borrowed(h), hc)) => Some((*h, *hc)),
                _ => None,
            };
            (pa.clause.clone(), pa.clause_counter, h)
        } else {
            let s = maybe_redact(params.redact_egress, format_atom_clause(entry.atom));
            let cc = TokenCounter::of(&s);
            (Cow::Owned(s), cc, None)
        };
        let c_tok = cc.tokens().max(1);
        let (mut blobs, mut extra, mut extra_cnt) = (Vec::new(), 0_u32, 0usize);
        for b in collect_atom_blob_refs(entry.atom) {
            if let Some((_, bc)) = blob_map.get(b) {
                if !prefix_blob_ids.contains(b) && extra_cnt < 2 {
                    extra = extra.saturating_add(bc.tokens().max(1));
                    extra_cnt += 1;
                }
                blobs.push(b);
            }
        }
        let eff_tok = c_tok.saturating_add(extra).max(1);
        let gain = atom_gain(entry.atom, entry.scores);
        units.push(DeltaUnit {
            id: Cow::Borrowed(entry.atom.atom_id.as_str()),
            tie: (entry.atom.origin_seq, entry.atom.body_hash.as_str()),
            atoms: UnitAtoms::One(entry.atom.atom_id.as_str(), entry.atom.revision),
            blobs,
            clause,
            cc,
            c_tok,
            eff_tok,
            gain,
            rho: (gain / u64::from(eff_tok)).max(1),
            mandatory: is_act && entry.atom.is_hard_pin(),
            ovf: is_act.then_some((entry.atom, ovf_h)),
            hint: entry.hint,
        });
    }

    let pre_b_tok: u32 = prefix_blob_ids
        .iter()
        .filter_map(|id| blob_map.get(id).map(|(_, c)| c.tokens().max(1)))
        .sum();
    let fixed = fixed_envelope_tokens(
        params.head_seq,
        params.budget_tokens,
        wire_prefix_counter,
        pre_b_tok,
        !(prefix_blob_ids.is_empty() && blob_map.is_empty()),
    );
    let rem = params.budget_tokens.saturating_sub(fixed);
    let (mut selected, unselected) = selection::select_delta(
        units,
        rem,
        &params,
        &prefix_hash,
        epoch_num,
        wire_prefix_counter,
    );
    let mut overflow = Vec::new();
    if !unselected.is_empty() {
        let spare = rem
            .saturating_sub(selected.iter().map(|u| u.c_tok).sum())
            .min((params.budget_tokens / 5).max(48));
        let mut acc = 0_u32;
        for u in &unselected {
            if overflow.len() >= MAX_OVERFLOW_ATOM_HANDLES {
                break;
            }
            if let Some((a, pre_h)) = u.ovf {
                let (line, ctr) = match pre_h {
                    Some((h, hc)) => (Cow::Borrowed(h), hc),
                    None => {
                        let h = maybe_redact(params.redact_egress, format_atom_handle(a));
                        let hc = TokenCounter::of(&h);
                        (Cow::Owned(h), hc)
                    }
                };
                let pad = if overflow.is_empty() && prefix_blob_ids.is_empty() {
                    12
                } else {
                    0
                };
                let add = ctr.tokens().max(1).saturating_add(pad);
                if acc.saturating_add(add) <= spare {
                    acc = acc.saturating_add(add);
                    overflow.push((a.atom_id.as_str(), line, ctr));
                }
            }
        }
    }

    let mut dropped_blobs: FxHashSet<&'a str> = FxHashSet::default();
    let mut active: BTreeSet<&'a str> = BTreeSet::new();
    let mut blobs_dirty = true;
    const INCOMPLETE: &str = "[!INCOMPLETE]";
    let mut incomplete = unselected.iter().any(|u| u.mandatory);
    let mut prefix_unchanged = false;
    let (tokens_used, total_bytes) = loop {
        if blobs_dirty {
            active.clear();
            active.extend(
                prefix_blob_ids
                    .iter()
                    .copied()
                    .chain(selected.iter().flat_map(|u| u.blobs.iter().copied()))
                    .filter(|b| !dropped_blobs.contains(b) && blob_map.contains_key(b)),
            );
            blobs_dirty = false;
        }
        let (tok, bytes) = measure_wire_envelope(
            &prefix_hash,
            epoch_num,
            params.head_seq,
            params.budget_tokens,
            wire_prefix_counter,
            active
                .iter()
                .filter_map(|b| blob_map.get(b).map(|(_, bc)| *bc))
                .chain(overflow.iter().map(|(_, _, oc)| *oc)),
            incomplete
                .then(|| TokenCounter::of(INCOMPLETE))
                .into_iter()
                .chain(selected.iter().map(|u| u.cc)),
        );
        if tok <= params.budget_tokens && bytes <= MAX_COMPILE_BYTES {
            if !prefix_unchanged && params.known_prefix_hash == Some(&prefix_hash) {
                prefix_unchanged = true;
                wire_prefix_block.clear();
                wire_prefix_counter = TokenCounter::new();
                continue;
            }
            break (tok, bytes);
        }
        if overflow.pop().is_some() {
            continue;
        }
        let extra_blobs = active
            .iter()
            .filter(|&&b| !prefix_blob_ids.contains(b))
            .count();
        if (extra_blobs > 2 || selected.len() <= 1)
            && let Some(&b) = active.iter().rev().find(|&&b| !prefix_blob_ids.contains(b))
        {
            dropped_blobs.insert(b);
            blobs_dirty = true;
            continue;
        }
        if let Some(pos) = selected.iter().position(|u| !u.mandatory) {
            blobs_dirty |= !selected.remove(pos).blobs.is_empty();
            continue;
        }
        if let Some(&b) = active.iter().next_back() {
            dropped_blobs.insert(b);
            blobs_dirty = true;
            continue;
        }
        incomplete = true;
        if !selected.is_empty() {
            blobs_dirty |= !selected.remove(0).blobs.is_empty();
            continue;
        }
        if !wire_prefix_block.is_empty() {
            let mut inner: Vec<&str> = wire_prefix_block
                .lines()
                .filter(|l| *l != "[FROZEN_PREFIX]" && *l != "[/FROZEN_PREFIX]")
                .collect();
            if inner.pop().is_some() && !inner.is_empty() {
                pinned_prefix.truncate(inner.len());
                wire_prefix_block = format_block_from_iter(
                    "[FROZEN_PREFIX]",
                    inner.into_iter(),
                    "[/FROZEN_PREFIX]",
                );
            } else {
                wire_prefix_block.clear();
                pinned_prefix.clear();
            }
            wire_prefix_counter = TokenCounter::of(&wire_prefix_block);
            prefix_hash = format!("b3:{}", blake3::hash(wire_prefix_block.as_bytes()).to_hex());
            continue;
        }
        return Err(CoreError::BudgetTooSmall {
            budget: params.budget_tokens,
            min: tok,
        });
    };

    let emitted_blobs = active
        .iter()
        .filter(|b| blob_map.contains_key(*b))
        .map(|b| (*b).to_owned())
        .collect();
    let overflow_handles = overflow.iter().map(|(a, _, _)| (*a).to_owned()).collect();
    let (handles_block, delta_block, full_text) = emit_wire_blocks(
        &prefix_hash,
        epoch_num,
        params.head_seq,
        tokens_used,
        params.budget_tokens,
        total_bytes,
        &wire_prefix_block,
        active
            .iter()
            .filter_map(|b| blob_map.get(b).map(|(l, _)| l.as_ref()))
            .chain(overflow.iter().map(|(_, l, _)| l.as_ref())),
        incomplete
            .then_some(INCOMPLETE)
            .into_iter()
            .chain(selected.iter().map(|u| u.clause.as_ref())),
    );
    let mut delta_exposed = Vec::with_capacity(selected.len());
    for u in &selected {
        match &u.atoms {
            UnitAtoms::One(aid, rev) => delta_exposed.push(((*aid).to_owned(), *rev)),
            UnitAtoms::Many(list) => {
                delta_exposed.extend(list.iter().map(|&(aid, rev)| (aid.to_owned(), rev)));
            }
        }
    }
    Ok(CompiledContext {
        space_id: params.space_id.to_owned(),
        snapshot_seq: params.head_seq,
        epoch_num,
        epoch_base_seq,
        prefix_hash,
        prefix_unchanged,
        tokens_used,
        tokens_budget: params.budget_tokens,
        prefix_block: wire_prefix_block,
        handles_block,
        delta_block,
        full_text,
        pinned_prefix,
        delta_exposed,
        emitted_blobs,
        overflow_handles,
        tier0_direct_answer: None,
    })
}
