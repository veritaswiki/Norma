use norma_core::RedactMode;
use norma_core::compact_codec::decompress_frame;
use norma_core::fxhash::FxHashMap;

use super::dec::{
    decode_atoms_body, decode_atoms_v5, decode_space_v3_events_into, decode_space_v3_events_slice,
    parse_v3_header, read_prefix, take_doc_order,
};
use super::ev::{parse_section_header, read_events_filtered, read_events_into_ledger};
use super::pool::{
    StrPool, mint_event_id_expected, pool_get, read_i64_col, read_str_col, read_u32_col,
    read_u64_col, take_clone, take_copy, take_pool, take_utf8_slice,
};
use super::v6::{
    SPACE_SECTION_VERSION_V6, SPACE_SECTION_VERSION_V7, decode_space_v6_events_into,
    decode_space_v6_events_slice, space_section_v6_contains_atom_id,
};
use super::{
    EV_F_ATOM_IDX, EV_F_ATOM_IDX_NEXT, EV_F_EVREF_UNIQUE, EV_F_HAS_EXP_REV, EV_F_HAS_PARENTS,
    EV_F_ID_DERIVED, EV_F_READ_CUT_ZERO, EV_F_REV_ONE, EV_F_SAME_SPACE, EV_F_SELF_REF_OP,
    EV_F_TS_EQ_PREV, SPACE_SECTION_VERSION_V2, SPACE_SECTION_VERSION_V3, SPACE_SECTION_VERSION_V4,
    V3_HEADER_SIZE, V4_FLAGS_COLUMNAR_V5, V4_FLAGS_LEGACY,
};
use crate::epistemic::{EpistemicResult, EpistemicState};
use crate::error::{EngineError, EngineResult};
use crate::ledger::atom_codec::{read_atom, write_atom};
use crate::ledger::codec::{
    BinaryReader, BinaryWriter, event_type_from_u8, lifecycle_from_u8, lifecycle_to_u8,
    witness_from_u8,
};
use crate::ledger::record_codec::compute_record_hash;
use crate::ledger::{EventRecord, LedgerOp, LedgerPayload};
use crate::native_db::space::SpaceState;

pub(super) const V4_HEADER_SIZE: usize = 24;

const OP_TAG_UPSERT_REF_POOLED: u8 = 0;
const OP_TAG_UPSERT_ATOM_RAW: u8 = 1;
const OP_TAG_SUPERSESSION_POOLED: u8 = 2;
const OP_TAG_PATH_COMPRESS_POOLED: u8 = 3;
const OP_TAG_CHECKPOINT: u8 = 4;
const OP_TAG_UPSERT_REF_ATOM_IDX: u8 = 10;
const OP_TAG_UPSERT_ATOM_SAME_AS_SPACE: u8 = 11;

pub(super) fn parse_v4_header(bytes: &[u8]) -> EpistemicResult<(u16, usize, usize, u64)> {
    if bytes.len() < V4_HEADER_SIZE {
        return Err(EngineError::TruncatedInput {
            expected: V4_HEADER_SIZE,
            actual: bytes.len(),
        }
        .into());
    }
    let flags = u16::from_le_bytes(
        bytes
            .get(6..8)
            .ok_or_else(|| EngineError::Codec("truncated v4 flags".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v4 flags".into()))?,
    );
    if flags != V4_FLAGS_LEGACY && flags != V4_FLAGS_COLUMNAR_V5 {
        return Err(EngineError::UnsupportedVersion(flags).into());
    }
    let atoms_len = u32::from_le_bytes(
        bytes
            .get(8..12)
            .ok_or_else(|| EngineError::Codec("truncated v4 atoms_len".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v4 atoms_len".into()))?,
    ) as usize;
    let events_len = u32::from_le_bytes(
        bytes
            .get(12..16)
            .ok_or_else(|| EngineError::Codec("truncated v4 events_len".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v4 events_len".into()))?,
    ) as usize;
    let events_count = u64::from_le_bytes(
        bytes
            .get(16..24)
            .ok_or_else(|| EngineError::Codec("truncated v4 events_count".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v4 events_count".into()))?,
    );
    let atoms_end = V4_HEADER_SIZE
        .checked_add(atoms_len)
        .ok_or(EngineError::CapacityOverflow("v4 atoms_end"))?;
    let events_end = atoms_end
        .checked_add(events_len)
        .ok_or(EngineError::CapacityOverflow("v4 events_end"))?;
    if events_end != bytes.len() {
        return Err(EngineError::TruncatedInput {
            expected: events_end,
            actual: bytes.len(),
        }
        .into());
    }
    Ok((flags, atoms_end, events_end, events_count))
}

fn decomp_v4(slice: &[u8]) -> EpistemicResult<Vec<u8>> {
    decompress_frame(slice)
        .map(std::borrow::Cow::into_owned)
        .map_err(|e| EngineError::Codec(e.to_string()).into())
}

fn decode_v4_or_v5_inner(
    bytes: &[u8],
    redact_mode: RedactMode,
    ev_slice: Option<(u64, usize)>,
) -> EpistemicResult<(SpaceState, Vec<EventRecord>)> {
    let (flags, atoms_end, events_end, events_count) = parse_v4_header(bytes)?;
    let atoms_raw = decomp_v4(bytes.get(V4_HEADER_SIZE..atoms_end).unwrap_or_default())?;
    let need_ev = ev_slice.is_some() && events_count > 0 && events_end > atoms_end;
    if flags == V4_FLAGS_COLUMNAR_V5 {
        let d = decode_atoms_v5(&atoms_raw, redact_mode)?;
        let events = if let Some((after_seq, limit)) = ev_slice.filter(|_| need_ev) {
            let events_raw = decomp_v4(bytes.get(atoms_end..events_end).unwrap_or_default())?;
            decode_events_v5_filtered(
                &events_raw,
                &d.all_atom_ids,
                &d.space_id,
                d.base_ts,
                &d.ep,
                after_seq,
                limit,
            )?
        } else {
            Vec::new()
        };
        let space = SpaceState::from_decoded_lazy(
            d.space_id,
            d.ep,
            d.doc_order,
            d.custom_edges,
            d.active_count,
            d.origin_sessions,
            events_count == 0,
            events_count,
            None,
        )?;
        return Ok((space, events));
    }
    let (p, ep, active_count, origin_sessions, custom_edges) =
        decode_atoms_body(&atoms_raw, redact_mode)?;
    let events = if let Some((after_seq, limit)) = ev_slice.filter(|_| need_ev) {
        let events_raw = decomp_v4(bytes.get(atoms_end..events_end).unwrap_or_default())?;
        let mut er = BinaryReader::new(&events_raw);
        let ev_pool = StrPool::read_borrowed(&mut er)?;
        read_events_filtered(
            &mut er,
            &ev_pool,
            &p.atom_ids,
            &p.space_id,
            p.base_ts,
            &ep,
            after_seq,
            limit,
        )?
    } else {
        Vec::new()
    };
    let doc_order = take_doc_order(p.atom_ids, p.doc_to_atom_len);
    let space = SpaceState::from_decoded_lazy(
        p.space_id,
        ep,
        doc_order,
        custom_edges,
        active_count,
        origin_sessions,
        events_count == 0,
        events_count,
        None,
    )?;
    Ok((space, events))
}

pub(crate) fn decode_space_v4_atoms(
    bytes: &[u8],
    redact_mode: RedactMode,
) -> EpistemicResult<SpaceState> {
    Ok(decode_v4_or_v5_inner(bytes, redact_mode, None)?.0)
}

pub(crate) fn decode_space_v4_with_events(
    bytes: &[u8],
    redact_mode: RedactMode,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<(SpaceState, Vec<EventRecord>)> {
    decode_v4_or_v5_inner(bytes, redact_mode, Some((after_seq, limit)))
}

pub(crate) fn decode_space_events_into(
    bytes: &[u8],
    ep: &mut EpistemicState,
) -> EpistemicResult<()> {
    let version = parse_section_header(bytes)?;
    if version == SPACE_SECTION_VERSION_V6 || version == SPACE_SECTION_VERSION_V7 {
        return decode_space_v6_events_into(bytes, ep);
    }
    if version == SPACE_SECTION_VERSION_V3 {
        return decode_space_v3_events_into(bytes, ep);
    }
    if version != SPACE_SECTION_VERSION_V4 {
        return Ok(());
    }
    let (flags, atoms_end, events_end, events_count) = parse_v4_header(bytes)?;
    if events_count == 0 || events_end == atoms_end {
        return Ok(());
    }
    let atoms_comp = bytes.get(V4_HEADER_SIZE..atoms_end).unwrap_or_default();
    let atoms_raw = decompress_frame(atoms_comp).map_err(|e| EngineError::Codec(e.to_string()))?;
    let events_comp = bytes.get(atoms_end..events_end).unwrap_or_default();
    let events_raw =
        decompress_frame(events_comp).map_err(|e| EngineError::Codec(e.to_string()))?;
    if flags == V4_FLAGS_COLUMNAR_V5 {
        let d = decode_atoms_v5(&atoms_raw, RedactMode::Redact)?;
        return decode_events_v5_into(
            &events_raw,
            &d.all_atom_ids,
            &d.space_id,
            d.base_ts,
            &d.ep,
            ep,
        );
    }
    let mut pr = BinaryReader::new(&atoms_raw);
    let p = read_prefix(&mut pr)?;
    let mut er = BinaryReader::new(&events_raw);
    let ev_pool = StrPool::read_borrowed(&mut er)?;
    read_events_into_ledger(&mut er, &ev_pool, &p.atom_ids, &p.space_id, p.base_ts, ep)?;
    er.finish()?;
    Ok(())
}

pub(crate) fn decode_space_events_slice(
    bytes: &[u8],
    ep: &EpistemicState,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<Vec<EventRecord>> {
    let version = parse_section_header(bytes)?;
    if version == SPACE_SECTION_VERSION_V6 || version == SPACE_SECTION_VERSION_V7 {
        return decode_space_v6_events_slice(bytes, ep, after_seq, limit);
    }
    if version == SPACE_SECTION_VERSION_V3 {
        return decode_space_v3_events_slice(bytes, ep, after_seq, limit);
    }
    if version != SPACE_SECTION_VERSION_V4 {
        return Ok(Vec::new());
    }
    let (flags, atoms_end, events_end, events_count) = parse_v4_header(bytes)?;
    if events_count == 0 || events_end == atoms_end {
        return Ok(Vec::new());
    }
    let atoms_comp = bytes.get(V4_HEADER_SIZE..atoms_end).unwrap_or_default();
    let atoms_raw = decompress_frame(atoms_comp).map_err(|e| EngineError::Codec(e.to_string()))?;
    let events_comp = bytes.get(atoms_end..events_end).unwrap_or_default();
    let events_raw =
        decompress_frame(events_comp).map_err(|e| EngineError::Codec(e.to_string()))?;
    if flags == V4_FLAGS_COLUMNAR_V5 {
        let d = decode_atoms_v5(&atoms_raw, RedactMode::Redact)?;
        return decode_events_v5_filtered(
            &events_raw,
            &d.all_atom_ids,
            &d.space_id,
            d.base_ts,
            &d.ep,
            after_seq,
            limit,
        );
    }
    let mut pr = BinaryReader::new(&atoms_raw);
    let p = read_prefix(&mut pr)?;
    let mut er = BinaryReader::new(&events_raw);
    let ev_pool = StrPool::read_borrowed(&mut er)?;
    read_events_filtered(
        &mut er,
        &ev_pool,
        &p.atom_ids,
        &p.space_id,
        p.base_ts,
        ep,
        after_seq,
        limit,
    )
}

pub(crate) fn space_section_contains_atom_id(bytes: &[u8], atom_id: &str) -> EpistemicResult<bool> {
    let version = parse_section_header(bytes)?;
    if version == SPACE_SECTION_VERSION_V6 || version == SPACE_SECTION_VERSION_V7 {
        return space_section_v6_contains_atom_id(bytes, atom_id);
    }
    if version == SPACE_SECTION_VERSION_V4 {
        let (flags, atoms_end, _, _) = parse_v4_header(bytes)?;
        let atoms_comp = bytes.get(V4_HEADER_SIZE..atoms_end).unwrap_or_default();
        let atoms_raw =
            decompress_frame(atoms_comp).map_err(|e| EngineError::Codec(e.to_string()))?;
        if flags == V4_FLAGS_COLUMNAR_V5 {
            let d = decode_atoms_v5(&atoms_raw, RedactMode::Redact)?;
            return Ok(d.all_atom_ids.iter().any(|id| id == atom_id));
        }
        let mut r = BinaryReader::new(&atoms_raw);
        let p = read_prefix(&mut r)?;
        return Ok(p.atom_ids.iter().any(|id| id == atom_id));
    }
    if version == SPACE_SECTION_VERSION_V3 || version == SPACE_SECTION_VERSION_V2 {
        let slice = if version == SPACE_SECTION_VERSION_V3 {
            let (split, _) = parse_v3_header(bytes)?;
            bytes.get(V3_HEADER_SIZE..split).unwrap_or_default()
        } else {
            bytes.get(6..).unwrap_or_default()
        };
        let mut r = BinaryReader::new(slice);
        let p = read_prefix(&mut r)?;
        return Ok(p.atom_ids.iter().any(|id| id == atom_id));
    }
    Ok(true)
}

pub(super) fn write_payload_v4(
    w: &mut BinaryWriter,
    ev: &EventRecord,
    space: &SpaceState,
    atom_idx_map: &FxHashMap<&str, u32>,
    base_ts: i64,
    pool: &mut StrPool,
) -> EngineResult<()> {
    let p = &ev.payload;
    w.write_len(p.ops.len())?;
    for op in &p.ops {
        match op {
            LedgerOp::UpsertAtomRef {
                atom_id,
                space_id,
                body_hash,
                revision,
                status,
                blob_ids,
            } => {
                if let Some(&aidx) = atom_idx_map.get(atom_id.as_str())
                    && space_id == &ev.space_id
                    && space
                        .epistemic
                        .get_atom(atom_id)
                        .is_some_and(|a| &a.body_hash == body_hash)
                {
                    w.write_u8(OP_TAG_UPSERT_REF_ATOM_IDX);
                    w.write_u32(aidx);
                    w.write_u64(*revision);
                    w.write_u8(lifecycle_to_u8(*status));
                    w.write_len(blob_ids.len())?;
                    for b in blob_ids {
                        w.write_u32(pool.intern(b)?);
                    }
                } else {
                    w.write_u8(OP_TAG_UPSERT_REF_POOLED);
                    w.write_u32(pool.intern(atom_id)?);
                    w.write_u32(pool.intern(space_id)?);
                    w.write_u32(pool.intern(body_hash)?);
                    w.write_u64(*revision);
                    w.write_u8(lifecycle_to_u8(*status));
                    w.write_len(blob_ids.len())?;
                    for b in blob_ids {
                        w.write_u32(pool.intern(b)?);
                    }
                }
            }
            LedgerOp::UpsertAtom { atom } => {
                if let Some(&aidx) = atom_idx_map.get(atom.atom_id.as_str())
                    && space
                        .epistemic
                        .get_atom(&atom.atom_id)
                        .is_some_and(|a| a == atom.as_ref())
                {
                    w.write_u8(OP_TAG_UPSERT_ATOM_SAME_AS_SPACE);
                    w.write_u32(aidx);
                } else {
                    w.write_u8(OP_TAG_UPSERT_ATOM_RAW);
                    write_atom(w, atom)?;
                }
            }
            LedgerOp::AddSupersessionEdge {
                old_atom_id,
                new_atom_id,
                relation,
            } => {
                w.write_u8(OP_TAG_SUPERSESSION_POOLED);
                w.write_u32(pool.intern(old_atom_id)?);
                w.write_u32(pool.intern(new_atom_id)?);
                w.write_u32(pool.intern(relation)?);
            }
            LedgerOp::PathCompressSupersession {
                atom_id,
                terminal_id,
                updated_at_ms,
            } => {
                w.write_u8(OP_TAG_PATH_COMPRESS_POOLED);
                w.write_u32(pool.intern(atom_id)?);
                w.write_u32(pool.intern(terminal_id)?);
                w.write_i64(updated_at_ms.saturating_sub(base_ts));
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
                w.write_u8(OP_TAG_CHECKPOINT);
                w.write_u32(pool.intern(space_id)?);
                w.write_u64(*atom_count);
                w.write_u64(*active_atom_count);
                w.write_u64(*dag_edge_count);
                w.write_fixed32(space_projection_hash);
                w.write_fixed32(pre_merkle_root);
                w.write_u64(*folded_events);
            }
        }
    }
    match p.frame_id.as_deref() {
        Some(f) => {
            w.write_u8(1);
            w.write_u32(pool.intern(f)?);
        }
        None => w.write_u8(0),
    }
    match p.note.as_deref() {
        Some(n) => {
            w.write_u8(1);
            w.write_u32(pool.intern(n)?);
        }
        None => w.write_u8(0),
    }
    Ok(())
}

pub(super) fn read_payload_v4(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    atom_ids: &[String],
    ev_space: &str,
    base_ts: i64,
    ep: &EpistemicState,
) -> EngineResult<LedgerPayload> {
    let op_count = r.read_len(1)?;
    let mut ops = Vec::with_capacity(op_count);
    for _ in 0..op_count {
        match r.read_u8()? {
            OP_TAG_UPSERT_REF_ATOM_IDX => {
                let aidx = r.read_u32()? as usize;
                let atom_id = atom_ids
                    .get(aidx)
                    .cloned()
                    .ok_or(EngineError::OutOfBounds {
                        index: aidx,
                        len: atom_ids.len(),
                    })?;
                let body_hash = ep
                    .get_atom(&atom_id)
                    .map(|a| a.body_hash.clone())
                    .ok_or_else(|| EngineError::Codec("v4 compact ref atom missing".into()))?;
                let revision = r.read_u64()?;
                let status = lifecycle_from_u8(r.read_u8()?)?;
                let bc = r.read_len(1)?;
                let mut blob_ids = Vec::with_capacity(bc);
                for _ in 0..bc {
                    blob_ids.push(pool_get(pool, r.read_u32()?)?);
                }
                ops.push(LedgerOp::UpsertAtomRef {
                    atom_id,
                    space_id: ev_space.to_owned(),
                    body_hash,
                    revision,
                    status,
                    blob_ids,
                });
            }
            OP_TAG_UPSERT_REF_POOLED => {
                let atom_id = pool_get(pool, r.read_u32()?)?;
                let space_id = pool_get(pool, r.read_u32()?)?;
                let body_hash = pool_get(pool, r.read_u32()?)?;
                let revision = r.read_u64()?;
                let status = lifecycle_from_u8(r.read_u8()?)?;
                let bc = r.read_len(1)?;
                let mut blob_ids = Vec::with_capacity(bc);
                for _ in 0..bc {
                    blob_ids.push(pool_get(pool, r.read_u32()?)?);
                }
                ops.push(LedgerOp::UpsertAtomRef {
                    atom_id,
                    space_id,
                    body_hash,
                    revision,
                    status,
                    blob_ids,
                });
            }
            OP_TAG_UPSERT_ATOM_SAME_AS_SPACE => {
                let aidx = r.read_u32()? as usize;
                let atom_id = atom_ids.get(aidx).ok_or(EngineError::OutOfBounds {
                    index: aidx,
                    len: atom_ids.len(),
                })?;
                let atom = ep
                    .get_atom(atom_id)
                    .cloned()
                    .ok_or_else(|| EngineError::Codec("v4 compact upsert atom missing".into()))?;
                ops.push(LedgerOp::UpsertAtom {
                    atom: Box::new(atom),
                });
            }
            OP_TAG_UPSERT_ATOM_RAW => ops.push(LedgerOp::UpsertAtom {
                atom: Box::new(read_atom(r)?),
            }),
            OP_TAG_SUPERSESSION_POOLED => ops.push(LedgerOp::AddSupersessionEdge {
                old_atom_id: pool_get(pool, r.read_u32()?)?,
                new_atom_id: pool_get(pool, r.read_u32()?)?,
                relation: pool_get(pool, r.read_u32()?)?,
            }),
            OP_TAG_PATH_COMPRESS_POOLED => ops.push(LedgerOp::PathCompressSupersession {
                atom_id: pool_get(pool, r.read_u32()?)?,
                terminal_id: pool_get(pool, r.read_u32()?)?,
                updated_at_ms: base_ts.saturating_add(r.read_i64()?),
            }),
            OP_TAG_CHECKPOINT => ops.push(LedgerOp::SpaceCheckpoint {
                space_id: pool_get(pool, r.read_u32()?)?,
                atom_count: r.read_u64()?,
                active_atom_count: r.read_u64()?,
                dag_edge_count: r.read_u64()?,
                space_projection_hash: r.read_fixed32()?,
                pre_merkle_root: r.read_fixed32()?,
                folded_events: r.read_u64()?,
            }),
            other => {
                return Err(EngineError::Codec(format!(
                    "invalid v4 compact ledger op tag {other}"
                )));
            }
        }
    }
    let frame_id = if r.read_bool()? {
        Some(pool_get(pool, r.read_u32()?)?)
    } else {
        None
    };
    let note = if r.read_bool()? {
        Some(pool_get(pool, r.read_u32()?)?)
    } else {
        None
    };
    Ok(LedgerPayload {
        ops,
        frame_id,
        note,
    })
}

fn decode_events_v5_all(
    events_raw: &[u8],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    ep: &EpistemicState,
) -> EpistemicResult<Vec<EventRecord>> {
    let mut r = BinaryReader::new(events_raw);
    let pool = StrPool::read_borrowed(&mut r)?;
    let m = r.read_len(0)?;
    let ef_lo = r.read_exact_slice(m)?;
    let ef_hi = r.read_exact_slice(m)?;
    let mut efs = Vec::with_capacity(m);
    for i in 0..m {
        efs.push(u16::from_le_bytes([
            ef_lo.get(i).copied().unwrap_or(0),
            ef_hi.get(i).copied().unwrap_or(0),
        ]));
    }
    let kw_col = r.read_exact_slice(m)?;
    let cnt_ef = |mask: u16, eq_zero: bool| -> usize {
        efs.iter()
            .filter(|&&f| ((f & mask) == 0) == eq_zero)
            .count()
    };
    let ev_spaces = read_u32_col(&mut r, cnt_ef(EV_F_SAME_SPACE, true))?;
    let ev_ids = read_str_col(&mut r, cnt_ef(EV_F_ID_DERIVED, true))?;
    let idx_cnt = efs
        .iter()
        .filter(|&&f| (f & EV_F_ATOM_IDX_NEXT) == 0 && (f & EV_F_ATOM_IDX) != 0)
        .count();
    let atom_idxs = read_u32_col(&mut r, idx_cnt)?;
    let str_cnt = efs
        .iter()
        .filter(|&&f| (f & EV_F_ATOM_IDX_NEXT) == 0 && (f & EV_F_ATOM_IDX) == 0)
        .count();
    let atom_strs = read_str_col(&mut r, str_cnt)?;
    let harnesses = read_u32_col(&mut r, m)?;
    let agents = read_u32_col(&mut r, m)?;
    let sessions = read_u32_col(&mut r, m)?;
    let read_cuts = read_u64_col(&mut r, cnt_ef(EV_F_READ_CUT_ZERO, true))?;
    let exp_revs = read_u64_col(&mut r, cnt_ef(EV_F_HAS_EXP_REV, false))?;
    let res_revs = read_u64_col(&mut r, cnt_ef(EV_F_REV_ONE, true))?;
    let evrefs_pool = read_u32_col(&mut r, cnt_ef(EV_F_EVREF_UNIQUE, true))?;
    let mut parents_col = Vec::with_capacity(cnt_ef(EV_F_HAS_PARENTS, false));
    for _ in 0..parents_col.capacity() {
        let pc = r.read_len(1)?;
        parents_col.push(read_u64_col(&mut r, pc)?);
    }
    let self_statuses = r.read_exact_slice(cnt_ef(EV_F_SELF_REF_OP, false))?;
    let ts_deltas = read_i64_col(&mut r, cnt_ef(EV_F_TS_EQ_PREV, true))?;
    let u_evref_cnt = r.read_len(1)?;
    let u_evref_lens = read_u32_col(&mut r, u_evref_cnt)?;
    let u_evref_bytes_len = r.read_len(1)?;
    let u_evref_bytes = r.read_exact_slice(u_evref_bytes_len)?;

    let mut out = Vec::with_capacity(m);
    let (mut prev_ev_ts, mut prev_hash, mut expected_aidx) = (base_ts, [0u8; 32], 0usize);
    let (mut i_sp, mut i_id, mut i_ai, mut i_as, mut i_rc) = (0, 0, 0, 0, 0);
    let (mut i_er, mut i_rr, mut i_ep, mut i_pr, mut i_sr, mut i_ts) = (0, 0, 0, 0, 0, 0);
    let (mut i_uev, mut p_uev) = (0, 0usize);

    for i in 0..m {
        let ef = efs.get(i).copied().unwrap_or(0);
        let ev_space = if (ef & EV_F_SAME_SPACE) != 0 {
            space_id.to_owned()
        } else {
            take_pool(&pool, &ev_spaces, &mut i_sp)?
        };
        let explicit_ev_id = ((ef & EV_F_ID_DERIVED) == 0)
            .then(|| take_clone(&ev_ids, &mut i_id))
            .transpose()?;
        let ev_atom_id = if (ef & EV_F_ATOM_IDX_NEXT) != 0 {
            let aidx = expected_aidx;
            expected_aidx += 1;
            take_clone(atom_ids, &mut { aidx })?
        } else if (ef & EV_F_ATOM_IDX) != 0 {
            let aidx = take_copy(&atom_idxs, &mut i_ai)? as usize;
            expected_aidx = aidx.saturating_add(1);
            take_clone(atom_ids, &mut { aidx })?
        } else {
            take_clone(&atom_strs, &mut i_as)?
        };
        let kw = kw_col.get(i).copied().unwrap_or(0);
        let event_kind = event_type_from_u8(kw & 0x0F)?;
        let witness_kind = witness_from_u8((kw >> 4) & 0x0F)?;
        let actor_harness = pool_get(&pool, harnesses.get(i).copied().unwrap_or(u32::MAX))?;
        let actor_agent = pool_get(&pool, agents.get(i).copied().unwrap_or(u32::MAX))?;
        let session_id = pool_get(&pool, sessions.get(i).copied().unwrap_or(u32::MAX))?;
        let read_cut_seq = if (ef & EV_F_READ_CUT_ZERO) != 0 {
            0
        } else {
            take_copy(&read_cuts, &mut i_rc)?
        };
        let expected_rev = ((ef & EV_F_HAS_EXP_REV) != 0)
            .then(|| take_copy(&exp_revs, &mut i_er))
            .transpose()?;
        let resulting_rev = if (ef & EV_F_REV_ONE) != 0 {
            1
        } else {
            take_copy(&res_revs, &mut i_rr)?
        };
        let evidence_ref = if (ef & EV_F_EVREF_UNIQUE) != 0 {
            let ulen = take_copy(&u_evref_lens, &mut i_uev)? as usize;
            take_utf8_slice(u_evref_bytes, &mut p_uev, ulen)?
        } else {
            take_pool(&pool, &evrefs_pool, &mut i_ep)?
        };
        let causal_parents = if (ef & EV_F_HAS_PARENTS) != 0 {
            take_clone(&parents_col, &mut i_pr)?
        } else {
            Vec::new()
        };
        let payload = if (ef & EV_F_SELF_REF_OP) != 0 {
            let st = lifecycle_from_u8(self_statuses.get(i_sr).copied().unwrap_or(255))?;
            i_sr += 1;
            let bhash = ep
                .get_atom(&ev_atom_id)
                .map(|a| a.body_hash.clone())
                .ok_or_else(|| EngineError::Codec("v5 self-ref atom missing".into()))?;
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
        } else {
            read_payload_v4(&mut r, &pool, atom_ids, &ev_space, base_ts, ep)?
        };
        let created_at_ms = if (ef & EV_F_TS_EQ_PREV) != 0 {
            prev_ev_ts
        } else {
            prev_ev_ts = prev_ev_ts.saturating_add(take_copy(&ts_deltas, &mut i_ts)?);
            prev_ev_ts
        };
        let event_seq = (i as u64).saturating_add(1);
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
        ev.event_hash = compute_record_hash(&ev)?;
        prev_hash = ev.event_hash;
        out.push(ev);
    }
    r.finish()?;
    if p_uev != u_evref_bytes.len() {
        return Err(EngineError::Codec("v5 evref buffer trailing bytes".into()).into());
    }
    Ok(out)
}

pub(super) fn decode_events_v5_into(
    events_raw: &[u8],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    atom_ep: &EpistemicState,
    out_ep: &mut EpistemicState,
) -> EpistemicResult<()> {
    let events = decode_events_v5_all(events_raw, atom_ids, space_id, base_ts, atom_ep)?;
    for ev in events {
        out_ep.ledger_mut().push_verified(ev)?;
    }
    Ok(())
}

pub(super) fn decode_events_v5_filtered(
    events_raw: &[u8],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    ep: &EpistemicState,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<Vec<EventRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let all = decode_events_v5_all(events_raw, atom_ids, space_id, base_ts, ep)?;
    Ok(all
        .into_iter()
        .filter(|ev| ev.event_seq > after_seq)
        .take(limit)
        .collect())
}
