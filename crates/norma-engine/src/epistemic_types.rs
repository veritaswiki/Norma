use std::fmt;

use norma_core::{
    Anchor, Atom, AtomKind, AttributionVerdict, CoreError, EpistemicTier, LearningEdge,
    LifecycleState, OutcomeVerdict, RedactError, RedactHit, ScopeKey, WitnessKind,
};

use crate::error::EngineError;
use crate::frame_store::FrameRecord;
use crate::ledger::EventRecord;

fn default_harness() -> String {
    "engine".into()
}

fn default_agent() -> String {
    "agent".into()
}

fn default_session() -> String {
    "default".into()
}

#[derive(Debug)]
pub enum EpistemicError {
    Core(CoreError),
    Redact(RedactError),
    Engine(EngineError),
    NotFound {
        entity: &'static str,
        id: String,
    },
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
    CorruptLedger {
        seq: u64,
        reason: String,
    },
    InvalidInput(String),
    Io(std::io::Error),
}

impl From<RedactError> for EpistemicError {
    fn from(err: RedactError) -> Self {
        Self::Redact(err)
    }
}

impl From<EngineError> for EpistemicError {
    fn from(err: EngineError) -> Self {
        Self::Engine(err)
    }
}

impl From<std::io::Error> for EpistemicError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl fmt::Display for EpistemicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(err) => err.fmt(f),
            Self::Redact(err) => err.fmt(f),
            Self::Engine(err) => err.fmt(f),
            Self::NotFound { entity, id } => write!(f, "not found: {entity} '{id}'"),
            Self::CasConflict {
                atom_id,
                expected_rev,
                actual_rev,
                actual_status,
                ..
            } => write!(
                f,
                "cas conflict on atom {atom_id}: expected rev {expected_rev}, actual rev {actual_rev} (status={actual_status})"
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
            Self::CorruptLedger { seq, reason } => {
                write!(f, "corrupt ledger at seq {seq}: {reason}")
            }
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::Io(err) => write!(f, "io error: {err}"),
        }
    }
}

impl std::error::Error for EpistemicError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Core(err) => Some(err),
            Self::Redact(err) => Some(err),
            Self::Engine(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<CoreError> for EpistemicError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::SelfPromotionBlocked { reason } => Self::SelfPromotionBlocked { reason },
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
            CoreError::InvalidInput(msg) => Self::InvalidInput(msg),
            other => Self::Core(other),
        }
    }
}

pub type EpistemicResult<T> = Result<T, EpistemicError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceMeta {
    pub space_id: String,
    pub head_seq: u64,
    pub prefix_epoch: u32,
    pub prefix_hash: String,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SupersessionEdge {
    pub old_atom_id: String,
    pub new_atom_id: String,
    pub relation: String,
    pub event_seq: u64,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TombstoneEntry {
    pub space_id: String,
    pub scope_canonical: String,
    pub slot_key: Option<String>,
    pub body_hash: String,
    pub tombstone_id: String,
    pub superseded_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceSnapshot {
    pub space: SpaceMeta,
    pub atoms: Vec<Atom>,
    pub supersession_edges: Vec<SupersessionEdge>,
    pub tombstones: Vec<TombstoneEntry>,
    pub idempotency_keys: Vec<(String, Vec<u8>)>,
    pub frames: Vec<FrameRecord>,
    pub events: Vec<EventRecord>,
}

#[derive(Clone, Debug)]
pub struct AssertRequest {
    pub space_id: String,
    pub scope: ScopeKey,
    pub kind: AtomKind,
    pub witness_kind: WitnessKind,
    pub evidence_ref: String,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub read_cut_seq: u64,
    pub frame_id: Option<String>,
    pub causal_parents: Vec<u64>,
    pub corroboration_sources: Vec<u64>,
    pub anchors: Vec<Anchor>,
    pub deref_blobs: Vec<String>,
    pub update_atom_id: Option<String>,
    pub expected_rev: Option<u64>,
    pub supersedes_id: Option<String>,
    pub override_supersession: bool,
    pub attribution_verdict: Option<AttributionVerdict>,
    pub learning_edge: Option<LearningEdge>,
    pub custom_atom_id: Option<String>,
    pub idempotency_key: Option<String>,
    pub now_ms: Option<i64>,
}

impl AssertRequest {
    #[must_use]
    pub fn new(
        space_id: impl Into<String>,
        scope: ScopeKey,
        kind: AtomKind,
        witness_kind: WitnessKind,
    ) -> Self {
        Self {
            space_id: space_id.into(),
            scope,
            kind,
            witness_kind,
            evidence_ref: String::new(),
            actor_harness: default_harness(),
            actor_agent: default_agent(),
            session_id: default_session(),
            read_cut_seq: 0,
            frame_id: None,
            causal_parents: Vec::new(),
            corroboration_sources: Vec::new(),
            anchors: Vec::new(),
            deref_blobs: Vec::new(),
            update_atom_id: None,
            expected_rev: None,
            supersedes_id: None,
            override_supersession: false,
            attribution_verdict: None,
            learning_edge: None,
            custom_atom_id: None,
            idempotency_key: None,
            now_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssertResponse {
    pub event_seq: u64,
    pub atom: Atom,
    pub cas_etag: String,
    pub merged_existing: bool,
    pub superseded_ids: Vec<String>,
    pub contested_conflict_group: Option<String>,
    pub redact_hits: Vec<RedactHit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionAction {
    Promote { target_tier: EpistemicTier },
    Corroborate { source_event_seqs: Vec<u64> },
    Drift,
    Reverify { refreshed_anchors: Vec<Anchor> },
    Quarantine,
    Supersede { new_atom_id: String },
    Tombstone,
}

#[derive(Clone, Debug)]
pub struct TransitionRequest {
    pub space_id: String,
    pub atom_id: String,
    pub expected_rev: Option<u64>,
    pub action: TransitionAction,
    pub witness_kind: WitnessKind,
    pub evidence_ref: String,
    pub reason: Option<String>,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub read_cut_seq: u64,
    pub causal_parents: Vec<u64>,
    pub now_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionResponse {
    pub event_seq: u64,
    pub atom: Atom,
    pub tombstoned_atoms: usize,
}

#[derive(Clone, Debug)]
pub struct FeedbackRequest {
    pub frame_id: String,
    pub cited_atoms: Vec<String>,
    pub verdict: OutcomeVerdict,
    pub evidence_ref: String,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackResponse {
    pub event_seq: u64,
    pub frame_id: String,
    pub cited_updated: Vec<String>,
    pub rent_charged: Vec<String>,
    pub auto_quarantined: Vec<String>,
}
