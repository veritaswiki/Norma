use std::collections::BTreeMap;

use norma_core::{
    Anchor, Atom, AtomKind, AttributionVerdict, BlobKind, BlobMeta, EpistemicTier, EventRecord,
    LearningEdge, OutcomeVerdict, RedactHit, ScopeKey, WitnessKind,
};

pub const MAX_DEREF_BYTES: usize = 16 * 1024;
pub const MAX_DEREF_ITEMS: usize = 20;
pub const MAX_STATUS_LIST_LIMIT: usize = 50;
pub const MAX_EVENTS_AFTER_LIMIT: usize = 5_000;

fn default_harness() -> String {
    "cli".into()
}
fn default_agent() -> String {
    "agent".into()
}
fn default_session() -> String {
    "default".into()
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
    pub anchors: Vec<Anchor>,
    pub deref_blobs: Vec<String>,
    pub update_atom_id: Option<String>,
    pub expected_rev: Option<u64>,
    pub supersedes_id: Option<String>,
    pub override_supersession: bool,
    pub attribution_verdict: Option<AttributionVerdict>,
    pub learning_edge: Option<LearningEdge>,
    pub custom_atom_id: Option<String>,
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
            anchors: Vec::new(),
            deref_blobs: Vec::new(),
            update_atom_id: None,
            expected_rev: None,
            supersedes_id: None,
            override_supersession: false,
            attribution_verdict: None,
            learning_edge: None,
            custom_atom_id: None,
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

#[derive(Clone, Debug)]
pub struct PutBlobRequest {
    pub space_id: String,
    pub kind: BlobKind,
    pub hint: String,
    pub data: Vec<u8>,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobSlice {
    pub meta: BlobMeta,
    pub byte_offset: usize,
    pub byte_len: usize,
    pub total_bytes: u64,
    pub truncated: bool,
    pub data: Vec<u8>,
    pub text_utf8: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionAction {
    Promote { target_tier: EpistemicTier },
    Corroborate { source_event_seqs: Vec<u64> },
    Drift,
    Reverify { refreshed_anchors: Vec<Anchor> },
    Quarantine,
    Supersede { new_atom_id: String },
    Retract,
    GcCompact { retention_seq_delta: u64 },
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
    pub atom: Option<Atom>,
    pub compressed_chains: usize,
    pub tombstoned_atoms: usize,
    pub swept_blobs: usize,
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

#[derive(Clone, Debug, Default)]
pub struct DerefRequest {
    pub space_id: Option<String>,
    pub atom_ids: Vec<String>,
    pub blob_ids: Vec<String>,
    pub byte_offset: usize,
    pub byte_limit: usize,
    pub include_quarantined: bool,
    pub include_superseded: bool,
    pub include_provenance: bool,
    pub neighbor_turn_radius: u8,
    pub section_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerefResponse {
    pub atoms: Vec<Atom>,
    pub blobs: Vec<BlobSlice>,
    pub provenance: Vec<EventRecord>,
    pub excluded_ids: Vec<String>,
    pub not_found_ids: Vec<String>,
    pub total_bytes: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StatusRequest {
    pub space_id: Option<String>,
    pub list_quarantined: bool,
    pub list_contested: bool,
    pub list_drifted: bool,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusResponse {
    pub space_id: Option<String>,
    pub head_seq: u64,
    pub prefix_epoch: u32,
    pub prefix_hash: String,
    pub total_atoms: u64,
    pub total_events: u64,
    pub total_blobs: u64,
    pub counts_by_status: BTreeMap<String, u64>,
    pub counts_by_tier: BTreeMap<String, u64>,
    pub quarantined_atoms: Vec<Atom>,
    pub contested_atoms: Vec<Atom>,
    pub drifted_atoms: Vec<Atom>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpacePrefixInfo {
    pub space_id: String,
    pub head_seq: u64,
    pub prefix_epoch: u32,
    pub prefix_hash: String,
}

#[derive(Clone, Debug)]
pub struct SpaceSummaryRow {
    pub space_id: String,
    pub head_seq: u64,
    pub prefix_epoch: u32,
    pub prefix_hash: String,
    pub active_atoms: u64,
    pub total_atoms: u64,
}
