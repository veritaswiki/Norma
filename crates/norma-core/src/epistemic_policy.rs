use std::collections::BTreeSet;

use crate::canonical::compute_conflict_group;
use crate::compiler::{PinnedPartition, classify_pinned_partition};
use crate::types::{Atom, CoreError, CreditStats, EpistemicTier, LifecycleState, WitnessKind};

#[must_use]
pub const fn prior_credit_for_tier(tier: EpistemicTier) -> (u32, u32) {
    match tier {
        EpistemicTier::E0Hypothesis => (1_000, 2_000),
        EpistemicTier::E1Corroborated => (2_000, 1_000),
        EpistemicTier::E2Verified => (4_000, 1_000),
        EpistemicTier::E3Axiom => (8_000, 500),
    }
}

#[must_use]
pub const fn ingest_policy(witness: WitnessKind) -> (EpistemicTier, LifecycleState, CreditStats) {
    let (tier, state) = match witness {
        WitnessKind::ModelAssertion | WitnessKind::OutcomeFeedback => {
            (EpistemicTier::E0Hypothesis, LifecycleState::Quarantine)
        }
        WitnessKind::Corroboration => (EpistemicTier::E1Corroborated, LifecycleState::Active),
        WitnessKind::ToolReceipt
        | WitnessKind::TestPass
        | WitnessKind::CommandExit
        | WitnessKind::FileHash => (EpistemicTier::E2Verified, LifecycleState::Active),
        WitnessKind::PrincipalDirective => (EpistemicTier::E3Axiom, LifecycleState::Active),
        WitnessKind::SystemGc => (EpistemicTier::E0Hypothesis, LifecycleState::Tombstone),
    };
    let (a, b) = prior_credit_for_tier(tier);
    (tier, state, CreditStats::new(a, b))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorroborationSource {
    pub session_id: String,
    pub e0_ancestors: Vec<u64>,
}

fn blocked(reason: impl Into<String>) -> CoreError {
    CoreError::SelfPromotionBlocked {
        reason: reason.into(),
    }
}

pub fn validate_corroboration(sources: &[CorroborationSource]) -> Result<(), CoreError> {
    if sources.len() < 2 {
        return Err(blocked(format!(
            "corroboration requires >= 2 sources, got {}",
            sources.len()
        )));
    }
    let mut sessions = BTreeSet::new();
    let mut ancestors: Vec<BTreeSet<u64>> = Vec::with_capacity(sources.len());
    for src in sources {
        let sid = src.session_id.trim();
        if sid.is_empty() {
            return Err(blocked("corroboration source has empty session_id"));
        }
        if !sessions.insert(sid) {
            return Err(blocked(format!(
                "duplicate session_id '{sid}' cannot self-corroborate"
            )));
        }
        ancestors.push(src.e0_ancestors.iter().copied().collect());
    }
    if sessions.len() < 2 {
        return Err(blocked("corroboration requires >= 2 distinct sessions"));
    }
    for (i, (src_i, anc_i)) in sources.iter().zip(ancestors.iter()).enumerate() {
        if let (Some(rest_src), Some(rest_anc)) = (sources.get(i + 1..), ancestors.get(i + 1..)) {
            for (src_j, anc_j) in rest_src.iter().zip(rest_anc.iter()) {
                if let Some(&seq) = anc_i.intersection(anc_j).next() {
                    return Err(blocked(format!(
                        "sessions '{}' and '{}' share E0 ancestor event seq {seq}",
                        src_i.session_id, src_j.session_id
                    )));
                }
            }
        }
    }
    Ok(())
}

pub fn validate_lifecycle_transition(
    from: LifecycleState,
    to: LifecycleState,
) -> Result<(), CoreError> {
    use LifecycleState::{Active, Contested, Drifted, Quarantine, Superseded, Tombstone};
    let valid = match from {
        Tombstone => to == Tombstone,
        Superseded => matches!(to, Superseded | Tombstone),
        Quarantine => matches!(to, Quarantine | Active | Superseded | Tombstone),
        Drifted => matches!(to, Drifted | Active | Quarantine | Superseded | Tombstone),
        Contested | Active => true,
    };
    if valid {
        return Ok(());
    }
    let reason = if from.is_absorbing() {
        format!("{from} is an absorbing non-resurrection state")
    } else {
        format!("direct transition {from} -> {to} is disallowed")
    };
    Err(CoreError::InvalidTransition { from, to, reason })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotCollisionResolution {
    IdempotentMerge,
    SupersedeExisting,
    QuarantineIncoming { conflict: bool },
    ContestedFork { conflict_group: String },
    RejectSlotOccupied,
}

#[must_use]
pub fn resolve_slot_collision(
    existing: &Atom,
    incoming_tier: EpistemicTier,
    incoming_body_hash: &str,
    incoming_read_cut_seq: u64,
    explicit_supersedes: bool,
    incoming_id: &str,
) -> SlotCollisionResolution {
    use EpistemicTier::{E0Hypothesis, E2Verified, E3Axiom};
    use SlotCollisionResolution::{
        ContestedFork, IdempotentMerge, QuarantineIncoming, RejectSlotOccupied, SupersedeExisting,
    };
    if existing.body_hash == incoming_body_hash {
        return IdempotentMerge;
    }
    if incoming_tier > existing.tier {
        return SupersedeExisting;
    }
    if incoming_tier == E0Hypothesis {
        return QuarantineIncoming { conflict: false };
    }
    if incoming_tier < existing.tier {
        return if existing.tier == E3Axiom && incoming_tier == E2Verified {
            QuarantineIncoming { conflict: true }
        } else {
            RejectSlotOccupied
        };
    }
    if explicit_supersedes || existing.origin_seq <= incoming_read_cut_seq {
        SupersedeExisting
    } else {
        let slot = existing.slot_key.as_deref().unwrap_or(&existing.atom_id);
        ContestedFork {
            conflict_group: compute_conflict_group(slot, &existing.atom_id, incoming_id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EpistemicPosture {
    StrictActive,
    ProfileGrounded,
    RuleGrounded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpistemicProjectionSignal {
    pub posture: EpistemicPosture,
    pub active_evidence_count: usize,
    pub profile_partition_count: usize,
    pub rule_partition_count: usize,
    pub contested_count: usize,
    pub abstention_recommended: bool,
}

#[must_use]
pub fn compute_epistemic_projection_signal(
    atoms: &[&Atom],
    pref_intent: bool,
    rule_intent: bool,
) -> EpistemicProjectionSignal {
    let (mut active, mut profile, mut rule, mut contested) = (0usize, 0usize, 0usize, 0usize);
    for &atom in atoms {
        match atom.status {
            LifecycleState::Active => {
                active += 1;
                match classify_pinned_partition(atom) {
                    PinnedPartition::UserProfilePreference => profile += 1,
                    PinnedPartition::PinnedRuleSchema => rule += 1,
                    PinnedPartition::General => {}
                }
            }
            LifecycleState::Contested => {
                contested += 1;
            }
            LifecycleState::Quarantine
            | LifecycleState::Drifted
            | LifecycleState::Superseded
            | LifecycleState::Tombstone => {}
        }
    }
    let posture = if rule_intent && rule > 0 {
        EpistemicPosture::RuleGrounded
    } else if pref_intent && profile > 0 {
        EpistemicPosture::ProfileGrounded
    } else {
        EpistemicPosture::StrictActive
    };
    EpistemicProjectionSignal {
        posture,
        active_evidence_count: active,
        profile_partition_count: profile,
        rule_partition_count: rule,
        contested_count: contested,
        abstention_recommended: active == 0 && contested == 0,
    }
}
