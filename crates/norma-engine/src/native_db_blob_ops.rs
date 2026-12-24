use std::collections::BTreeSet;

use norma_core::{LifecycleState, collect_atom_blob_refs};

use crate::epistemic::helpers::current_unix_ms;
use crate::epistemic::{EpistemicError, EpistemicResult};
use crate::native_db::blobs::{BlobRecordMeta, BlobSlice, BlobStoreState, BlobSweepReport};
use crate::native_db::wal_codec::{
    WalOp, encode_put_blob_wal, encode_put_blobs_batch_wal, encode_wal_op,
};
use crate::native_db::{NativeDb, lock_err};

impl NativeDb {
    pub fn put_blob(&self, space_id: &str, payload: &[u8]) -> EpistemicResult<String> {
        let mut xg = self.inner.enter_xproc_write()?;
        let sp = space_id.trim();
        if sp.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "space_id must not be empty for put_blob".into(),
            ));
        }
        let now = current_unix_ms();
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let (blob_id, needs_ckpt, overflowed, did_change) = {
            let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
            let (blob_id, changed) = blobs.put_with_ts(sp, payload, now)?;
            let mut ckpt = false;
            let mut overflowed = false;
            if changed {
                let (kind, wal_bytes) = encode_put_blob_wal(sp, now, payload)?;
                let (appended, c) = self.inner.wal_append_or_overflow(kind, 0, &wal_bytes)?;
                ckpt = c;
                overflowed = !appended;
            }
            (blob_id, ckpt, overflowed, changed)
        };
        drop(wg);
        if did_change {
            xg.mark_mutated();
        }
        if self.maybe_auto_checkpoint(None, needs_ckpt, overflowed)? {
            xg.mark_mutated();
        }
        Ok(blob_id)
    }

    pub fn put_blobs_batch(&self, items: &[(&str, &[u8])]) -> EpistemicResult<Vec<String>> {
        const WAL_SUBBATCH_MAX_BYTES: usize = 128 * 1024;
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let now = current_unix_ms();
        let mut needs_ckpt = false;
        let mut overflowed = false;
        let mut did_change = false;
        let ids = {
            let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
            let mut ids = Vec::with_capacity(items.len());
            let mut changed_items: Vec<(&str, i64, &[u8])> = Vec::new();
            for &(space_id, payload) in items {
                let sp = space_id.trim();
                if sp.is_empty() {
                    return Err(EpistemicError::InvalidInput(
                        "space_id must not be empty for put_blob".into(),
                    ));
                }
                let (blob_id, changed) = blobs.put_with_ts(sp, payload, now)?;
                if changed {
                    changed_items.push((sp, now, payload));
                }
                ids.push(blob_id);
            }
            if !changed_items.is_empty() {
                did_change = true;
                let mut chunk_start = 0usize;
                while chunk_start < changed_items.len() {
                    let mut chunk_bytes = 0usize;
                    let mut chunk_end = chunk_start;
                    while let Some(&(sp, _, payload)) = changed_items.get(chunk_end) {
                        let item_est = sp.len().saturating_add(payload.len()).saturating_add(16);
                        if chunk_end > chunk_start
                            && chunk_bytes.saturating_add(item_est) > WAL_SUBBATCH_MAX_BYTES
                        {
                            break;
                        }
                        chunk_bytes = chunk_bytes.saturating_add(item_est);
                        chunk_end += 1;
                    }
                    if let Some(chunk) = changed_items.get(chunk_start..chunk_end) {
                        let (kind, wal_bytes) = encode_put_blobs_batch_wal(chunk)?;
                        let (appended, ckpt) =
                            self.inner.wal_append_or_overflow(kind, 0, &wal_bytes)?;
                        if ckpt {
                            needs_ckpt = true;
                        }
                        if !appended {
                            overflowed = true;
                            break;
                        }
                    }
                    chunk_start = chunk_end;
                }
            }
            ids
        };
        drop(wg);
        if did_change {
            xg.mark_mutated();
        }
        if self.maybe_auto_checkpoint(None, needs_ckpt, overflowed)? {
            xg.mark_mutated();
        }
        Ok(ids)
    }

    pub fn get_blob(
        &self,
        space_id: Option<&str>,
        blob_id: &str,
    ) -> EpistemicResult<Option<Vec<u8>>> {
        {
            let blobs = self.inner.blobs.read().map_err(|_| lock_err("blobs"))?;
            if let Some(res) = blobs.get_readonly(space_id, blob_id) {
                return res;
            }
        }
        let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
        blobs.get(space_id, blob_id)
    }

    pub fn get_blob_slice(
        &self,
        space_id: Option<&str>,
        blob_id: &str,
        offset: usize,
        max_bytes: usize,
    ) -> EpistemicResult<Option<BlobSlice>> {
        {
            let blobs = self.inner.blobs.read().map_err(|_| lock_err("blobs"))?;
            if let Some(res) = blobs.get_readonly(space_id, blob_id) {
                return Ok(
                    res?.map(|raw| BlobStoreState::slice_raw(blob_id, &raw, offset, max_bytes))
                );
            }
        }
        let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
        blobs.get_slice(space_id, blob_id, offset, max_bytes)
    }

    #[must_use]
    pub fn blob_exists(&self, blob_id: &str) -> bool {
        {
            let blobs = match self.inner.blobs.read() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(found) = blobs.exists_readonly(blob_id) {
                return found;
            }
        }
        let mut blobs = match self.inner.blobs.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        blobs.exists(blob_id).unwrap_or(false)
    }

    #[must_use]
    pub fn blob_meta(&self, blob_id: &str) -> Option<BlobRecordMeta> {
        {
            let blobs = match self.inner.blobs.read() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(meta) = blobs.meta_readonly(blob_id) {
                return meta;
            }
        }
        let mut blobs = match self.inner.blobs.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        blobs.meta(blob_id).ok().flatten()
    }

    pub fn sweep_unreferenced_blobs(&self) -> EpistemicResult<BlobSweepReport> {
        let mut xg = self.inner.enter_xproc_write()?;
        let wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_all_spaces_materialized()?;
        let mut referenced = BTreeSet::new();
        for (_, arc) in self.inner.snapshot_shards_sorted()? {
            let shard = arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(ref space) = shard.state {
                for atom in space.epistemic.atoms().values() {
                    if atom.status != LifecycleState::Tombstone {
                        for b in collect_atom_blob_refs(atom) {
                            let clean = b.trim();
                            let stripped = clean.strip_prefix("@blob:").unwrap_or(clean);
                            referenced.insert(stripped.to_owned());
                        }
                    }
                }
            }
        }
        let (report, needs_ckpt, overflowed) = {
            let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
            blobs.ensure_loaded()?;
            let total_before = blobs.len();
            let unreferenced = blobs.collect_unreferenced_ids(&referenced)?;
            let (swept_count, bytes_reclaimed) = blobs.remove_ids(&unreferenced)?;
            let mut ckpt = false;
            let mut overflowed = false;
            if swept_count > 0 {
                self.inner.ensure_aux_loaded()?;
                {
                    let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
                    aux.remove_blobs(&unreferenced);
                }
                let (kind, wal_bytes) = encode_wal_op(&WalOp::SweepBlobs {
                    removed_ids: unreferenced,
                })?;
                let (appended, c) = self.inner.wal_append_or_overflow(kind, 0, &wal_bytes)?;
                ckpt = c;
                overflowed = !appended;
            }
            (
                BlobSweepReport {
                    total_before,
                    referenced_count: total_before.saturating_sub(swept_count),
                    swept_count,
                    bytes_reclaimed,
                },
                ckpt,
                overflowed,
            )
        };
        drop(wg);
        if report.swept_count > 0 {
            xg.mark_mutated();
        }
        if self.maybe_auto_checkpoint(None, needs_ckpt, overflowed)? {
            xg.mark_mutated();
        }
        Ok(report)
    }
}
