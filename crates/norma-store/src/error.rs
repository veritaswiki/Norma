use std::fmt;
use std::path::PathBuf;

use norma_core::{CoreError, EmbedderError, EpistemicTier, JsonError, LifecycleState, RedactError};
use norma_engine::EngineError;
use norma_engine::epistemic::EpistemicError;

#[derive(Debug)]
pub enum StoreError {
    Core(CoreError),
    Redact(RedactError),
    Engine(EngineError),
    Io(std::io::Error),
    Json(JsonError),
    Embedder(EmbedderError),
    PermissionDenied {
        path: PathBuf,
        reason: String,
    },
    NotFound {
        entity: &'static str,
        id: String,
    },
    InvalidInput(String),
    CasConflict {
        atom_id: String,
        expected_rev: u64,
        actual_rev: u64,
        actual_status: LifecycleState,
        superseded_by: Option<String>,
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
    SelfPromotionBlocked {
        reason: String,
    },
    AttributionBlocked {
        reason: String,
    },
    InvalidTransition {
        from: LifecycleState,
        to: LifecycleState,
        reason: String,
    },
    CorruptLedger {
        seq: u64,
        reason: String,
    },
    IntegrityFailed(String),
    PayloadTooLarge {
        bytes: usize,
        max_bytes: usize,
    },
}

impl From<RedactError> for StoreError {
    fn from(err: RedactError) -> Self {
        Self::Redact(err)
    }
}

impl From<EngineError> for StoreError {
    fn from(err: EngineError) -> Self {
        Self::Engine(err)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<JsonError> for StoreError {
    fn from(err: JsonError) -> Self {
        Self::Json(err)
    }
}

impl From<EmbedderError> for StoreError {
    fn from(err: EmbedderError) -> Self {
        Self::Embedder(err)
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(err) => err.fmt(f),
            Self::Redact(err) => err.fmt(f),
            Self::Engine(err) => write!(f, "engine error: {err}"),
            Self::Io(err) => write!(f, "io error: {err}"),
            Self::Json(err) => write!(f, "json serialization error: {err}"),
            Self::Embedder(err) => err.fmt(f),
            Self::PermissionDenied { path, reason } => {
                write!(
                    f,
                    "permission check failed for {}: {reason}",
                    path.display()
                )
            }
            Self::NotFound { entity, id } => write!(f, "{entity} not found: {id}"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::CasConflict {
                atom_id,
                expected_rev,
                actual_rev,
                actual_status,
                superseded_by,
            } => write!(
                f,
                "CAS conflict on atom {atom_id}: expected rev {expected_rev}, actual rev {actual_rev} (status={actual_status}, superseded_by={superseded_by:?})"
            ),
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
            Self::SelfPromotionBlocked { reason } => {
                write!(f, "epistemic self-promotion blocked: {reason}")
            }
            Self::AttributionBlocked { reason } => {
                write!(f, "causal attribution write gate blocked: {reason}")
            }
            Self::InvalidTransition { from, to, reason } => {
                write!(
                    f,
                    "invalid lifecycle transition from {from} to {to}: {reason}"
                )
            }
            Self::CorruptLedger { seq, reason } => {
                write!(f, "corrupt event ledger at seq {seq}: {reason}")
            }
            Self::IntegrityFailed(msg) => {
                write!(f, "database integrity verification failed: {msg}")
            }
            Self::PayloadTooLarge { bytes, max_bytes } => {
                write!(
                    f,
                    "payload size {bytes} bytes exceeds limit {max_bytes} bytes"
                )
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Core(err) => Some(err),
            Self::Redact(err) => Some(err),
            Self::Engine(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::Embedder(err) => Some(err),
            _ => None,
        }
    }
}

impl From<CoreError> for StoreError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::SecretRejected(r) => Self::Redact(r),
            CoreError::SlotOccupied {
                existing_atom_id,
                existing_revision,
                existing_tier,
            } => Self::SlotOccupied {
                existing_atom_id,
                existing_revision,
                existing_tier,
            },
            CoreError::StaleResurrectionBlocked {
                tombstone_id,
                superseded_by,
            } => Self::StaleResurrectionBlocked {
                tombstone_id,
                superseded_by,
            },
            CoreError::SupersessionCycle { from_id, to_id } => {
                Self::SupersessionCycle { from_id, to_id }
            }
            CoreError::SelfPromotionBlocked { reason } => Self::SelfPromotionBlocked { reason },
            CoreError::AttributionBlocked { reason } => Self::AttributionBlocked { reason },
            CoreError::InvalidTransition { from, to, reason } => {
                Self::InvalidTransition { from, to, reason }
            }
            CoreError::InvalidInput(msg) => Self::InvalidInput(msg),
            other => Self::Core(other),
        }
    }
}

impl From<EpistemicError> for StoreError {
    fn from(err: EpistemicError) -> Self {
        match err {
            EpistemicError::Core(c) => Self::from(c),
            EpistemicError::Redact(r) => Self::Redact(r),
            EpistemicError::Engine(e) => Self::Engine(e),
            EpistemicError::NotFound { entity, id } => Self::NotFound { entity, id },
            EpistemicError::CasConflict {
                atom_id,
                expected_rev,
                actual_rev,
                actual_status,
                superseded_by,
            } => Self::CasConflict {
                atom_id,
                expected_rev,
                actual_rev,
                actual_status,
                superseded_by,
            },
            EpistemicError::SlotOccupied {
                existing_atom_id,
                existing_revision,
                existing_tier,
            } => Self::SlotOccupied {
                existing_atom_id,
                existing_revision,
                existing_tier,
            },
            EpistemicError::StaleResurrectionBlocked {
                tombstone_id,
                superseded_by,
            } => Self::StaleResurrectionBlocked {
                tombstone_id,
                superseded_by,
            },
            EpistemicError::SupersessionCycle { from_id, to_id } => {
                Self::SupersessionCycle { from_id, to_id }
            }
            EpistemicError::SelfPromotionBlocked { reason } => {
                Self::SelfPromotionBlocked { reason }
            }
            EpistemicError::CorruptLedger { seq, reason } => Self::CorruptLedger { seq, reason },
            EpistemicError::InvalidInput(msg) => Self::InvalidInput(msg),
            EpistemicError::Io(e) => Self::Io(e),
        }
    }
}
