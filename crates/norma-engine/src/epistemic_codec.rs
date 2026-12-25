use std::collections::BTreeSet;

use norma_core::compact_codec::{compress_frame, decompress_frame};
use norma_core::{Atom, RedactHit};

use crate::epistemic::EpistemicState;
use crate::epistemic::types::{
    AssertResponse, EpistemicError, EpistemicResult, SpaceMeta, SpaceSnapshot, SupersessionEdge,
    TombstoneEntry,
};
use crate::error::EngineError;
use crate::frame_store::{FrameRecord, read_frame_record, write_frame_record};
use crate::ledger::atom_codec::{read_atom, write_atom};
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::ledger::record_codec::{read_event_record, write_event_record};

const SNAPSHOT_MAGIC: [u8; 4] = *b"NMS1";
const SNAPSHOT_VERSION: u16 = 1;

impl EpistemicState {
    pub fn encode_space(&self, space_id: &str) -> EpistemicResult<Vec<u8>> {
        let space = self
            .spaces
            .get(space_id)
            .cloned()
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: space_id.to_owned(),
            })?;
        let atoms: Vec<Atom> = self
            .atoms
            .values()
            .filter(|a| a.space_id == space_id)
            .cloned()
            .collect();
        let space_atom_ids: BTreeSet<&str> = atoms.iter().map(|a| a.atom_id.as_str()).collect();
        let supersession_edges: Vec<SupersessionEdge> = self
            .supersession_edges
            .values()
            .filter(|e| {
                space_atom_ids.contains(e.old_atom_id.as_str())
                    || space_atom_ids.contains(e.new_atom_id.as_str())
            })
            .cloned()
            .collect();
        let tombstones: Vec<TombstoneEntry> = self
            .tombstone_body_hashes
            .iter()
            .filter(|((sp, _, _, _), _)| sp == space_id)
            .map(
                |((sp, scope_canonical, slot_key, body_hash), (tombstone_id, superseded_by))| {
                    TombstoneEntry {
                        space_id: sp.clone(),
                        scope_canonical: scope_canonical.clone(),
                        slot_key: slot_key.clone(),
                        body_hash: body_hash.clone(),
                        tombstone_id: tombstone_id.clone(),
                        superseded_by: superseded_by.clone(),
                    }
                },
            )
            .collect();
        let needle = format!(":{space_id}:");
        let idempotency_keys: Vec<(String, Vec<u8>)> = self
            .idempotency_keys
            .iter()
            .filter(|(k, _)| k.contains(&needle))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let frames: Vec<FrameRecord> = self
            .frames
            .frames_for_space(space_id)
            .into_iter()
            .cloned()
            .collect();
        let events = self
            .ledger
            .records()
            .iter()
            .filter(|r| r.space_id == space_id)
            .cloned()
            .collect();
        encode_space_snapshot(&SpaceSnapshot {
            space,
            atoms,
            supersession_edges,
            tombstones,
            idempotency_keys,
            frames,
            events,
        })
    }

    pub fn decode_space(bytes: &[u8]) -> EpistemicResult<SpaceSnapshot> {
        decode_space_snapshot(bytes)
    }

    pub fn from_space_snapshot(snap: SpaceSnapshot) -> EpistemicResult<Self> {
        let mut state = Self::new();
        state.load_space_snapshot(snap)?;
        Ok(state)
    }

    pub fn load_space_snapshot(&mut self, snap: SpaceSnapshot) -> EpistemicResult<()> {
        let sp = snap.space.space_id.clone();
        self.spaces.insert(sp, snap.space);
        for atom in snap.atoms {
            self.replace_atom_state_no_epoch(atom);
        }
        for edge in snap.supersession_edges {
            self.add_supersession_edge_state(edge);
        }
        for tb in snap.tombstones {
            self.tombstone_body_hashes.insert(
                (tb.space_id, tb.scope_canonical, tb.slot_key, tb.body_hash),
                (tb.tombstone_id, tb.superseded_by),
            );
        }
        for (k, v) in snap.idempotency_keys {
            self.idempotency_keys.insert(k, v);
        }
        for frame in snap.frames {
            self.frames.insert(frame)?;
        }
        for ev in snap.events {
            if self.ledger.get_by_seq(ev.event_seq).is_none() {
                self.ledger.push_verified(ev)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn encode_space_snapshot(snap: &SpaceSnapshot) -> EpistemicResult<Vec<u8>> {
    let mut w = BinaryWriter::with_capacity(512);
    w.write_str(&snap.space.space_id)?;
    w.write_u64(snap.space.head_seq);
    w.write_u32(snap.space.prefix_epoch);
    w.write_str(&snap.space.prefix_hash)?;
    w.write_i64(snap.space.created_at_ms);

    w.write_len(snap.atoms.len())?;
    for atom in &snap.atoms {
        write_atom(&mut w, atom)?;
    }

    w.write_len(snap.supersession_edges.len())?;
    for edge in &snap.supersession_edges {
        w.write_str(&edge.old_atom_id)?;
        w.write_str(&edge.new_atom_id)?;
        w.write_str(&edge.relation)?;
        w.write_u64(edge.event_seq);
        w.write_i64(edge.created_at_ms);
    }

    w.write_len(snap.tombstones.len())?;
    for tb in &snap.tombstones {
        w.write_str(&tb.space_id)?;
        w.write_str(&tb.scope_canonical)?;
        w.write_opt_str(tb.slot_key.as_deref())?;
        w.write_str(&tb.body_hash)?;
        w.write_str(&tb.tombstone_id)?;
        w.write_opt_str(tb.superseded_by.as_deref())?;
    }

    w.write_len(snap.idempotency_keys.len())?;
    for (k, v) in &snap.idempotency_keys {
        w.write_str(k)?;
        w.write_bytes(v)?;
    }

    w.write_len(snap.frames.len())?;
    for frame in &snap.frames {
        write_frame_record(&mut w, frame)?;
    }

    w.write_len(snap.events.len())?;
    for ev in &snap.events {
        write_event_record(&mut w, ev)?;
    }

    let raw = w.into_bytes();
    let checksum = *blake3::hash(&raw).as_bytes();
    let compressed = compress_frame(&raw);
    let mut out = Vec::with_capacity(4 + 2 + 32 + compressed.len());
    out.extend_from_slice(&SNAPSHOT_MAGIC);
    out.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
    out.extend_from_slice(&checksum);
    out.extend_from_slice(&compressed);
    Ok(out)
}

pub(crate) fn decode_space_snapshot(bytes: &[u8]) -> EpistemicResult<SpaceSnapshot> {
    if bytes.len() < 38 {
        return Err(EpistemicError::Engine(EngineError::TruncatedInput {
            expected: 38,
            actual: bytes.len(),
        }));
    }
    let magic: [u8; 4] = bytes
        .get(0..4)
        .ok_or_else(|| EngineError::Codec("truncated snapshot magic".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid snapshot magic".into()))?;
    if magic != SNAPSHOT_MAGIC {
        return Err(EpistemicError::Engine(EngineError::InvalidMagic(magic)));
    }
    let ver_slice: [u8; 2] = bytes
        .get(4..6)
        .ok_or_else(|| EngineError::Codec("truncated snapshot version".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid snapshot version".into()))?;
    let version = u16::from_le_bytes(ver_slice);
    if version != SNAPSHOT_VERSION {
        return Err(EpistemicError::Engine(EngineError::UnsupportedVersion(
            version,
        )));
    }
    let expected_checksum: [u8; 32] = bytes
        .get(6..38)
        .ok_or_else(|| EngineError::Codec("truncated snapshot checksum".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid snapshot checksum".into()))?;
    let raw = decompress_frame(bytes.get(38..).unwrap_or_default())
        .map_err(|e| EngineError::Codec(e.to_string()))?;
    if blake3::hash(&raw).as_bytes() != &expected_checksum {
        return Err(EpistemicError::Engine(EngineError::CorruptChecksum {
            page_id: 0,
        }));
    }
    let mut r = BinaryReader::new(&raw);
    let space = SpaceMeta {
        space_id: r.read_str()?,
        head_seq: r.read_u64()?,
        prefix_epoch: r.read_u32()?,
        prefix_hash: r.read_str()?,
        created_at_ms: r.read_i64()?,
    };

    let atom_count = r.read_len(4)?;
    let mut atoms = Vec::with_capacity(atom_count);
    for _ in 0..atom_count {
        atoms.push(read_atom(&mut r)?);
    }

    let edge_count = r.read_len(4)?;
    let mut supersession_edges = Vec::with_capacity(edge_count);
    for _ in 0..edge_count {
        supersession_edges.push(SupersessionEdge {
            old_atom_id: r.read_str()?,
            new_atom_id: r.read_str()?,
            relation: r.read_str()?,
            event_seq: r.read_u64()?,
            created_at_ms: r.read_i64()?,
        });
    }

    let tb_count = r.read_len(4)?;
    let mut tombstones = Vec::with_capacity(tb_count);
    for _ in 0..tb_count {
        tombstones.push(TombstoneEntry {
            space_id: r.read_str()?,
            scope_canonical: r.read_str()?,
            slot_key: r.read_opt_str()?,
            body_hash: r.read_str()?,
            tombstone_id: r.read_str()?,
            superseded_by: r.read_opt_str()?,
        });
    }

    let idem_count = r.read_len(2)?;
    let mut idempotency_keys = Vec::with_capacity(idem_count);
    for _ in 0..idem_count {
        idempotency_keys.push((r.read_str()?, r.read_bytes()?));
    }

    let frame_count = r.read_len(4)?;
    let mut frames = Vec::with_capacity(frame_count);
    for _ in 0..frame_count {
        frames.push(read_frame_record(&mut r)?);
    }

    let ev_count = r.read_len(4)?;
    let mut events = Vec::with_capacity(ev_count);
    for _ in 0..ev_count {
        events.push(read_event_record(&mut r)?);
    }

    r.finish()?;
    Ok(SpaceSnapshot {
        space,
        atoms,
        supersession_edges,
        tombstones,
        idempotency_keys,
        frames,
        events,
    })
}

pub(crate) fn encode_assert_response(resp: &AssertResponse) -> EpistemicResult<Vec<u8>> {
    let mut w = BinaryWriter::with_capacity(192);
    w.write_u64(resp.event_seq);
    write_atom(&mut w, &resp.atom)?;
    w.write_str(&resp.cas_etag)?;
    w.write_bool(resp.merged_existing);
    w.write_str_vec(&resp.superseded_ids)?;
    w.write_opt_str(resp.contested_conflict_group.as_deref())?;
    w.write_len(resp.redact_hits.len())?;
    for hit in &resp.redact_hits {
        w.write_str(&hit.rule_id)?;
        w.write_len(hit.count)?;
    }
    Ok(w.into_bytes())
}

pub(crate) fn decode_assert_response(bytes: &[u8]) -> EpistemicResult<AssertResponse> {
    let mut r = BinaryReader::new(bytes);
    let event_seq = r.read_u64()?;
    let atom = read_atom(&mut r)?;
    let cas_etag = r.read_str()?;
    let merged_existing = r.read_bool()?;
    let superseded_ids = r.read_str_vec()?;
    let contested_conflict_group = r.read_opt_str()?;
    let hit_count = r.read_len(2)?;
    let mut redact_hits = Vec::with_capacity(hit_count);
    for _ in 0..hit_count {
        redact_hits.push(RedactHit {
            rule_id: r.read_str()?,
            count: r.read_len(0)?,
        });
    }
    r.finish()?;
    Ok(AssertResponse {
        event_seq,
        atom,
        cas_etag,
        merged_existing,
        superseded_ids,
        contested_conflict_group,
        redact_hits,
    })
}
