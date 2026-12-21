use norma_core::{
    BlobKind, BlobMeta, ChapterSynopsis, DocumentSynopsis, EventRecord as CoreEventRecord,
    OutcomeVerdict, SalientEntity, SynopsisPhase,
};

use crate::epistemic::{EpistemicResult, FeedbackRequest, TransitionAction, TransitionRequest};
use crate::error::{EngineError, EngineResult};
use crate::ledger::atom_codec::{read_anchor, write_anchor};
use crate::ledger::codec::{
    BinaryReader, BinaryWriter, event_type_from_u8, event_type_to_u8, tier_from_u8, tier_to_u8,
    witness_from_u8, witness_to_u8,
};
use crate::native_db::aux::AuxIdempotencyReceipt;

fn write_fixed16(w: &mut BinaryWriter, bytes: &[u8; 16]) {
    for &b in bytes {
        w.write_u8(b);
    }
}

fn read_fixed16(r: &mut BinaryReader<'_>) -> EngineResult<[u8; 16]> {
    let slice = r.read_exact_slice(16)?;
    slice
        .try_into()
        .map_err(|_| EngineError::Codec("invalid 16-byte field".into()))
}

fn write_opt_i64(w: &mut BinaryWriter, opt: Option<i64>) {
    match opt {
        Some(v) => {
            w.write_u8(1);
            w.write_i64(v);
        }
        None => w.write_u8(0),
    }
}

fn read_opt_i64(r: &mut BinaryReader<'_>) -> EngineResult<Option<i64>> {
    if r.read_bool()? {
        Ok(Some(r.read_i64()?))
    } else {
        Ok(None)
    }
}

pub(crate) fn write_idempotency_receipt(w: &mut BinaryWriter, rec: &AuxIdempotencyReceipt) {
    w.write_u16_le(rec.status_code);
    write_fixed16(w, &rec.atom_id);
    w.write_u64(rec.rev);
    w.write_fixed32(&rec.body_digest);
}

pub(crate) fn read_idempotency_receipt(
    r: &mut BinaryReader<'_>,
) -> EngineResult<AuxIdempotencyReceipt> {
    let status_code = r.read_u16_le()?;
    let atom_id = read_fixed16(r)?;
    let rev = r.read_u64()?;
    let body_digest = r.read_fixed32()?;
    Ok(AuxIdempotencyReceipt {
        status_code,
        atom_id,
        rev,
        body_digest,
    })
}

pub(crate) fn write_transition_req_bin(
    w: &mut BinaryWriter,
    req: &TransitionRequest,
) -> EpistemicResult<()> {
    w.write_str(&req.space_id)?;
    w.write_str(&req.atom_id)?;
    w.write_opt_u64(req.expected_rev);
    match &req.action {
        TransitionAction::Promote { target_tier } => {
            w.write_u8(0);
            w.write_u8(tier_to_u8(*target_tier));
        }
        TransitionAction::Corroborate { source_event_seqs } => {
            w.write_u8(1);
            w.write_len(source_event_seqs.len())?;
            for &s in source_event_seqs {
                w.write_u64(s);
            }
        }
        TransitionAction::Drift => w.write_u8(2),
        TransitionAction::Reverify { refreshed_anchors } => {
            w.write_u8(3);
            w.write_len(refreshed_anchors.len())?;
            for a in refreshed_anchors {
                write_anchor(w, a)?;
            }
        }
        TransitionAction::Quarantine => w.write_u8(4),
        TransitionAction::Supersede { new_atom_id } => {
            w.write_u8(5);
            w.write_str(new_atom_id)?;
        }
        TransitionAction::Tombstone => w.write_u8(6),
    }
    w.write_u8(witness_to_u8(req.witness_kind));
    w.write_str(&req.evidence_ref)?;
    w.write_opt_str(req.reason.as_deref())?;
    w.write_str(&req.actor_harness)?;
    w.write_str(&req.actor_agent)?;
    w.write_str(&req.session_id)?;
    w.write_u64(req.read_cut_seq);
    w.write_len(req.causal_parents.len())?;
    for &p in &req.causal_parents {
        w.write_u64(p);
    }
    write_opt_i64(w, req.now_ms);
    Ok(())
}

pub(crate) fn read_transition_req_bin(
    r: &mut BinaryReader<'_>,
) -> EpistemicResult<TransitionRequest> {
    let space_id = r.read_str()?;
    let atom_id = r.read_str()?;
    let expected_rev = r.read_opt_u64()?;
    let action = match r.read_u8()? {
        0 => TransitionAction::Promote {
            target_tier: tier_from_u8(r.read_u8()?)?,
        },
        1 => {
            let n = r.read_len(1)?;
            let mut seqs = Vec::with_capacity(n);
            for _ in 0..n {
                seqs.push(r.read_u64()?);
            }
            TransitionAction::Corroborate {
                source_event_seqs: seqs,
            }
        }
        2 => TransitionAction::Drift,
        3 => {
            let n = r.read_len(2)?;
            let mut anchors = Vec::with_capacity(n);
            for _ in 0..n {
                anchors.push(read_anchor(r)?);
            }
            TransitionAction::Reverify {
                refreshed_anchors: anchors,
            }
        }
        4 => TransitionAction::Quarantine,
        5 => TransitionAction::Supersede {
            new_atom_id: r.read_str()?,
        },
        6 => TransitionAction::Tombstone,
        other => {
            return Err(
                EngineError::Codec(format!("invalid transition action tag {other}")).into(),
            );
        }
    };
    let witness_kind = witness_from_u8(r.read_u8()?)?;
    let evidence_ref = r.read_str()?;
    let reason = r.read_opt_str()?;
    let actor_harness = r.read_str()?;
    let actor_agent = r.read_str()?;
    let session_id = r.read_str()?;
    let read_cut_seq = r.read_u64()?;
    let np = r.read_len(1)?;
    let mut causal_parents = Vec::with_capacity(np);
    for _ in 0..np {
        causal_parents.push(r.read_u64()?);
    }
    let now_ms = read_opt_i64(r)?;
    Ok(TransitionRequest {
        space_id,
        atom_id,
        expected_rev,
        action,
        witness_kind,
        evidence_ref,
        reason,
        actor_harness,
        actor_agent,
        session_id,
        read_cut_seq,
        causal_parents,
        now_ms,
    })
}

pub(crate) fn write_feedback_req_bin(
    w: &mut BinaryWriter,
    req: &FeedbackRequest,
) -> EpistemicResult<()> {
    w.write_str(&req.frame_id)?;
    w.write_str_vec(&req.cited_atoms)?;
    let vtag = match req.verdict {
        OutcomeVerdict::VerifiedSuccess => 0u8,
        OutcomeVerdict::VerifiedFailure => 1u8,
        OutcomeVerdict::Contradicted => 2u8,
    };
    w.write_u8(vtag);
    w.write_str(&req.evidence_ref)?;
    w.write_str(&req.actor_harness)?;
    w.write_str(&req.actor_agent)?;
    w.write_str(&req.session_id)?;
    write_opt_i64(w, req.now_ms);
    Ok(())
}

pub(crate) fn read_feedback_req_bin(r: &mut BinaryReader<'_>) -> EpistemicResult<FeedbackRequest> {
    let frame_id = r.read_str()?;
    let cited_atoms = r.read_str_vec()?;
    let verdict = match r.read_u8()? {
        0 => OutcomeVerdict::VerifiedSuccess,
        1 => OutcomeVerdict::VerifiedFailure,
        2 => OutcomeVerdict::Contradicted,
        other => return Err(EngineError::Codec(format!("invalid verdict tag {other}")).into()),
    };
    let evidence_ref = r.read_str()?;
    let actor_harness = r.read_str()?;
    let actor_agent = r.read_str()?;
    let session_id = r.read_str()?;
    let now_ms = read_opt_i64(r)?;
    Ok(FeedbackRequest {
        frame_id,
        cited_atoms,
        verdict,
        evidence_ref,
        actor_harness,
        actor_agent,
        session_id,
        now_ms,
    })
}

pub(crate) fn write_blob_meta(w: &mut BinaryWriter, m: &BlobMeta) -> EngineResult<()> {
    w.write_str(&m.blob_id)?;
    w.write_u8(blob_kind_to_u8(m.kind));
    w.write_u64(m.byte_len);
    w.write_u32(m.est_tokens);
    w.write_u32(m.ref_count);
    w.write_u64(m.created_seq);
    w.write_str(&m.hint)?;
    w.write_i64(m.created_at_ms);
    Ok(())
}

pub(crate) fn read_blob_meta(r: &mut BinaryReader<'_>) -> EngineResult<BlobMeta> {
    Ok(BlobMeta {
        blob_id: r.read_str()?,
        kind: blob_kind_from_u8(r.read_u8()?)?,
        byte_len: r.read_u64()?,
        est_tokens: r.read_u32()?,
        ref_count: r.read_u32()?,
        created_seq: r.read_u64()?,
        hint: r.read_str()?,
        created_at_ms: r.read_i64()?,
    })
}

pub(crate) fn write_synopsis(w: &mut BinaryWriter, s: &DocumentSynopsis) -> EngineResult<()> {
    w.write_str(&s.doc_id)?;
    w.write_len(s.total_bytes)?;
    w.write_u32(s.token_count);
    w.write_len(s.chapters.len())?;
    for c in &s.chapters {
        w.write_u32(c.chapter_index);
        w.write_u8(synopsis_phase_to_u8(c.phase));
        w.write_str(&c.title)?;
        w.write_str(&c.key_sentence)?;
        w.write_str_vec(&c.entities)?;
        w.write_len(c.byte_start)?;
        w.write_len(c.byte_end)?;
    }
    w.write_len(s.salient_entities.len())?;
    for e in &s.salient_entities {
        w.write_str(&e.name)?;
        w.write_len(e.mentions)?;
        w.write_len(e.section_spread)?;
        w.write_u64(e.salience_score);
    }
    w.write_str(&s.rendered)?;
    Ok(())
}

pub(crate) fn read_synopsis(r: &mut BinaryReader<'_>) -> EngineResult<DocumentSynopsis> {
    let doc_id = r.read_str()?;
    let total_bytes = r.read_len(0)?;
    let token_count = r.read_u32()?;
    let ch_count = r.read_len(12)?;
    let mut chapters = Vec::with_capacity(ch_count);
    for _ in 0..ch_count {
        chapters.push(ChapterSynopsis {
            chapter_index: r.read_u32()?,
            phase: synopsis_phase_from_u8(r.read_u8()?)?,
            title: r.read_str()?,
            key_sentence: r.read_str()?,
            entities: r.read_str_vec()?,
            byte_start: r.read_len(0)?,
            byte_end: r.read_len(0)?,
        });
    }
    let ent_count = r.read_len(12)?;
    let mut salient_entities = Vec::with_capacity(ent_count);
    for _ in 0..ent_count {
        salient_entities.push(SalientEntity {
            name: r.read_str()?,
            mentions: r.read_len(0)?,
            section_spread: r.read_len(0)?,
            salience_score: r.read_u64()?,
        });
    }
    let rendered = r.read_str()?;
    Ok(DocumentSynopsis {
        doc_id,
        total_bytes,
        token_count,
        chapters,
        salient_entities,
        rendered,
    })
}

pub(crate) fn write_core_event(w: &mut BinaryWriter, ev: &CoreEventRecord) -> EngineResult<()> {
    w.write_u64(ev.seq);
    w.write_str(&ev.event_id)?;
    w.write_str(&ev.space_id)?;
    w.write_str(&ev.atom_id)?;
    w.write_u8(event_type_to_u8(ev.event_type));
    w.write_str(&ev.actor_harness)?;
    w.write_str(&ev.actor_session)?;
    w.write_u64(ev.read_cut_seq);
    w.write_len(ev.causal_parents.len())?;
    for &p in &ev.causal_parents {
        w.write_u64(p);
    }
    w.write_u8(witness_to_u8(ev.witness_kind));
    w.write_str(&ev.witness_ref)?;
    w.write_opt_u64(ev.expected_rev);
    w.write_u64(ev.resulting_rev);
    w.write_str(&ev.payload_json)?;
    w.write_fixed32(&ev.prev_hash);
    w.write_fixed32(&ev.event_hash);
    w.write_u8(ev.hash_version);
    w.write_fixed32(&ev.payload_digest);
    w.write_i64(ev.created_at_ms);
    Ok(())
}

pub(crate) fn read_core_event(r: &mut BinaryReader<'_>) -> EngineResult<CoreEventRecord> {
    read_core_event_versioned(r, true)
}

pub(crate) fn read_core_event_versioned(
    r: &mut BinaryReader<'_>,
    has_v2_fields: bool,
) -> EngineResult<CoreEventRecord> {
    let seq = r.read_u64()?;
    let event_id = r.read_str()?;
    let space_id = r.read_str()?;
    let atom_id = r.read_str()?;
    let event_type = event_type_from_u8(r.read_u8()?)?;
    let actor_harness = r.read_str()?;
    let actor_session = r.read_str()?;
    let read_cut_seq = r.read_u64()?;
    let pc = r.read_len(1)?;
    let mut causal_parents = Vec::with_capacity(pc);
    for _ in 0..pc {
        causal_parents.push(r.read_u64()?);
    }
    let witness_kind = witness_from_u8(r.read_u8()?)?;
    let witness_ref = r.read_str()?;
    let expected_rev = r.read_opt_u64()?;
    let resulting_rev = r.read_u64()?;
    let payload_json = r.read_str()?;
    let prev_hash = r.read_fixed32()?;
    let event_hash = r.read_fixed32()?;
    let (hash_version, payload_digest) = if has_v2_fields {
        (r.read_u8()?, r.read_fixed32()?)
    } else {
        (1, [0u8; 32])
    };
    let created_at_ms = r.read_i64()?;
    Ok(CoreEventRecord {
        seq,
        event_id,
        space_id,
        atom_id,
        event_type,
        actor_harness,
        actor_session,
        read_cut_seq,
        causal_parents,
        witness_kind,
        witness_ref,
        expected_rev,
        resulting_rev,
        payload_json,
        prev_hash,
        event_hash,
        hash_version,
        payload_digest,
        created_at_ms,
    })
}

const fn blob_kind_to_u8(k: BlobKind) -> u8 {
    match k {
        BlobKind::Json => 0,
        BlobKind::UnifiedDiff => 1,
        BlobKind::CodeSlice => 2,
        BlobKind::DiagnosticLog => 3,
        BlobKind::Script => 4,
        BlobKind::TextUtf8 => 5,
    }
}

fn blob_kind_from_u8(v: u8) -> EngineResult<BlobKind> {
    match v {
        0 => Ok(BlobKind::Json),
        1 => Ok(BlobKind::UnifiedDiff),
        2 => Ok(BlobKind::CodeSlice),
        3 => Ok(BlobKind::DiagnosticLog),
        4 => Ok(BlobKind::Script),
        5 => Ok(BlobKind::TextUtf8),
        other => Err(EngineError::Codec(format!("invalid blob_kind tag {other}"))),
    }
}

const fn synopsis_phase_to_u8(p: SynopsisPhase) -> u8 {
    match p {
        SynopsisPhase::Beginning => 0,
        SynopsisPhase::MiddleTurningPoint => 1,
        SynopsisPhase::Ending => 2,
    }
}

fn synopsis_phase_from_u8(v: u8) -> EngineResult<SynopsisPhase> {
    match v {
        0 => Ok(SynopsisPhase::Beginning),
        1 => Ok(SynopsisPhase::MiddleTurningPoint),
        2 => Ok(SynopsisPhase::Ending),
        other => Err(EngineError::Codec(format!(
            "invalid synopsis_phase tag {other}"
        ))),
    }
}
