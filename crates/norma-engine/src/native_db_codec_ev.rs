use norma_core::RedactMode;
use norma_core::compact_codec::{write_u64_leb128, zigzag_encode_i64};

use super::v4::read_payload_v4;
use super::{
    EV_F_ATOM_IDX, EV_F_COMPACT_PAYLOAD, EV_F_HAS_EXP_REV, EV_F_HAS_PARENTS, EV_F_ID_DERIVED,
    EV_F_READ_CUT_ZERO, EV_F_REV_ONE, EV_F_SAME_SPACE, EV_F_SELF_REF_OP, EV_F_TS_EQ_PREV,
    SPACE_SECTION_MAGIC, mint_event_id_expected, pool_get,
};
use crate::epistemic::{EpistemicResult, EpistemicState};
use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{
    BinaryReader, event_type_from_u8, event_type_to_u8, lifecycle_from_u8, lifecycle_to_u8,
    witness_from_u8, witness_to_u8,
};
use crate::ledger::record_codec::{compute_record_hash, read_payload};
use crate::ledger::{EventRecord, LedgerOp, LedgerPayload};
use crate::native_db::space::SpaceState;

pub(crate) fn parse_section_header(bytes: &[u8]) -> EpistemicResult<u16> {
    if bytes.len() < 6 {
        return Err(EngineError::TruncatedInput {
            expected: 6,
            actual: bytes.len(),
        }
        .into());
    }
    let magic: [u8; 4] = bytes
        .get(0..4)
        .ok_or_else(|| EngineError::Codec("truncated space section magic".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid space section magic".into()))?;
    if magic != SPACE_SECTION_MAGIC {
        return Err(EngineError::InvalidMagic(magic).into());
    }
    let ver_slice: [u8; 2] = bytes
        .get(4..6)
        .ok_or_else(|| EngineError::Codec("truncated space section version".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid space section version".into()))?;
    Ok(u16::from_le_bytes(ver_slice))
}

pub(crate) fn decode_space_v1(
    bytes: &[u8],
    redact_mode: RedactMode,
) -> EpistemicResult<SpaceState> {
    let body = bytes.get(6..).unwrap_or_default();
    let mut r = BinaryReader::new(body);
    let epistemic_bytes = r.read_bytes()?;
    let doc_order = r.read_str_vec()?;
    let custom_count = r.read_len(4)?;
    let mut custom_edges = Vec::with_capacity(custom_count);
    for _ in 0..custom_count {
        let src = r.read_u32()?;
        let rel = r.read_str()?;
        let dst = r.read_u32()?;
        let weight_q16 = r.read_u16_le()?;
        custom_edges.push((src, rel, dst, weight_q16));
    }
    r.finish()?;
    let snap = EpistemicState::decode_space(&epistemic_bytes)?;
    let space_id = snap.space.space_id.clone();
    let epistemic = EpistemicState::from_space_snapshot(snap)?.with_redact_mode(redact_mode);
    SpaceState::from_epistemic_state(space_id, epistemic, Some(doc_order), custom_edges)
}

#[inline]
fn hash_u64(h: &mut blake3::Hasher, v: u64, buf: &mut Vec<u8>) {
    buf.clear();
    write_u64_leb128(buf, v);
    h.update(buf);
}

#[inline]
fn hash_str(h: &mut blake3::Hasher, s: &str, buf: &mut Vec<u8>) {
    hash_u64(h, s.len() as u64, buf);
    h.update(s.as_bytes());
}

fn compute_record_hash_streaming(ev: &EventRecord, buf: &mut Vec<u8>) -> EngineResult<[u8; 32]> {
    let all_simple_ops = ev
        .payload
        .ops
        .iter()
        .all(|op| matches!(op, LedgerOp::UpsertAtomRef { .. }));
    if !all_simple_ops {
        return compute_record_hash(ev);
    }
    let mut h = blake3::Hasher::new();
    h.update(b"norma:nmg2:event_hash:v2\0");
    h.update(&ev.prev_hash);
    hash_u64(&mut h, ev.event_seq, buf);
    hash_str(&mut h, &ev.event_id, buf);
    hash_str(&mut h, &ev.space_id, buf);
    hash_str(&mut h, &ev.atom_id, buf);
    h.update(&[event_type_to_u8(ev.event_kind)]);
    hash_str(&mut h, &ev.actor_harness, buf);
    hash_str(&mut h, &ev.actor_agent, buf);
    hash_str(&mut h, &ev.session_id, buf);
    hash_u64(&mut h, ev.read_cut_seq, buf);
    match ev.expected_rev {
        Some(v) => {
            h.update(&[1]);
            hash_u64(&mut h, v, buf);
        }
        None => {
            h.update(&[0]);
        }
    }
    hash_u64(&mut h, ev.resulting_rev, buf);
    h.update(&[witness_to_u8(ev.witness_kind)]);
    hash_str(&mut h, &ev.evidence_ref, buf);
    hash_u64(&mut h, ev.causal_parents.len() as u64, buf);
    for &p in &ev.causal_parents {
        hash_u64(&mut h, p, buf);
    }
    hash_u64(&mut h, ev.payload.ops.len() as u64, buf);
    for op in &ev.payload.ops {
        if let LedgerOp::UpsertAtomRef {
            atom_id,
            space_id,
            body_hash,
            revision,
            status,
            blob_ids,
        } = op
        {
            h.update(&[0]);
            hash_str(&mut h, atom_id, buf);
            hash_str(&mut h, space_id, buf);
            hash_str(&mut h, body_hash, buf);
            hash_u64(&mut h, *revision, buf);
            h.update(&[lifecycle_to_u8(*status)]);
            hash_u64(&mut h, blob_ids.len() as u64, buf);
            for b in blob_ids {
                hash_str(&mut h, b, buf);
            }
        }
    }
    match ev.payload.frame_id.as_deref() {
        Some(f) => {
            h.update(&[1]);
            hash_str(&mut h, f, buf);
        }
        None => {
            h.update(&[0]);
        }
    }
    match ev.payload.note.as_deref() {
        Some(n) => {
            h.update(&[1]);
            hash_str(&mut h, n, buf);
        }
        None => {
            h.update(&[0]);
        }
    }
    hash_u64(&mut h, zigzag_encode_i64(ev.created_at_ms), buf);
    Ok(*h.finalize().as_bytes())
}

#[allow(clippy::too_many_arguments)]
fn decode_single_event(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    ep: &EpistemicState,
    event_seq: u64,
    prev_ev_ts: &mut i64,
    prev_hash: [u8; 32],
    hash_scratch: &mut Vec<u8>,
) -> EpistemicResult<EventRecord> {
    let ef = r.read_u16_le()?;
    let ev_space = if (ef & EV_F_SAME_SPACE) != 0 {
        space_id.to_owned()
    } else {
        pool_get(pool, r.read_u32()?)?
    };
    let explicit_ev_id = if (ef & EV_F_ID_DERIVED) == 0 {
        Some(r.read_str()?)
    } else {
        None
    };
    let ev_atom_id = if (ef & EV_F_ATOM_IDX) != 0 {
        let aidx = r.read_u32()? as usize;
        atom_ids
            .get(aidx)
            .cloned()
            .ok_or(EngineError::OutOfBounds {
                index: aidx,
                len: atom_ids.len(),
            })?
    } else {
        r.read_str()?
    };
    let kw_byte = r.read_u8()?;
    let event_kind = event_type_from_u8(kw_byte & 0x0F)?;
    let witness_kind = witness_from_u8((kw_byte >> 4) & 0x0F)?;
    let actor_harness = pool_get(pool, r.read_u32()?)?;
    let actor_agent = pool_get(pool, r.read_u32()?)?;
    let session_id = pool_get(pool, r.read_u32()?)?;
    let read_cut_seq = if (ef & EV_F_READ_CUT_ZERO) != 0 {
        0
    } else {
        r.read_u64()?
    };
    let expected_rev = if (ef & EV_F_HAS_EXP_REV) != 0 {
        Some(r.read_u64()?)
    } else {
        None
    };
    let resulting_rev = if (ef & EV_F_REV_ONE) != 0 {
        1
    } else {
        r.read_u64()?
    };
    let evidence_ref = pool_get(pool, r.read_u32()?)?;
    let causal_parents = if (ef & EV_F_HAS_PARENTS) != 0 {
        let pc = r.read_len(1)?;
        let mut v = Vec::with_capacity(pc);
        for _ in 0..pc {
            v.push(r.read_u64()?);
        }
        v
    } else {
        Vec::new()
    };
    let payload = if (ef & EV_F_SELF_REF_OP) != 0 {
        let st = lifecycle_from_u8(r.read_u8()?)?;
        let bhash = ep
            .get_atom(&ev_atom_id)
            .map(|a| a.body_hash.clone())
            .ok_or_else(|| EngineError::Codec("self-ref atom missing".into()))?;
        LedgerPayload {
            ops: vec![LedgerOp::UpsertAtomRef {
                atom_id: ev_atom_id.clone(),
                space_id: ev_space.clone(),
                body_hash: bhash,
                revision: resulting_rev,
                status: st,
                blob_ids: Vec::new(),
            }],
            frame_id: None,
            note: None,
        }
    } else if (ef & EV_F_COMPACT_PAYLOAD) != 0 {
        read_payload_v4(r, pool, atom_ids, &ev_space, base_ts, ep)?
    } else {
        read_payload(r)?
    };
    let created_at_ms = if (ef & EV_F_TS_EQ_PREV) != 0 {
        *prev_ev_ts
    } else {
        *prev_ev_ts = prev_ev_ts.saturating_add(r.read_i64()?);
        *prev_ev_ts
    };
    let event_id = explicit_ev_id.unwrap_or_else(|| {
        mint_event_id_expected(event_seq, &ev_space, &ev_atom_id, created_at_ms)
    });
    let mut ev = EventRecord {
        event_seq,
        event_id,
        space_id: ev_space,
        atom_id: ev_atom_id,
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
        event_hash: [0u8; 32],
        created_at_ms,
    };
    ev.event_hash = compute_record_hash_streaming(&ev, hash_scratch)?;
    Ok(ev)
}

pub(super) fn read_events_into_ledger(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    ep: &mut EpistemicState,
) -> EpistemicResult<()> {
    let ev_count = r.read_len(4)?;
    let mut prev_ev_ts = base_ts;
    let mut prev_hash = [0u8; 32];
    let mut hash_scratch = Vec::with_capacity(16);
    for i in 0..ev_count {
        let event_seq = (i as u64).saturating_add(1);
        let ev = decode_single_event(
            r,
            pool,
            atom_ids,
            space_id,
            base_ts,
            ep,
            event_seq,
            &mut prev_ev_ts,
            prev_hash,
            &mut hash_scratch,
        )?;
        prev_hash = ev.event_hash;
        ep.ledger_mut().push_verified(ev)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read_events_filtered(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    ep: &EpistemicState,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<Vec<EventRecord>> {
    let ev_count = r.read_len(4)?;
    if limit == 0 || after_seq >= ev_count as u64 {
        return Ok(Vec::new());
    }
    let want = (ev_count as u64)
        .saturating_sub(after_seq)
        .min(limit as u64) as usize;
    let mut out = Vec::with_capacity(want);
    let mut prev_ev_ts = base_ts;
    let mut prev_hash = [0u8; 32];
    let mut hash_scratch = Vec::with_capacity(16);
    for i in 0..ev_count {
        let event_seq = (i as u64).saturating_add(1);
        let ev = decode_single_event(
            r,
            pool,
            atom_ids,
            space_id,
            base_ts,
            ep,
            event_seq,
            &mut prev_ev_ts,
            prev_hash,
            &mut hash_scratch,
        )?;
        prev_hash = ev.event_hash;
        if event_seq > after_seq {
            out.push(ev);
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}
