use std::collections::BTreeSet;

use crate::epistemic::{AssertRequest, EpistemicError, EpistemicResult};
use crate::native_db::wal_codec::WalOp;
use crate::native_db::{NativeDbInner, lock_err};

impl NativeDbInner {
    pub(crate) fn apply_recovered_wal_op(&self, op: WalOp) -> EpistemicResult<()> {
        match op {
            WalOp::AssertAtom(req) => self.apply_recovered_assert(*req)?,
            WalOp::AssertBatch(reqs) => {
                let mut touched_spaces = BTreeSet::new();
                for req in reqs {
                    let sp = req.space_id.trim().to_owned();
                    let shard_arc = self.get_or_create_shard(&sp)?;
                    let mut shard = shard_arc.write_exclusive()?;
                    let _ = self.ensure_shard_materialized(&mut shard)?;
                    self.ensure_shard_events_loaded(&mut shard)?;
                    let touched = if let Some(space) = shard.state_mut() {
                        let prev_len = space.epistemic.ledger().len();
                        let _ = space.epistemic.assert_atom(req)?;
                        let ids = space.record_ingested_events(prev_len);
                        space.sync_soa_atoms(&ids)?;
                        ids
                    } else {
                        Vec::new()
                    };
                    drop(shard);
                    self.index_atom_space(&touched, &sp)?;
                    touched_spaces.insert(sp);
                }
                for sp in touched_spaces {
                    if let Some(shard_arc) = self.get_shard(&sp)? {
                        let mut shard = shard_arc.write_exclusive()?;
                        if let Some(space) = shard.state_mut() {
                            space.refresh_active_count();
                            shard.summary = space.summary();
                        }
                    }
                }
            }
            WalOp::TransitionAtom(req) => {
                let sp = self.resolve_space_for_transition(&req)?;
                let Some(shard_arc) = self.get_shard(&sp)? else {
                    return Ok(());
                };
                let mut shard = shard_arc.write_exclusive()?;
                let _ = self.ensure_shard_materialized(&mut shard)?;
                self.ensure_shard_events_loaded(&mut shard)?;
                let touched = if let Some(space) = shard.state_mut() {
                    let prev_len = space.epistemic.ledger().len();
                    let _ = space.epistemic.transition_atom(*req)?;
                    let ids = space.record_ingested_events(prev_len);
                    space.sync_soa_atoms(&ids)?;
                    space.refresh_active_count();
                    shard.summary = space.summary();
                    ids
                } else {
                    Vec::new()
                };
                drop(shard);
                self.index_atom_space(&touched, &sp)?;
            }
            WalOp::ApplyFeedback(req) => {
                let sp = self
                    .resolve_space_for_frame(&req.frame_id)?
                    .ok_or_else(|| EpistemicError::NotFound {
                        entity: "frame",
                        id: req.frame_id.clone(),
                    })?;
                let Some(shard_arc) = self.get_shard(&sp)? else {
                    return Ok(());
                };
                let mut shard = shard_arc.write_exclusive()?;
                let _ = self.ensure_shard_materialized(&mut shard)?;
                self.ensure_shard_events_loaded(&mut shard)?;
                let touched = if let Some(space) = shard.state_mut() {
                    let prev_len = space.epistemic.ledger().len();
                    let _ = space.epistemic.apply_feedback(*req)?;
                    let ids = space.record_ingested_events(prev_len);
                    space.sync_soa_atoms(&ids)?;
                    space.refresh_active_count();
                    shard.summary = space.summary();
                    ids
                } else {
                    Vec::new()
                };
                drop(shard);
                self.index_atom_space(&touched, &sp)?;
            }
            WalOp::RecordFrame(frame) => {
                let sp = frame.space_id.trim().to_owned();
                let fid = frame.frame_id.clone();
                let shard_arc = self.get_or_create_shard(&sp)?;
                let mut shard = shard_arc.write_exclusive()?;
                let _ = self.ensure_shard_materialized(&mut shard)?;
                if let Some(space) = shard.state_mut() {
                    space.epistemic.register_frame(*frame)?;
                    space.dirty = true;
                    shard.summary = space.summary();
                }
                drop(shard);
                self.index_frame_space(&fid, &sp)?;
            }
            WalOp::PutBlob {
                space_id,
                created_at_ms,
                payload,
            } => {
                let mut blobs = self.blobs.write().map_err(|_| lock_err("blobs"))?;
                let _ = blobs.put_with_ts(&space_id, &payload, created_at_ms)?;
            }
            WalOp::PutBlobsBatch(items) => {
                let mut blobs = self.blobs.write().map_err(|_| lock_err("blobs"))?;
                for (space_id, created_at_ms, payload) in items {
                    let _ = blobs.put_with_ts(&space_id, &payload, created_at_ms)?;
                }
            }
            WalOp::SweepBlobs { removed_ids } => {
                let mut blobs = self.blobs.write().map_err(|_| lock_err("blobs"))?;
                let _ = blobs.remove_ids(&removed_ids)?;
                drop(blobs);
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                aux.remove_blobs(&removed_ids);
            }
            WalOp::AddHyperEdge {
                space_id,
                src_atom_id,
                relation,
                dst_atom_id,
                weight_q16,
            } => {
                if let Some(shard_arc) = self.get_shard(&space_id)? {
                    let mut shard = shard_arc.write_exclusive()?;
                    let _ = self.ensure_shard_materialized(&mut shard)?;
                    if let Some(space) = shard.state_mut() {
                        space.add_custom_hyperedge(
                            &src_atom_id,
                            &relation,
                            &dst_atom_id,
                            weight_q16,
                        )?;
                    }
                }
            }
            WalOp::AuxBlobMeta {
                space_id,
                meta,
                is_utf8,
            } => {
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                let _ = aux.insert_blob(&space_id, *meta, is_utf8);
            }
            WalOp::AuxIdempotency { key, receipt } => {
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                aux.record_idempotency(&key, receipt);
            }
            WalOp::AuxSpacePrefix {
                space_id,
                epoch,
                prefix_hash,
            } => {
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                aux.update_space_prefix_state(&space_id, epoch, &prefix_hash);
            }
            WalOp::AuxSynopsis { space_id, synopsis } => {
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                aux.upsert_space_synopsis(&space_id, *synopsis);
            }
            WalOp::AuxGlobalCursor {
                record,
                engine_seq,
                engine_event_count,
            } => {
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                aux.apply_wal_global_event(*record, engine_seq, engine_event_count);
            }
        }
        Ok(())
    }

    fn apply_recovered_assert(&self, req: AssertRequest) -> EpistemicResult<()> {
        let sp = req.space_id.trim().to_owned();
        let shard_arc = self.get_or_create_shard(&sp)?;
        let mut shard = shard_arc.write_exclusive()?;
        let _ = self.ensure_shard_materialized(&mut shard)?;
        self.ensure_shard_events_loaded(&mut shard)?;
        let touched = if let Some(space) = shard.state_mut() {
            let prev_len = space.epistemic.ledger().len();
            let _ = space.epistemic.assert_atom(req)?;
            let ids = space.record_ingested_events(prev_len);
            space.sync_soa_atoms(&ids)?;
            space.refresh_active_count();
            shard.summary = space.summary();
            ids
        } else {
            Vec::new()
        };
        drop(shard);
        self.index_atom_space(&touched, &sp)?;
        Ok(())
    }
}
