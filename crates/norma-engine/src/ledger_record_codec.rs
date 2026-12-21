use crate::error::{EngineError, EngineResult};
use crate::ledger::atom_codec::{read_atom, write_atom};
use crate::ledger::codec::{
    BinaryReader, BinaryWriter, event_type_from_u8, event_type_to_u8, lifecycle_from_u8,
    lifecycle_to_u8, witness_from_u8, witness_to_u8,
};
use crate::ledger::{EventRecord, LedgerOp, LedgerPayload};

pub(crate) fn write_ledger_op(w: &mut BinaryWriter, op: &LedgerOp) -> EngineResult<()> {
    match op {
        LedgerOp::UpsertAtomRef {
            atom_id,
            space_id,
            body_hash,
            revision,
            status,
            blob_ids,
        } => {
            w.write_u8(0);
            w.write_str(atom_id)?;
            w.write_str(space_id)?;
            w.write_str(body_hash)?;
            w.write_u64(*revision);
            w.write_u8(lifecycle_to_u8(*status));
            w.write_str_vec(blob_ids)?;
        }
        LedgerOp::UpsertAtom { atom } => {
            w.write_u8(1);
            write_atom(w, atom)?;
        }
        LedgerOp::AddSupersessionEdge {
            old_atom_id,
            new_atom_id,
            relation,
        } => {
            w.write_u8(2);
            w.write_str(old_atom_id)?;
            w.write_str(new_atom_id)?;
            w.write_str(relation)?;
        }
        LedgerOp::PathCompressSupersession {
            atom_id,
            terminal_id,
            updated_at_ms,
        } => {
            w.write_u8(3);
            w.write_str(atom_id)?;
            w.write_str(terminal_id)?;
            w.write_i64(*updated_at_ms);
        }
        LedgerOp::SpaceCheckpoint {
            space_id,
            atom_count,
            active_atom_count,
            dag_edge_count,
            space_projection_hash,
            pre_merkle_root,
            folded_events,
        } => {
            w.write_u8(4);
            w.write_str(space_id)?;
            w.write_u64(*atom_count);
            w.write_u64(*active_atom_count);
            w.write_u64(*dag_edge_count);
            w.write_fixed32(space_projection_hash);
            w.write_fixed32(pre_merkle_root);
            w.write_u64(*folded_events);
        }
    }
    Ok(())
}

pub(crate) fn read_ledger_op(r: &mut BinaryReader<'_>) -> EngineResult<LedgerOp> {
    match r.read_u8()? {
        0 => Ok(LedgerOp::UpsertAtomRef {
            atom_id: r.read_str()?,
            space_id: r.read_str()?,
            body_hash: r.read_str()?,
            revision: r.read_u64()?,
            status: lifecycle_from_u8(r.read_u8()?)?,
            blob_ids: r.read_str_vec()?,
        }),
        1 => Ok(LedgerOp::UpsertAtom {
            atom: Box::new(read_atom(r)?),
        }),
        2 => Ok(LedgerOp::AddSupersessionEdge {
            old_atom_id: r.read_str()?,
            new_atom_id: r.read_str()?,
            relation: r.read_str()?,
        }),
        3 => Ok(LedgerOp::PathCompressSupersession {
            atom_id: r.read_str()?,
            terminal_id: r.read_str()?,
            updated_at_ms: r.read_i64()?,
        }),
        4 => Ok(LedgerOp::SpaceCheckpoint {
            space_id: r.read_str()?,
            atom_count: r.read_u64()?,
            active_atom_count: r.read_u64()?,
            dag_edge_count: r.read_u64()?,
            space_projection_hash: r.read_fixed32()?,
            pre_merkle_root: r.read_fixed32()?,
            folded_events: r.read_u64()?,
        }),
        other => Err(EngineError::Codec(format!("invalid ledger op tag {other}"))),
    }
}

pub(crate) fn write_payload(w: &mut BinaryWriter, p: &LedgerPayload) -> EngineResult<()> {
    w.write_len(p.ops.len())?;
    for op in &p.ops {
        write_ledger_op(w, op)?;
    }
    w.write_opt_str(p.frame_id.as_deref())?;
    w.write_opt_str(p.note.as_deref())?;
    Ok(())
}

pub(crate) fn read_payload(r: &mut BinaryReader<'_>) -> EngineResult<LedgerPayload> {
    let op_count = r.read_len(1)?;
    let mut ops = Vec::with_capacity(op_count);
    for _ in 0..op_count {
        ops.push(read_ledger_op(r)?);
    }
    let frame_id = r.read_opt_str()?;
    let note = r.read_opt_str()?;
    Ok(LedgerPayload {
        ops,
        frame_id,
        note,
    })
}

pub(crate) fn write_event_record(w: &mut BinaryWriter, ev: &EventRecord) -> EngineResult<()> {
    w.write_u64(ev.event_seq);
    w.write_str(&ev.event_id)?;
    w.write_str(&ev.space_id)?;
    w.write_str(&ev.atom_id)?;
    w.write_u8(event_type_to_u8(ev.event_kind));
    w.write_str(&ev.actor_harness)?;
    w.write_str(&ev.actor_agent)?;
    w.write_str(&ev.session_id)?;
    w.write_u64(ev.read_cut_seq);
    w.write_opt_u64(ev.expected_rev);
    w.write_u64(ev.resulting_rev);
    w.write_u8(witness_to_u8(ev.witness_kind));
    w.write_str(&ev.evidence_ref)?;
    w.write_len(ev.causal_parents.len())?;
    for &parent in &ev.causal_parents {
        w.write_u64(parent);
    }
    write_payload(w, &ev.payload)?;
    w.write_fixed32(&ev.prev_hash);
    w.write_fixed32(&ev.event_hash);
    w.write_i64(ev.created_at_ms);
    Ok(())
}

pub(crate) fn read_event_record(r: &mut BinaryReader<'_>) -> EngineResult<EventRecord> {
    let event_seq = r.read_u64()?;
    let event_id = r.read_str()?;
    let space_id = r.read_str()?;
    let atom_id = r.read_str()?;
    let event_kind = event_type_from_u8(r.read_u8()?)?;
    let actor_harness = r.read_str()?;
    let actor_agent = r.read_str()?;
    let session_id = r.read_str()?;
    let read_cut_seq = r.read_u64()?;
    let expected_rev = r.read_opt_u64()?;
    let resulting_rev = r.read_u64()?;
    let witness_kind = witness_from_u8(r.read_u8()?)?;
    let evidence_ref = r.read_str()?;
    let parent_count = r.read_len(1)?;
    let mut causal_parents = Vec::with_capacity(parent_count);
    for _ in 0..parent_count {
        causal_parents.push(r.read_u64()?);
    }
    let payload = read_payload(r)?;
    let prev_hash = r.read_fixed32()?;
    let event_hash = r.read_fixed32()?;
    let created_at_ms = r.read_i64()?;
    Ok(EventRecord {
        event_seq,
        event_id,
        space_id,
        atom_id,
        event_kind,
        actor_harness,
        actor_agent,
        session_id,
        read_cut_seq,
        expected_rev,
        resulting_rev,
        witness_kind,
        evidence_ref,
        causal_parents,
        payload,
        prev_hash,
        event_hash,
        created_at_ms,
    })
}

const HASH_DOMAIN_V2: &[u8] = b"norma:nmg2:event_hash:v2\0";
const HASH_DOMAIN_V1: &[u8] = b"norma:nmg1:event_hash:v1\0";
const HASH_DOMAIN_LEGACY_V1: &[u8] = b"norma:event_hash:v1\0";

fn encode_record_hash_body(ev: &EventRecord) -> EngineResult<Vec<u8>> {
    let mut w = BinaryWriter::with_capacity(128);
    w.write_fixed32(&ev.prev_hash);
    w.write_u64(ev.event_seq);
    w.write_str(&ev.event_id)?;
    w.write_str(&ev.space_id)?;
    w.write_str(&ev.atom_id)?;
    w.write_u8(event_type_to_u8(ev.event_kind));
    w.write_str(&ev.actor_harness)?;
    w.write_str(&ev.actor_agent)?;
    w.write_str(&ev.session_id)?;
    w.write_u64(ev.read_cut_seq);
    w.write_opt_u64(ev.expected_rev);
    w.write_u64(ev.resulting_rev);
    w.write_u8(witness_to_u8(ev.witness_kind));
    w.write_str(&ev.evidence_ref)?;
    w.write_len(ev.causal_parents.len())?;
    for &parent in &ev.causal_parents {
        w.write_u64(parent);
    }
    write_payload(&mut w, &ev.payload)?;
    w.write_i64(ev.created_at_ms);
    Ok(w.into_bytes())
}

fn hash_with_domain(domain: &[u8], body: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(body);
    *hasher.finalize().as_bytes()
}

pub fn compute_record_hash(ev: &EventRecord) -> EngineResult<[u8; 32]> {
    let body = encode_record_hash_body(ev)?;
    Ok(hash_with_domain(HASH_DOMAIN_V2, &body))
}

pub fn compute_record_hash_v1(ev: &EventRecord) -> EngineResult<[u8; 32]> {
    let body = encode_record_hash_body(ev)?;
    Ok(hash_with_domain(HASH_DOMAIN_V1, &body))
}

pub fn verify_record_hash(ev: &EventRecord) -> EngineResult<bool> {
    let body = encode_record_hash_body(ev)?;
    Ok(hash_with_domain(HASH_DOMAIN_V2, &body) == ev.event_hash
        || hash_with_domain(HASH_DOMAIN_V1, &body) == ev.event_hash
        || hash_with_domain(HASH_DOMAIN_LEGACY_V1, &body) == ev.event_hash)
}
