use std::collections::{BTreeMap, BTreeSet};

use norma_core::{EventType, LifecycleState, collect_atom_blob_refs};

use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::lifecycle_to_u8;
use crate::ledger::{EventLedger, EventRecord, LedgerOp, LedgerPayload, NewEventInput};

type FoldedAtomMap = BTreeMap<(String, String), (String, u64, LifecycleState, Vec<String>)>;
type FoldedEdgeSet = BTreeSet<(String, String, String)>;

#[inline]
fn merkle_parent_hash(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[0x01u8]);
    hasher.update(left);
    hasher.update(right);
    *hasher.finalize().as_bytes()
}

#[derive(Clone, Debug)]
pub struct StreamingMerkleHasher {
    peaks: [Option<[u8; 32]>; 64],
    count: u64,
}

impl Default for StreamingMerkleHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingMerkleHasher {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            peaks: [None; 64],
            count: 0,
        }
    }

    pub fn push(&mut self, leaf: [u8; 32]) {
        let mut node = leaf;
        let mut level = 0usize;
        while let Some(slot) = self.peaks.get_mut(level) {
            match slot.take() {
                Some(left) => {
                    node = merkle_parent_hash(&left, &node);
                    level = level.saturating_add(1);
                }
                None => {
                    *slot = Some(node);
                    self.count = self.count.saturating_add(1);
                    return;
                }
            }
        }
    }

    #[must_use]
    pub fn finalize(&self) -> [u8; 32] {
        if self.count == 0 {
            return [0u8; 32];
        }
        let lowest = self.count.trailing_zeros() as usize;
        let highest = u64::BITS
            .saturating_sub(1)
            .saturating_sub(self.count.leading_zeros()) as usize;
        let Some(mut acc) = self.peaks.get(lowest).and_then(|slot| *slot) else {
            return [0u8; 32];
        };
        if lowest == highest {
            return acc;
        }
        acc = merkle_parent_hash(&acc, &acc);
        let mut level = lowest.saturating_add(1);
        while level <= highest {
            acc = match self.peaks.get(level).and_then(|slot| *slot) {
                Some(left) => merkle_parent_hash(&left, &acc),
                None => merkle_parent_hash(&acc, &acc),
            };
            level = level.saturating_add(1);
        }
        acc
    }
}

fn update_lp(h: &mut blake3::Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn fold_canonical_state(records: &[EventRecord]) -> (FoldedAtomMap, FoldedEdgeSet) {
    let mut atoms: FoldedAtomMap = BTreeMap::new();
    let mut edges: FoldedEdgeSet = BTreeSet::new();
    for rec in records {
        for op in &rec.payload.ops {
            match op {
                LedgerOp::UpsertAtomRef {
                    atom_id,
                    space_id,
                    body_hash,
                    revision,
                    status,
                    blob_ids,
                } => {
                    let mut sorted_blobs = blob_ids.clone();
                    sorted_blobs.sort();
                    atoms.insert(
                        (space_id.clone(), atom_id.clone()),
                        (body_hash.clone(), *revision, *status, sorted_blobs),
                    );
                }
                LedgerOp::UpsertAtom { atom } => {
                    let mut sorted_blobs = collect_atom_blob_refs(atom);
                    sorted_blobs.sort();
                    atoms.insert(
                        (atom.space_id.clone(), atom.atom_id.clone()),
                        (
                            atom.body_hash.clone(),
                            atom.revision,
                            atom.status,
                            sorted_blobs,
                        ),
                    );
                }
                LedgerOp::AddSupersessionEdge {
                    old_atom_id,
                    new_atom_id,
                    relation,
                } => {
                    edges.insert((old_atom_id.clone(), new_atom_id.clone(), relation.clone()));
                }
                LedgerOp::PathCompressSupersession { .. } | LedgerOp::SpaceCheckpoint { .. } => {}
            }
        }
    }
    (atoms, edges)
}

pub(crate) fn compute_chain_merkle_root(records: &[EventRecord]) -> [u8; 32] {
    let mut merkle = StreamingMerkleHasher::new();
    for rec in records {
        merkle.push(rec.event_hash);
    }
    merkle.finalize()
}

pub(crate) fn compute_phi_merkle_root(records: &[EventRecord]) -> [u8; 32] {
    let (atoms, edges) = fold_canonical_state(records);
    let mut merkle = StreamingMerkleHasher::new();
    for ((space_id, atom_id), (body_hash, revision, status, blob_ids)) in atoms {
        let mut h = blake3::Hasher::new();
        h.update(b"norma:phi:atom:v1\0");
        update_lp(&mut h, space_id.as_bytes());
        update_lp(&mut h, atom_id.as_bytes());
        update_lp(&mut h, body_hash.as_bytes());
        h.update(&revision.to_le_bytes());
        h.update(&[lifecycle_to_u8(status)]);
        h.update(&(blob_ids.len() as u64).to_le_bytes());
        for bid in blob_ids {
            update_lp(&mut h, bid.as_bytes());
        }
        merkle.push(*h.finalize().as_bytes());
    }
    for (old_id, new_id, rel) in edges {
        let mut h = blake3::Hasher::new();
        h.update(b"norma:phi:edge:v1\0");
        update_lp(&mut h, old_id.as_bytes());
        update_lp(&mut h, new_id.as_bytes());
        update_lp(&mut h, rel.as_bytes());
        merkle.push(*h.finalize().as_bytes());
    }
    merkle.finalize()
}

pub(crate) fn compact_ledger(ledger: &EventLedger) -> EngineResult<EventLedger> {
    let report = ledger.verify_chain();
    if !report.valid {
        return Err(EngineError::Codec(
            report.reason.unwrap_or_else(|| "invalid chain".into()),
        ));
    }
    let mut latest_atoms: BTreeMap<(String, String), (LedgerOp, &EventRecord)> = BTreeMap::new();
    let mut edges: BTreeMap<(String, String, String), &EventRecord> = BTreeMap::new();
    for rec in ledger.records() {
        for op in &rec.payload.ops {
            match op {
                LedgerOp::UpsertAtomRef {
                    atom_id,
                    space_id,
                    body_hash,
                    revision,
                    status,
                    blob_ids,
                } => {
                    let mut sorted_blobs = blob_ids.clone();
                    sorted_blobs.sort();
                    latest_atoms.insert(
                        (space_id.clone(), atom_id.clone()),
                        (
                            LedgerOp::UpsertAtomRef {
                                atom_id: atom_id.clone(),
                                space_id: space_id.clone(),
                                body_hash: body_hash.clone(),
                                revision: *revision,
                                status: *status,
                                blob_ids: sorted_blobs,
                            },
                            rec,
                        ),
                    );
                }
                LedgerOp::UpsertAtom { atom } => {
                    latest_atoms.insert(
                        (atom.space_id.clone(), atom.atom_id.clone()),
                        (LedgerOp::atom_ref_from_atom(atom), rec),
                    );
                }
                LedgerOp::AddSupersessionEdge {
                    old_atom_id,
                    new_atom_id,
                    relation,
                } => {
                    edges.insert(
                        (old_atom_id.clone(), new_atom_id.clone(), relation.clone()),
                        rec,
                    );
                }
                LedgerOp::PathCompressSupersession { .. } | LedgerOp::SpaceCheckpoint { .. } => {}
            }
        }
    }
    let mut out = EventLedger::new();
    for ((space_id, atom_id), (op, src)) in latest_atoms {
        let revision = match &op {
            LedgerOp::UpsertAtomRef { revision, .. } => *revision,
            _ => src.resulting_rev,
        };
        out.append(NewEventInput {
            space_id: &space_id,
            atom_id: &atom_id,
            event_kind: src.event_kind,
            actor_harness: &src.actor_harness,
            actor_agent: &src.actor_agent,
            session_id: &src.session_id,
            read_cut_seq: src.read_cut_seq,
            expected_rev: None,
            resulting_rev: revision,
            witness_kind: src.witness_kind,
            evidence_ref: &src.evidence_ref,
            causal_parents: &[],
            payload: LedgerPayload {
                ops: vec![op],
                frame_id: None,
                note: Some("compacted".into()),
            },
            created_at_ms: src.created_at_ms,
        })?;
    }
    for ((old_atom_id, new_atom_id, relation), src) in edges {
        out.append(NewEventInput {
            space_id: &src.space_id,
            atom_id: &new_atom_id,
            event_kind: EventType::Supersede,
            actor_harness: &src.actor_harness,
            actor_agent: &src.actor_agent,
            session_id: &src.session_id,
            read_cut_seq: src.read_cut_seq,
            expected_rev: None,
            resulting_rev: src.resulting_rev,
            witness_kind: src.witness_kind,
            evidence_ref: &src.evidence_ref,
            causal_parents: &[],
            payload: LedgerPayload {
                ops: vec![LedgerOp::AddSupersessionEdge {
                    old_atom_id,
                    new_atom_id: new_atom_id.clone(),
                    relation,
                }],
                frame_id: None,
                note: Some("compacted_edge".into()),
            },
            created_at_ms: src.created_at_ms,
        })?;
    }
    Ok(out)
}
