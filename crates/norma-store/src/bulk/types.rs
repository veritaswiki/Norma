use norma_core::{Anchor, AtomKind, BlobKind, CoreError, GuardPolarity, ScopeKey, WitnessKind};

pub const DEFAULT_BULK_CHUNK_SIZE: usize = 4_096;

fn default_harness() -> String {
    "bulk_importer".into()
}
fn default_agent() -> String {
    "importer".into()
}
fn default_session() -> String {
    "bulk_import".into()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BulkAtomStatus {
    #[default]
    DefaultFromWitness,
    Quarantine,
    Superseded {
        superseded_by: Option<String>,
    },
    Tombstone,
}

#[derive(Clone, Debug)]
pub struct BulkBlobInput {
    pub space_id: String,
    pub kind: BlobKind,
    pub hint: String,
    pub data: Vec<u8>,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
    pub pre_redact_hits: u64,
}

impl BulkBlobInput {
    #[must_use]
    pub fn text(
        space_id: impl Into<String>,
        kind: BlobKind,
        hint: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            space_id: space_id.into(),
            kind,
            hint: hint.into(),
            data: text.into().into_bytes(),
            actor_harness: default_harness(),
            actor_agent: default_agent(),
            session_id: default_session(),
            now_ms: None,
            pre_redact_hits: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BulkAtomInput {
    pub space_id: String,
    pub scope: ScopeKey,
    pub kind: AtomKind,
    pub witness_kind: WitnessKind,
    pub evidence_ref: String,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub anchors: Vec<Anchor>,
    pub deref_blobs: Vec<String>,
    pub custom_atom_id: Option<String>,
    pub target_status: BulkAtomStatus,
    pub read_cut_seq: Option<u64>,
    pub note: Option<String>,
    pub now_ms: Option<i64>,
}

impl BulkAtomInput {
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
            anchors: Vec::new(),
            deref_blobs: Vec::new(),
            custom_atom_id: None,
            target_status: BulkAtomStatus::DefaultFromWitness,
            read_cut_seq: None,
            note: None,
            now_ms: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum BulkIngestItem {
    Blob(BulkBlobInput),
    Atom(Box<BulkAtomInput>),
    DocumentWithAtoms {
        blob: BulkBlobInput,
        atoms: Vec<BulkAtomInput>,
    },
    SupersessionEdge {
        space_id: String,
        old_atom_id: String,
        new_atom_id: String,
        relation: String,
        actor_harness: String,
        actor_agent: String,
        session_id: String,
        now_ms: Option<i64>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkIngestReport {
    pub atoms_inserted: u64,
    pub atoms_superseded: u64,
    pub atoms_deduped: u64,
    pub atoms_skipped_tombstone: u64,
    pub blobs_inserted: u64,
    pub blobs_deduped: u64,
    pub blob_bytes_ingested: u64,
    pub edges_inserted: u64,
    pub events_appended: u64,
    pub redact_hits_total: u64,
    pub elapsed_ms: u64,
    pub head_seq: u64,
}

impl BulkIngestReport {
    #[must_use]
    pub fn atoms_per_sec(&self) -> f64 {
        let total = self.atoms_inserted.saturating_add(self.atoms_deduped);
        if total == 0 {
            0.0
        } else {
            (total as f64) / ((self.elapsed_ms.max(1) as f64) / 1_000.0)
        }
    }

    pub fn merge(&mut self, o: &Self) {
        self.atoms_inserted += o.atoms_inserted;
        self.atoms_superseded += o.atoms_superseded;
        self.atoms_deduped += o.atoms_deduped;
        self.atoms_skipped_tombstone += o.atoms_skipped_tombstone;
        self.blobs_inserted += o.blobs_inserted;
        self.blobs_deduped += o.blobs_deduped;
        self.blob_bytes_ingested += o.blob_bytes_ingested;
        self.edges_inserted += o.edges_inserted;
        self.events_appended += o.events_appended;
        self.redact_hits_total += o.redact_hits_total;
        self.elapsed_ms += o.elapsed_ms;
        self.head_seq = self.head_seq.max(o.head_seq);
    }
}

pub fn validate_atom_kind_strict(kind: &AtomKind) -> Result<(), CoreError> {
    kind.validate()?;
    if let AtomKind::Guard {
        polarity: GuardPolarity::Forbid,
        redirect,
        ..
    } = kind
        && redirect.as_deref().is_none_or(|r| r.trim().is_empty())
    {
        return Err(CoreError::InvalidInput(
            "!FORBID guard must include a non-empty positive redirect (=> USE <redirect>)".into(),
        ));
    }
    Ok(())
}
