use std::sync::Arc;

use arc_swap::ArcSwap;
use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::{
    Atom, BootstrapEvidenceKind, ChannelRoutingWeights, QueryOutcomeKind, ShadowAliasCandidate,
    ShadowBootstrapConfig, ShadowStatus, apply_outcome_telemetry, discover_shadow_candidates,
    hash_term_u64, validate_shadow_weights,
};

use crate::ops::{FeedbackRequest, FeedbackResponse};
use crate::{NormaStore, StoreError};

#[path = "evolution_ledger.rs"]
mod evolution_ledger;

const MAX_SHADOW_CANDIDATES_PER_SPACE: usize = 512;
const MAX_PROMOTED_ALIASES_PER_SPACE: usize = 256;

pub type PromotedAliasEntry = (u64, Box<str>, Box<str>, u16);

#[derive(Clone, Debug, Default)]
pub struct SpaceEvolutionState {
    pub weights: ChannelRoutingWeights,
    pub previous_weights: Option<ChannelRoutingWeights>,
    pub shadow_candidates: Vec<ShadowAliasCandidate>,
    pub promoted_aliases: Vec<PromotedAliasEntry>,
    pub previous_promoted_aliases: Option<Vec<PromotedAliasEntry>>,
}

impl SpaceEvolutionState {
    pub fn promoted_aliases_for_hash(
        &self,
        trigger_hash: u64,
    ) -> impl Iterator<Item = (&str, &str, u16)> {
        self.promoted_aliases
            .iter()
            .filter(move |(hash, _, _, _)| *hash == trigger_hash)
            .map(|(_, trigger, target, weight)| (trigger.as_ref(), target.as_ref(), *weight))
    }
}

#[derive(Debug, Default)]
pub(crate) struct EvolutionRegistry {
    spaces: ArcSwap<FxHashMap<String, Arc<SpaceEvolutionState>>>,
}

impl EvolutionRegistry {
    pub(crate) fn new() -> Self {
        Self {
            spaces: ArcSwap::from_pointee(FxHashMap::default()),
        }
    }

    #[inline]
    pub(crate) fn get(&self, space_id: &str) -> Option<Arc<SpaceEvolutionState>> {
        let guard = self.spaces.load();
        if guard.is_empty() {
            return None;
        }
        guard.get(space_id).cloned()
    }

    pub(crate) fn try_update_space<T>(
        &self,
        space_id: &str,
        f: impl Fn(&mut SpaceEvolutionState) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut outcome: Option<Result<T, StoreError>> = None;
        self.spaces.rcu(|current| {
            let mut state = current
                .get(space_id)
                .map(|arc| (**arc).clone())
                .unwrap_or_default();
            match f(&mut state) {
                Ok(val) => {
                    outcome = Some(Ok(val));
                    let mut next = (**current).clone();
                    next.insert(space_id.to_string(), Arc::new(state));
                    Arc::new(next)
                }
                Err(err) => {
                    outcome = Some(Err(err));
                    Arc::clone(current)
                }
            }
        });
        outcome.unwrap_or_else(|| Err(invalid_input("evolution registry update did not execute")))
    }
}

pub(super) fn invalid_input(msg: impl Into<String>) -> StoreError {
    StoreError::InvalidInput(msg.into())
}

pub(super) fn validate_space_id(space_id: &str) -> Result<&str, StoreError> {
    let trimmed = space_id.trim();
    if trimmed.is_empty() {
        return Err(invalid_input("space_id must be non-empty"));
    }
    Ok(trimmed)
}

pub(super) fn collect_active_space_atoms(
    store: &NormaStore,
    space_id: &str,
) -> Result<(Vec<Atom>, u64), StoreError> {
    Ok(store.db.with_space_soa(space_id, |soa, ep| {
        let mut atoms = Vec::new();
        let mut head_seq = 0u64;
        for idx in 0..soa.len() {
            let f = soa.flag(idx);
            if (f & crate::derived_cache_types::SOA_FLAG_ACTIVE) != 0
                && let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
            {
                head_seq = head_seq.max(atom.origin_seq);
                atoms.push(atom.clone());
            }
        }
        (atoms, head_seq)
    })?)
}

fn insert_promoted_alias(
    promoted: &mut Vec<PromotedAliasEntry>,
    trigger: &str,
    target: &str,
    weight_milli: u16,
) {
    let (trigger_norm, target_norm) = (trigger.trim(), target.trim());
    if trigger_norm.is_empty() || target_norm.is_empty() || trigger_norm == target_norm {
        return;
    }
    let trigger_hash = hash_term_u64(&trigger_norm.to_ascii_lowercase());
    for entry in promoted.iter_mut() {
        if entry.0 == trigger_hash
            && entry.1.as_ref() == trigger_norm
            && entry.2.as_ref() == target_norm
        {
            entry.3 = entry.3.max(weight_milli);
            return;
        }
    }
    if promoted.len() < MAX_PROMOTED_ALIASES_PER_SPACE {
        promoted.push((
            trigger_hash,
            trigger_norm.to_string().into_boxed_str(),
            target_norm.to_string().into_boxed_str(),
            weight_milli,
        ));
    }
}

impl NormaStore {
    #[must_use]
    pub fn space_routing_weights(&self, space_id: &str) -> ChannelRoutingWeights {
        self.evolution
            .get(space_id)
            .map(|state| state.weights)
            .unwrap_or_default()
    }

    #[must_use]
    pub fn space_shadow_candidates(&self, space_id: &str) -> Vec<ShadowAliasCandidate> {
        self.evolution
            .get(space_id)
            .map(|state| state.shadow_candidates.clone())
            .unwrap_or_default()
    }

    pub fn apply_feedback_with_outcome(
        &self,
        req: FeedbackRequest,
        outcome: Option<QueryOutcomeKind>,
        active_channels: Option<u8>,
    ) -> Result<FeedbackResponse, StoreError> {
        let space_id = self.frame_space_id(&req.frame_id)?;
        let resp = self.apply_feedback(req)?;
        if let (Some(sp), Some(kind)) = (space_id, outcome) {
            let _ =
                self.apply_space_outcome_telemetry(&sp, kind, active_channels.unwrap_or(0xFF))?;
        }
        Ok(resp)
    }

    pub fn bootstrap_shadow_aliases(
        &self,
        space_id: &str,
        cfg: &ShadowBootstrapConfig,
    ) -> Result<Vec<ShadowAliasCandidate>, StoreError> {
        let space_id = validate_space_id(space_id)?;
        let (atoms, head_seq) = collect_active_space_atoms(self, space_id)?;
        let mut discovered = discover_shadow_candidates(space_id, &atoms, cfg, head_seq);
        discovered.retain(|c| c.space_id == space_id && !c.provenance_atom_ids.is_empty());
        for candidate in &mut discovered {
            candidate.status = ShadowStatus::Staged;
        }
        discovered.truncate(MAX_SHADOW_CANDIDATES_PER_SPACE);

        let staged_snapshot = discovered.clone();
        self.evolution.try_update_space(space_id, |state| {
            let mut merged: FxHashMap<String, ShadowAliasCandidate> = state
                .shadow_candidates
                .iter()
                .filter(|c| c.status == ShadowStatus::Promoted)
                .map(|c| (c.candidate_id.clone(), c.clone()))
                .collect();
            for candidate in &discovered {
                merged
                    .entry(candidate.candidate_id.clone())
                    .or_insert_with(|| candidate.clone());
            }
            let mut next_candidates: Vec<ShadowAliasCandidate> = merged.into_values().collect();
            next_candidates.sort_by(|a, b| a.candidate_id.cmp(&b.candidate_id));
            next_candidates.truncate(MAX_SHADOW_CANDIDATES_PER_SPACE);
            state.shadow_candidates = next_candidates;
            Ok(())
        })?;

        Ok(staged_snapshot)
    }

    pub fn promote_shadow_aliases(
        &self,
        space_id: &str,
        candidate_ids: &[String],
    ) -> Result<usize, StoreError> {
        let space_id = validate_space_id(space_id)?;
        if candidate_ids.is_empty() {
            return Ok(0);
        }
        let requested: FxHashSet<&str> = candidate_ids.iter().map(String::as_str).collect();

        self.evolution.try_update_space(space_id, |state| {
            let mut matched_indices = Vec::with_capacity(requested.len());
            for (idx, candidate) in state.shadow_candidates.iter().enumerate() {
                if !requested.contains(candidate.candidate_id.as_str()) {
                    continue;
                }
                if candidate.space_id != space_id {
                    return Err(invalid_input(format!(
                        "shadow candidate '{}' does not belong to space '{space_id}'",
                        candidate.candidate_id
                    )));
                }
                if candidate.provenance_atom_ids.is_empty() {
                    return Err(invalid_input(format!(
                        "shadow candidate '{}' lacks provenance atom ids",
                        candidate.candidate_id
                    )));
                }
                if candidate.status != ShadowStatus::Staged {
                    return Err(invalid_input(format!(
                        "shadow candidate '{}' is not in staged status",
                        candidate.candidate_id
                    )));
                }
                matched_indices.push(idx);
            }
            if matched_indices.len() != requested.len() {
                return Err(invalid_input(format!(
                    "one or more shadow candidate ids not found in space '{space_id}'"
                )));
            }

            state.previous_promoted_aliases = Some(state.promoted_aliases.clone());
            let mut promoted_count = 0usize;
            for idx in matched_indices {
                if let Some(candidate) = state.shadow_candidates.get_mut(idx) {
                    candidate.status = ShadowStatus::Promoted;
                    insert_promoted_alias(
                        &mut state.promoted_aliases,
                        &candidate.trigger,
                        &candidate.target,
                        candidate.weight_milli,
                    );
                    if candidate.evidence_kind == BootstrapEvidenceKind::ExplicitRename {
                        insert_promoted_alias(
                            &mut state.promoted_aliases,
                            &candidate.target,
                            &candidate.trigger,
                            candidate.weight_milli,
                        );
                    }
                    promoted_count = promoted_count.saturating_add(1);
                }
            }
            state
                .promoted_aliases
                .sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
            Ok(promoted_count)
        })
    }

    pub fn apply_space_outcome_telemetry(
        &self,
        space_id: &str,
        outcome: QueryOutcomeKind,
        active_channels: u8,
    ) -> Result<ChannelRoutingWeights, StoreError> {
        let space_id = validate_space_id(space_id)?;
        self.evolution.try_update_space(space_id, |state| {
            let next = apply_outcome_telemetry(&state.weights, outcome, active_channels);
            if !validate_shadow_weights(&next) {
                return Err(invalid_input(
                    "computed routing weights violate safety bounds",
                ));
            }
            state.previous_weights = Some(state.weights);
            state.weights = next;
            Ok(next)
        })
    }

    pub fn rollback_evolution(&self, space_id: &str) -> Result<ChannelRoutingWeights, StoreError> {
        let space_id = validate_space_id(space_id)?;
        self.evolution.try_update_space(space_id, |state| {
            if let Some(prev_weights) = state.previous_weights.take() {
                if !validate_shadow_weights(&prev_weights) {
                    return Err(invalid_input(
                        "previous routing weights violate safety bounds",
                    ));
                }
                state.weights = prev_weights;
            }
            if let Some(prev_aliases) = state.previous_promoted_aliases.take() {
                let retained: FxHashSet<(Box<str>, Box<str>)> = prev_aliases
                    .iter()
                    .map(|(_, trigger, target, _)| (trigger.clone(), target.clone()))
                    .collect();
                for candidate in &mut state.shadow_candidates {
                    if candidate.status == ShadowStatus::Promoted {
                        let key = (
                            candidate.trigger.trim().to_string().into_boxed_str(),
                            candidate.target.trim().to_string().into_boxed_str(),
                        );
                        if !retained.contains(&key) {
                            candidate.status = ShadowStatus::RolledBack;
                        }
                    }
                }
                state.promoted_aliases = prev_aliases;
            }
            Ok(state.weights)
        })
    }
}

#[cfg(test)]
#[path = "evolution_store_test.rs"]
mod tests;
