use crate::redact::RedactError;

use super::{EpistemicTier, LifecycleState};

#[derive(Clone, PartialEq, Eq)]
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

// Keep diagnostic categories and numeric bounds without forwarding arbitrary
// reasons, rule fields, or atom identifiers to debug logs.
impl std::fmt::Debug for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::AtomTooLarge { tokens, max } => {
                return f
                    .debug_struct("AtomTooLarge")
                    .field("tokens", tokens)
                    .field("max", max)
                    .finish();
            }
            Self::BudgetTooSmall { budget, min } => {
                return f
                    .debug_struct("BudgetTooSmall")
                    .field("budget", budget)
                    .field("min", min)
                    .finish();
            }
            Self::BudgetTooLarge { budget, max } => {
                return f
                    .debug_struct("BudgetTooLarge")
                    .field("budget", budget)
                    .field("max", max)
                    .finish();
            }
            Self::SecretRejected(_) => "SecretRejected",
            Self::InvalidTransition { .. } => "InvalidTransition",
            Self::SelfPromotionBlocked { .. } => "SelfPromotionBlocked",
            Self::AttributionBlocked { .. } => "AttributionBlocked",
            Self::SlotOccupied { .. } => "SlotOccupied",
            Self::StaleResurrectionBlocked { .. } => "StaleResurrectionBlocked",
            Self::SupersessionCycle { .. } => "SupersessionCycle",
            Self::InvalidInput(_) => "InvalidInput",
        };
        f.debug_struct(name).finish_non_exhaustive()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_summary_keeps_error_categories_and_omits_input() {
        let err = CoreError::InvalidInput("private-input".into());
        assert!(format!("{err:?}").contains("InvalidInput"));
        assert!(!format!("{err:#?}").contains("private-input"));
        assert_eq!(err.to_string(), "invalid input: private-input");
        let err = CoreError::SecretRejected(RedactError::SecretRejected {
            rule_id: "private-rule".into(),
            field: "private-field".into(),
        });
        assert!(!format!("{err:?}").contains("private-"));
        assert!(std::error::Error::source(&err).is_some());
    }
}
