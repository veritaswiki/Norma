use norma_core::Atom;
use norma_core::compact_codec::deserialize_compact_json;
use norma_core::json::{ToJson, to_json_string};

use crate::epistemic::{AssertRequest, EpistemicResult};
use crate::error::EngineError;
use crate::ledger::EventRecord;
use crate::ledger::atom_codec::{
    read_anchor, read_atom_kind, read_scope, write_anchor, write_atom_kind, write_scope,
};
use crate::ledger::codec::{BinaryReader, BinaryWriter, witness_from_u8, witness_to_u8};

const REQ_F_READ_CUT_MAX: u16 = 1 << 0;
const REQ_F_READ_CUT_VAL: u16 = 1 << 1;
const REQ_F_CUSTOM_ID: u16 = 1 << 2;
const REQ_F_NOW_MS: u16 = 1 << 3;
const REQ_F_DEREF_BLOBS: u16 = 1 << 4;
const REQ_F_ANCHORS: u16 = 1 << 5;
const REQ_F_FRAME_ID: u16 = 1 << 6;
const REQ_F_CAUSAL_PARENTS: u16 = 1 << 7;
const REQ_F_CORROB_SOURCES: u16 = 1 << 8;
const REQ_F_UPDATE_ID: u16 = 1 << 9;
const REQ_F_EXPECTED_REV: u16 = 1 << 10;
const REQ_F_SUPERSEDES_ID: u16 = 1 << 11;
const REQ_F_OVERRIDE_SUP: u16 = 1 << 12;
const REQ_F_IDEM_KEY: u16 = 1 << 13;

pub(crate) fn can_encode_committed_without_clone(req: &AssertRequest) -> bool {
    req.frame_id.is_none()
        && req.corroboration_sources.is_empty()
        && req.update_atom_id.is_none()
        && req.expected_rev.is_none()
        && req.supersedes_id.is_none()
        && !req.override_supersession
        && req.attribution_verdict.is_none()
        && req.learning_edge.is_none()
        && req.idempotency_key.is_none()
}

pub(crate) fn write_committed_assert_bin(
    w: &mut BinaryWriter,
    atom: &Atom,
    ev: &EventRecord,
    include_custom_id: bool,
) -> EpistemicResult<()> {
    w.write_u8(2);
    let mut flags = REQ_F_NOW_MS;
    if ev.read_cut_seq == u64::MAX {
        flags |= REQ_F_READ_CUT_MAX;
    } else if ev.read_cut_seq != 0 {
        flags |= REQ_F_READ_CUT_VAL;
    }
    if include_custom_id {
        flags |= REQ_F_CUSTOM_ID;
    }
    if !atom.deref_blobs.is_empty() {
        flags |= REQ_F_DEREF_BLOBS;
    }
    if !atom.anchors.is_empty() {
        flags |= REQ_F_ANCHORS;
    }
    if !ev.causal_parents.is_empty() {
        flags |= REQ_F_CAUSAL_PARENTS;
    }
    w.write_u16_le(flags);
    w.write_str(&atom.space_id)?;
    write_scope(w, &atom.scope)?;
    write_atom_kind(w, &atom.kind)?;
    w.write_u8(witness_to_u8(ev.witness_kind));
    w.write_str(&ev.evidence_ref)?;
    w.write_str(&ev.actor_harness)?;
    w.write_str(&ev.actor_agent)?;
    w.write_str(&ev.session_id)?;
    if (flags & REQ_F_READ_CUT_VAL) != 0 {
        w.write_u64(ev.read_cut_seq);
    }
    if include_custom_id {
        w.write_str(&atom.atom_id)?;
    }
    w.write_i64(atom.updated_at_ms);
    if !atom.deref_blobs.is_empty() {
        w.write_str_vec(&atom.deref_blobs)?;
    }
    if !atom.anchors.is_empty() {
        w.write_len(atom.anchors.len())?;
        for a in &atom.anchors {
            write_anchor(w, a)?;
        }
    }
    if !ev.causal_parents.is_empty() {
        w.write_len(ev.causal_parents.len())?;
        for &p in &ev.causal_parents {
            w.write_u64(p);
        }
    }
    Ok(())
}

pub(crate) fn write_assert_req_bin(
    w: &mut BinaryWriter,
    req: &AssertRequest,
) -> EpistemicResult<()> {
    if req.attribution_verdict.is_some() || req.learning_edge.is_some() {
        w.write_u8(0);
        let json = to_json_string(&req.to_json());
        w.write_str(&json)?;
        return Ok(());
    }
    w.write_u8(2);
    let mut flags = 0u16;
    if req.read_cut_seq == u64::MAX {
        flags |= REQ_F_READ_CUT_MAX;
    } else if req.read_cut_seq != 0 {
        flags |= REQ_F_READ_CUT_VAL;
    }
    if req.custom_atom_id.is_some() {
        flags |= REQ_F_CUSTOM_ID;
    }
    if req.now_ms.is_some() {
        flags |= REQ_F_NOW_MS;
    }
    if !req.deref_blobs.is_empty() {
        flags |= REQ_F_DEREF_BLOBS;
    }
    if !req.anchors.is_empty() {
        flags |= REQ_F_ANCHORS;
    }
    if req.frame_id.is_some() {
        flags |= REQ_F_FRAME_ID;
    }
    if !req.causal_parents.is_empty() {
        flags |= REQ_F_CAUSAL_PARENTS;
    }
    if !req.corroboration_sources.is_empty() {
        flags |= REQ_F_CORROB_SOURCES;
    }
    if req.update_atom_id.is_some() {
        flags |= REQ_F_UPDATE_ID;
    }
    if req.expected_rev.is_some() {
        flags |= REQ_F_EXPECTED_REV;
    }
    if req.supersedes_id.is_some() {
        flags |= REQ_F_SUPERSEDES_ID;
    }
    if req.override_supersession {
        flags |= REQ_F_OVERRIDE_SUP;
    }
    if req.idempotency_key.is_some() {
        flags |= REQ_F_IDEM_KEY;
    }
    w.write_u16_le(flags);
    w.write_str(&req.space_id)?;
    write_scope(w, &req.scope)?;
    write_atom_kind(w, &req.kind)?;
    w.write_u8(witness_to_u8(req.witness_kind));
    w.write_str(&req.evidence_ref)?;
    w.write_str(&req.actor_harness)?;
    w.write_str(&req.actor_agent)?;
    w.write_str(&req.session_id)?;
    if (flags & REQ_F_READ_CUT_VAL) != 0 {
        w.write_u64(req.read_cut_seq);
    }
    if let Some(ref cid) = req.custom_atom_id {
        w.write_str(cid)?;
    }
    if let Some(ts) = req.now_ms {
        w.write_i64(ts);
    }
    if !req.deref_blobs.is_empty() {
        w.write_str_vec(&req.deref_blobs)?;
    }
    if !req.anchors.is_empty() {
        w.write_len(req.anchors.len())?;
        for a in &req.anchors {
            write_anchor(w, a)?;
        }
    }
    if let Some(ref fid) = req.frame_id {
        w.write_str(fid)?;
    }
    if !req.causal_parents.is_empty() {
        w.write_len(req.causal_parents.len())?;
        for &p in &req.causal_parents {
            w.write_u64(p);
        }
    }
    if !req.corroboration_sources.is_empty() {
        w.write_len(req.corroboration_sources.len())?;
        for &s in &req.corroboration_sources {
            w.write_u64(s);
        }
    }
    if let Some(ref uid) = req.update_atom_id {
        w.write_str(uid)?;
    }
    if let Some(er) = req.expected_rev {
        w.write_u64(er);
    }
    if let Some(ref sid) = req.supersedes_id {
        w.write_str(sid)?;
    }
    if let Some(ref ik) = req.idempotency_key {
        w.write_str(ik)?;
    }
    Ok(())
}

pub(crate) fn read_assert_req_bin(r: &mut BinaryReader<'_>) -> EpistemicResult<AssertRequest> {
    match r.read_u8()? {
        2 => {
            let flags = r.read_u16_le()?;
            let space_id = r.read_str()?;
            let scope = read_scope(r)?;
            let kind = read_atom_kind(r)?;
            let witness_kind = witness_from_u8(r.read_u8()?)?;
            let evidence_ref = r.read_str()?;
            let actor_harness = r.read_str()?;
            let actor_agent = r.read_str()?;
            let session_id = r.read_str()?;
            let read_cut_seq = if (flags & REQ_F_READ_CUT_MAX) != 0 {
                u64::MAX
            } else if (flags & REQ_F_READ_CUT_VAL) != 0 {
                r.read_u64()?
            } else {
                0
            };
            let custom_atom_id = ((flags & REQ_F_CUSTOM_ID) != 0)
                .then(|| r.read_str())
                .transpose()?;
            let now_ms = ((flags & REQ_F_NOW_MS) != 0)
                .then(|| r.read_i64())
                .transpose()?;
            let deref_blobs = if (flags & REQ_F_DEREF_BLOBS) != 0 {
                r.read_str_vec()?
            } else {
                Vec::new()
            };
            let anchors = if (flags & REQ_F_ANCHORS) != 0 {
                let ac = r.read_len(1)?;
                let mut v = Vec::with_capacity(ac);
                for _ in 0..ac {
                    v.push(read_anchor(r)?);
                }
                v
            } else {
                Vec::new()
            };
            let frame_id = ((flags & REQ_F_FRAME_ID) != 0)
                .then(|| r.read_str())
                .transpose()?;
            let causal_parents = read_u64_vec_if(r, (flags & REQ_F_CAUSAL_PARENTS) != 0)?;
            let corroboration_sources = read_u64_vec_if(r, (flags & REQ_F_CORROB_SOURCES) != 0)?;
            let update_atom_id = ((flags & REQ_F_UPDATE_ID) != 0)
                .then(|| r.read_str())
                .transpose()?;
            let expected_rev = ((flags & REQ_F_EXPECTED_REV) != 0)
                .then(|| r.read_u64())
                .transpose()?;
            let supersedes_id = ((flags & REQ_F_SUPERSEDES_ID) != 0)
                .then(|| r.read_str())
                .transpose()?;
            let override_supersession = (flags & REQ_F_OVERRIDE_SUP) != 0;
            let idempotency_key = ((flags & REQ_F_IDEM_KEY) != 0)
                .then(|| r.read_str())
                .transpose()?;
            Ok(AssertRequest {
                space_id,
                scope,
                kind,
                witness_kind,
                evidence_ref,
                actor_harness,
                actor_agent,
                session_id,
                read_cut_seq,
                frame_id,
                causal_parents,
                corroboration_sources,
                anchors,
                deref_blobs,
                update_atom_id,
                expected_rev,
                supersedes_id,
                override_supersession,
                attribution_verdict: None,
                learning_edge: None,
                custom_atom_id,
                idempotency_key,
                now_ms,
            })
        }
        1 => {
            let space_id = r.read_str()?;
            let scope = read_scope(r)?;
            let kind = read_atom_kind(r)?;
            let witness_kind = witness_from_u8(r.read_u8()?)?;
            let evidence_ref = r.read_str()?;
            let actor_harness = r.read_str()?;
            let actor_agent = r.read_str()?;
            let session_id = r.read_str()?;
            let custom_atom_id = r.read_opt_str()?;
            let now_ms = if r.read_bool()? {
                Some(r.read_i64()?)
            } else {
                None
            };
            Ok(AssertRequest {
                space_id,
                scope,
                kind,
                witness_kind,
                evidence_ref,
                actor_harness,
                actor_agent,
                session_id,
                read_cut_seq: 0,
                frame_id: None,
                causal_parents: Vec::new(),
                corroboration_sources: Vec::new(),
                anchors: Vec::new(),
                deref_blobs: Vec::new(),
                update_atom_id: None,
                expected_rev: None,
                supersedes_id: None,
                override_supersession: false,
                attribution_verdict: None,
                learning_edge: None,
                custom_atom_id,
                idempotency_key: None,
                now_ms,
            })
        }
        0 => {
            let json = r.read_str()?;
            deserialize_compact_json(&json).map_err(|e| EngineError::Codec(e.to_string()).into())
        }
        t => Err(EngineError::Codec(format!("invalid assert item tag {t}")).into()),
    }
}

fn read_u64_vec_if(r: &mut BinaryReader<'_>, present: bool) -> EpistemicResult<Vec<u64>> {
    if !present {
        return Ok(Vec::new());
    }
    let n = r.read_len(1)?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(r.read_u64()?);
    }
    Ok(v)
}
