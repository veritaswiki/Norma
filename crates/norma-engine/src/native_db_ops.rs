use norma_core::fxhash::FxHashMap;

use crate::epistemic::helpers::current_unix_ms;
use crate::epistemic::ops::prepare_presanitized_batch;
use crate::epistemic::{
    AssertRequest, AssertResponse, EpistemicError, EpistemicResult, FeedbackRequest,
    FeedbackResponse, TransitionRequest, TransitionResponse,
};
use crate::frame_store::FrameRecord;
use crate::ledger::codec::BinaryWriter;
use crate::native_db::shard::sanitize_wal_req_from_resp;
use crate::native_db::wal_codec::{
    WalOp, can_encode_committed_without_clone, encode_wal_op, finalize_assert_batch_wal,
    write_assert_req_bin, write_committed_assert_bin,
};
use crate::native_db::{NativeDb, lock_err};

type SpaceGroupOutcome = (
    Vec<(usize, EpistemicResult<AssertResponse>)>,
    bool,
    bool,
    bool,
);

impl NativeDb {
    pub fn assert_atom(&self, mut req: AssertRequest) -> EpistemicResult<AssertResponse> {
        let mut xg = self.inner.enter_xproc_write()?;
        let sp = req.space_id.trim().to_owned();
        if sp.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "space_id must not be empty".into(),
            ));
        }
        let now = req.now_ms.unwrap_or_else(current_unix_ms);
        req.now_ms = Some(now);
        let pure_create_hint = req.update_atom_id.is_none() && req.supersedes_id.is_none();
        let fast_wal = can_encode_committed_without_clone(&req);
        let mut fallback_wal_req = (!fast_wal).then(|| req.clone());

        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let shard_arc = self.inner.get_or_create_shard(&sp)?;
        let (resp, pending_wal, did_commit) = {
            let mut shard = shard_arc.write_lock()?;
            let need_history = req.witness_kind == norma_core::WitnessKind::Corroboration;
            let needs_prep = shard.state.is_none()
                || shard.state_ref().is_some_and(|s| {
                    !s.events_loaded
                        && (need_history
                            || (s.epistemic.ledger().base_seq() == 0
                                && s.persisted_event_count > 0))
                });
            if needs_prep {
                shard.clear_mirror();
                let prev_snap = shard_arc.read_snap.swap(None);
                drop(prev_snap);
                if let Some(ref arc) = shard.state {
                    crate::native_db::shard::wait_arc_unique(arc);
                }
                let _ = self.inner.ensure_shard_materialized(&mut shard)?;
                self.inner
                    .ensure_shard_ledger_ready_for_write(&mut shard, need_history)?;
            }

            let (resp, wal_payload_opt) = shard_arc.apply_assert_locked(
                &mut shard,
                &sp,
                req,
                pure_create_hint,
                fast_wal,
                &mut fallback_wal_req,
            )?;

            let did_commit = wal_payload_opt.is_some();
            let pending_wal = if let Some((kind, payload)) = wal_payload_opt {
                Some(
                    self.inner
                        .prepare_wal_append_for_space(Some(&sp), kind, 0, &payload)?,
                )
            } else {
                None
            };
            (resp, pending_wal, did_commit)
        };
        let (needs_ckpt, overflowed) = if let Some(pending) = pending_wal {
            self.inner.finish_wal_append(pending)?
        } else {
            (false, false)
        };
        drop(wg);
        if did_commit {
            xg.mark_mutated();
        }

        if self.maybe_auto_checkpoint(Some(&sp), needs_ckpt, overflowed)? {
            xg.mark_mutated();
        }
        Ok(resp)
    }

    pub fn assert_atoms_batch(
        &self,
        reqs: Vec<AssertRequest>,
    ) -> EpistemicResult<Vec<EpistemicResult<AssertResponse>>> {
        if reqs.is_empty() {
            return Ok(Vec::new());
        }
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let default_now = current_unix_ms();
        let mut fallback_items: Vec<(bool, bool, Option<AssertRequest>)> =
            Vec::with_capacity(reqs.len());
        for req in &reqs {
            let fast_wal = can_encode_committed_without_clone(req);
            let need_history = req.witness_kind == norma_core::WitnessKind::Corroboration;
            let mut fallback = (!fast_wal).then(|| req.clone());
            if let Some(ref mut wreq) = fallback {
                wreq.now_ms = Some(wreq.now_ms.unwrap_or(default_now));
            }
            fallback_items.push((fast_wal, need_history, fallback));
        }
        let prepared = prepare_presanitized_batch(reqs, self.inner.config.redact_mode, default_now);
        let total_reqs = prepared.len();

        let mut results: Vec<Option<EpistemicResult<AssertResponse>>> =
            (0..total_reqs).map(|_| None).collect();
        let mut space_index: FxHashMap<String, usize> = FxHashMap::default();
        let mut space_groups = Vec::new();

        for (orig_idx, (item, (fast_wal, need_history, fallback_req))) in
            prepared.into_iter().zip(fallback_items).enumerate()
        {
            let sp_opt = match &item {
                Ok(p) => Some(p.space_id.clone()),
                Err(f) if f.idem_scoped.is_some() => f.space_id.clone(),
                Err(_) => None,
            };
            let Some(sp_name) = sp_opt else {
                if let Err(f) = item
                    && let Some(slot) = results.get_mut(orig_idx)
                {
                    *slot = Some(Err(f.err));
                }
                continue;
            };
            let group_idx = if let Some(&idx) = space_index.get(&sp_name) {
                idx
            } else {
                let idx = space_groups.len();
                space_index.insert(sp_name.clone(), idx);
                space_groups.push((sp_name, Vec::new()));
                idx
            };
            if let Some((_, group)) = space_groups.get_mut(group_idx) {
                group.push((orig_idx, item, fast_wal, need_history, fallback_req));
            }
        }

        let run_group = |sp_name: &str,
                         group: Vec<(usize, _, bool, bool, Option<AssertRequest>)>|
         -> EpistemicResult<SpaceGroupOutcome> {
            const WAL_SUBBATCH_MAX_BYTES: usize = 128 * 1024;
            let mut local_results = Vec::with_capacity(group.len());
            let any_need_history = group.iter().any(|(_, _, _, need_history, _)| *need_history);
            let shard_arc = match self.inner.get_or_create_shard(sp_name) {
                Ok(s) => s,
                Err(err) => {
                    let mut err_opt = Some(err);
                    for (orig_idx, _, _, _, _) in group {
                        let e = err_opt.take().unwrap_or_else(|| EpistemicError::NotFound {
                            entity: "space",
                            id: sp_name.to_owned(),
                        });
                        local_results.push((orig_idx, Err(e)));
                    }
                    return Ok((local_results, false, false, false));
                }
            };

            let mut batch_w =
                BinaryWriter::with_capacity(group.len().min(512).saturating_mul(96) + 32);
            let mut sub_batches: Vec<(usize, Vec<u8>)> = Vec::new();
            let mut sub_committed_count = 0usize;
            let mut cur_touched: Vec<String> = Vec::with_capacity(group.len());
            let mut did_write = false;
            let mut needs_ckpt = false;
            let mut overflowed = false;

            let mut shard = shard_arc.write_exclusive()?;
            if let Err(err) = self
                .inner
                .ensure_shard_materialized(&mut shard)
                .and_then(|_| {
                    self.inner
                        .ensure_shard_ledger_ready_for_write(&mut shard, any_need_history)
                })
            {
                let mut err_opt = Some(err);
                for (orig_idx, _, _, _, _) in group {
                    let e = err_opt.take().unwrap_or_else(|| EpistemicError::NotFound {
                        entity: "space",
                        id: sp_name.to_owned(),
                    });
                    local_results.push((orig_idx, Err(e)));
                }
                return Ok((local_results, false, false, false));
            }

            let Some(space) = shard.state_mut() else {
                for (orig_idx, _, _, _, _) in group {
                    local_results.push((
                        orig_idx,
                        Err(EpistemicError::NotFound {
                            entity: "space",
                            id: sp_name.to_owned(),
                        }),
                    ));
                }
                return Ok((local_results, false, false, false));
            };

            for (orig_idx, item, fast_wal, _, mut fallback_req) in group {
                let prev_len = space.epistemic.ledger().len();
                let step = match space.epistemic.assert_presanitized(item) {
                    Ok(resp) => {
                        let committed = space.epistemic.ledger().len() > prev_len;
                        if committed {
                            space.dirty = true;
                            let last_ev = space.epistemic.ledger().records().last();
                            if let Some(ev) = last_ev {
                                for op in &ev.payload.ops {
                                    match op {
                                        crate::ledger::LedgerOp::UpsertAtomRef {
                                            atom_id, ..
                                        } => {
                                            cur_touched.push(atom_id.clone());
                                        }
                                        crate::ledger::LedgerOp::UpsertAtom { atom } => {
                                            cur_touched.push(atom.atom_id.clone());
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                cur_touched.push(resp.atom.atom_id.clone());
                                for sid in &resp.superseded_ids {
                                    cur_touched.push(sid.clone());
                                }
                            }
                            if fast_wal && let Some(ev) = last_ev {
                                write_committed_assert_bin(
                                    &mut batch_w,
                                    &resp.atom,
                                    ev,
                                    !resp.merged_existing,
                                )?;
                            } else if let Some(ref mut wreq) = fallback_req {
                                sanitize_wal_req_from_resp(wreq, &resp, last_ev);
                                wreq.now_ms = Some(resp.atom.updated_at_ms);
                                if wreq.update_atom_id.is_none() && !resp.merged_existing {
                                    wreq.custom_atom_id = Some(resp.atom.atom_id.clone());
                                }
                                write_assert_req_bin(&mut batch_w, wreq)?;
                            }
                            sub_committed_count = sub_committed_count.saturating_add(1);
                            if batch_w.len() >= WAL_SUBBATCH_MAX_BYTES {
                                let finished = std::mem::replace(
                                    &mut batch_w,
                                    BinaryWriter::with_capacity(32 * 1024),
                                );
                                sub_batches.push((sub_committed_count, finished.into_bytes()));
                                sub_committed_count = 0;
                            }
                        }
                        Ok(resp)
                    }
                    Err(err) => Err(err),
                };
                local_results.push((orig_idx, step));
            }

            if sub_committed_count > 0 {
                let finished = std::mem::replace(&mut batch_w, BinaryWriter::with_capacity(64));
                sub_batches.push((sub_committed_count, finished.into_bytes()));
            }

            if !cur_touched.is_empty() {
                space.sync_soa_atoms(&cur_touched)?;
                if cur_touched.len() <= 64
                    && space.recall_built
                    && space.lazy_v6_recall.is_none()
                    && !space.index_dirty
                {
                    space.index_touched_delta(&cur_touched)?;
                    space.indexed_ledger_len = space.epistemic.ledger().len();
                }
                space.refresh_active_count();
                let next_summary = space.summary();
                shard.summary = next_summary;
                did_write = true;
            }

            for (cnt, raw_items) in sub_batches {
                let ws = self
                    .inner
                    .get_or_open_space_wal(crate::segment::space_id_hash(sp_name))?;
                let (cur_wal, thr) = (self.inner.wal_current_bytes_total(), ws.wal_threshold());
                let projected = cur_wal
                    .saturating_add(raw_items.len() as u64)
                    .saturating_add(64);
                let compress = projected.saturating_mul(4) >= thr.saturating_mul(3);
                let (kind, payload) = finalize_assert_batch_wal(cnt, &raw_items, compress)?;
                let (appended, ckpt) =
                    self.inner
                        .wal_append_for_space(Some(sp_name), kind, 0, &payload)?;
                did_write = true;
                if ckpt {
                    needs_ckpt = true;
                }
                if !appended {
                    needs_ckpt = true;
                    overflowed = true;
                    break;
                }
            }

            Ok((local_results, did_write, needs_ckpt, overflowed))
        };

        let mut any_did_write = false;
        let mut any_needs_ckpt = false;
        let mut any_overflowed = false;
        let mut last_ckpt_space: Option<String> = None;

        if space_groups.len() > 1 && total_reqs >= 256 {
            let group_outcomes: Vec<(String, EpistemicResult<SpaceGroupOutcome>)> =
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(space_groups.len());
                    for (sp_name, group) in space_groups {
                        let rg = &run_group;
                        handles.push(scope.spawn(move || {
                            let res = rg(&sp_name, group);
                            (sp_name, res)
                        }));
                    }
                    let mut out = Vec::with_capacity(handles.len());
                    for h in handles {
                        if let Ok(pair) = h.join() {
                            out.push(pair);
                        }
                    }
                    out
                });
            for (sp_name, outcome_res) in group_outcomes {
                let (local_results, did_write, needs_ckpt, overflowed) = outcome_res?;
                for (orig_idx, step) in local_results {
                    if let Some(slot) = results.get_mut(orig_idx) {
                        *slot = Some(step);
                    }
                }
                if did_write {
                    any_did_write = true;
                }
                if needs_ckpt {
                    any_needs_ckpt = true;
                    last_ckpt_space = Some(sp_name);
                }
                if overflowed {
                    any_overflowed = true;
                }
            }
        } else {
            for (sp_name, group) in space_groups {
                let (local_results, did_write, needs_ckpt, overflowed) =
                    run_group(&sp_name, group)?;
                for (orig_idx, step) in local_results {
                    if let Some(slot) = results.get_mut(orig_idx) {
                        *slot = Some(step);
                    }
                }
                if did_write {
                    any_did_write = true;
                }
                if needs_ckpt {
                    any_needs_ckpt = true;
                    last_ckpt_space = Some(sp_name);
                }
                if overflowed {
                    any_overflowed = true;
                }
            }
        }
        drop(wg);

        if any_did_write {
            xg.mark_mutated();
        }
        if self.maybe_auto_checkpoint(last_ckpt_space.as_deref(), any_needs_ckpt, any_overflowed)? {
            xg.mark_mutated();
        }

        let ordered_results = results
            .into_iter()
            .map(|slot| {
                slot.unwrap_or_else(|| {
                    Err(EpistemicError::InvalidInput(
                        "missing batch result slot".into(),
                    ))
                })
            })
            .collect();
        Ok(ordered_results)
    }

    pub fn transition_atom(
        &self,
        mut req: TransitionRequest,
    ) -> EpistemicResult<TransitionResponse> {
        let mut xg = self.inner.enter_xproc_write()?;
        let now = req.now_ms.unwrap_or_else(current_unix_ms);
        req.now_ms = Some(now);
        let sp = self.inner.resolve_space_for_transition(&req)?;
        req.space_id = sp.clone();
        let wal_req = req.clone();

        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let shard_arc = self
            .inner
            .get_shard(&sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.clone(),
            })?;

        let (resp, touched, pending_wal, did_commit) = {
            let mut shard = shard_arc.write_exclusive()?;
            if !self.inner.ensure_shard_materialized(&mut shard)? {
                return Err(EpistemicError::NotFound {
                    entity: "space",
                    id: sp,
                });
            }
            let need_history = matches!(
                req.action,
                crate::epistemic::TransitionAction::Corroborate { .. }
            );
            self.inner
                .ensure_shard_ledger_ready_for_write(&mut shard, need_history)?;

            let (resp, committed, touched) = {
                let space = shard.state_mut().ok_or_else(|| EpistemicError::NotFound {
                    entity: "space",
                    id: sp.clone(),
                })?;
                let prev_len = space.epistemic.ledger().len();
                let resp = space.epistemic.transition_atom(req)?;
                let committed = space.epistemic.ledger().len() > prev_len;
                let (touched, next_summary) = if committed {
                    let ids = space.record_ingested_events(prev_len);
                    space.sync_soa_atoms(&ids)?;
                    space.refresh_active_count();
                    (ids, Some(space.summary()))
                } else {
                    (Vec::new(), None)
                };
                if let Some(sum) = next_summary {
                    shard.summary = sum;
                }
                (resp, committed, touched)
            };

            let pending_wal = if committed {
                self.inner.index_atom_space(&touched, &sp)?;
                let (kind, payload) = encode_wal_op(&WalOp::TransitionAtom(Box::new(wal_req)))?;
                Some(
                    self.inner
                        .prepare_wal_append_for_space(Some(&sp), kind, 0, &payload)?,
                )
            } else {
                None
            };
            (resp, touched, pending_wal, committed)
        };
        let (needs_ckpt, overflowed) = if let Some(pending) = pending_wal {
            self.inner.finish_wal_append(pending)?
        } else {
            (false, false)
        };
        drop(wg);
        if did_commit {
            xg.mark_mutated();
        }

        let _ = touched;
        if self.maybe_auto_checkpoint(Some(&sp), needs_ckpt, overflowed)? {
            xg.mark_mutated();
        }
        Ok(resp)
    }

    pub fn apply_feedback(&self, mut req: FeedbackRequest) -> EpistemicResult<FeedbackResponse> {
        let mut xg = self.inner.enter_xproc_write()?;
        let now = req.now_ms.unwrap_or_else(current_unix_ms);
        req.now_ms = Some(now);
        let wal_req = req.clone();
        let sp = self
            .inner
            .resolve_space_for_frame(&req.frame_id)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "frame",
                id: req.frame_id.clone(),
            })?;

        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let shard_arc = self
            .inner
            .get_shard(&sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.clone(),
            })?;

        let (resp, needs_ckpt, overflowed, did_commit) = {
            let mut shard = shard_arc.write_exclusive()?;
            let _ = self.inner.ensure_shard_materialized(&mut shard)?;
            self.inner
                .ensure_shard_ledger_ready_for_write(&mut shard, false)?;

            let (resp, committed, touched) = {
                let space = shard.state_mut().ok_or_else(|| EpistemicError::NotFound {
                    entity: "space",
                    id: sp.clone(),
                })?;
                let prev_len = space.epistemic.ledger().len();
                let resp = space.epistemic.apply_feedback(req)?;
                let committed = space.epistemic.ledger().len() > prev_len;
                let (touched, next_summary) = if committed {
                    let ids = space.record_ingested_events(prev_len);
                    space.sync_soa_atoms(&ids)?;
                    space.refresh_active_count();
                    (ids, Some(space.summary()))
                } else {
                    (Vec::new(), None)
                };
                if let Some(sum) = next_summary {
                    shard.summary = sum;
                }
                (resp, committed, touched)
            };

            let mut needs_ckpt = false;
            let mut overflowed = false;
            if committed {
                self.inner.index_atom_space(&touched, &sp)?;
                let (kind, payload) = encode_wal_op(&WalOp::ApplyFeedback(Box::new(wal_req)))?;
                let (appended, ckpt) =
                    self.inner
                        .wal_append_for_space(Some(&sp), kind, 0, &payload)?;
                needs_ckpt = ckpt;
                overflowed = !appended;
            }
            (resp, needs_ckpt, overflowed, committed)
        };
        drop(wg);
        if did_commit {
            xg.mark_mutated();
        }

        if self.maybe_auto_checkpoint(Some(&sp), needs_ckpt, overflowed)? {
            xg.mark_mutated();
        }
        Ok(resp)
    }

    pub fn add_hyperedge(
        &self,
        space_id: &str,
        src_atom_id: &str,
        relation: &str,
        dst_atom_id: &str,
        weight_q16: u16,
    ) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_write()?;
        let sp = space_id.trim();
        if sp.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "space_id must not be empty".into(),
            ));
        }
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let shard_arc = self
            .inner
            .get_shard(sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })?;

        let (needs_ckpt, overflowed) = {
            let mut shard = shard_arc.write_exclusive()?;
            if !self.inner.ensure_shard_materialized(&mut shard)? {
                return Err(EpistemicError::NotFound {
                    entity: "space",
                    id: sp.to_owned(),
                });
            }
            if let Some(space) = shard.state_mut() {
                space.add_custom_hyperedge(src_atom_id, relation, dst_atom_id, weight_q16)?;
                space.flush_recall_indexes()?;
            }
            let (kind, payload) = encode_wal_op(&WalOp::AddHyperEdge {
                space_id: sp.to_owned(),
                src_atom_id: src_atom_id.to_owned(),
                relation: relation.to_owned(),
                dst_atom_id: dst_atom_id.to_owned(),
                weight_q16,
            })?;
            let (appended, ckpt) = self
                .inner
                .wal_append_for_space(Some(sp), kind, 0, &payload)?;
            (ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();

        let _ = self.maybe_auto_checkpoint(Some(sp), needs_ckpt, overflowed)?;
        Ok(())
    }

    pub fn record_frame(&self, frame: FrameRecord) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_write()?;
        let sp = frame.space_id.trim().to_owned();
        if sp.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "frame space_id must not be empty".into(),
            ));
        }
        let fid = frame.frame_id.clone();
        let wal_frame = frame.clone();

        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let shard_arc = self.inner.get_or_create_shard(&sp)?;
        let (needs_ckpt, overflowed) = {
            let mut shard = shard_arc.write_exclusive()?;
            let _ = self.inner.ensure_shard_materialized(&mut shard)?;
            {
                let next_summary = {
                    let space = shard.state_mut().ok_or_else(|| EpistemicError::NotFound {
                        entity: "space",
                        id: sp.clone(),
                    })?;
                    space.epistemic.register_frame(frame)?;
                    space.dirty = true;
                    space.summary()
                };
                shard.summary = next_summary;
            }
            self.inner.index_frame_space(&fid, &sp)?;
            let (kind, payload) = encode_wal_op(&WalOp::RecordFrame(Box::new(wal_frame)))?;
            let (appended, ckpt) = self
                .inner
                .wal_append_for_space(Some(&sp), kind, 0, &payload)?;
            (ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();

        let _ = self.maybe_auto_checkpoint(Some(&sp), needs_ckpt, overflowed)?;
        Ok(())
    }
}
