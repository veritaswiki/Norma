use std::collections::BTreeSet;

use norma_core::json::{ToJson, to_json_string};
use norma_core::{
    Atom, AtomKind, AtomValue, BlobKind, BlobMeta, DEFAULT_SYNOPSIS_MAX_TOKENS, EventType,
    LifecycleState, RedactMode, Redactor, WitnessKind, build_hierarchical_synopsis,
    collect_atom_blob_refs, estimate_tokens, extract_declarative_triples,
};
use norma_engine::GlobalEventInput;
use norma_engine::epistemic::AssertRequest as EngineAssertRequest;

use crate::NormaStore;
use crate::bulk::{BulkAtomInput, validate_atom_kind_strict};
use crate::derived_cache_types::extract_atom_anchor_iso;
use crate::error::StoreError;
use crate::projection::{
    LedgerPayload, ProjectionOp, egress_redact_atom, engine_blob_id, non_empty_or,
    normalize_blob_id,
};

use super::types::{AssertRequest, AssertResponse, TransitionAction};

pub(crate) const MAX_BLOB_BYTES: usize = 8 * 1024 * 1024;
const EXTRACTED_EDGE_WEIGHT_Q16: u16 = 45_875;

pub(crate) fn normalize_atom_kind_blobs(kind: &mut AtomKind) {
    if let AtomKind::State { value, .. } = kind {
        normalize_value_blobs(value);
    }
}

fn normalize_value_blobs(value: &mut AtomValue) {
    match value {
        AtomValue::BlobRef(bid) => *bid = normalize_blob_id(bid),
        AtomValue::Tuple(items) => {
            for item in items {
                normalize_value_blobs(item);
            }
        }
        _ => {}
    }
}

pub(crate) fn to_engine_assert_req(
    store: &NormaStore,
    mut req: AssertRequest,
    idempotency_key: Option<String>,
) -> Result<EngineAssertRequest, StoreError> {
    validate_atom_kind_strict(&req.kind)?;
    normalize_atom_kind_blobs(&mut req.kind);
    let space_id = req.space_id.trim().to_owned();
    let translated_cut = store
        .db
        .translate_read_cut_seq(&space_id, req.read_cut_seq)?;
    let mut translated_parents = Vec::with_capacity(req.causal_parents.len());
    for &s in &req.causal_parents {
        translated_parents.push(store.db.translate_engine_seq(s)?);
    }
    let witness_kind =
        if req.witness_kind == WitnessKind::Corroboration && req.causal_parents.len() < 2 {
            WitnessKind::ToolReceipt
        } else {
            req.witness_kind
        };
    let deref_blobs: Vec<String> = req
        .deref_blobs
        .into_iter()
        .map(|b| normalize_blob_id(&b))
        .collect();
    Ok(EngineAssertRequest {
        space_id: req.space_id,
        scope: req.scope,
        kind: req.kind,
        witness_kind,
        evidence_ref: req.evidence_ref,
        actor_harness: req.actor_harness,
        actor_agent: req.actor_agent,
        session_id: req.session_id,
        read_cut_seq: translated_cut,
        frame_id: req.frame_id,
        causal_parents: translated_parents.clone(),
        corroboration_sources: translated_parents,
        anchors: req.anchors,
        deref_blobs,
        update_atom_id: req.update_atom_id,
        expected_rev: req.expected_rev,
        supersedes_id: req.supersedes_id,
        override_supersession: req.override_supersession,
        attribution_verdict: req.attribution_verdict,
        learning_edge: req.learning_edge,
        custom_atom_id: req.custom_atom_id,
        idempotency_key,
        now_ms: req.now_ms,
    })
}

pub(crate) fn from_engine_assert_resp(
    resp: norma_engine::epistemic::AssertResponse,
) -> AssertResponse {
    let redactor = Redactor::global();
    AssertResponse {
        event_seq: resp.event_seq,
        atom: egress_redact_atom(&resp.atom, redactor),
        cas_etag: resp.cas_etag,
        merged_existing: resp.merged_existing,
        superseded_ids: resp.superseded_ids,
        contested_conflict_group: resp.contested_conflict_group,
        redact_hits: resp.redact_hits,
    }
}

pub(crate) fn sanitize_blob_payload(
    data: Vec<u8>,
    mode: RedactMode,
) -> Result<(Vec<u8>, bool, u32), StoreError> {
    if data.len() > MAX_BLOB_BYTES {
        return Err(StoreError::PayloadTooLarge {
            bytes: data.len(),
            max_bytes: MAX_BLOB_BYTES,
        });
    }
    let redactor = Redactor::global();
    match String::from_utf8(data) {
        Ok(text) => {
            let outcome = redactor.scan_and_redact("blob.data", &text, mode)?;
            let est_tokens = estimate_tokens(&outcome.sanitized).max(1);
            Ok((outcome.sanitized.into_bytes(), true, est_tokens))
        }
        Err(err) => {
            let bytes = err.into_bytes();
            let lossy = String::from_utf8_lossy(&bytes);
            if mode == RedactMode::StrictReject {
                let _ = redactor.scan_and_redact("blob.data", &lossy, mode)?;
            }
            let est_tokens = u32::try_from(bytes.len().div_ceil(4))
                .unwrap_or(u32::MAX)
                .max(1);
            Ok((bytes, false, est_tokens))
        }
    }
}

pub(crate) fn transition_event_type(action: &TransitionAction) -> EventType {
    match action {
        TransitionAction::Promote { .. } | TransitionAction::Reverify { .. } => EventType::Promote,
        TransitionAction::Corroborate { .. } => EventType::Corroborate,
        TransitionAction::Drift => EventType::MarkDrifted,
        TransitionAction::Quarantine => EventType::Quarantine,
        TransitionAction::Supersede { .. } => EventType::Supersede,
        TransitionAction::Retract | TransitionAction::GcCompact { .. } => EventType::TombstoneGc,
    }
}

pub(crate) fn compact_atom_ref(atom: &Atom) -> ProjectionOp {
    ProjectionOp::UpsertAtomRef {
        atom_id: atom.atom_id.clone(),
        space_id: atom.space_id.clone(),
        body_hash: atom.body_hash.clone(),
        revision: atom.revision,
        status: atom.status,
        blob_ids: collect_atom_blob_refs(atom)
            .into_iter()
            .map(|b| normalize_blob_id(&b))
            .collect(),
    }
}

impl NormaStore {
    pub(crate) fn record_assert_global_event(
        &self,
        out: &AssertResponse,
        engine_seq: u64,
        meta: &AssertEventMeta,
    ) -> Result<u64, StoreError> {
        let redactor = Redactor::global();
        let mut ops = Vec::with_capacity(1 + out.superseded_ids.len() * 2);
        ops.push(compact_atom_ref(&out.atom));
        for sid in &out.superseded_ids {
            if let Some(old_atom) = self.db.get_atom(sid)? {
                ops.push(compact_atom_ref(&old_atom));
            }
            ops.push(ProjectionOp::AddSupersessionEdge {
                old_atom_id: sid.clone(),
                new_atom_id: out.atom.atom_id.clone(),
                relation: "supersedes".into(),
            });
        }
        let payload = LedgerPayload {
            ops,
            frame_id: meta.frame_id.clone(),
            note: None,
        };
        let payload_json = to_json_string(&payload.to_json());
        Ok(self.db.append_global_event(GlobalEventInput {
            space_id: out.atom.space_id.clone(),
            atom_id: out.atom.atom_id.clone(),
            event_type: EventType::Assert,
            actor_harness: redactor.redact_text(non_empty_or(&meta.actor_harness, "cli")),
            actor_session: redactor.redact_text(non_empty_or(&meta.session_id, "default")),
            read_cut_seq: meta.read_cut_seq,
            causal_parents: meta.causal_parents.clone(),
            witness_kind: meta.witness_kind,
            witness_ref: redactor.redact_text(&meta.evidence_ref),
            expected_rev: meta.expected_rev,
            resulting_rev: out.atom.revision,
            payload_json,
            created_at_ms: out.atom.updated_at_ms,
            engine_seq,
            engine_event_count: 1,
        })?)
    }

    pub(crate) fn record_blob_put_global_event(
        &self,
        space_id: &str,
        meta: &BlobMeta,
        actor_harness: &str,
        session_id: &str,
    ) -> Result<u64, StoreError> {
        let redactor = Redactor::global();
        let payload = LedgerPayload {
            ops: vec![ProjectionOp::PutBlob {
                meta: meta.clone(),
                blake3: Some(engine_blob_id(&meta.blob_id).to_owned()),
                data_utf8: None,
                data_bytes: Vec::new(),
            }],
            frame_id: None,
            note: None,
        };
        let payload_json = to_json_string(&payload.to_json());
        Ok(self.db.append_global_event(GlobalEventInput {
            space_id: space_id.to_owned(),
            atom_id: meta.blob_id.clone(),
            event_type: EventType::BlobPut,
            actor_harness: redactor.redact_text(non_empty_or(actor_harness, "cli")),
            actor_session: redactor.redact_text(non_empty_or(session_id, "default")),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            witness_kind: WitnessKind::ToolReceipt,
            witness_ref: format!("blob:{}", meta.blob_id),
            expected_rev: None,
            resulting_rev: 1,
            payload_json,
            created_at_ms: meta.created_at_ms,
            engine_seq: 0,
            engine_event_count: 0,
        })?)
    }

    pub(crate) fn sweep_unreferenced_blobs_safe(&self) -> Result<u64, StoreError> {
        let mut referenced_eng = BTreeSet::new();
        for sp in self.db.list_spaces_summary()? {
            self.db.with_space_soa(&sp.space_id, |soa, ep| {
                for idx in 0..soa.len() {
                    if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                        && atom.status != LifecycleState::Tombstone
                    {
                        for b in collect_atom_blob_refs(atom) {
                            referenced_eng.insert(engine_blob_id(&b).to_owned());
                        }
                    }
                }
            })?;
        }
        let aux_ids = self.db.list_blob_ids()?;
        let mut unref_ids = Vec::new();
        for bid in &aux_ids {
            let eng = engine_blob_id(bid);
            if !referenced_eng.contains(eng) && self.db.blob_exists(eng) {
                unref_ids.push(bid.clone());
            }
        }
        let total_db_blobs = self.db.stats().blob_count;
        if unref_ids.is_empty() && total_db_blobs <= referenced_eng.len() {
            return Ok(0);
        }

        let mut preserve: Vec<(String, Vec<String>, Vec<u8>)> = Vec::new();
        for eng in &referenced_eng {
            if let Ok(Some(sl)) = self.db.get_blob_slice(None, eng, 0, MAX_BLOB_BYTES) {
                let spaces = self
                    .db
                    .blob_meta(eng)
                    .map(|m| m.spaces.into_iter().collect::<Vec<_>>())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec!["default".to_owned()]);
                preserve.push((eng.clone(), spaces, sl.data));
            }
        }
        let report = self.db.sweep_unreferenced_blobs()?;
        let mut restored = 0usize;
        for (eng, spaces, data) in preserve {
            if !self.db.blob_exists(&eng) {
                for sp in spaces {
                    let _ = self.db.put_blob(&sp, &data);
                }
                restored = restored.saturating_add(1);
            }
        }
        if !unref_ids.is_empty() {
            self.db.remove_aux_blob_metas(&unref_ids)?;
            self.cache.remove_blobs(&unref_ids);
        }
        Ok(report.swept_count.saturating_sub(restored) as u64)
    }

    pub(crate) fn link_extracted_triple_hyperedges(&self, space_id: &str, atom: &Atom) {
        if atom.status != LifecycleState::Active {
            return;
        }
        let AtomKind::State {
            value: AtomValue::Literal(text),
            ..
        } = &atom.kind
        else {
            return;
        };
        if text.len() < 12 {
            return;
        }
        let anchor_iso = extract_atom_anchor_iso(atom);
        let triples = extract_declarative_triples(
            text,
            &atom.atom_id,
            atom.origin_seq,
            anchor_iso.as_deref(),
        );
        if triples.is_empty() {
            return;
        }
        let peers: Vec<(String, String)> = self
            .db
            .with_space_soa(space_id, |soa, _| {
                let mut out = Vec::new();
                for t in triples.iter().take(6) {
                    for raw_key in [t.subject.trim(), t.object.trim()] {
                        let key = norma_core::normalize_entity_alias(raw_key);
                        let lookup = if key.is_empty() {
                            raw_key.to_ascii_lowercase()
                        } else {
                            key
                        };
                        let h = norma_core::hash_term_u64(&lookup);
                        let mut taken = 0usize;
                        soa.visit_subject_docs(h, |doc_id| {
                            if taken >= 4 || out.len() >= 8 {
                                return;
                            }
                            if soa.is_active(doc_id)
                                && let Some(pid) = soa.atom_id_at(doc_id)
                                && pid != atom.atom_id
                            {
                                out.push((t.relation.clone(), pid.to_owned()));
                                taken += 1;
                            }
                        });
                        if out.len() >= 8 {
                            break;
                        }
                    }
                    if out.len() >= 8 {
                        break;
                    }
                }
                out
            })
            .unwrap_or_default();
        for (rel, peer_id) in peers {
            let _ = self.db.add_hyperedge(
                space_id,
                &atom.atom_id,
                &rel,
                &peer_id,
                EXTRACTED_EDGE_WEIGHT_Q16,
            );
        }
    }
}

pub(crate) fn maybe_record_blob_synopsis(
    db: &norma_engine::NativeDb,
    space_id: &str,
    hint: &str,
    clean_bytes: &[u8],
) {
    if !hint.starts_with("auto_tile:")
        && clean_bytes.len() >= 2_000
        && db.space_synopses(space_id).map_or(0, |v| v.len()) < 4
        && let Ok(text) = std::str::from_utf8(clean_bytes)
        && text.chars().count() >= 2_000
    {
        let doc_id = if hint.is_empty() {
            format!("blob_{}", text.len())
        } else {
            hint.to_owned()
        };
        let syn = build_hierarchical_synopsis(&doc_id, text, DEFAULT_SYNOPSIS_MAX_TOKENS);
        let _ = db.upsert_space_synopsis(space_id, syn);
    }
}

pub(crate) fn opt_trim(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

pub(crate) struct AssertEventMeta {
    pub actor_harness: String,
    pub session_id: String,
    pub read_cut_seq: u64,
    pub causal_parents: Vec<u64>,
    pub witness_kind: WitnessKind,
    pub evidence_ref: String,
    pub expected_rev: Option<u64>,
    pub frame_id: Option<String>,
}

impl AssertEventMeta {
    pub(crate) fn from_req(req: &AssertRequest) -> Self {
        Self {
            actor_harness: req.actor_harness.clone(),
            session_id: req.session_id.clone(),
            read_cut_seq: req.read_cut_seq,
            causal_parents: req.causal_parents.clone(),
            witness_kind: req.witness_kind,
            evidence_ref: req.evidence_ref.clone(),
            expected_rev: req.expected_rev,
            frame_id: req.frame_id.clone(),
        }
    }
}

pub(crate) struct PendingAdaptiveBlob {
    pub space_id: String,
    pub clean_bytes: Vec<u8>,
    pub is_utf8: bool,
    pub meta: BlobMeta,
    pub harness: String,
    pub session: String,
}

pub(crate) fn prepare_adaptive_blob(
    space_id: &str,
    subject: &str,
    slot: &str,
    raw_text: &str,
    atom: &BulkAtomInput,
    mode: RedactMode,
    default_now: i64,
) -> Result<PendingAdaptiveBlob, StoreError> {
    let redactor = Redactor::global();
    let raw_hint = format!("adaptive:{subject}.{slot}");
    let hint = redactor
        .scan_and_redact("blob.hint", raw_hint.trim(), mode)?
        .sanitized;
    let harness = redactor
        .scan_and_redact(
            "actor_harness",
            non_empty_or(&atom.actor_harness, "cli"),
            mode,
        )?
        .sanitized;
    let _ = redactor.scan_and_redact(
        "actor_agent",
        non_empty_or(&atom.actor_agent, "agent"),
        mode,
    )?;
    let session = redactor
        .scan_and_redact(
            "session_id",
            non_empty_or(&atom.session_id, "default"),
            mode,
        )?
        .sanitized;
    let (clean_bytes, is_utf8, est_tokens) =
        sanitize_blob_payload(raw_text.as_bytes().to_vec(), mode)?;
    let byte_len = clean_bytes.len() as u64;
    let raw_hex = norma_core::hex::encode(blake3::hash(&clean_bytes).as_bytes());
    let blob_id = normalize_blob_id(&raw_hex);
    let meta = BlobMeta {
        blob_id,
        kind: BlobKind::TextUtf8,
        byte_len,
        est_tokens,
        ref_count: 1,
        created_seq: 0,
        hint,
        created_at_ms: atom.now_ms.unwrap_or(default_now),
    };
    Ok(PendingAdaptiveBlob {
        space_id: space_id.to_owned(),
        clean_bytes,
        is_utf8,
        meta,
        harness,
        session,
    })
}

impl NormaStore {
    pub(crate) fn commit_adaptive_batch(
        &self,
        pending: &[PendingAdaptiveBlob],
        normal_items: Vec<crate::bulk::BulkIngestItem>,
        extra_report: crate::bulk::BulkIngestReport,
    ) -> Result<crate::bulk::BulkIngestReport, StoreError> {
        let ckpt_guard = (!pending.is_empty()).then(|| self.db.defer_auto_checkpoint());
        if !pending.is_empty() {
            for b in pending {
                if b.is_utf8 {
                    maybe_record_blob_synopsis(&self.db, &b.space_id, &b.meta.hint, &b.clean_bytes);
                }
            }
            let blob_refs: Vec<(&str, &[u8])> = pending
                .iter()
                .map(|b| (b.space_id.as_str(), b.clean_bytes.as_slice()))
                .collect();
            let _ = self.db.put_blobs_batch(&blob_refs)?;

            let mut meta_inputs: Vec<(&str, BlobMeta, bool)> = Vec::with_capacity(pending.len());
            for b in pending {
                let mut meta = b.meta.clone();
                let gseq =
                    self.record_blob_put_global_event(&b.space_id, &meta, &b.harness, &b.session)?;
                meta.created_seq = gseq;
                meta_inputs.push((b.space_id.as_str(), meta, b.is_utf8));
            }
            let stored_metas = self.db.record_blob_metas_batch(&meta_inputs)?;
            for stored in stored_metas {
                self.cache.cache_blob_meta(stored);
            }
            let _ = self.db.bump_catalog_epoch();
        }
        let out = if normal_items.is_empty() {
            if ckpt_guard.is_some() {
                self.db.flush_wal()?;
            }
            extra_report
        } else {
            let mut rep = self.ingest_batch(normal_items)?;
            rep.merge(&extra_report);
            rep
        };
        if let Some(guard) = ckpt_guard {
            let _ = guard.finish(None)?;
        }
        Ok(out)
    }
}
