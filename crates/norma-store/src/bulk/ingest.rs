use std::time::Instant;

use norma_core::{
    AtomKind, AtomValue, BlobKind, BlobMeta, DEFAULT_SYNOPSIS_MAX_TOKENS, MAX_ATOM_TOKENS,
    MICRO_ATOM_MAX_TOKENS, RedactMode, Redactor, WitnessKind, build_hierarchical_synopsis,
    estimate_tokens,
};
use norma_engine::epistemic::EpistemicError;

use crate::NormaStore;
use crate::config::current_unix_ms;
use crate::error::StoreError;
use crate::projection::{engine_blob_id, non_empty_or, normalize_blob_id};

use super::ingest_helpers::{
    BulkEventGroup, BulkEventGroups, PendingEdge, atom_raw_content_bytes, estimate_clause_tokens,
    preflight_validate_slot_conflicts, to_engine_req,
};
use super::tile::{fast_tile_text_for_atoms, quick_state_literal_fits_max};
use super::types::{
    BulkAtomInput, BulkAtomStatus, BulkBlobInput, BulkIngestItem, BulkIngestReport,
    validate_atom_kind_strict,
};

const SYNOPSIS_MIN_CHARS: usize = 2_000;
const MAX_BULK_SYNOPSES_PER_SPACE: usize = 4;
const AUTO_TILE_OVERLAP_TOKENS: u16 = 28;
const AUTO_TILE_BLOB_MIN_BYTES: usize = 32_768;

struct BulkPostMeta {
    witness_kind: WitnessKind,
    evidence_ref: String,
    actor_harness: String,
    actor_agent: String,
    session_id: String,
}

fn intern_post_meta(metas: &mut Vec<BulkPostMeta>, inp: &BulkAtomInput) -> usize {
    let start = metas.len().saturating_sub(8);
    if let Some(slice) = metas.get(start..) {
        for (offset, m) in slice.iter().enumerate().rev() {
            if m.witness_kind == inp.witness_kind
                && m.evidence_ref == inp.evidence_ref
                && m.actor_harness == inp.actor_harness
                && m.actor_agent == inp.actor_agent
                && m.session_id == inp.session_id
            {
                return start + offset;
            }
        }
    }
    let idx = metas.len();
    metas.push(BulkPostMeta {
        witness_kind: inp.witness_kind,
        evidence_ref: inp.evidence_ref.clone(),
        actor_harness: inp.actor_harness.clone(),
        actor_agent: inp.actor_agent.clone(),
        session_id: inp.session_id.clone(),
    });
    idx
}

struct CandidateBlob {
    space_id: String,
    raw_len: u64,
    clean_bytes: Vec<u8>,
}

struct PreparedBlob {
    space_id: String,
    clean_bytes: Vec<u8>,
    is_utf8: bool,
    hits: u64,
    raw_hex: String,
    meta: BlobMeta,
}

fn prepare_blob_pure(
    blob: BulkBlobInput,
    default_now: i64,
    mode: RedactMode,
) -> Result<PreparedBlob, StoreError> {
    let space_id = non_empty_or(&blob.space_id, "default").to_owned();
    let redactor = Redactor::global();
    let hint_out = redactor.scan_and_redact("blob.hint", blob.hint.trim(), mode)?;
    let mut hits = blob.pre_redact_hits;
    hits = hits.saturating_add(hint_out.hits.iter().map(|h| h.count as u64).sum::<u64>());
    let (clean_bytes, is_utf8, est_tokens) = match String::from_utf8(blob.data) {
        Ok(text) => {
            let out = redactor.scan_and_redact("blob.data", &text, mode)?;
            hits = hits.saturating_add(out.hits.iter().map(|h| h.count as u64).sum::<u64>());
            let toks = estimate_tokens(&out.sanitized).max(1);
            (out.sanitized.into_bytes(), true, toks)
        }
        Err(err) => {
            let bytes = err.into_bytes();
            let toks = u32::try_from(bytes.len().div_ceil(4))
                .unwrap_or(u32::MAX)
                .max(1);
            (bytes, false, toks)
        }
    };
    let raw_len = clean_bytes.len() as u64;
    let raw_hex = norma_core::hex::encode(blake3::hash(&clean_bytes).as_bytes());
    let blob_id = normalize_blob_id(&raw_hex);
    let meta = BlobMeta {
        blob_id,
        kind: blob.kind,
        byte_len: raw_len,
        est_tokens,
        ref_count: 1,
        created_seq: 0,
        hint: hint_out.sanitized,
        created_at_ms: blob.now_ms.unwrap_or(default_now),
    };
    Ok(PreparedBlob {
        space_id,
        clean_bytes,
        is_utf8,
        hits,
        raw_hex,
        meta,
    })
}

fn prepare_blobs_parallel(
    raw: Vec<BulkBlobInput>,
    default_now: i64,
    mode: RedactMode,
) -> Result<Vec<PreparedBlob>, StoreError> {
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get().clamp(2, 8))
        .min(raw.len());
    let chunk_len = raw.len().div_ceil(workers);
    let mut slots: Vec<Option<BulkBlobInput>> = raw.into_iter().map(Some).collect();
    let per_chunk: Vec<Result<Vec<PreparedBlob>, StoreError>> = std::thread::scope(|sc| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in slots.chunks_mut(chunk_len) {
            handles.push(sc.spawn(move || {
                let mut out = Vec::with_capacity(chunk.len());
                for slot in chunk {
                    if let Some(b) = slot.take() {
                        out.push(prepare_blob_pure(b, default_now, mode)?);
                    }
                }
                Ok(out)
            }));
        }
        let mut collected = Vec::with_capacity(handles.len());
        for h in handles {
            collected.push(h.join().unwrap_or_else(|_| {
                Err(StoreError::IntegrityFailed("blob worker panicked".into()))
            }));
        }
        collected
    });
    let mut out = Vec::with_capacity(slots.len());
    for part in per_chunk {
        out.extend(part?);
    }
    Ok(out)
}

fn push_touched_space(touched: &mut Vec<String>, space_id: &str) {
    if touched.last().is_some_and(|s| s == space_id) || touched.iter().any(|s| s == space_id) {
        return;
    }
    touched.push(space_id.to_owned());
}

fn flush_active_group(
    ops_by_group: &mut BulkEventGroups,
    active: Option<(String, String, BulkEventGroup)>,
) {
    if let Some((sp, ev_ref, group)) = active {
        match ops_by_group.get_mut(&(sp.clone(), ev_ref.clone())) {
            Some(existing) => {
                existing.max_eng_seq = existing.max_eng_seq.max(group.max_eng_seq);
                existing.ops.extend(group.ops);
            }
            None => {
                ops_by_group.insert((sp, ev_ref), group);
            }
        }
    }
}

impl NormaStore {
    pub fn assert_batch(&self, items: Vec<BulkIngestItem>) -> Result<BulkIngestReport, StoreError> {
        self.ingest_batch_adaptive(items)
    }

    pub fn ingest_batch_chunked<I>(
        &self,
        items: I,
        chunk_size: usize,
    ) -> Result<BulkIngestReport, StoreError>
    where
        I: IntoIterator<Item = BulkIngestItem>,
    {
        let cap = chunk_size.max(1);
        let mut total = BulkIngestReport::default();
        let mut buf = Vec::with_capacity(cap.min(8_192));
        for item in items {
            buf.push(item);
            if buf.len() >= cap {
                let batch = std::mem::replace(&mut buf, Vec::with_capacity(cap.min(8_192)));
                total.merge(&self.ingest_batch_inner(batch, false)?);
            }
        }
        if !buf.is_empty() {
            total.merge(&self.ingest_batch_inner(buf, false)?);
        }
        Ok(total)
    }

    pub fn ingest_batch(&self, items: Vec<BulkIngestItem>) -> Result<BulkIngestReport, StoreError> {
        self.ingest_batch_inner(items, true)
    }

    fn ingest_batch_inner(
        &self,
        mut items: Vec<BulkIngestItem>,
        _flush_aux: bool,
    ) -> Result<BulkIngestReport, StoreError> {
        if items.is_empty() {
            return Ok(BulkIngestReport::default());
        }
        let ckpt_guard = self.db.defer_auto_checkpoint();
        let started = Instant::now();
        let default_now = current_unix_ms();
        let mut report = BulkIngestReport::default();
        let mut touched_spaces: Vec<String> = Vec::new();
        let mut pending_atoms: Vec<(BulkAtomInput, BulkAtomStatus)> = Vec::new();
        let mut pending_edges: Vec<PendingEdge> = Vec::new();
        let mut pending_blobs: Vec<(String, BlobMeta, bool)> = Vec::new();
        let mut cand_eng_ids: Vec<String> = Vec::new();
        let mut cand_blobs: Vec<CandidateBlob> = Vec::new();
        let mut batch_seen_blobs: norma_core::fxhash::FxHashSet<String> =
            norma_core::fxhash::FxHashSet::default();

        let blob_count = items
            .iter()
            .filter(|it| {
                matches!(
                    it,
                    BulkIngestItem::Blob(_) | BulkIngestItem::DocumentWithAtoms { .. }
                )
            })
            .count();
        let mut prepped_blobs = if blob_count >= 64 {
            let mut raw = Vec::with_capacity(blob_count);
            for it in &mut items {
                match it {
                    BulkIngestItem::Blob(b) | BulkIngestItem::DocumentWithAtoms { blob: b, .. } => {
                        let empty = BulkBlobInput::text("", BlobKind::TextUtf8, "", "");
                        raw.push(std::mem::replace(b, empty));
                    }
                    _ => {}
                }
            }
            prepare_blobs_parallel(raw, default_now, self.config.redact_mode)?.into_iter()
        } else {
            Vec::new().into_iter()
        };

        for item in items {
            match item {
                BulkIngestItem::Blob(blob) => {
                    let _ = self.commit_prepared_blob(
                        match prepped_blobs.next() {
                            Some(pb) => pb,
                            None => prepare_blob_pure(blob, default_now, self.config.redact_mode)?,
                        },
                        &mut batch_seen_blobs,
                        &mut cand_eng_ids,
                        &mut cand_blobs,
                        &mut pending_blobs,
                        &mut report,
                    );
                }
                BulkIngestItem::Atom(atom) => {
                    self.prepare_or_tile_atom(
                        *atom,
                        None,
                        default_now,
                        &mut batch_seen_blobs,
                        &mut cand_eng_ids,
                        &mut cand_blobs,
                        &mut pending_atoms,
                        &mut pending_blobs,
                        &mut report,
                    )?;
                }
                BulkIngestItem::DocumentWithAtoms { blob, atoms } => {
                    let meta = self.commit_prepared_blob(
                        match prepped_blobs.next() {
                            Some(pb) => pb,
                            None => prepare_blob_pure(blob, default_now, self.config.redact_mode)?,
                        },
                        &mut batch_seen_blobs,
                        &mut cand_eng_ids,
                        &mut cand_blobs,
                        &mut pending_blobs,
                        &mut report,
                    );
                    for atom in atoms {
                        self.prepare_or_tile_atom(
                            atom,
                            Some(&meta.blob_id),
                            default_now,
                            &mut batch_seen_blobs,
                            &mut cand_eng_ids,
                            &mut cand_blobs,
                            &mut pending_atoms,
                            &mut pending_blobs,
                            &mut report,
                        )?;
                    }
                }
                BulkIngestItem::SupersessionEdge {
                    space_id,
                    old_atom_id,
                    new_atom_id,
                    relation,
                    actor_harness,
                    actor_agent,
                    session_id,
                    now_ms,
                } => {
                    let (sp, old, new) = (
                        space_id.trim().to_owned(),
                        old_atom_id.trim().to_owned(),
                        new_atom_id.trim().to_owned(),
                    );
                    if sp.is_empty() || old.is_empty() || new.is_empty() || old == new {
                        return Err(StoreError::InvalidInput(
                            "invalid supersession edge: space_id, old_atom_id, new_atom_id must be non-empty and distinct".into(),
                        ));
                    }
                    push_touched_space(&mut touched_spaces, &sp);
                    pending_edges.push(PendingEdge {
                        space_id: sp,
                        old_id: old,
                        new_id: new,
                        relation,
                        actor_harness,
                        actor_agent,
                        session_id,
                        now_ms: now_ms.unwrap_or(default_now),
                    });
                }
            }
        }

        if !pending_atoms.is_empty() {
            preflight_validate_slot_conflicts(&self.db, &pending_atoms)?;
        }

        if !cand_blobs.is_empty() {
            let exists_flags = self.db.filter_existing_blobs(&cand_eng_ids)?;
            drop(cand_eng_ids);
            let mut pending_db_blobs: Vec<(String, Vec<u8>)> = Vec::new();
            for (cand, existed) in cand_blobs.into_iter().zip(exists_flags) {
                if existed {
                    report.blobs_deduped = report.blobs_deduped.saturating_add(1);
                } else {
                    report.blobs_inserted = report.blobs_inserted.saturating_add(1);
                    report.blob_bytes_ingested =
                        report.blob_bytes_ingested.saturating_add(cand.raw_len);
                    pending_db_blobs.push((cand.space_id, cand.clean_bytes));
                }
            }
            if !pending_db_blobs.is_empty() {
                let refs: Vec<(&str, &[u8])> = pending_db_blobs
                    .iter()
                    .map(|(sp, bytes)| (sp.as_str(), bytes.as_slice()))
                    .collect();
                let _ = self.db.put_blobs_batch(&refs)?;
            }
        }

        let mut ops_by_group: BulkEventGroups = BulkEventGroups::new();

        if !pending_atoms.is_empty() {
            let mut engine_reqs = Vec::with_capacity(pending_atoms.len());
            let mut post_meta: Vec<BulkPostMeta> = Vec::with_capacity(4);
            let mut post_statuses: Vec<(usize, i64, Option<u64>, BulkAtomStatus)> =
                Vec::with_capacity(pending_atoms.len());
            for (atom_inp, st) in pending_atoms {
                push_touched_space(&mut touched_spaces, &atom_inp.space_id);
                let meta_idx = intern_post_meta(&mut post_meta, &atom_inp);
                let now_ms = atom_inp.now_ms.unwrap_or(default_now);
                let read_cut = atom_inp.read_cut_seq;
                post_statuses.push((meta_idx, now_ms, read_cut, st));
                engine_reqs.push(to_engine_req(atom_inp, default_now));
            }
            let results = self.db.assert_atoms_batch(engine_reqs)?;
            let mut active_group: Option<(String, String, BulkEventGroup)> = None;
            for (res, (meta_idx, now_ms, read_cut, st)) in results.into_iter().zip(post_statuses) {
                match res {
                    Ok(resp) => {
                        report.redact_hits_total = report.redact_hits_total.saturating_add(
                            resp.redact_hits
                                .iter()
                                .map(|rh| rh.count as u64)
                                .sum::<u64>(),
                        );
                        report.events_appended = report.events_appended.saturating_add(1);
                        if resp.merged_existing {
                            report.atoms_deduped = report.atoms_deduped.saturating_add(1);
                        } else {
                            report.atoms_inserted = report.atoms_inserted.saturating_add(1);
                        }
                        report.atoms_superseded = report
                            .atoms_superseded
                            .saturating_add(resp.superseded_ids.len() as u64);
                        let sp = &resp.atom.space_id;
                        let Some(pm) = post_meta.get(meta_idx) else {
                            continue;
                        };
                        let same_active = active_group
                            .as_ref()
                            .is_some_and(|(asp, aev, _)| asp == sp && aev == &pm.evidence_ref);
                        if !same_active {
                            flush_active_group(&mut ops_by_group, active_group.take());
                            let existing =
                                ops_by_group.remove(&(sp.clone(), pm.evidence_ref.clone()));
                            let grp = existing.unwrap_or_else(|| BulkEventGroup {
                                ops: Vec::new(),
                                max_eng_seq: 0,
                                harness: pm.actor_harness.clone(),
                                session: pm.session_id.clone(),
                                ts: now_ms,
                                event_type: norma_core::EventType::Assert,
                                read_cut_seq: read_cut.unwrap_or(0),
                            });
                            active_group = Some((sp.clone(), pm.evidence_ref.clone(), grp));
                        }
                        if let Some((_, _, ref mut entry)) = active_group {
                            self.record_bulk_atom_group_ops(
                                entry,
                                sp,
                                &resp.atom,
                                resp.event_seq,
                                read_cut,
                                &resp.superseded_ids,
                            );
                        }
                        if !matches!(st, BulkAtomStatus::DefaultFromWitness) {
                            self.apply_bulk_post_status(
                                sp,
                                &resp.atom.atom_id,
                                pm.witness_kind,
                                &pm.actor_harness,
                                &pm.actor_agent,
                                &pm.session_id,
                                now_ms,
                                st,
                                &mut report,
                            )?;
                        }
                    }
                    Err(EpistemicError::StaleResurrectionBlocked { .. }) => {
                        report.atoms_skipped_tombstone =
                            report.atoms_skipped_tombstone.saturating_add(1);
                    }
                    Err(err) => return Err(StoreError::from(err)),
                }
            }
            flush_active_group(&mut ops_by_group, active_group);
        }

        if !pending_blobs.is_empty() {
            let batch_refs: Vec<(&str, BlobMeta, bool)> = pending_blobs
                .iter()
                .map(|(sp, meta, is_utf8)| (sp.as_str(), meta.clone(), *is_utf8))
                .collect();
            let _ = self.db.record_blob_metas_batch(&batch_refs)?;
        }

        self.apply_pending_edges(pending_edges, &mut report)?;
        self.record_bulk_global_events(ops_by_group, &mut report)?;
        self.db.flush_wal()?;
        let _ = ckpt_guard.finish(touched_spaces.last().map(String::as_str))?;

        let _ = self.db.bump_catalog_epoch();
        report.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(report)
    }

    fn commit_prepared_blob(
        &self,
        pb: PreparedBlob,
        batch_seen_blobs: &mut norma_core::fxhash::FxHashSet<String>,
        cand_eng_ids: &mut Vec<String>,
        cand_blobs: &mut Vec<CandidateBlob>,
        pending_blobs: &mut Vec<(String, BlobMeta, bool)>,
        report: &mut BulkIngestReport,
    ) -> BlobMeta {
        let PreparedBlob {
            space_id,
            clean_bytes,
            is_utf8,
            hits,
            raw_hex,
            meta,
        } = pb;
        if is_utf8
            && !meta.hint.starts_with("auto_tile:")
            && clean_bytes.len() >= SYNOPSIS_MIN_CHARS
            && self.db.space_synopses(&space_id).map_or(0, |v| v.len())
                < MAX_BULK_SYNOPSES_PER_SPACE
            && let Ok(text) = std::str::from_utf8(&clean_bytes)
            && text.chars().count() >= SYNOPSIS_MIN_CHARS
        {
            let doc_id = if meta.hint.is_empty() {
                format!("blob_{}", text.len())
            } else {
                meta.hint.clone()
            };
            let syn = build_hierarchical_synopsis(&doc_id, text, DEFAULT_SYNOPSIS_MAX_TOKENS);
            let _ = self.db.upsert_space_synopsis(&space_id, syn);
        }
        report.redact_hits_total = report.redact_hits_total.saturating_add(hits);
        let raw_len = meta.byte_len;
        if !batch_seen_blobs.contains(&raw_hex) {
            cand_eng_ids.push(engine_blob_id(&raw_hex).to_owned());
            batch_seen_blobs.insert(raw_hex);
            cand_blobs.push(CandidateBlob {
                space_id: space_id.clone(),
                raw_len,
                clean_bytes,
            });
        } else {
            report.blobs_deduped = report.blobs_deduped.saturating_add(1);
        }
        pending_blobs.push((space_id, meta.clone(), is_utf8));
        meta
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_single_blob(
        &self,
        blob: BulkBlobInput,
        default_now: i64,
        batch_seen_blobs: &mut norma_core::fxhash::FxHashSet<String>,
        cand_eng_ids: &mut Vec<String>,
        cand_blobs: &mut Vec<CandidateBlob>,
        pending_blobs: &mut Vec<(String, BlobMeta, bool)>,
        report: &mut BulkIngestReport,
    ) -> Result<BlobMeta, StoreError> {
        let pb = prepare_blob_pure(blob, default_now, self.config.redact_mode)?;
        Ok(self.commit_prepared_blob(
            pb,
            batch_seen_blobs,
            cand_eng_ids,
            cand_blobs,
            pending_blobs,
            report,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_or_tile_atom(
        &self,
        mut inp: BulkAtomInput,
        extra_blob: Option<&str>,
        default_now: i64,
        batch_seen_blobs: &mut norma_core::fxhash::FxHashSet<String>,
        cand_eng_ids: &mut Vec<String>,
        cand_blobs: &mut Vec<CandidateBlob>,
        pending: &mut Vec<(BulkAtomInput, BulkAtomStatus)>,
        pending_blobs: &mut Vec<(String, BlobMeta, bool)>,
        report: &mut BulkIngestReport,
    ) -> Result<(), StoreError> {
        let trimmed_len = inp.space_id.trim().len();
        if trimmed_len == 0 {
            return Err(StoreError::InvalidInput(
                "space_id must not be empty".into(),
            ));
        }
        if trimmed_len != inp.space_id.len() {
            inp.space_id = inp.space_id.trim().to_owned();
        }
        validate_atom_kind_strict(&inp.kind)?;
        if let Some(bid) = extra_blob {
            let norm = normalize_blob_id(bid);
            if !inp.deref_blobs.iter().any(|b| normalize_blob_id(b) == norm) {
                inp.deref_blobs.push(norm);
            }
        }

        let safe_ceiling = MAX_ATOM_TOKENS.saturating_sub(12);
        if atom_raw_content_bytes(&inp) <= usize::from(safe_ceiling)
            || quick_state_literal_fits_max(&inp, safe_ceiling)
            || estimate_clause_tokens(&inp) <= u32::from(safe_ceiling)
        {
            let st = std::mem::take(&mut inp.target_status);
            pending.push((inp, st));
            return Ok(());
        }

        let is_state_literal = matches!(
            &inp.kind,
            AtomKind::State {
                value: AtomValue::Literal(_),
                ..
            }
        );
        if !is_state_literal {
            let st = std::mem::take(&mut inp.target_status);
            pending.push((inp, st));
            return Ok(());
        }

        let prev_kind = std::mem::replace(
            &mut inp.kind,
            AtomKind::State {
                subject: String::new(),
                slot: String::new(),
                cardinality: norma_core::Cardinality::Single,
                value: AtomValue::Literal(String::new()),
            },
        );
        let AtomKind::State {
            subject,
            slot,
            cardinality,
            value: AtomValue::Literal(raw_text),
        } = prev_kind
        else {
            return Ok(());
        };

        if raw_text.len() >= AUTO_TILE_BLOB_MIN_BYTES {
            let meta = self.prepare_single_blob(
                BulkBlobInput {
                    space_id: inp.space_id.clone(),
                    kind: BlobKind::TextUtf8,
                    hint: format!("auto_tile:{subject}.{slot}"),
                    data: raw_text.as_bytes().to_vec(),
                    actor_harness: inp.actor_harness.clone(),
                    actor_agent: inp.actor_agent.clone(),
                    session_id: inp.session_id.clone(),
                    now_ms: inp.now_ms,
                    pre_redact_hits: 0,
                },
                default_now,
                batch_seen_blobs,
                cand_eng_ids,
                cand_blobs,
                pending_blobs,
                report,
            )?;
            if !inp.deref_blobs.iter().any(|b| b == &meta.blob_id) {
                inp.deref_blobs.push(meta.blob_id.clone());
            }
            if inp.evidence_ref.is_empty() {
                inp.evidence_ref = format!("blob:{}", meta.blob_id);
            }
        }

        inp.kind = AtomKind::State {
            subject: subject.clone(),
            slot: format!("{slot}_t000"),
            cardinality,
            value: AtomValue::Literal(String::new()),
        };
        let overhead = estimate_clause_tokens(&inp).saturating_add(24);
        let tile_budget = u32::from(MICRO_ATOM_MAX_TOKENS)
            .saturating_sub(overhead)
            .clamp(48, u32::from(MICRO_ATOM_MAX_TOKENS));
        let tile_u16 = u16::try_from(tile_budget).unwrap_or(200);
        let overlap = AUTO_TILE_OVERLAP_TOKENS.min(tile_u16 / 4);
        let tiles = fast_tile_text_for_atoms(&raw_text, tile_u16, overlap);
        let st = std::mem::take(&mut inp.target_status);

        for (tile_idx, excerpt) in tiles.into_iter().enumerate() {
            let mut sub = inp.clone();
            sub.custom_atom_id = None;
            sub.kind = AtomKind::State {
                subject: subject.clone(),
                slot: format!("{slot}_t{tile_idx:03}"),
                cardinality,
                value: AtomValue::Literal(excerpt),
            };
            pending.push((sub, st.clone()));
        }
        Ok(())
    }
}
