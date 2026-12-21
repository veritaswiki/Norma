use norma_core::json::{FromJson, ToJson, from_json_str, to_json_string};
use norma_core::{
    AtomKind, AtomValue, BlobKind, BlobMeta, Cardinality, MAX_ATOM_TOKENS, MICRO_ATOM_MAX_TOKENS,
    Redactor, folding::looks_like_structured_document, tile_document_lossless_tokens,
};
use norma_engine::AuxIdempotencyReceipt;
use norma_engine::epistemic::{
    FeedbackRequest as EngineFeedbackRequest, TransitionAction as EngineTransitionAction,
    TransitionRequest as EngineTransitionRequest,
};

use crate::NormaStore;
use crate::bulk::{BulkIngestItem, BulkIngestReport};
use crate::config::current_unix_ms;
use crate::derived_cache::{resolve_atom_id_or_prefix_via_db, resolve_blob_id_via_db};
use crate::derived_cache_types::default_blob_meta_from_engine;
use crate::error::StoreError;
use crate::folding_store::{DocTreeIngestRequest, probe_atom_tokens};
use crate::projection::{
    LedgerPayload, egress_redact_atom, engine_blob_id, non_empty_or, normalize_blob_id,
    strip_handle_prefix,
};

use super::types::{
    AssertRequest, AssertResponse, BlobSlice, FeedbackRequest, FeedbackResponse, MAX_DEREF_BYTES,
    PutBlobRequest, TransitionAction, TransitionRequest, TransitionResponse,
};
use super::write_helpers::{
    AssertEventMeta, compact_atom_ref, from_engine_assert_resp, maybe_record_blob_synopsis,
    opt_trim, sanitize_blob_payload, to_engine_assert_req, transition_event_type,
};

impl NormaStore {
    pub fn assert_atom(&self, req: AssertRequest) -> Result<AssertResponse, StoreError> {
        self.assert_atom_inner(req, None)
    }

    pub fn assert_atom_idempotent(
        &self,
        req: AssertRequest,
        key: Option<&str>,
    ) -> Result<AssertResponse, StoreError> {
        let scope = req.space_id.trim().to_owned();
        let idem_key = key
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| format!("mem_assert:{scope}:{k}"));
        self.run_idempotent(
            &scope,
            "mem_assert",
            key,
            || self.assert_atom_inner(req, idem_key),
            |r| (encode_idem_id_16(&r.atom.atom_id), r.atom.revision),
        )
    }

    fn assert_atom_inner(
        &self,
        req: AssertRequest,
        idempotency_key: Option<String>,
    ) -> Result<AssertResponse, StoreError> {
        let space_id = req.space_id.trim().to_owned();
        if let Some(ref uid) = req.update_atom_id {
            let clean_uid = strip_handle_prefix(uid, "@atom:");
            if !clean_uid.is_empty()
                && let Some(ex) = self.db.get_atom(clean_uid)?
                && ex.space_id != space_id
            {
                return Err(StoreError::InvalidInput(format!(
                    "cannot update atom '{}' belonging to space '{}' from space '{}'",
                    ex.atom_id, ex.space_id, space_id
                )));
            }
        }
        if let Some(ref old_id) = req.supersedes_id {
            let clean_old = strip_handle_prefix(old_id, "@atom:");
            if !clean_old.is_empty()
                && let Some(ex) = self.db.get_atom(clean_old)?
                && ex.space_id != space_id
            {
                return Err(StoreError::InvalidInput(format!(
                    "cannot supersede atom '{}' belonging to space '{}' from space '{}'",
                    ex.atom_id, ex.space_id, space_id
                )));
            }
        }

        if let Some(ref fid) = req.frame_id
            && let Some(cached) = self.cache.get_cached_frame(fid)
            && self.db.get_frame(fid)?.is_none()
        {
            self.db.record_frame(cached.to_record())?;
        }

        let ev_meta = AssertEventMeta::from_req(&req);
        let engine_req = to_engine_assert_req(self, req, idempotency_key)?;
        let resp = self.db.assert_atom(engine_req)?;
        let engine_seq = resp.event_seq;
        let mut out = from_engine_assert_resp(resp);

        let gseq = self.record_assert_global_event(&out, engine_seq, &ev_meta)?;
        out.event_seq = gseq;

        self.link_extracted_triple_hyperedges(&space_id, &out.atom);
        let _ = self.db.bump_catalog_epoch();
        Ok(out)
    }

    pub fn put_blob(&self, req: PutBlobRequest) -> Result<BlobMeta, StoreError> {
        let space_id = non_empty_or(&req.space_id, "global").to_owned();
        let redactor = Redactor::global();
        let mode = self.config.redact_mode;
        let hint = redactor
            .scan_and_redact("blob.hint", req.hint.trim(), mode)?
            .sanitized;
        let harness = redactor
            .scan_and_redact(
                "actor_harness",
                non_empty_or(&req.actor_harness, "cli"),
                mode,
            )?
            .sanitized;
        let _ = redactor.scan_and_redact(
            "actor_agent",
            non_empty_or(&req.actor_agent, "agent"),
            mode,
        )?;
        let session = redactor
            .scan_and_redact("session_id", non_empty_or(&req.session_id, "default"), mode)?
            .sanitized;

        let (clean_bytes, is_utf8, est_tokens) = sanitize_blob_payload(req.data, mode)?;
        if is_utf8 {
            maybe_record_blob_synopsis(&self.db, &space_id, &hint, &clean_bytes);
        }
        let byte_len = clean_bytes.len() as u64;
        let raw_id = self.db.put_blob(&space_id, &clean_bytes)?;
        let blob_id = normalize_blob_id(&raw_id);
        let now = req.now_ms.unwrap_or_else(current_unix_ms);
        let mut meta = BlobMeta {
            blob_id,
            kind: req.kind,
            byte_len,
            est_tokens,
            ref_count: 1,
            created_seq: 0,
            hint,
            created_at_ms: now,
        };
        let gseq = self.record_blob_put_global_event(&space_id, &meta, &harness, &session)?;
        meta.created_seq = gseq;
        let stored = self.db.record_blob_meta(&space_id, meta, is_utf8)?;
        self.cache.cache_blob_meta(stored.clone());
        let _ = self.db.bump_catalog_epoch();
        Ok(stored)
    }

    pub fn put_blob_idempotent(
        &self,
        req: PutBlobRequest,
        key: Option<&str>,
    ) -> Result<BlobMeta, StoreError> {
        let scope = req.space_id.clone();
        self.run_idempotent(
            &scope,
            "mem_blob_put",
            key,
            || self.put_blob(req),
            |meta| (encode_idem_id_16(&meta.blob_id), 1),
        )
    }

    pub fn get_blob_slice(
        &self,
        blob_id: &str,
        byte_offset: usize,
        byte_limit: usize,
    ) -> Result<BlobSlice, StoreError> {
        let clean = strip_handle_prefix(blob_id, "@blob:");
        if clean.is_empty() {
            return Err(StoreError::InvalidInput("blob_id must not be empty".into()));
        }
        let resolved = resolve_blob_id_via_db(&self.db, clean);
        let eng_id = engine_blob_id(&resolved);
        let cap = if byte_limit == 0 {
            MAX_DEREF_BYTES
        } else {
            byte_limit.min(MAX_DEREF_BYTES)
        };
        let Some(slice) = self.db.get_blob_slice(None, eng_id, byte_offset, cap)? else {
            return Err(StoreError::NotFound {
                entity: "blob",
                id: resolved,
            });
        };
        let redactor = Redactor::global();
        let aux_rec = self.db.get_aux_blob_record(&resolved)?;
        let mut meta = match aux_rec {
            Some(r) => r.meta,
            None => match self.db.blob_meta(eng_id) {
                Some(bm) => default_blob_meta_from_engine(bm.blob_id, bm.raw_len, bm.created_at_ms),
                None => default_blob_meta_from_engine(
                    resolved.clone(),
                    u32::try_from(slice.total_len).unwrap_or(u32::MAX),
                    0,
                ),
            },
        };
        meta.blob_id = normalize_blob_id(&meta.blob_id);
        meta.hint = redactor.redact_text(&meta.hint);

        let (data, text_utf8) = match String::from_utf8(slice.data) {
            Ok(s) => {
                let clean_text = redactor.redact_text(&s);
                let bytes = clean_text.as_bytes().to_vec();
                (bytes, Some(clean_text))
            }
            Err(err) => (err.into_bytes(), None),
        };
        let byte_len = data.len();
        Ok(BlobSlice {
            meta,
            byte_offset: slice.offset,
            byte_len,
            total_bytes: slice.total_len as u64,
            truncated: slice.truncated,
            data,
            text_utf8,
        })
    }

    pub fn sweep_unreferenced_blob(&self, blob_id: &str) -> Result<bool, StoreError> {
        let clean = strip_handle_prefix(blob_id, "@blob:");
        if clean.is_empty() {
            return Ok(false);
        }
        let resolved = resolve_blob_id_via_db(&self.db, clean);
        let eng_id = engine_blob_id(&resolved);
        if !self.db.blob_exists(eng_id) {
            return Ok(false);
        }
        let _ = self.sweep_unreferenced_blobs_safe()?;
        Ok(!self.db.blob_exists(eng_id))
    }

    pub fn transition_atom(
        &self,
        req: TransitionRequest,
    ) -> Result<TransitionResponse, StoreError> {
        if let TransitionAction::GcCompact { .. } = req.action {
            let swept = self.sweep_unreferenced_blobs_safe()?;
            let ckpt = self.db.checkpoint_compact()?;
            self.cache.invalidate_all();
            let _ = self.db.bump_catalog_epoch();
            return Ok(TransitionResponse {
                event_seq: ckpt.checkpoint_seq,
                atom: None,
                compressed_chains: 0,
                tombstoned_atoms: 0,
                swept_blobs: usize::try_from(swept).unwrap_or(usize::MAX),
            });
        }

        let req_sp = req.space_id.trim();
        let target_id = strip_handle_prefix(&req.atom_id, "@atom:").to_owned();
        let resolved_id = match self.db.get_atom(&target_id)? {
            Some(a) => {
                if !req_sp.is_empty() && a.space_id != req_sp {
                    return Err(StoreError::InvalidInput(format!(
                        "cannot transition atom '{}' belonging to space '{}' from space '{}'",
                        a.atom_id, a.space_id, req_sp
                    )));
                }
                a.atom_id
            }
            None => {
                resolve_atom_id_or_prefix_via_db(&self.db, &target_id, opt_trim(&req.space_id))?
                    .map_or(target_id, |a| a.atom_id)
            }
        };
        let ev_type = transition_event_type(&req.action);
        let engine_action = match req.action {
            TransitionAction::Promote { target_tier } => {
                EngineTransitionAction::Promote { target_tier }
            }
            TransitionAction::Corroborate { source_event_seqs } => {
                let mut mapped = Vec::with_capacity(source_event_seqs.len());
                for s in source_event_seqs {
                    mapped.push(self.db.translate_engine_seq(s)?);
                }
                EngineTransitionAction::Corroborate {
                    source_event_seqs: mapped,
                }
            }
            TransitionAction::Drift => EngineTransitionAction::Drift,
            TransitionAction::Reverify { refreshed_anchors } => {
                EngineTransitionAction::Reverify { refreshed_anchors }
            }
            TransitionAction::Quarantine => EngineTransitionAction::Quarantine,
            TransitionAction::Supersede { new_atom_id } => {
                let clean_new = strip_handle_prefix(&new_atom_id, "@atom:").to_owned();
                let resolved_new = match self.db.get_atom(&clean_new)? {
                    Some(t) => {
                        if !req_sp.is_empty() && t.space_id != req_sp {
                            return Err(StoreError::InvalidInput(format!(
                                "cannot supersede onto cross-space atom '{}' in space '{}'",
                                t.atom_id, t.space_id
                            )));
                        }
                        t.atom_id
                    }
                    None => resolve_atom_id_or_prefix_via_db(
                        &self.db,
                        &clean_new,
                        opt_trim(&req.space_id),
                    )?
                    .map_or(clean_new, |a| a.atom_id),
                };
                EngineTransitionAction::Supersede {
                    new_atom_id: resolved_new,
                }
            }
            TransitionAction::Retract | TransitionAction::GcCompact { .. } => {
                EngineTransitionAction::Tombstone
            }
        };
        let translated_cut = self.db.translate_read_cut_seq(req_sp, req.read_cut_seq)?;
        let mut translated_parents = Vec::with_capacity(req.causal_parents.len());
        for &s in &req.causal_parents {
            translated_parents.push(self.db.translate_engine_seq(s)?);
        }
        let harness = req.actor_harness.clone();
        let session = req.session_id.clone();
        let witness_kind = req.witness_kind;
        let evidence_ref = req.evidence_ref.clone();
        let expected_rev = req.expected_rev;
        let orig_cut = req.read_cut_seq;
        let orig_parents = req.causal_parents.clone();

        let engine_req = EngineTransitionRequest {
            space_id: req.space_id,
            atom_id: resolved_id,
            expected_rev: req.expected_rev,
            action: engine_action,
            witness_kind: req.witness_kind,
            evidence_ref: req.evidence_ref,
            reason: req.reason,
            actor_harness: req.actor_harness,
            actor_agent: req.actor_agent,
            session_id: req.session_id,
            read_cut_seq: translated_cut,
            causal_parents: translated_parents,
            now_ms: req.now_ms,
        };
        let resp = self.db.transition_atom(engine_req)?;
        let sp = resp.atom.space_id.clone();
        let redactor = Redactor::global();
        let clean_atom = egress_redact_atom(&resp.atom, redactor);
        let payload_json = to_json_string(
            &LedgerPayload {
                ops: vec![compact_atom_ref(&clean_atom)],
                frame_id: None,
                note: None,
            }
            .to_json(),
        );
        let gseq = self
            .db
            .append_global_event(norma_engine::GlobalEventInput {
                space_id: sp.clone(),
                atom_id: clean_atom.atom_id.clone(),
                event_type: ev_type,
                actor_harness: redactor.redact_text(non_empty_or(&harness, "cli")),
                actor_session: redactor.redact_text(non_empty_or(&session, "default")),
                read_cut_seq: orig_cut,
                causal_parents: orig_parents,
                witness_kind,
                witness_ref: redactor.redact_text(&evidence_ref),
                expected_rev,
                resulting_rev: clean_atom.revision,
                payload_json,
                created_at_ms: clean_atom.updated_at_ms,
                engine_seq: resp.event_seq,
                engine_event_count: 1,
            })?;
        let _ = self.db.bump_catalog_epoch();
        Ok(TransitionResponse {
            event_seq: gseq,
            atom: Some(clean_atom),
            compressed_chains: 0,
            tombstoned_atoms: resp.tombstoned_atoms,
            swept_blobs: 0,
        })
    }

    pub fn transition_atom_idempotent(
        &self,
        req: TransitionRequest,
        key: Option<&str>,
    ) -> Result<TransitionResponse, StoreError> {
        let scope = req.space_id.clone();
        self.run_idempotent(
            &scope,
            "mem_transition",
            key,
            || self.transition_atom(req),
            |r| {
                let id = r
                    .atom
                    .as_ref()
                    .map_or([0u8; 16], |a| encode_idem_id_16(&a.atom_id));
                let rev = r.atom.as_ref().map_or(r.event_seq, |a| a.revision);
                (id, rev)
            },
        )
    }

    pub fn apply_feedback(&self, req: FeedbackRequest) -> Result<FeedbackResponse, StoreError> {
        if let Some(cached) = self.cache.get_cached_frame(&req.frame_id)
            && self.db.get_frame(&req.frame_id)?.is_none()
        {
            self.db.record_frame(cached.to_record())?;
        }
        let frame_space = self
            .cache
            .frame_space_id(&req.frame_id)
            .or(self.db.frame_space_id(&req.frame_id)?);
        let engine_req = EngineFeedbackRequest {
            frame_id: req.frame_id,
            cited_atoms: req.cited_atoms,
            verdict: req.verdict,
            evidence_ref: req.evidence_ref,
            actor_harness: req.actor_harness,
            actor_agent: req.actor_agent,
            session_id: req.session_id,
            now_ms: req.now_ms,
        };
        let resp = self.db.apply_feedback(engine_req)?;
        if let Some(sp) = frame_space {
            self.cache.invalidate_space(&sp);
        }
        let _ = self.db.bump_catalog_epoch();
        Ok(FeedbackResponse {
            event_seq: resp.event_seq,
            frame_id: resp.frame_id,
            cited_updated: resp.cited_updated,
            rent_charged: resp.rent_charged,
            auto_quarantined: resp.auto_quarantined,
        })
    }

    pub fn apply_feedback_idempotent(
        &self,
        req: FeedbackRequest,
        key: Option<&str>,
    ) -> Result<FeedbackResponse, StoreError> {
        let scope = req.frame_id.clone();
        self.run_idempotent(
            &scope,
            "mem_feedback",
            key,
            || self.apply_feedback(req),
            |r| (encode_idem_id_16(&r.frame_id), r.event_seq),
        )
    }

    fn run_idempotent<
        T: ToJson + FromJson,
        F: FnOnce() -> Result<T, StoreError>,
        R: FnOnce(&T) -> ([u8; 16], u64),
    >(
        &self,
        sp: &str,
        op: &str,
        key: Option<&str>,
        exec: F,
        receipt_of: R,
    ) -> Result<T, StoreError> {
        let Some(raw) = key.map(str::trim).filter(|k| !k.is_empty()) else {
            return exec();
        };
        let scoped = format!("{op}:{sp}:{raw}");
        if let Some(receipt) = self.db.check_idempotency(&scoped)?
            && let Some(cached) = self
                .cache
                .get_idempotent_json(&scoped, &receipt.body_digest)
            && let Ok(parsed) = from_json_str::<T>(&cached)
        {
            return Ok(parsed);
        }
        let res = exec()?;
        let json = to_json_string(&res.to_json());
        let body_digest = *blake3::hash(json.as_bytes()).as_bytes();
        let (atom_id, rev) = receipt_of(&res);
        self.cache.put_idempotent_json(&scoped, body_digest, json);
        let _ = self.db.record_idempotency(
            &scoped,
            AuxIdempotencyReceipt {
                status_code: 200,
                atom_id,
                rev,
                body_digest,
            },
        );
        Ok(res)
    }
}

fn encode_idem_id_16(id: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let h = blake3::hash(id.as_bytes());
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

const AUTO_ADAPTIVE_CONTENT_TOKENS: u16 = MICRO_ATOM_MAX_TOKENS;
const AUTO_ADAPTIVE_OVERLAP_TOKENS: u16 = 28;
const AUTO_ADAPTIVE_FAST_BYTES: usize = 320;
const AUTO_ADAPTIVE_BLOB_MIN_BYTES: usize = 4_096;

fn state_lit_str(kind: &AtomKind) -> Option<&str> {
    match kind {
        AtomKind::State {
            value: AtomValue::Literal(s),
            ..
        } => Some(s.as_str()),
        _ => None,
    }
}

impl NormaStore {
    pub(crate) fn ingest_batch_adaptive(
        &self,
        items: Vec<BulkIngestItem>,
    ) -> Result<BulkIngestReport, StoreError> {
        let has_oversized = items.iter().any(|it| {
            matches!(it, BulkIngestItem::Atom(a) if state_lit_str(&a.kind).is_some_and(|r| r.len() > AUTO_ADAPTIVE_FAST_BYTES))
        });
        if !has_oversized {
            return self.ingest_batch(items);
        }

        let mut normal_items = Vec::with_capacity(items.len());
        let mut extra_report = BulkIngestReport::default();
        let safe_ceiling = u32::from(MAX_ATOM_TOKENS.saturating_sub(12));

        for item in items {
            let BulkIngestItem::Atom(mut atom) = item else {
                normal_items.push(item);
                continue;
            };
            let sp = atom.space_id.trim().to_owned();
            let Some(raw_len) = state_lit_str(&atom.kind).map(str::len) else {
                normal_items.push(BulkIngestItem::Atom(atom));
                continue;
            };
            if raw_len <= AUTO_ADAPTIVE_FAST_BYTES || sp.is_empty() {
                normal_items.push(BulkIngestItem::Atom(atom));
                continue;
            }
            let is_conv_subject = match &atom.kind {
                AtomKind::State { subject, .. } => {
                    subject.starts_with("session:") || subject.starts_with("turn:")
                }
                _ => false,
            };
            let is_structured = !is_conv_subject
                && state_lit_str(&atom.kind).is_some_and(looks_like_structured_document);
            let clause_tok = probe_atom_tokens(
                &sp,
                &atom.scope,
                &atom.kind,
                atom.witness_kind,
                atom.deref_blobs.clone(),
            );
            if clause_tok <= safe_ceiling && !is_structured {
                normal_items.push(BulkIngestItem::Atom(atom));
                continue;
            }
            let empty_kind = AtomKind::State {
                subject: String::new(),
                slot: String::new(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(String::new()),
            };
            let AtomKind::State {
                subject,
                slot,
                cardinality,
                value: AtomValue::Literal(raw_text),
            } = std::mem::replace(&mut atom.kind, empty_kind)
            else {
                normal_items.push(BulkIngestItem::Atom(atom));
                continue;
            };

            if is_structured {
                let doc_id = format!("{subject}.{slot}");
                let resp = self.ingest_doctree_document(DocTreeIngestRequest {
                    space_id: sp,
                    doc_id: Some(doc_id.clone()),
                    title: doc_id,
                    format: None,
                    bytes: raw_text.into_bytes(),
                    scope: atom.scope,
                    witness_kind: atom.witness_kind,
                    actor_harness: atom.actor_harness,
                    actor_agent: atom.actor_agent,
                    session_id: atom.session_id,
                    now_ms: atom.now_ms,
                })?;
                extra_report.blobs_inserted = extra_report.blobs_inserted.saturating_add(1);
                extra_report.atoms_inserted = extra_report.atoms_inserted.saturating_add(
                    (1 + resp.skeleton_atom_ids.len() + resp.leaf_atom_ids.len()) as u64,
                );
                continue;
            }

            if raw_text.len() >= AUTO_ADAPTIVE_BLOB_MIN_BYTES && atom.deref_blobs.is_empty() {
                let meta = self.put_blob(PutBlobRequest {
                    space_id: sp.clone(),
                    kind: BlobKind::TextUtf8,
                    hint: format!("adaptive:{subject}.{slot}"),
                    data: raw_text.as_bytes().to_vec(),
                    actor_harness: atom.actor_harness.clone(),
                    actor_agent: atom.actor_agent.clone(),
                    session_id: atom.session_id.clone(),
                    now_ms: atom.now_ms,
                })?;
                extra_report.blobs_inserted = extra_report.blobs_inserted.saturating_add(1);
                extra_report.blob_bytes_ingested = extra_report
                    .blob_bytes_ingested
                    .saturating_add(meta.byte_len);
                atom.deref_blobs.push(meta.blob_id.clone());
                if atom.evidence_ref.is_empty() {
                    atom.evidence_ref = format!("blob:{}", meta.blob_id);
                }
            }

            let probe_kind = AtomKind::State {
                subject: subject.clone(),
                slot: format!("{slot}_t000"),
                cardinality,
                value: AtomValue::Literal(String::new()),
            };
            let overhead = probe_atom_tokens(
                &sp,
                &atom.scope,
                &probe_kind,
                atom.witness_kind,
                atom.deref_blobs.clone(),
            )
            .saturating_add(16);
            let cap = u32::from(MAX_ATOM_TOKENS)
                .saturating_sub(overhead)
                .min(u32::from(AUTO_ADAPTIVE_CONTENT_TOKENS))
                .clamp(32, u32::from(AUTO_ADAPTIVE_CONTENT_TOKENS)) as u16;
            for (idx, tile) in tile_document_lossless_tokens(
                &raw_text,
                cap,
                AUTO_ADAPTIVE_OVERLAP_TOKENS.min(cap / 4),
            )
            .into_iter()
            .enumerate()
            {
                let mut sub = (*atom).clone();
                sub.custom_atom_id = None;
                sub.kind = AtomKind::State {
                    subject: subject.clone(),
                    slot: format!("{slot}_t{idx:03}"),
                    cardinality,
                    value: AtomValue::Literal(tile.excerpt),
                };
                normal_items.push(BulkIngestItem::Atom(Box::new(sub)));
            }
        }

        if normal_items.is_empty() {
            Ok(extra_report)
        } else {
            let mut rep = self.ingest_batch(normal_items)?;
            rep.merge(&extra_report);
            Ok(rep)
        }
    }
}
