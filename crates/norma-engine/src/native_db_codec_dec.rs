use norma_core::fxhash::FxHashMap;
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, CreditStats, LifecycleState, RedactMode,
    compute_body_hash, compute_slot_key, extract_subjects,
};

use super::ev::{read_events_filtered, read_events_into_ledger};
use super::pool::{
    V5AtomCols, mint_atom_id_expected, read_aux_section, read_credit, read_pool_vec, read_u32_col,
    take_clone, take_copy, take_pool, take_utf8_slice,
};
use super::{
    ATOM_F_BODY_DERIVED, ATOM_F_DEFAULT_CREDIT, ATOM_F_HAS_ANCHORS, ATOM_F_HAS_BLOBS,
    ATOM_F_HAS_CONFLICT, ATOM_F_HAS_ORIGIN_SESS, ATOM_F_HAS_SUPERSEDED, ATOM_F_REV_ONE,
    ATOM_F_SAME_SPACE, ATOM_F_SLOT_DERIVED, ATOM_F_SUBJ_DERIVED, ATOM_F_UPD_EQ_CREATED,
    ATOM_F_VERIFIED_EQ_ORIGIN, StrPool, V3_HEADER_SIZE, pool_get, read_pooled_kind,
    read_pooled_scope,
};
use crate::epistemic::{EpistemicResult, EpistemicState, SpaceMeta};
use crate::error::EngineError;
use crate::ledger::EventRecord;
use crate::ledger::atom_codec::read_anchor;
use crate::ledger::codec::{BinaryReader, hex_encode, lifecycle_from_u8, tier_from_u8};
use crate::native_db::space::SpaceState;

pub(super) struct ParsedPrefix<'a> {
    pub(super) pool: Vec<&'a str>,
    pub(super) space_id: String,
    pub(super) head_seq: u64,
    pub(super) prefix_epoch: u32,
    pub(super) prefix_hash: String,
    pub(super) base_ts: i64,
    pub(super) atom_ids: Vec<String>,
    pub(super) doc_to_atom_len: usize,
}

pub(super) type DecodedAtomsBody<'a> = (
    ParsedPrefix<'a>,
    EpistemicState,
    usize,
    FxHashMap<String, String>,
    Vec<(u32, String, u32, u16)>,
);

pub(super) fn parse_v3_header(bytes: &[u8]) -> EpistemicResult<(usize, u64)> {
    if bytes.len() < V3_HEADER_SIZE {
        return Err(EngineError::TruncatedInput {
            expected: V3_HEADER_SIZE,
            actual: bytes.len(),
        }
        .into());
    }
    let off_arr: [u8; 4] = bytes
        .get(6..10)
        .ok_or_else(|| EngineError::Codec("truncated v3 events_offset".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid v3 events_offset".into()))?;
    let cnt_arr: [u8; 8] = bytes
        .get(10..18)
        .ok_or_else(|| EngineError::Codec("truncated v3 events_count".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid v3 events_count".into()))?;
    let events_offset = u32::from_le_bytes(off_arr) as usize;
    let events_count = u64::from_le_bytes(cnt_arr);
    let split = V3_HEADER_SIZE
        .checked_add(events_offset)
        .ok_or(EngineError::CapacityOverflow("v3 split"))?;
    if split > bytes.len() {
        return Err(EngineError::TruncatedInput {
            expected: split,
            actual: bytes.len(),
        }
        .into());
    }
    Ok((split, events_count))
}

pub(super) fn read_prefix<'a>(r: &mut BinaryReader<'a>) -> EpistemicResult<ParsedPrefix<'a>> {
    let pool = StrPool::read_borrowed(r)?;
    let space_id = pool_get(&pool, r.read_u32()?)?;
    let head_seq = r.read_u64()?;
    let prefix_epoch = r.read_u32()?;
    let prefix_hash = pool_get(&pool, r.read_u32()?)?;
    let base_ts = r.read_i64()?;

    let id_count = r.read_len(1)?;
    let mut atom_ids = Vec::with_capacity(id_count);
    for _ in 0..id_count {
        match r.read_u8()? {
            1 => atom_ids.push(hex_encode(r.read_exact_slice(12)?)),
            0 => atom_ids.push(pool_get(&pool, r.read_u32()?)?),
            t => return Err(EngineError::Codec(format!("invalid atom_id tag {t}")).into()),
        }
    }
    let doc_to_atom_len = r.read_len(0)?;
    if doc_to_atom_len > atom_ids.len() {
        return Err(EngineError::Codec("doc_to_atom exceeds atom_ids".into()).into());
    }
    Ok(ParsedPrefix {
        pool,
        space_id,
        head_seq,
        prefix_epoch,
        prefix_hash,
        base_ts,
        atom_ids,
        doc_to_atom_len,
    })
}

pub(super) fn take_doc_order(mut atom_ids: Vec<String>, doc_to_atom_len: usize) -> Vec<String> {
    atom_ids.truncate(doc_to_atom_len);
    atom_ids
}

pub(super) fn decode_atoms_body<'a>(
    atoms_slice: &'a [u8],
    redact_mode: RedactMode,
) -> EpistemicResult<DecodedAtomsBody<'a>> {
    let mut r = BinaryReader::new(atoms_slice);
    let p = read_prefix(&mut r)?;
    let mut ep = init_epistemic_meta(
        &p.space_id,
        p.head_seq,
        p.prefix_epoch,
        &p.prefix_hash,
        p.base_ts,
        redact_mode,
    );
    let (active_count, origin_sessions) = read_atoms_v2(
        &mut r,
        &p.pool,
        &p.atom_ids,
        &p.space_id,
        p.base_ts,
        &mut ep,
    )?;
    let custom_edges = read_aux_section(&mut r, &p.pool, p.base_ts, &mut ep, false)?;
    r.finish()?;
    Ok((p, ep, active_count, origin_sessions, custom_edges))
}

fn init_epistemic_meta(
    space_id: &str,
    head_seq: u64,
    prefix_epoch: u32,
    prefix_hash: &str,
    base_ts: i64,
    redact_mode: RedactMode,
) -> EpistemicState {
    let mut ep = EpistemicState::new().with_redact_mode(redact_mode);
    ep.spaces.insert(
        space_id.to_owned(),
        SpaceMeta {
            space_id: space_id.to_owned(),
            head_seq,
            prefix_epoch,
            prefix_hash: prefix_hash.to_owned(),
            created_at_ms: base_ts,
        },
    );
    ep
}

pub(crate) fn decode_space_v2(
    bytes: &[u8],
    redact_mode: RedactMode,
) -> EpistemicResult<SpaceState> {
    let body = bytes.get(6..).ok_or(EngineError::TruncatedInput {
        expected: 6,
        actual: bytes.len(),
    })?;
    let mut r = BinaryReader::new(body);
    let p = read_prefix(&mut r)?;
    let mut ep = init_epistemic_meta(
        &p.space_id,
        p.head_seq,
        p.prefix_epoch,
        &p.prefix_hash,
        p.base_ts,
        redact_mode,
    );

    let (active_count, origin_sessions) = read_atoms_v2(
        &mut r,
        &p.pool,
        &p.atom_ids,
        &p.space_id,
        p.base_ts,
        &mut ep,
    )?;
    let custom_edges = read_aux_section(&mut r, &p.pool, p.base_ts, &mut ep, false)?;
    read_events_into_ledger(
        &mut r,
        &p.pool,
        &p.atom_ids,
        &p.space_id,
        p.base_ts,
        &mut ep,
    )?;
    r.finish()?;

    let ev_count = ep.ledger().len() as u64;
    let doc_order = take_doc_order(p.atom_ids, p.doc_to_atom_len);
    SpaceState::from_decoded_lazy(
        p.space_id,
        ep,
        doc_order,
        custom_edges,
        active_count,
        origin_sessions,
        true,
        ev_count,
        None,
    )
}

pub(crate) fn decode_space_v3_atoms(
    bytes: &[u8],
    redact_mode: RedactMode,
) -> EpistemicResult<SpaceState> {
    let (split, events_count) = parse_v3_header(bytes)?;
    let (p, ep, active_count, origin_sessions, custom_edges) = decode_atoms_body(
        bytes.get(V3_HEADER_SIZE..split).unwrap_or_default(),
        redact_mode,
    )?;
    let doc_order = take_doc_order(p.atom_ids, p.doc_to_atom_len);
    SpaceState::from_decoded_lazy(
        p.space_id,
        ep,
        doc_order,
        custom_edges,
        active_count,
        origin_sessions,
        events_count == 0,
        events_count,
        None,
    )
}

pub(crate) fn decode_space_v3_with_events(
    bytes: &[u8],
    redact_mode: RedactMode,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<(SpaceState, Vec<EventRecord>)> {
    let (split, events_count) = parse_v3_header(bytes)?;
    let (p, ep, active_count, origin_sessions, custom_edges) = decode_atoms_body(
        bytes.get(V3_HEADER_SIZE..split).unwrap_or_default(),
        redact_mode,
    )?;
    let mut er = BinaryReader::new(bytes.get(split..).unwrap_or_default());
    let ev_pool = StrPool::read_borrowed(&mut er)?;
    let events = read_events_filtered(
        &mut er,
        &ev_pool,
        &p.atom_ids,
        &p.space_id,
        p.base_ts,
        &ep,
        after_seq,
        limit,
    )?;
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

fn v3_event_prefix(bytes: &[u8]) -> EpistemicResult<(ParsedPrefix<'_>, &[u8])> {
    let (split, _) = parse_v3_header(bytes)?;
    let mut pr = BinaryReader::new(bytes.get(V3_HEADER_SIZE..split).unwrap_or_default());
    Ok((
        read_prefix(&mut pr)?,
        bytes.get(split..).unwrap_or_default(),
    ))
}

pub(crate) fn decode_space_v3_events_into(
    bytes: &[u8],
    ep: &mut EpistemicState,
) -> EpistemicResult<()> {
    let (p, events_slice) = v3_event_prefix(bytes)?;
    let mut er = BinaryReader::new(events_slice);
    let ev_pool = StrPool::read_borrowed(&mut er)?;
    read_events_into_ledger(&mut er, &ev_pool, &p.atom_ids, &p.space_id, p.base_ts, ep)?;
    er.finish()?;
    Ok(())
}

pub(crate) fn decode_space_v3_events_slice(
    bytes: &[u8],
    ep: &EpistemicState,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<Vec<EventRecord>> {
    let (p, events_slice) = v3_event_prefix(bytes)?;
    let mut er = BinaryReader::new(events_slice);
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

fn read_atoms_v2(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    atom_ids: &[String],
    space_id: &str,
    base_ts: i64,
    ep: &mut EpistemicState,
) -> EpistemicResult<(usize, FxHashMap<String, String>)> {
    let atom_count = r.read_len(4)?;
    let mut prev_origin = 0i64;
    let mut active_count = 0usize;
    let mut origin_sessions: FxHashMap<String, String> = FxHashMap::default();
    for _ in 0..atom_count {
        let aidx = r.read_u32()? as usize;
        let atom_id = atom_ids
            .get(aidx)
            .cloned()
            .ok_or(EngineError::OutOfBounds {
                index: aidx,
                len: atom_ids.len(),
            })?;
        let flags = r.read_u16_le()?;
        let a_space_id = if (flags & ATOM_F_SAME_SPACE) != 0 {
            space_id.to_owned()
        } else {
            pool_get(pool, r.read_u32()?)?
        };
        let revision = if (flags & ATOM_F_REV_ONE) != 0 {
            1
        } else {
            r.read_u64()?
        };
        let scope = read_pooled_scope(r, pool)?;
        let kind = read_pooled_kind(r, pool)?;
        let body_hash = if (flags & ATOM_F_BODY_DERIVED) != 0 {
            compute_body_hash(&kind)
        } else {
            r.read_str()?
        };
        let slot_key = if (flags & ATOM_F_SLOT_DERIVED) != 0 {
            compute_slot_key(&a_space_id, &scope, &kind)
        } else {
            r.read_opt_str()?
        };
        let subjects = if (flags & ATOM_F_SUBJ_DERIVED) != 0 {
            extract_subjects(&kind)
        } else {
            read_pool_vec(r, pool)?
        };
        let ts_byte = r.read_u8()?;
        let tier = tier_from_u8(ts_byte & 0x0F)?;
        let status = lifecycle_from_u8((ts_byte >> 4) & 0x0F)?;
        if status == LifecycleState::Active {
            active_count = active_count.saturating_add(1);
        }
        prev_origin = prev_origin.saturating_add(r.read_i64()?);
        let origin_seq =
            u64::try_from(prev_origin).map_err(|_| EngineError::CapacityOverflow("origin_seq"))?;
        let verified_seq = if (flags & ATOM_F_VERIFIED_EQ_ORIGIN) != 0 {
            Some(origin_seq)
        } else {
            r.read_opt_u64()?
        };
        let superseded_by = ((flags & ATOM_F_HAS_SUPERSEDED) != 0)
            .then(|| pool_get(pool, r.read_u32()?))
            .transpose()?;
        let conflict_group = ((flags & ATOM_F_HAS_CONFLICT) != 0)
            .then(|| pool_get(pool, r.read_u32()?))
            .transpose()?;
        let anchors = if (flags & ATOM_F_HAS_ANCHORS) != 0 {
            let ac = r.read_len(1)?;
            let mut v = Vec::with_capacity(ac);
            for _ in 0..ac {
                v.push(read_anchor(r)?);
            }
            v
        } else {
            Vec::new()
        };
        let credit = if (flags & ATOM_F_DEFAULT_CREDIT) != 0 {
            CreditStats::default()
        } else {
            read_credit(r)?
        };
        let token_len =
            u16::try_from(r.read_u32()?).map_err(|_| EngineError::CapacityOverflow("token_len"))?;
        let deref_blobs = if (flags & ATOM_F_HAS_BLOBS) != 0 {
            read_pool_vec(r, pool)?
        } else {
            Vec::new()
        };
        let created_at_ms = base_ts.saturating_add(r.read_i64()?);
        let updated_at_ms = if (flags & ATOM_F_UPD_EQ_CREATED) != 0 {
            created_at_ms
        } else {
            created_at_ms.saturating_add(r.read_i64()?)
        };
        if (flags & ATOM_F_HAS_ORIGIN_SESS) != 0 {
            let sess = pool_get(pool, r.read_u32()?)?;
            origin_sessions.insert(atom_id.clone(), sess);
        }
        ep.insert_decoded_atom_fresh(Atom {
            atom_id,
            space_id: a_space_id,
            revision,
            scope,
            kind,
            slot_key,
            subjects,
            body_hash,
            tier,
            status,
            origin_seq,
            verified_seq,
            superseded_by,
            conflict_group,
            anchors,
            credit,
            token_len,
            deref_blobs,
            created_at_ms,
            updated_at_ms,
        });
    }
    Ok((active_count, origin_sessions))
}

fn flag_at(hdr: (u8, Option<&[u8]>), idx: usize) -> u8 {
    if hdr.0 == 2 {
        hdr.1.and_then(|s| s.get(idx).copied()).unwrap_or(0)
    } else {
        hdr.0
    }
}

pub(super) struct DecodedV5Atoms {
    pub(super) space_id: String,
    pub(super) base_ts: i64,
    pub(super) ep: EpistemicState,
    pub(super) all_atom_ids: Vec<String>,
    pub(super) doc_order: Vec<String>,
    pub(super) active_count: usize,
    pub(super) origin_sessions: FxHashMap<String, String>,
    pub(super) custom_edges: Vec<(u32, String, u32, u16)>,
}

pub(super) fn decode_atoms_v5(
    bytes: &[u8],
    redact_mode: RedactMode,
) -> EpistemicResult<DecodedV5Atoms> {
    let mut r = BinaryReader::new(bytes);
    let pool = StrPool::read_borrowed(&mut r)?;
    let space_id = pool_get(&pool, r.read_u32()?)?;
    let head_seq = r.read_u64()?;
    let prefix_epoch = r.read_u32()?;
    let prefix_hash = pool_get(&pool, r.read_u32()?)?;
    let base_ts = r.read_i64()?;

    let mut ep = init_epistemic_meta(
        &space_id,
        head_seq,
        prefix_epoch,
        &prefix_hash,
        base_ts,
        redact_mode,
    );

    let n = r.read_len(0)?;
    let doc_matches_ordered = r.read_u8()?;
    let mut doc_only_ids = Vec::new();
    let doc_indices = if doc_matches_ordered == 1 {
        None
    } else {
        let doc_only_count = r.read_len(1)?;
        doc_only_ids.reserve(doc_only_count);
        for _ in 0..doc_only_count {
            match r.read_u8()? {
                1 => doc_only_ids.push(hex_encode(r.read_exact_slice(12)?)),
                0 => doc_only_ids.push(pool_get(&pool, r.read_u32()?)?),
                t => return Err(EngineError::Codec(format!("invalid v5 doc_only tag {t}")).into()),
            }
        }
        let dlen = r.read_len(1)?;
        Some(read_u32_col(&mut r, dlen)?)
    };

    let cols = V5AtomCols::read(&mut r, &pool, n)?;
    let custom_edges = read_aux_section(&mut r, &pool, base_ts, &mut ep, true)?;
    let u_slot_cnt = r.read_len(1)?;
    let u_slot_lens = read_u32_col(&mut r, u_slot_cnt)?;
    let u_slot_blen = r.read_len(1)?;
    let u_slot_bytes = r.read_exact_slice(u_slot_blen)?;
    let lit_count = r.read_len(1)?;
    let lit_lens = read_u32_col(&mut r, lit_count)?;
    let lit_blen = r.read_len(1)?;
    let lit_bytes = r.read_exact_slice(lit_blen)?;
    r.finish()?;

    let mut ordered_ids = Vec::with_capacity(n);
    let mut unique_lits = Vec::with_capacity(lit_count);
    let mut active_count = 0usize;
    let mut origin_sessions = FxHashMap::default();
    let (mut prev_ctr, mut prev_origin, mut prev_created) = (0u64, 0i64, base_ts);
    let (mut cur, mut i_sc) = ([0usize; 25], [0usize; 4]);

    for i in 0..n {
        let flags = cols.flags.get(i).copied().unwrap_or(0);
        let a_space_id = if (flags & ATOM_F_SAME_SPACE) != 0 {
            space_id.clone()
        } else {
            take_pool(&pool, &cols.extra_spaces, &mut cur[0])?
        };
        let revision = if (flags & ATOM_F_REV_ONE) != 0 {
            1
        } else {
            take_copy(&cols.revisions, &mut cur[1])?
        };
        let mask = cols.scope_masks.get(i).copied().unwrap_or(0);
        if (mask & !0x0F) != 0 {
            return Err(EngineError::Codec(format!("invalid v5 scope mask {mask}")).into());
        }
        let scope = norma_core::ScopeKey {
            workspace: ((mask & 1) != 0)
                .then(|| take_pool(&pool, &cols.scope_cols[0], &mut i_sc[0]))
                .transpose()?,
            repo: ((mask & 2) != 0)
                .then(|| take_pool(&pool, &cols.scope_cols[1], &mut i_sc[1]))
                .transpose()?,
            task: ((mask & 4) != 0)
                .then(|| take_pool(&pool, &cols.scope_cols[2], &mut i_sc[2]))
                .transpose()?,
            session: ((mask & 8) != 0)
                .then(|| take_pool(&pool, &cols.scope_cols[3], &mut i_sc[3]))
                .transpose()?,
        };
        let ktag = cols.kind_tags.get(i).copied().unwrap_or(255);
        let kind = match ktag {
            0..=2 => {
                let subject = take_pool(&pool, &cols.state_subjects, &mut cur[2])?;
                let st_pos = cur[2] - 1;
                let smode = flag_at(cols.slot_hdr, st_pos);
                let slot = if smode == 0 {
                    take_pool(&pool, &cols.state_slot_pools, &mut cur[3])?
                } else {
                    let slen = take_copy(&u_slot_lens, &mut cur[4])? as usize;
                    take_utf8_slice(u_slot_bytes, &mut cur[5], slen)?
                };
                let cbyte = flag_at(cols.card_hdr, st_pos);
                let cardinality = match cbyte {
                    0 => Cardinality::Single,
                    1 => Cardinality::Set,
                    o => return Err(EngineError::Codec(format!("invalid cardinality {o}")).into()),
                };
                let value = match ktag {
                    0 => {
                        let llen = take_copy(&lit_lens, &mut cur[6])? as usize;
                        let s = take_utf8_slice(lit_bytes, &mut cur[7], llen)?;
                        unique_lits.push(s.clone());
                        AtomValue::Literal(s)
                    }
                    1 => {
                        let dup = take_copy(&cols.lit_dup_ids, &mut cur[8])? as usize;
                        AtomValue::Literal(take_clone(&unique_lits, &mut { dup })?)
                    }
                    _ => take_clone(&cols.other_vals, &mut cur[9])?,
                };
                AtomKind::State {
                    subject,
                    slot,
                    cardinality,
                    value,
                }
            }
            3 | 4 => take_clone(&cols.op_guards, &mut cur[10])?,
            o => return Err(EngineError::Codec(format!("invalid v5 kind tag {o}")).into()),
        };

        let body_hash = if (flags & ATOM_F_BODY_DERIVED) != 0 {
            compute_body_hash(&kind)
        } else {
            take_clone(&cols.extra_bhashes, &mut cur[11])?
        };
        let slot_key = if (flags & ATOM_F_SLOT_DERIVED) != 0 {
            compute_slot_key(&a_space_id, &scope, &kind)
        } else {
            take_clone(&cols.extra_skeys, &mut cur[12])?
        };
        let subjects = if (flags & ATOM_F_SUBJ_DERIVED) != 0 {
            extract_subjects(&kind)
        } else {
            take_clone(&cols.extra_subjs, &mut cur[13])?
        };
        let ts_byte = cols.tier_status.get(i).copied().unwrap_or(0);
        let tier = tier_from_u8(ts_byte & 0x0F)?;
        let status = lifecycle_from_u8((ts_byte >> 4) & 0x0F)?;
        if status == LifecycleState::Active {
            active_count = active_count.saturating_add(1);
        }
        prev_origin = prev_origin
            .saturating_add(1)
            .saturating_add(cols.origin_deltas.get(i).copied().unwrap_or(0));
        let origin_seq =
            u64::try_from(prev_origin).map_err(|_| EngineError::CapacityOverflow("origin_seq"))?;
        let verified_seq = if (flags & ATOM_F_VERIFIED_EQ_ORIGIN) != 0 {
            Some(origin_seq)
        } else {
            take_copy(&cols.ver_seqs, &mut cur[14])?
        };
        let superseded_by = ((flags & ATOM_F_HAS_SUPERSEDED) != 0)
            .then(|| take_pool(&pool, &cols.sup_cg.0, &mut cur[15]))
            .transpose()?;
        let conflict_group = ((flags & ATOM_F_HAS_CONFLICT) != 0)
            .then(|| take_pool(&pool, &cols.sup_cg.1, &mut cur[16]))
            .transpose()?;
        let anchors = if (flags & ATOM_F_HAS_ANCHORS) != 0 {
            take_clone(&cols.ancs_col, &mut cur[17])?
        } else {
            Vec::new()
        };
        let credit = if (flags & ATOM_F_DEFAULT_CREDIT) != 0 {
            CreditStats::default()
        } else {
            take_copy(&cols.creds_col, &mut cur[18])?
        };
        let token_len = u16::from_le_bytes([
            cols.tok_bytes.0.get(i).copied().unwrap_or(0),
            cols.tok_bytes.1.get(i).copied().unwrap_or(0),
        ]);
        let deref_blobs = if (flags & ATOM_F_HAS_BLOBS) != 0 {
            take_clone(&cols.blobs_col, &mut cur[19])?
        } else {
            Vec::new()
        };
        prev_created = prev_created.saturating_add(cols.time_deltas.0.get(i).copied().unwrap_or(0));
        let created_at_ms = prev_created;
        let updated_at_ms = if (flags & ATOM_F_UPD_EQ_CREATED) != 0 {
            created_at_ms
        } else {
            created_at_ms.saturating_add(take_copy(&cols.time_deltas.1, &mut cur[20])?)
        };
        let aid_mode = if cols.aid_hdr.0 == 1 {
            0
        } else {
            cols.aid_hdr
                .1
                .and_then(|s| s.get(i).copied())
                .unwrap_or(255)
        };
        let atom_id = match aid_mode {
            0 => {
                let ctr = u64::try_from(
                    i128::from(prev_ctr)
                        + 1
                        + i128::from(take_copy(&cols.aid_ctr_deltas, &mut cur[22])?),
                )
                .map_err(|_| EngineError::CapacityOverflow("v5 atom_id ctr"))?;
                prev_ctr = ctr;
                mint_atom_id_expected(ctr, &a_space_id, &body_hash, created_at_ms)
            }
            1 => {
                let off = cur[23].saturating_mul(12);
                cur[23] += 1;
                hex_encode(cols.aid_hex_bytes.get(off..off + 12).ok_or(
                    EngineError::TruncatedInput {
                        expected: off + 12,
                        actual: cols.aid_hex_bytes.len(),
                    },
                )?)
            }
            2 => take_pool(&pool, &cols.aid_pool_ids, &mut cur[24])?,
            o => return Err(EngineError::Codec(format!("invalid v5 atom_id mode {o}")).into()),
        };
        if (flags & ATOM_F_HAS_ORIGIN_SESS) != 0 {
            origin_sessions.insert(
                atom_id.clone(),
                take_pool(&pool, &cols.origin_sess_col, &mut cur[21])?,
            );
        }
        ordered_ids.push(atom_id.clone());
        ep.insert_decoded_atom_fresh(Atom {
            atom_id,
            space_id: a_space_id,
            revision,
            scope,
            kind,
            slot_key,
            subjects,
            body_hash,
            tier,
            status,
            origin_seq,
            verified_seq,
            superseded_by,
            conflict_group,
            anchors,
            credit,
            token_len,
            deref_blobs,
            created_at_ms,
            updated_at_ms,
        });
    }
    if cur[5] != u_slot_bytes.len() || cur[7] != lit_bytes.len() {
        return Err(EngineError::Codec("v5 text buffer trailing bytes".into()).into());
    }
    let mut all_atom_ids = ordered_ids;
    all_atom_ids.extend(doc_only_ids);
    let doc_order = match doc_indices {
        None => all_atom_ids.get(..n).unwrap_or_default().to_vec(),
        Some(indices) => {
            let mut out = Vec::with_capacity(indices.len());
            for idx in indices {
                out.push(take_clone(&all_atom_ids, &mut { idx as usize })?);
            }
            out
        }
    };
    Ok(DecodedV5Atoms {
        space_id,
        base_ts,
        ep,
        all_atom_ids,
        doc_order,
        active_count,
        origin_sessions,
        custom_edges,
    })
}
