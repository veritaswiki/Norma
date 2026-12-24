use std::collections::BTreeMap;

use norma_core::{BlobMeta, DocumentSynopsis, EventRecord as CoreEventRecord};

use crate::epistemic::EpistemicResult;
use crate::ledger::EventRecord;
use crate::native_db::aux::{AuxBlobRecord, GlobalEventInput};
use crate::native_db::wal_codec::{WalOp, encode_wal_op};
use crate::native_db::{NativeDb, lock_err};

pub type GlobalEventStats = (u64, u64, BTreeMap<String, (u64, u64)>, u64);

impl NativeDb {
    pub fn record_blob_meta(
        &self,
        space_id: &str,
        meta: BlobMeta,
        is_utf8: bool,
    ) -> EpistemicResult<BlobMeta> {
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_aux_loaded()?;
        let (stored, needs_ckpt, overflowed) = {
            let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
            let stored = aux.insert_blob(space_id.trim(), meta, is_utf8);
            let (kind, payload) = encode_wal_op(&WalOp::AuxBlobMeta {
                space_id: space_id.trim().to_owned(),
                meta: Box::new(stored.clone()),
                is_utf8,
            })?;
            let (appended, ckpt) = self.inner.wal_append_or_overflow(kind, 0, &payload)?;
            (stored, ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();
        let _ = self.maybe_auto_checkpoint(None, needs_ckpt, overflowed)?;
        Ok(stored)
    }

    pub fn record_blob_metas_batch(
        &self,
        items: &[(&str, BlobMeta, bool)],
    ) -> EpistemicResult<Vec<BlobMeta>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut xg = self.inner.enter_xproc_write()?;
        let mut wg_opt = Some(
            self.inner
                .write_gate
                .read()
                .map_err(|_| lock_err("write_gate"))?,
        );
        self.inner.ensure_aux_loaded()?;
        let mut needs_ckpt = false;
        let mut res = Vec::with_capacity(items.len());
        for (space_id, meta, is_utf8) in items {
            let sp = space_id.trim();
            let (kind, payload, stored) = {
                let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
                let stored = aux.insert_blob(sp, meta.clone(), *is_utf8);
                let (kind, payload) = encode_wal_op(&WalOp::AuxBlobMeta {
                    space_id: sp.to_owned(),
                    meta: Box::new(stored.clone()),
                    is_utf8: *is_utf8,
                })?;
                (kind, payload, stored)
            };
            let (appended, ckpt) = self.inner.wal_append_or_overflow(kind, 0, &payload)?;
            if !appended {
                drop(wg_opt.take());
                let _ = self.checkpoint_compact_internal(None, false)?;
                wg_opt = Some(
                    self.inner
                        .write_gate
                        .read()
                        .map_err(|_| lock_err("write_gate"))?,
                );
                needs_ckpt = false;
            } else if ckpt {
                needs_ckpt = true;
            }
            res.push(stored);
        }
        drop(wg_opt);
        xg.mark_mutated();
        let _ = self.maybe_auto_checkpoint(None, needs_ckpt, false)?;
        Ok(res)
    }

    pub fn get_blob_meta(&self, blob_id: &str) -> EpistemicResult<Option<BlobMeta>> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.get_blob_meta(blob_id))
    }

    pub fn get_aux_blob_record(&self, blob_id: &str) -> EpistemicResult<Option<AuxBlobRecord>> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.get_blob_record(blob_id))
    }

    pub fn list_blob_ids(&self) -> EpistemicResult<Vec<String>> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.list_blob_ids())
    }

    pub fn blob_count(&self) -> EpistemicResult<usize> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.blobs.len())
    }

    pub fn resolve_blob_id_or_prefix(&self, id_or_prefix: &str) -> EpistemicResult<Option<String>> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.resolve_blob_id_or_prefix(id_or_prefix))
    }

    pub fn blob_accessible_in_spaces(
        &self,
        blob_id: &str,
        spaces: &[String],
    ) -> EpistemicResult<bool> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.blob_accessible_in_spaces(blob_id, spaces))
    }

    pub fn remove_aux_blob_metas(&self, removed_ids: &[String]) -> EpistemicResult<()> {
        if removed_ids.is_empty() {
            return Ok(());
        }
        self.inner.ensure_aux_loaded()?;
        let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
        aux.remove_blobs(removed_ids);
        Ok(())
    }

    pub fn check_idempotency(
        &self,
        key: &str,
    ) -> EpistemicResult<Option<crate::native_db::aux::AuxIdempotencyReceipt>> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.check_idempotency(key))
    }

    pub fn record_idempotency(
        &self,
        key: &str,
        receipt: crate::native_db::aux::AuxIdempotencyReceipt,
    ) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_aux_loaded()?;
        let (needs_ckpt, overflowed) = {
            let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
            aux.record_idempotency(key, receipt);
            let (kind, payload) = encode_wal_op(&WalOp::AuxIdempotency {
                key: key.to_owned(),
                receipt,
            })?;
            let (appended, ckpt) = self.inner.wal_append_or_overflow(kind, 0, &payload)?;
            (ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();
        let _ = self.maybe_auto_checkpoint(None, needs_ckpt, overflowed)?;
        Ok(())
    }

    pub fn space_prefix_state(&self, space_id: &str) -> EpistemicResult<Option<(u32, String)>> {
        let _hot = self.inner.check_xproc_hot()?;
        self.inner.ensure_aux_loaded()?;
        let sp = space_id.trim();
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.space_prefix_state(sp))
    }

    pub fn update_space_prefix_state(
        &self,
        space_id: &str,
        epoch: u32,
        prefix_hash: &str,
    ) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_aux_loaded()?;
        let sp = space_id.trim().to_owned();
        let (needs_ckpt, overflowed) = {
            let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
            aux.update_space_prefix_state(&sp, epoch, prefix_hash);
            let (kind, payload) = encode_wal_op(&WalOp::AuxSpacePrefix {
                space_id: sp.clone(),
                epoch,
                prefix_hash: prefix_hash.to_owned(),
            })?;
            let (appended, ckpt) = self.inner.wal_append_or_overflow(kind, 0, &payload)?;
            (ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();
        let _ = self.maybe_auto_checkpoint(Some(&sp), needs_ckpt, overflowed)?;
        Ok(())
    }

    pub fn space_synopses(&self, space_id: &str) -> EpistemicResult<Vec<DocumentSynopsis>> {
        let _xg = self.inner.enter_xproc_read()?;
        self.inner.ensure_aux_loaded()?;
        let sp = space_id.trim();
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.space_synopses(sp))
    }

    pub fn upsert_space_synopsis(
        &self,
        space_id: &str,
        syn: DocumentSynopsis,
    ) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_aux_loaded()?;
        let sp = space_id.trim().to_owned();
        let (needs_ckpt, overflowed) = {
            let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
            aux.upsert_space_synopsis(&sp, syn.clone());
            let (kind, payload) = encode_wal_op(&WalOp::AuxSynopsis {
                space_id: sp.clone(),
                synopsis: Box::new(syn),
            })?;
            let (appended, ckpt) = self.inner.wal_append_or_overflow(kind, 0, &payload)?;
            (ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();
        let _ = self.maybe_auto_checkpoint(Some(&sp), needs_ckpt, overflowed)?;
        Ok(())
    }

    pub fn append_global_event(&self, inp: GlobalEventInput) -> EpistemicResult<u64> {
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_aux_loaded()?;
        let engine_seq = inp.engine_seq;
        let engine_event_count = inp.engine_event_count;
        let (seq, needs_ckpt, overflowed) = {
            let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
            let (seq, rec) = aux.append_global_event(inp);
            let (kind, payload) = encode_wal_op(&WalOp::AuxGlobalCursor {
                record: Box::new(rec),
                engine_seq,
                engine_event_count,
            })?;
            let (appended, ckpt) = self.inner.wal_append_or_overflow(kind, 0, &payload)?;
            (seq, ckpt, !appended)
        };
        drop(wg);
        xg.mark_mutated();
        let _ = self.maybe_auto_checkpoint(None, needs_ckpt, overflowed)?;
        Ok(seq)
    }

    pub fn global_events_after(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> EpistemicResult<(u64, Vec<CoreEventRecord>)> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.global_events_after(since_seq, limit))
    }

    pub fn translate_engine_seq(&self, global_seq: u64) -> EpistemicResult<u64> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.translate_engine_seq(global_seq))
    }

    pub fn translate_read_cut_seq(&self, space_id: &str, global_cut: u64) -> EpistemicResult<u64> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.translate_read_cut_seq(space_id.trim(), global_cut))
    }

    pub fn global_event_stats(&self) -> EpistemicResult<GlobalEventStats> {
        self.inner.ensure_aux_loaded()?;
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok((
            aux.last_global_seq,
            aux.total_global_events,
            aux.space_event_stats.clone(),
            aux.engine_events_recorded,
        ))
    }

    pub fn inspect_events(
        &self,
        space_id: Option<&str>,
        since_seq: u64,
        limit: usize,
    ) -> EpistemicResult<(u64, Vec<EventRecord>, Vec<CoreEventRecord>)> {
        let (head_seq, global_evs) = self.global_events_after(since_seq, limit)?;
        let engine_evs = self.events_after(space_id, since_seq, limit)?;
        Ok((head_seq, engine_evs, global_evs))
    }

    pub fn bump_catalog_epoch(&self) -> EpistemicResult<u64> {
        let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
        aux.catalog_epoch = aux.catalog_epoch.saturating_add(1);
        Ok(aux.catalog_epoch)
    }

    pub fn catalog_epoch(&self) -> EpistemicResult<u64> {
        let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
        Ok(aux.catalog_epoch)
    }
}
