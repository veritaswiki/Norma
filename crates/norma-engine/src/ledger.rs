use norma_core::compact_codec::{compress_frame, decompress_frame};
use norma_core::{Atom, EventType, LifecycleState, WitnessKind, collect_atom_blob_refs};

#[path = "ledger_atom_codec.rs"]
pub(crate) mod atom_codec;
#[path = "ledger_codec.rs"]
pub(crate) mod codec;
#[path = "ledger_merkle.rs"]
pub(crate) mod merkle;
#[path = "ledger_record_codec.rs"]
pub(crate) mod record_codec;

use crate::error::{EngineError, EngineResult};
use codec::{BinaryReader, BinaryWriter, hex_encode};
pub use merkle::StreamingMerkleHasher;
pub use record_codec::{compute_record_hash, compute_record_hash_v1, verify_record_hash};
use record_codec::{read_event_record, write_event_record};

const LEDGER_MAGIC: [u8; 4] = *b"NML1";
const LEDGER_VERSION: u16 = 1;
const MAX_EVENTS_AFTER_LIMIT: usize = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerOp {
    UpsertAtomRef {
        atom_id: String,
        space_id: String,
        body_hash: String,
        revision: u64,
        status: LifecycleState,
        blob_ids: Vec<String>,
    },
    UpsertAtom {
        atom: Box<Atom>,
    },
    AddSupersessionEdge {
        old_atom_id: String,
        new_atom_id: String,
        relation: String,
    },
    PathCompressSupersession {
        atom_id: String,
        terminal_id: String,
        updated_at_ms: i64,
    },
    SpaceCheckpoint {
        space_id: String,
        atom_count: u64,
        active_atom_count: u64,
        dag_edge_count: u64,
        space_projection_hash: [u8; 32],
        pre_merkle_root: [u8; 32],
        folded_events: u64,
    },
}

impl LedgerOp {
    #[must_use]
    pub fn atom_ref_from_atom(atom: &Atom) -> Self {
        let mut blob_ids = collect_atom_blob_refs(atom);
        blob_ids.sort();
        Self::UpsertAtomRef {
            atom_id: atom.atom_id.clone(),
            space_id: atom.space_id.clone(),
            body_hash: atom.body_hash.clone(),
            revision: atom.revision,
            status: atom.status,
            blob_ids,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LedgerPayload {
    pub ops: Vec<LedgerOp>,
    pub frame_id: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRecord {
    pub event_seq: u64,
    pub event_id: String,
    pub space_id: String,
    pub atom_id: String,
    pub event_kind: EventType,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub read_cut_seq: u64,
    pub expected_rev: Option<u64>,
    pub resulting_rev: u64,
    pub witness_kind: WitnessKind,
    pub evidence_ref: String,
    pub causal_parents: Vec<u64>,
    pub payload: LedgerPayload,
    pub prev_hash: [u8; 32],
    pub event_hash: [u8; 32],
    pub created_at_ms: i64,
}

pub struct NewEventInput<'a> {
    pub space_id: &'a str,
    pub atom_id: &'a str,
    pub event_kind: EventType,
    pub actor_harness: &'a str,
    pub actor_agent: &'a str,
    pub session_id: &'a str,
    pub read_cut_seq: u64,
    pub expected_rev: Option<u64>,
    pub resulting_rev: u64,
    pub witness_kind: WitnessKind,
    pub evidence_ref: &'a str,
    pub causal_parents: &'a [u64],
    pub payload: LedgerPayload,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainVerifyReport {
    pub valid: bool,
    pub event_count: u64,
    pub head_seq: u64,
    pub head_event_hash: [u8; 32],
    pub broken_at_seq: Option<u64>,
    pub reason: Option<String>,
}

fn mint_event_id(seq: u64, space_id: &str, atom_id: &str, created_at_ms: i64) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"norma:nmg1:event_id:v1\0");
    h.update(&seq.to_le_bytes());
    h.update(&created_at_ms.to_le_bytes());
    h.update(space_id.as_bytes());
    h.update(&[0u8]);
    h.update(atom_id.as_bytes());
    let digest = h.finalize();
    let short = digest.as_bytes().get(..12).unwrap_or(digest.as_bytes());
    format!("ev_{seq}_{}", hex_encode(short))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventLedger {
    records: Vec<EventRecord>,
    base_seq: u64,
    base_hash: [u8; 32],
}

impl EventLedger {
    #[must_use]
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
            base_seq: 0,
            base_hash: [0u8; 32],
        }
    }

    #[must_use]
    pub fn with_cursor(base_seq: u64, base_hash: [u8; 32]) -> Self {
        Self {
            records: Vec::new(),
            base_seq,
            base_hash,
        }
    }

    #[must_use]
    pub fn base_seq(&self) -> u64 {
        self.base_seq
    }

    #[must_use]
    pub fn len(&self) -> usize {
        (self.base_seq as usize).saturating_add(self.records.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.base_seq == 0 && self.records.is_empty()
    }

    #[must_use]
    pub fn head_seq(&self) -> u64 {
        self.records.last().map_or(self.base_seq, |r| r.event_seq)
    }

    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.head_seq().saturating_add(1)
    }

    #[must_use]
    pub fn head_hash(&self) -> [u8; 32] {
        self.records.last().map_or(self.base_hash, |r| r.event_hash)
    }

    #[must_use]
    pub fn records(&self) -> &[EventRecord] {
        &self.records
    }

    #[must_use]
    pub fn into_records(self) -> Vec<EventRecord> {
        self.records
    }

    #[must_use]
    pub fn records_since_total_len(&self, prev_total_len: usize) -> &[EventRecord] {
        let skip = prev_total_len.saturating_sub(self.base_seq as usize);
        self.records.get(skip..).unwrap_or_default()
    }

    pub fn prepend_persisted_prefix(
        &mut self,
        mut persisted: Vec<EventRecord>,
    ) -> EngineResult<()> {
        if persisted.len() as u64 != self.base_seq {
            return Err(EngineError::Codec(format!(
                "persisted event prefix length mismatch: expected {}, got {}",
                self.base_seq,
                persisted.len()
            )));
        }
        let persisted_hash = persisted.last().map_or([0u8; 32], |r| r.event_hash);
        if persisted_hash != self.base_hash {
            return Err(EngineError::Codec(
                "persisted event prefix head_hash mismatch".into(),
            ));
        }
        persisted.append(&mut self.records);
        self.records = persisted;
        self.base_seq = 0;
        self.base_hash = [0u8; 32];
        Ok(())
    }

    pub fn records_mut(&mut self) -> &mut [EventRecord] {
        &mut self.records
    }

    #[must_use]
    pub fn get_by_seq(&self, seq: u64) -> Option<&EventRecord> {
        let idx = self
            .records
            .binary_search_by_key(&seq, |r| r.event_seq)
            .ok()?;
        self.records.get(idx)
    }

    pub fn append(&mut self, input: NewEventInput<'_>) -> EngineResult<&EventRecord> {
        let event_seq = self
            .head_seq()
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("event_seq"))?;
        let prev_hash = self.head_hash();
        let event_id = mint_event_id(
            event_seq,
            input.space_id,
            input.atom_id,
            input.created_at_ms,
        );
        let mut rec = EventRecord {
            event_seq,
            event_id,
            space_id: input.space_id.to_owned(),
            atom_id: input.atom_id.to_owned(),
            event_kind: input.event_kind,
            actor_harness: input.actor_harness.to_owned(),
            actor_agent: input.actor_agent.to_owned(),
            session_id: input.session_id.to_owned(),
            read_cut_seq: input.read_cut_seq,
            expected_rev: input.expected_rev,
            resulting_rev: input.resulting_rev,
            witness_kind: input.witness_kind,
            evidence_ref: input.evidence_ref.to_owned(),
            causal_parents: input.causal_parents.to_vec(),
            payload: input.payload,
            prev_hash,
            event_hash: [0u8; 32],
            created_at_ms: input.created_at_ms,
        };
        rec.event_hash = compute_record_hash(&rec)?;
        self.records.push(rec);
        self.records
            .last()
            .ok_or(EngineError::CapacityOverflow("ledger push"))
    }

    pub fn push_verified(&mut self, record: EventRecord) -> EngineResult<()> {
        let expected_seq = self
            .head_seq()
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("event_seq"))?;
        if record.event_seq != expected_seq {
            return Err(EngineError::Codec(format!(
                "event_seq mismatch: expected {expected_seq}, got {}",
                record.event_seq
            )));
        }
        if record.prev_hash != self.head_hash() {
            return Err(EngineError::Codec(format!(
                "prev_hash mismatch at seq {}",
                record.event_seq
            )));
        }
        if !verify_record_hash(&record)? {
            return Err(EngineError::Codec(format!(
                "event_hash mismatch at seq {}",
                record.event_seq
            )));
        }
        self.records.push(record);
        Ok(())
    }

    #[must_use]
    pub fn verify_chain(&self) -> ChainVerifyReport {
        let mut expected_seq = 1u64;
        let mut expected_prev = [0u8; 32];
        let fail = |seq: u64, reason: String| ChainVerifyReport {
            valid: false,
            event_count: self.len() as u64,
            head_seq: self.head_seq(),
            head_event_hash: self.head_hash(),
            broken_at_seq: Some(seq),
            reason: Some(reason),
        };
        if self.base_seq != 0 {
            return fail(
                self.base_seq,
                "cannot verify partial ledger without persisted prefix".into(),
            );
        }
        for rec in &self.records {
            if rec.event_seq != expected_seq {
                return fail(
                    rec.event_seq,
                    format!(
                        "non-contiguous seq: expected {expected_seq}, got {}",
                        rec.event_seq
                    ),
                );
            }
            if rec.prev_hash != expected_prev {
                return fail(rec.event_seq, "prev_hash chain break".into());
            }
            match verify_record_hash(rec) {
                Ok(true) => {}
                Ok(false) => return fail(rec.event_seq, "event_hash digest mismatch".into()),
                Err(err) => return fail(rec.event_seq, err.to_string()),
            }
            expected_prev = rec.event_hash;
            expected_seq = expected_seq.saturating_add(1);
        }
        ChainVerifyReport {
            valid: true,
            event_count: self.records.len() as u64,
            head_seq: self.head_seq(),
            head_event_hash: self.head_hash(),
            broken_at_seq: None,
            reason: None,
        }
    }

    #[must_use]
    pub fn events_after(
        &self,
        space_id: Option<&str>,
        after_seq: u64,
        limit: usize,
    ) -> Vec<&EventRecord> {
        let cap = limit.min(MAX_EVENTS_AFTER_LIMIT);
        if cap == 0 {
            return Vec::new();
        }
        let start = self.records.partition_point(|r| r.event_seq <= after_seq);
        self.records
            .get(start..)
            .unwrap_or_default()
            .iter()
            .filter(|r| space_id.is_none_or(|sp| r.space_id == sp))
            .take(cap)
            .collect()
    }

    #[must_use]
    pub fn chain_merkle_root(&self) -> [u8; 32] {
        merkle::compute_chain_merkle_root(&self.records)
    }

    #[must_use]
    pub fn merkle_root(&self) -> [u8; 32] {
        merkle::compute_phi_merkle_root(&self.records)
    }

    pub fn compact(&self) -> EngineResult<EventLedger> {
        merkle::compact_ledger(self)
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        if self.base_seq != 0 {
            return Err(EngineError::Codec(
                "cannot encode partial ledger without persisted prefix".into(),
            ));
        }
        let mut body = BinaryWriter::with_capacity(self.records.len().saturating_mul(128));
        body.write_len(self.records.len())?;
        for rec in &self.records {
            write_event_record(&mut body, rec)?;
        }
        let compressed = compress_frame(&body.into_bytes());
        let mut out = Vec::with_capacity(6 + compressed.len());
        out.extend_from_slice(&LEDGER_MAGIC);
        out.extend_from_slice(&LEDGER_VERSION.to_le_bytes());
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        let magic: [u8; 4] = bytes
            .get(0..4)
            .ok_or(EngineError::TruncatedInput {
                expected: 6,
                actual: bytes.len(),
            })?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid ledger magic".into()))?;
        if magic != LEDGER_MAGIC {
            return Err(EngineError::InvalidMagic(magic));
        }
        let ver_bytes: [u8; 2] = bytes
            .get(4..6)
            .ok_or(EngineError::TruncatedInput {
                expected: 6,
                actual: bytes.len(),
            })?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid ledger version".into()))?;
        let version = u16::from_le_bytes(ver_bytes);
        if version != LEDGER_VERSION {
            return Err(EngineError::UnsupportedVersion(version));
        }
        let raw = decompress_frame(bytes.get(6..).unwrap_or_default())
            .map_err(|e| EngineError::Codec(e.to_string()))?;
        let mut r = BinaryReader::new(&raw);
        let count = r.read_len(4)?;
        let mut ledger = Self::new();
        for _ in 0..count {
            ledger.push_verified(read_event_record(&mut r)?)?;
        }
        r.finish()?;
        Ok(ledger)
    }
}
