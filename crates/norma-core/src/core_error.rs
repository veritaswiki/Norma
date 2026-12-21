use crate::redact::RedactError;

use super::{EpistemicTier, LifecycleState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    AtomTooLarge {
        tokens: u32,
        max: u16,
    },
    SecretRejected(RedactError),
    InvalidTransition {
        from: LifecycleState,
        to: LifecycleState,
        reason: String,
    },
    SelfPromotionBlocked {
        reason: String,
    },
    AttributionBlocked {
        reason: String,
    },
    SlotOccupied {
        existing_atom_id: String,
        existing_revision: u64,
        existing_tier: EpistemicTier,
    },
    StaleResurrectionBlocked {
        tombstone_id: String,
        superseded_by: Option<String>,
    },
    SupersessionCycle {
        from_id: String,
        to_id: String,
    },
    BudgetTooSmall {
        budget: u32,
        min: u32,
    },
    BudgetTooLarge {
        budget: u32,
        max: u32,
    },
    InvalidInput(String),
}

impl From<RedactError> for CoreError {
    fn from(err: RedactError) -> Self {
        Self::SecretRejected(err)
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AtomTooLarge { tokens, max } => {
                write!(f, "atom exceeds token ceiling: {tokens} > {max}")
            }
            Self::SecretRejected(err) => err.fmt(f),
            Self::InvalidTransition { from, to, reason } => {
                write!(
                    f,
                    "invalid lifecycle transition from {from} to {to}: {reason}"
                )
            }
            Self::SelfPromotionBlocked { reason } => {
                write!(f, "epistemic self-promotion blocked: {reason}")
            }
            Self::AttributionBlocked { reason } => {
                write!(f, "causal attribution write gate blocked: {reason}")
            }
            Self::SlotOccupied {
                existing_atom_id,
                existing_revision,
                existing_tier,
            } => write!(
                f,
                "slot occupied by atom {existing_atom_id} at rev {existing_revision} (tier {existing_tier})"
            ),
            Self::StaleResurrectionBlocked {
                tombstone_id,
                superseded_by,
            } => write!(
                f,
                "stale resurrection blocked for tombstoned atom {tombstone_id} (superseded_by: {superseded_by:?})"
            ),
            Self::SupersessionCycle { from_id, to_id } => {
                write!(
                    f,
                    "supersession cycle detected between {from_id} and {to_id}"
                )
            }
            Self::BudgetTooSmall { budget, min } => {
                write!(f, "token budget {budget} is below minimum {min}")
            }
            Self::BudgetTooLarge { budget, max } => {
                write!(f, "token budget {budget} exceeds maximum {max}")
            }
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SecretRejected(err) => Some(err),
            _ => None,
        }
    }
}
