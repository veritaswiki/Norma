#[cfg(test)]
use norma_core::compact_codec::compress_frame_high;
use norma_core::fxhash::FxHashMap;
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, CreditStats, LifecycleState, compute_body_hash,
    compute_slot_key, extract_subjects,
};

#[cfg(test)]
use crate::epistemic::{EpistemicError, EpistemicResult};
use crate::error::{EngineError, EngineResult};
use crate::ledger::atom_codec::write_anchor;
use crate::ledger::codec::{
    BinaryWriter, event_type_to_u8, lifecycle_to_u8, tier_to_u8, witness_to_u8,
};
use crate::ledger::{EventRecord, LedgerOp};
use crate::native_db::space::SpaceState;

#[path = "native_db_codec_dec.rs"]
mod dec;
#[path = "native_db_codec_ev.rs"]
mod ev;
#[path = "native_db_codec_pool.rs"]
mod pool;
#[cfg(test)]
#[path = "native_db_codec_v5_tests.rs"]
mod tests;
#[path = "native_db_codec_v4.rs"]
mod v4;
#[path = "native_db_codec_v6.rs"]
mod v6;

pub(crate) use dec::{decode_space_v2, decode_space_v3_atoms, decode_space_v3_with_events};
pub(crate) use ev::{decode_space_v1, parse_section_header};
use pool::{
    StrPool, hex_decode_12, hex_decode_32_opt, mint_atom_id_expected, mint_event_id_expected,
    pool_get, read_pooled_kind, read_pooled_scope, write_aux_v5, write_pooled_kind,
    write_pooled_val,
};
#[cfg(test)]
use v4::V4_HEADER_SIZE;
use v4::write_payload_v4;
pub(crate) use v4::{
    decode_space_events_into, decode_space_events_slice, decode_space_v4_atoms,
    decode_space_v4_with_events, space_section_contains_atom_id,
};
pub(crate) use v6::{
    SPACE_SECTION_VERSION_V6, SPACE_SECTION_VERSION_V7, decode_space_v6_atoms,
    decode_space_v6_with_events, encode_space_v6_opts, hydrate_v6_recall,
};

pub(crate) const SPACE_SECTION_MAGIC: [u8; 4] = *b"NMPS";
pub(crate) const SPACE_SECTION_VERSION_V2: u16 = 2;
pub(crate) const SPACE_SECTION_VERSION_V3: u16 = 3;
pub(crate) const SPACE_SECTION_VERSION_V4: u16 = 4;
pub(super) const V3_HEADER_SIZE: usize = 18;
pub(super) const V4_FLAGS_LEGACY: u16 = 0;
pub(super) const V4_FLAGS_COLUMNAR_V5: u16 = 1;

pub(super) const ATOM_F_SAME_SPACE: u16 = 1 << 0;
pub(super) const ATOM_F_REV_ONE: u16 = 1 << 1;
pub(super) const ATOM_F_BODY_DERIVED: u16 = 1 << 2;
pub(super) const ATOM_F_SLOT_DERIVED: u16 = 1 << 3;
pub(super) const ATOM_F_SUBJ_DERIVED: u16 = 1 << 4;
pub(super) const ATOM_F_VERIFIED_EQ_ORIGIN: u16 = 1 << 5;
pub(super) const ATOM_F_HAS_SUPERSEDED: u16 = 1 << 6;
pub(super) const ATOM_F_HAS_CONFLICT: u16 = 1 << 7;
pub(super) const ATOM_F_HAS_ANCHORS: u16 = 1 << 8;
pub(super) const ATOM_F_HAS_BLOBS: u16 = 1 << 9;
pub(super) const ATOM_F_UPD_EQ_CREATED: u16 = 1 << 10;
pub(super) const ATOM_F_HAS_ORIGIN_SESS: u16 = 1 << 11;
pub(super) const ATOM_F_DEFAULT_CREDIT: u16 = 1 << 12;

pub(super) const EV_F_SAME_SPACE: u16 = 1 << 0;
pub(super) const EV_F_ID_DERIVED: u16 = 1 << 1;
pub(super) const EV_F_ATOM_IDX: u16 = 1 << 2;
pub(super) const EV_F_HAS_EXP_REV: u16 = 1 << 3;
pub(super) const EV_F_REV_ONE: u16 = 1 << 4;
pub(super) const EV_F_READ_CUT_ZERO: u16 = 1 << 5;
pub(super) const EV_F_HAS_PARENTS: u16 = 1 << 6;
pub(super) const EV_F_SELF_REF_OP: u16 = 1 << 7;
pub(super) const EV_F_TS_EQ_PREV: u16 = 1 << 8;
pub(super) const EV_F_COMPACT_PAYLOAD: u16 = 1 << 9;
pub(super) const EV_F_ATOM_IDX_NEXT: u16 = 1 << 10;
pub(super) const EV_F_EVREF_UNIQUE: u16 = 1 << 11;

fn append_bytes(w: &mut BinaryWriter, data: &[u8]) {
    for &b in data {
        w.write_u8(b);
    }
}

fn write_byte_flag_col(w: &mut BinaryWriter, vals: &[u8]) {
    if vals.is_empty() {
        return;
    }
    let first = vals[0];
    if (first == 0 || first == 1) && vals.iter().all(|&b| b == first) {
        w.write_u8(first);
    } else {
        w.write_u8(2);
        append_bytes(w, vals);
    }
}

#[cfg(test)]
pub(crate) fn encode_space_v4(space: &SpaceState) -> EpistemicResult<Vec<u8>> {
    let meta = space
        .epistemic
        .spaces()
        .get(&space.space_id)
        .ok_or_else(|| EpistemicError::NotFound {
            entity: "space",
            id: space.space_id.clone(),
        })?;
    let mut ordered_atoms: Vec<&Atom> = space.epistemic.atoms().values().collect();
    ordered_atoms.sort_by(|a, b| {
        a.origin_seq
            .cmp(&b.origin_seq)
            .then_with(|| a.atom_id.cmp(&b.atom_id))
    });
    let mut atom_idx_map: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(ordered_atoms.len(), Default::default());
    for (i, atom) in ordered_atoms.iter().enumerate() {
        let idx = u32::try_from(i).map_err(|_| EngineError::CapacityOverflow("atom_idx"))?;
        atom_idx_map.insert(atom.atom_id.as_str(), idx);
    }
    let mut doc_only_ids: Vec<&str> = Vec::new();
    for aid in &space.doc_to_atom {
        if !atom_idx_map.contains_key(aid.as_str()) {
            let idx = u32::try_from(ordered_atoms.len().saturating_add(doc_only_ids.len()))
                .map_err(|_| EngineError::CapacityOverflow("atom_idx"))?;
            doc_only_ids.push(aid.as_str());
            atom_idx_map.insert(aid.as_str(), idx);
        }
    }

    let atoms_comp = {
        let atoms_raw = encode_atoms_v5(space, meta, &ordered_atoms, &atom_idx_map, &doc_only_ids)?;
        compress_frame_high(&atoms_raw)
    };

    let ev_count = space.epistemic.ledger().len() as u64;
    let events_comp = if ev_count == 0 {
        Vec::new()
    } else {
        let events_raw = encode_events_v5(space, &atom_idx_map, meta.created_at_ms)?;
        compress_frame_high(&events_raw)
    };

    let atoms_comp_len = u32::try_from(atoms_comp.len())
        .map_err(|_| EngineError::CapacityOverflow("v5 atoms_comp_len"))?;
    let events_comp_len = u32::try_from(events_comp.len())
        .map_err(|_| EngineError::CapacityOverflow("v5 events_comp_len"))?;

    let mut out = Vec::with_capacity(V4_HEADER_SIZE + atoms_comp.len() + events_comp.len());
    out.extend_from_slice(&SPACE_SECTION_MAGIC);
    out.extend_from_slice(&SPACE_SECTION_VERSION_V4.to_le_bytes());
    out.extend_from_slice(&V4_FLAGS_COLUMNAR_V5.to_le_bytes());
    out.extend_from_slice(&atoms_comp_len.to_le_bytes());
    out.extend_from_slice(&events_comp_len.to_le_bytes());
    out.extend_from_slice(&ev_count.to_le_bytes());
    out.extend_from_slice(&atoms_comp);
    out.extend_from_slice(&events_comp);
    Ok(out)
}

pub(super) fn encode_atoms_v5(
    space: &SpaceState,
    meta: &crate::epistemic::SpaceMeta,
    ordered_atoms: &[&Atom],
    atom_idx_map: &FxHashMap<&str, u32>,
    doc_only_ids: &[&str],
) -> EngineResult<Vec<u8>> {
    let n = ordered_atoms.len();
    let mut pool = StrPool::new();
    let space_pool_id = pool.intern(&meta.space_id)?;
    let prefix_hash_id = pool.intern(&meta.prefix_hash)?;

    let mut slot_counts: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(n.min(4096), Default::default());
    for atom in ordered_atoms {
        if let AtomKind::State { slot, .. } = &atom.kind {
            let e = slot_counts.entry(slot.as_str()).or_insert(0);
            *e = e.saturating_add(1);
        }
    }

    let doc_matches_ordered = doc_only_ids.is_empty()
        && space.doc_to_atom.len() == n
        && space
            .doc_to_atom
            .iter()
            .zip(ordered_atoms)
            .all(|(d, a)| d == &a.atom_id);

    let mut hdr_w = BinaryWriter::with_capacity(doc_only_ids.len().saturating_mul(16) + 64);
    hdr_w.write_u32(space_pool_id);
    hdr_w.write_u64(meta.head_seq);
    hdr_w.write_u32(meta.prefix_epoch);
    hdr_w.write_u32(prefix_hash_id);
    hdr_w.write_i64(meta.created_at_ms);
    hdr_w.write_len(n)?;
    hdr_w.write_u8(u8::from(doc_matches_ordered));
    if !doc_matches_ordered {
        hdr_w.write_len(doc_only_ids.len())?;
        for &aid in doc_only_ids {
            if let Some(raw12) = hex_decode_12(aid) {
                hdr_w.write_u8(1);
                append_bytes(&mut hdr_w, &raw12);
            } else {
                hdr_w.write_u8(0);
                hdr_w.write_u32(pool.intern(aid)?);
            }
        }
        hdr_w.write_len(space.doc_to_atom.len())?;
        for aid in &space.doc_to_atom {
            let idx = *atom_idx_map
                .get(aid.as_str())
                .ok_or_else(|| EngineError::Codec("missing doc atom_idx".into()))?;
            hdr_w.write_u32(idx);
        }
    }

    let mut aid_modes = Vec::with_capacity(n);
    let (mut flags_lo, mut flags_hi) = (Vec::with_capacity(n), Vec::with_capacity(n));
    let (mut scope_masks, mut kind_tags) = (Vec::with_capacity(n), Vec::with_capacity(n));
    let (mut tier_status, mut tok_lo, mut tok_hi) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    let (mut slot_modes, mut cards) = (Vec::with_capacity(n), Vec::with_capacity(n));

    let mut extra_spaces = BinaryWriter::with_capacity(32);
    let mut revisions = BinaryWriter::with_capacity(32);
    let (mut ws_col, mut repo_col, mut task_col, mut sess_col) = (
        BinaryWriter::with_capacity(64),
        BinaryWriter::with_capacity(64),
        BinaryWriter::with_capacity(64),
        BinaryWriter::with_capacity(128),
    );
    let mut state_subjects = BinaryWriter::with_capacity(n.saturating_mul(2));
    let mut state_slot_pools = BinaryWriter::with_capacity(256);
    let mut lit_dup_ids = BinaryWriter::with_capacity(64);
    let mut other_vals = BinaryWriter::with_capacity(128);
    let mut op_guards = BinaryWriter::with_capacity(64);
    let mut extra_bhashes = BinaryWriter::with_capacity(64);
    let mut extra_skeys = BinaryWriter::with_capacity(64);
    let mut extra_subjs = BinaryWriter::with_capacity(64);
    let mut origin_deltas = BinaryWriter::with_capacity(n);
    let mut ver_seqs = BinaryWriter::with_capacity(64);
    let mut sup_col = BinaryWriter::with_capacity(64);
    let mut cg_col = BinaryWriter::with_capacity(64);
    let mut ancs_col = BinaryWriter::with_capacity(64);
    let mut creds_col = BinaryWriter::with_capacity(64);
    let mut blobs_col = BinaryWriter::with_capacity(64);
    let mut created_deltas = BinaryWriter::with_capacity(n.saturating_mul(2));
    let mut upd_deltas = BinaryWriter::with_capacity(64);
    let mut aid_ctr_deltas = BinaryWriter::with_capacity(n);
    let mut aid_hex_bytes = Vec::new();
    let mut aid_pool_ids = BinaryWriter::with_capacity(32);
    let mut origin_sess_col = BinaryWriter::with_capacity(n.saturating_mul(2));

    let mut u_slot_lens = BinaryWriter::with_capacity(n);
    let mut u_slot_count = 0usize;
    let mut u_slot_bytes = Vec::with_capacity(n.saturating_mul(10));
    let mut lit_lens = BinaryWriter::with_capacity(n.saturating_mul(2));
    let mut lit_count = 0usize;
    let mut lit_bytes = Vec::with_capacity(n.saturating_mul(64));
    let mut seen_lits: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(n.min(4096), Default::default());

    let (mut prev_ctr, mut prev_origin, mut prev_created) = (0u64, 0i64, meta.created_at_ms);

    for atom in ordered_atoms {
        let mut flags = 0u16;
        if atom.space_id == space.space_id {
            flags |= ATOM_F_SAME_SPACE;
        } else {
            extra_spaces.write_u32(pool.intern(&atom.space_id)?);
        }
        if atom.revision == 1 {
            flags |= ATOM_F_REV_ONE;
        } else {
            revisions.write_u64(atom.revision);
        }

        let smask = u8::from(atom.scope.workspace.is_some())
            | (u8::from(atom.scope.repo.is_some()) << 1)
            | (u8::from(atom.scope.task.is_some()) << 2)
            | (u8::from(atom.scope.session.is_some()) << 3);
        scope_masks.push(smask);
        if let Some(ref v) = atom.scope.workspace {
            ws_col.write_u32(pool.intern(v)?);
        }
        if let Some(ref v) = atom.scope.repo {
            repo_col.write_u32(pool.intern(v)?);
        }
        if let Some(ref v) = atom.scope.task {
            task_col.write_u32(pool.intern(v)?);
        }
        if let Some(ref v) = atom.scope.session {
            sess_col.write_u32(pool.intern(v)?);
        }

        match &atom.kind {
            AtomKind::State {
                subject,
                slot,
                cardinality,
                value,
            } => {
                state_subjects.write_u32(pool.intern(subject)?);
                if slot_counts.get(slot.as_str()).copied().unwrap_or(0) > 1 {
                    slot_modes.push(0);
                    state_slot_pools.write_u32(pool.intern(slot)?);
                } else {
                    slot_modes.push(1);
                    u_slot_lens.write_len(slot.len())?;
                    u_slot_bytes.extend_from_slice(slot.as_bytes());
                    u_slot_count += 1;
                }
                cards.push(u8::from(matches!(cardinality, Cardinality::Set)));
                match value {
                    AtomValue::Literal(s) => {
                        if let Some(&idx) = seen_lits.get(s.as_str()) {
                            kind_tags.push(1);
                            lit_dup_ids.write_u32(idx);
                        } else {
                            let idx = u32::try_from(lit_count)
                                .map_err(|_| EngineError::CapacityOverflow("v5 lit_idx"))?;
                            seen_lits.insert(s.as_str(), idx);
                            kind_tags.push(0);
                            lit_lens.write_len(s.len())?;
                            lit_bytes.extend_from_slice(s.as_bytes());
                            lit_count += 1;
                        }
                    }
                    other => {
                        kind_tags.push(2);
                        write_pooled_val(&mut other_vals, other, &mut pool, 0)?;
                    }
                }
            }
            AtomKind::Operator { .. } => {
                kind_tags.push(3);
                write_pooled_kind(&mut op_guards, &atom.kind, &mut pool)?;
            }
            AtomKind::Guard { .. } => {
                kind_tags.push(4);
                write_pooled_kind(&mut op_guards, &atom.kind, &mut pool)?;
            }
        }

        if compute_body_hash(&atom.kind) == atom.body_hash {
            flags |= ATOM_F_BODY_DERIVED;
        } else if let Some(raw32) = hex_decode_32_opt(&atom.body_hash) {
            extra_bhashes.write_u8(1);
            extra_bhashes.write_fixed32(&raw32);
        } else {
            extra_bhashes.write_u8(0);
            extra_bhashes.write_str(&atom.body_hash)?;
        }
        if compute_slot_key(&atom.space_id, &atom.scope, &atom.kind) == atom.slot_key {
            flags |= ATOM_F_SLOT_DERIVED;
        } else {
            extra_skeys.write_opt_str(atom.slot_key.as_deref())?;
        }
        if extract_subjects(&atom.kind) == atom.subjects {
            flags |= ATOM_F_SUBJ_DERIVED;
        } else {
            extra_subjs.write_len(atom.subjects.len())?;
            for s in &atom.subjects {
                extra_subjs.write_u32(pool.intern(s)?);
            }
        }

        tier_status
            .push((tier_to_u8(atom.tier) & 0x0F) | ((lifecycle_to_u8(atom.status) & 0x0F) << 4));
        let orig_i64 = i64::try_from(atom.origin_seq)
            .map_err(|_| EngineError::CapacityOverflow("origin_seq"))?;
        origin_deltas.write_i64(orig_i64.saturating_sub(prev_origin).saturating_sub(1));
        prev_origin = orig_i64;

        if atom.verified_seq == Some(atom.origin_seq) {
            flags |= ATOM_F_VERIFIED_EQ_ORIGIN;
        } else {
            ver_seqs.write_opt_u64(atom.verified_seq);
        }
        if let Some(ref sup) = atom.superseded_by {
            flags |= ATOM_F_HAS_SUPERSEDED;
            sup_col.write_u32(pool.intern(sup)?);
        }
        if let Some(ref cg) = atom.conflict_group {
            flags |= ATOM_F_HAS_CONFLICT;
            cg_col.write_u32(pool.intern(cg)?);
        }
        if !atom.anchors.is_empty() {
            flags |= ATOM_F_HAS_ANCHORS;
            ancs_col.write_len(atom.anchors.len())?;
            for a in &atom.anchors {
                write_anchor(&mut ancs_col, a)?;
            }
        }
        if atom.credit == CreditStats::default() {
            flags |= ATOM_F_DEFAULT_CREDIT;
        } else {
            creds_col.write_u32(atom.credit.alpha_milli);
            creds_col.write_u32(atom.credit.beta_milli);
            creds_col.write_u32(atom.credit.exposures);
            creds_col.write_u32(atom.credit.citations);
            creds_col.write_u32(atom.credit.ghost_exposures);
            creds_col.write_u64(atom.credit.last_outcome_seq);
        }
        let tbytes = atom.token_len.to_le_bytes();
        tok_lo.push(tbytes[0]);
        tok_hi.push(tbytes[1]);
        if !atom.deref_blobs.is_empty() {
            flags |= ATOM_F_HAS_BLOBS;
            blobs_col.write_len(atom.deref_blobs.len())?;
            for b in &atom.deref_blobs {
                blobs_col.write_u32(pool.intern(b)?);
            }
        }
        created_deltas.write_i64(atom.created_at_ms.saturating_sub(prev_created));
        prev_created = atom.created_at_ms;
        if atom.updated_at_ms == atom.created_at_ms {
            flags |= ATOM_F_UPD_EQ_CREATED;
        } else {
            upd_deltas.write_i64(atom.updated_at_ms.saturating_sub(atom.created_at_ms));
        }

        let matched_ctr = [
            prev_ctr.saturating_add(1),
            atom.origin_seq,
            prev_ctr.saturating_add(2),
            prev_ctr.saturating_add(3),
            prev_ctr.saturating_add(4),
        ]
        .into_iter()
        .find(|&c| {
            c > 0
                && mint_atom_id_expected(c, &atom.space_id, &atom.body_hash, atom.created_at_ms)
                    == atom.atom_id
        });
        if let Some(c) = matched_ctr {
            let delta = i64::try_from(i128::from(c) - i128::from(prev_ctr) - 1)
                .map_err(|_| EngineError::CapacityOverflow("v5 atom_id ctr delta"))?;
            aid_modes.push(0);
            aid_ctr_deltas.write_i64(delta);
            prev_ctr = c;
        } else if let Some(raw12) = hex_decode_12(&atom.atom_id) {
            aid_modes.push(1);
            aid_hex_bytes.extend_from_slice(&raw12);
        } else {
            aid_modes.push(2);
            aid_pool_ids.write_u32(pool.intern(&atom.atom_id)?);
        }

        if atom
            .scope
            .session
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            let resolved = space.resolve_atom_session(atom);
            if resolved != "default" {
                flags |= ATOM_F_HAS_ORIGIN_SESS;
                origin_sess_col.write_u32(pool.intern(&resolved)?);
            }
        }
        let fb = flags.to_le_bytes();
        flags_lo.push(fb[0]);
        flags_hi.push(fb[1]);
    }

    let mut aux_w = BinaryWriter::with_capacity(256);
    write_aux_v5(&mut aux_w, space, meta.created_at_ms, &mut pool)?;

    let mut col_w = BinaryWriter::with_capacity(n.saturating_mul(24) + 256);
    if aid_modes.iter().all(|&m| m == 0) {
        col_w.write_u8(1);
    } else {
        col_w.write_u8(0);
        append_bytes(&mut col_w, &aid_modes);
    }
    append_bytes(&mut col_w, &flags_lo);
    append_bytes(&mut col_w, &flags_hi);
    append_bytes(&mut col_w, &scope_masks);
    append_bytes(&mut col_w, &kind_tags);
    append_bytes(&mut col_w, &tier_status);
    append_bytes(&mut col_w, &tok_lo);
    append_bytes(&mut col_w, &tok_hi);
    write_byte_flag_col(&mut col_w, &slot_modes);
    write_byte_flag_col(&mut col_w, &cards);

    let mut pool_fin = BinaryWriter::with_capacity(pool.len().saturating_mul(16) + 32);
    pool.write_to(&mut pool_fin)?;
    let pool_bytes = pool_fin.into_bytes();
    let mut out =
        Vec::with_capacity(pool_bytes.len() + lit_bytes.len() + n.saturating_mul(32) + 512);
    out.extend_from_slice(&pool_bytes);
    out.extend_from_slice(&hdr_w.into_bytes());
    out.extend_from_slice(&col_w.into_bytes());
    for part in [
        extra_spaces,
        revisions,
        ws_col,
        repo_col,
        task_col,
        sess_col,
        state_subjects,
        state_slot_pools,
        lit_dup_ids,
        other_vals,
        op_guards,
        extra_bhashes,
        extra_skeys,
        extra_subjs,
        origin_deltas,
        ver_seqs,
        sup_col,
        cg_col,
        ancs_col,
        creds_col,
        blobs_col,
        created_deltas,
        upd_deltas,
        aid_ctr_deltas,
    ] {
        out.extend_from_slice(&part.into_bytes());
    }
    out.extend_from_slice(&aid_hex_bytes);
    out.extend_from_slice(&aid_pool_ids.into_bytes());
    out.extend_from_slice(&origin_sess_col.into_bytes());
    out.extend_from_slice(&aux_w.into_bytes());

    let mut tail_w = BinaryWriter::with_capacity(u_slot_bytes.len() + lit_bytes.len() + n * 4 + 32);
    tail_w.write_len(u_slot_count)?;
    out.extend_from_slice(&tail_w.into_bytes());
    out.extend_from_slice(&u_slot_lens.into_bytes());
    let mut u_len_w = BinaryWriter::with_capacity(16);
    u_len_w.write_bytes(&u_slot_bytes)?;
    u_len_w.write_len(lit_count)?;
    out.extend_from_slice(&u_len_w.into_bytes());
    out.extend_from_slice(&lit_lens.into_bytes());
    let mut l_hdr_w = BinaryWriter::with_capacity(16);
    l_hdr_w.write_len(lit_bytes.len())?;
    out.extend_from_slice(&l_hdr_w.into_bytes());
    out.extend_from_slice(&lit_bytes);
    Ok(out)
}

pub(super) fn encode_events_v5(
    space: &SpaceState,
    atom_idx_map: &FxHashMap<&str, u32>,
    base_ts: i64,
) -> EngineResult<Vec<u8>> {
    let events = space.epistemic.ledger().records();
    let m = events.len();
    let mut ev_pool = StrPool::new();
    let mut evref_counts: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(m.min(4096), Default::default());
    for ev in events {
        let e = evref_counts.entry(ev.evidence_ref.as_str()).or_insert(0);
        *e = e.saturating_add(1);
    }

    let (mut ef_lo, mut ef_hi) = (Vec::with_capacity(m), Vec::with_capacity(m));
    let mut kw_col = Vec::with_capacity(m);
    let mut ev_spaces = BinaryWriter::with_capacity(32);
    let mut ev_ids = BinaryWriter::with_capacity(32);
    let mut atom_idxs = BinaryWriter::with_capacity(64);
    let mut atom_strs = BinaryWriter::with_capacity(64);
    let (mut harnesses, mut agents, mut sessions) = (
        BinaryWriter::with_capacity(m),
        BinaryWriter::with_capacity(m),
        BinaryWriter::with_capacity(m),
    );
    let mut read_cuts = BinaryWriter::with_capacity(32);
    let mut exp_revs = BinaryWriter::with_capacity(32);
    let mut res_revs = BinaryWriter::with_capacity(32);
    let mut evrefs_pool = BinaryWriter::with_capacity(m);
    let mut parents_col = BinaryWriter::with_capacity(64);
    let mut self_statuses = Vec::with_capacity(m);
    let mut payloads = BinaryWriter::with_capacity(128);
    let mut ts_deltas = BinaryWriter::with_capacity(m);
    let mut u_evref_lens = BinaryWriter::with_capacity(m);
    let mut u_evref_cnt = 0usize;
    let mut u_evref_bytes = Vec::with_capacity(m.saturating_mul(12));

    let mut prev_ev_ts = base_ts;
    let mut expected_aidx = 0u32;

    for ev in events {
        let mut ef = 0u16;
        if ev.space_id == space.space_id {
            ef |= EV_F_SAME_SPACE;
        } else {
            ev_spaces.write_u32(ev_pool.intern(&ev.space_id)?);
        }
        if ev.event_id
            == mint_event_id_expected(ev.event_seq, &ev.space_id, &ev.atom_id, ev.created_at_ms)
        {
            ef |= EV_F_ID_DERIVED;
        } else {
            ev_ids.write_str(&ev.event_id)?;
        }
        match atom_idx_map.get(ev.atom_id.as_str()).copied() {
            Some(aidx) if aidx == expected_aidx => {
                ef |= EV_F_ATOM_IDX_NEXT;
                expected_aidx = expected_aidx.saturating_add(1);
            }
            Some(aidx) => {
                ef |= EV_F_ATOM_IDX;
                atom_idxs.write_u32(aidx);
                expected_aidx = aidx.saturating_add(1);
            }
            None => atom_strs.write_str(&ev.atom_id)?,
        }
        kw_col.push(
            (event_type_to_u8(ev.event_kind) & 0x0F)
                | ((witness_to_u8(ev.witness_kind) & 0x0F) << 4),
        );
        harnesses.write_u32(ev_pool.intern(&ev.actor_harness)?);
        agents.write_u32(ev_pool.intern(&ev.actor_agent)?);
        sessions.write_u32(ev_pool.intern(&ev.session_id)?);
        if ev.read_cut_seq == 0 {
            ef |= EV_F_READ_CUT_ZERO;
        } else {
            read_cuts.write_u64(ev.read_cut_seq);
        }
        if let Some(er) = ev.expected_rev {
            ef |= EV_F_HAS_EXP_REV;
            exp_revs.write_u64(er);
        }
        if ev.resulting_rev == 1 {
            ef |= EV_F_REV_ONE;
        } else {
            res_revs.write_u64(ev.resulting_rev);
        }
        if evref_counts
            .get(ev.evidence_ref.as_str())
            .copied()
            .unwrap_or(0)
            > 1
        {
            evrefs_pool.write_u32(ev_pool.intern(&ev.evidence_ref)?);
        } else {
            ef |= EV_F_EVREF_UNIQUE;
            u_evref_lens.write_len(ev.evidence_ref.len())?;
            u_evref_bytes.extend_from_slice(ev.evidence_ref.as_bytes());
            u_evref_cnt += 1;
        }
        if !ev.causal_parents.is_empty() {
            ef |= EV_F_HAS_PARENTS;
            parents_col.write_len(ev.causal_parents.len())?;
            for &cp in &ev.causal_parents {
                parents_col.write_u64(cp);
            }
        }
        if let Some(st) = check_self_ref_op(ev, space) {
            ef |= EV_F_SELF_REF_OP;
            self_statuses.push(lifecycle_to_u8(st));
        } else {
            ef |= EV_F_COMPACT_PAYLOAD;
            write_payload_v4(
                &mut payloads,
                ev,
                space,
                atom_idx_map,
                base_ts,
                &mut ev_pool,
            )?;
        }
        if ev.created_at_ms == prev_ev_ts {
            ef |= EV_F_TS_EQ_PREV;
        } else {
            ts_deltas.write_i64(ev.created_at_ms.saturating_sub(prev_ev_ts));
            prev_ev_ts = ev.created_at_ms;
        }
        let fb = ef.to_le_bytes();
        ef_lo.push(fb[0]);
        ef_hi.push(fb[1]);
    }

    let mut pool_w = BinaryWriter::with_capacity(ev_pool.len().saturating_mul(16) + 16);
    ev_pool.write_to(&mut pool_w)?;
    let mut hdr_w = BinaryWriter::with_capacity(m.saturating_mul(3) + 16);
    hdr_w.write_len(m)?;
    append_bytes(&mut hdr_w, &ef_lo);
    append_bytes(&mut hdr_w, &ef_hi);
    append_bytes(&mut hdr_w, &kw_col);

    let mut out = Vec::with_capacity(m.saturating_mul(16) + u_evref_bytes.len() + 256);
    out.extend_from_slice(&pool_w.into_bytes());
    out.extend_from_slice(&hdr_w.into_bytes());
    for part in [
        ev_spaces,
        ev_ids,
        atom_idxs,
        atom_strs,
        harnesses,
        agents,
        sessions,
        read_cuts,
        exp_revs,
        res_revs,
        evrefs_pool,
        parents_col,
    ] {
        out.extend_from_slice(&part.into_bytes());
    }
    out.extend_from_slice(&self_statuses);
    out.extend_from_slice(&ts_deltas.into_bytes());
    let mut tail_w = BinaryWriter::with_capacity(16);
    tail_w.write_len(u_evref_cnt)?;
    out.extend_from_slice(&tail_w.into_bytes());
    out.extend_from_slice(&u_evref_lens.into_bytes());
    let mut ub_w = BinaryWriter::with_capacity(u_evref_bytes.len() + 16);
    ub_w.write_bytes(&u_evref_bytes)?;
    out.extend_from_slice(&ub_w.into_bytes());
    out.extend_from_slice(&payloads.into_bytes());
    Ok(out)
}

fn check_self_ref_op(ev: &EventRecord, space: &SpaceState) -> Option<LifecycleState> {
    if ev.payload.frame_id.is_some() || ev.payload.note.is_some() || ev.payload.ops.len() != 1 {
        return None;
    }
    if let Some(LedgerOp::UpsertAtomRef {
        atom_id,
        space_id,
        body_hash,
        revision,
        status,
        blob_ids,
    }) = ev.payload.ops.first()
        && atom_id == &ev.atom_id
        && space_id == &ev.space_id
        && *revision == ev.resulting_rev
        && blob_ids.is_empty()
        && let Some(atom) = space.epistemic.get_atom(atom_id)
        && &atom.body_hash == body_hash
    {
        return Some(*status);
    }
    None
}
