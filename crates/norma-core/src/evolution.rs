use crate::compiler::{
    PinnedPartition, atom_session_anchor, classify_pinned_partition, is_temporal_or_ttl_atom,
};
use crate::types::{Atom, AtomKind, AtomValue, Cardinality};

#[path = "evolution_shadow.rs"]
mod evolution_shadow;

pub use crate::evolution_verifier::{
    ArithmeticHeaderSnapshot, ClaimAssertion, EVOLUTION_LEDGER_SPACE_PREFIX, EvolutionReceipt,
    FORBIDDEN_NEURAL_CRATES, VerificationReport, VerifierIssue, VerifierIssueKind,
    audit_anti_cheat_source, audit_zero_embedding_manifest, is_isolated_evolution_space,
    replay_evolution_ledger, serialize_evolution_ledger, verify_claims_against_evidence,
};
pub use evolution_shadow::{
    BootstrapEvidenceKind, ShadowAliasCandidate, ShadowBootstrapConfig, ShadowStatus,
    compute_pmi_milli, discover_shadow_candidates,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SymbolicPartition {
    FactSingle,
    EpisodeSet,
    UserProfile,
    RuleSchema,
}

#[inline]
fn atom_cardinality(atom: &Atom) -> Cardinality {
    match &atom.kind {
        AtomKind::State { cardinality, .. } => *cardinality,
        AtomKind::Guard { .. } | AtomKind::Operator { .. } => Cardinality::Single,
    }
}

#[inline]
pub(super) fn atom_subject_and_slot(atom: &Atom) -> (&str, &str) {
    match &atom.kind {
        AtomKind::State { subject, slot, .. } => (subject.as_str(), slot.as_str()),
        AtomKind::Guard { target, .. } => (target.as_str(), "guard"),
        AtomKind::Operator { domain, .. } => (domain.as_str(), "operator"),
    }
}

#[inline]
pub(super) fn atom_literal_text(atom: &Atom) -> Option<&str> {
    match &atom.kind {
        AtomKind::State {
            value: AtomValue::Literal(text),
            ..
        } => Some(text.as_str()),
        AtomKind::Guard { rule, .. } => Some(rule.as_str()),
        AtomKind::Operator { postcondition, .. } => Some(postcondition.as_str()),
        AtomKind::State { .. } => None,
    }
}

#[must_use]
pub fn classify_symbolic_partition(atom: &Atom) -> SymbolicPartition {
    match classify_pinned_partition(atom) {
        PinnedPartition::PinnedRuleSchema => SymbolicPartition::RuleSchema,
        PinnedPartition::UserProfilePreference => SymbolicPartition::UserProfile,
        PinnedPartition::General => {
            if atom_cardinality(atom) == Cardinality::Set
                || atom_session_anchor(atom).is_some()
                || is_temporal_or_ttl_atom(atom)
            {
                SymbolicPartition::EpisodeSet
            } else {
                SymbolicPartition::FactSingle
            }
        }
    }
}

#[must_use]
pub const fn recommended_cardinality(partition: SymbolicPartition) -> Cardinality {
    match partition {
        SymbolicPartition::EpisodeSet => Cardinality::Set,
        SymbolicPartition::FactSingle
        | SymbolicPartition::UserProfile
        | SymbolicPartition::RuleSchema => Cardinality::Single,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymbolicWriteAudit {
    pub partition: SymbolicPartition,
    pub recommended_cardinality: Cardinality,
    pub cardinality_aligned: bool,
}

#[must_use]
pub fn audit_symbolic_write(atom: &Atom) -> SymbolicWriteAudit {
    let partition = classify_symbolic_partition(atom);
    let recommended = recommended_cardinality(partition);
    SymbolicWriteAudit {
        partition,
        recommended_cardinality: recommended,
        cardinality_aligned: atom_cardinality(atom) == recommended,
    }
}

#[cfg(test)]
#[path = "evolution_test.rs"]
mod tests;
