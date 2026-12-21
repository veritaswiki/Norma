use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::native_db::catalog::{
    CatalogSpaceEntry, ROOT_CATALOG_SPACE_KEY, RootCatalog, SPACES_DIR_NAME,
    atomic_write_space_file_opts, cleanup_orphan_space_files, space_file_name_for_hash,
    sync_spaces_dir,
};
use crate::native_db::runtime::PersistedSpaceView;
use crate::native_db::wal_codec::{
    EngineDurabilityMode, NativeDbMeta, WAL_SHARDS_DIR_NAME, build_space_bloom,
};
use crate::native_db::{
    BLOBS_FILE_NAME, CheckpointReport, NativeDb, SEGMENT_FILE_NAME, SpaceShardHandle,
    ensure_dir_0700_fast, lock_err,
};
use crate::segment::{Nmg1SegmentHeader, Nmg1SegmentReader, Nmg1SegmentWriter};
use std::sync::atomic::Ordering;

const ATOM_SPACES_COMPACT_THRESHOLD: usize = 2_048;
const ACTIVE_SPACE_KEEP_EVENTS_MAX: usize = 128;

type PersistedSegmentBatch = (
    Nmg1SegmentHeader,
    u64,
    BTreeSet<String>,
    BTreeMap<String, CatalogSpaceEntry>,
    Vec<String>,
    BTreeMap<String, usize>,
);

impl NativeDb {
    pub(crate) fn checkpoint_compact_internal(
        &self,
        keep_events_space: Option<&str>,
        explicit_compact: bool,
    ) -> EpistemicResult<CheckpointReport> {
        let _ckpt_guard = self
            .inner
            .checkpoint_lock
            .lock()
            .map_err(|_| lock_err("checkpoint_lock"))?;
        let mut wg_opt = Some(
            self.inner
                .write_gate
                .write()
                .map_err(|_| lock_err("write_gate"))?,
        );

        let data_dir = &self.inner.data_dir;
        let seg_path = data_dir.join(SEGMENT_FILE_NAME);
        let blobs_path = data_dir.join(BLOBS_FILE_NAME);
        let meta_path = &self.inner.meta_path;

        let wal_shards = self.inner.snapshot_wal_shards();
        let mut rotated_slots = Vec::with_capacity(wal_shards.len());
        let mut wal_bytes_reclaimed = 0u64;
        let mut max_wal_seq = self.inner.last_checkpoint_seq.load(Ordering::Acquire);
        for ws in &wal_shards {
            wal_bytes_reclaimed = wal_bytes_reclaimed.saturating_add(ws.current_bytes());
            let (old_slot_idx, slot_max) = ws.begin_ping_pong_checkpoint()?;
            max_wal_seq = max_wal_seq.max(slot_max);
            rotated_slots.push((Arc::clone(ws), old_slot_idx));
        }
        drop(wal_shards);
        if let Ok(mut lw) = self.inner.legacy_wal.lock()
            && let Some(ref mut w) = *lw
        {
            wal_bytes_reclaimed = wal_bytes_reclaimed.saturating_add(w.current_bytes());
            max_wal_seq = max_wal_seq.max(w.next_seq().saturating_sub(1));
        }
        let gseq_cur = self
            .inner
            .global_seq
            .read()
            .map_err(|_| lock_err("global_seq"))?
            .current_ticket();
        let checkpoint_seq = max_wal_seq.max(gseq_cur);
        drop(wg_opt.take());

        let (blobs_bytes, blobs_dirty, blob_count, blob_raw, blob_packed) = {
            let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
            let was_dirty = blobs.is_dirty();
            let bytes = if was_dirty || (!blobs_path.exists() && blobs.len() > 0) {
                blobs.ensure_loaded()?;
                let n = blobs.save_atomic(&blobs_path)?;
                blobs.clear_dirty();
                n
            } else if blobs_path.exists() {
                std::fs::metadata(&blobs_path)?.len()
            } else {
                0
            };
            (
                bytes,
                was_dirty,
                blobs.len(),
                blobs.total_raw_bytes(),
                blobs.total_packed_bytes(),
            )
        };

        let durable_sync =
            explicit_compact || self.inner.durability_mode() == EngineDurabilityMode::StrictDurable;

        let shards = self.inner.snapshot_shards_sorted()?;
        let mut any_space_dirty = false;
        for (sid, arc) in &shards {
            let g = arc.read().map_err(|_| lock_err("shard"))?;
            let want_high = explicit_compact || keep_events_space != Some(sid.as_str());
            if want_high && g.fast_compressed {
                any_space_dirty = true;
                break;
            }
            if let Some(ref space) = g.state {
                if space.dirty || !g.in_segment {
                    any_space_dirty = true;
                    break;
                }
            } else if !g.in_segment {
                any_space_dirty = true;
                break;
            }
        }

        let aux_dirty = self
            .inner
            .aux_loaded
            .load(std::sync::atomic::Ordering::Acquire)
            && self.inner.aux.read().map_err(|_| lock_err("aux"))?.dirty;
        let has_segment = self
            .inner
            .meta
            .read()
            .map_err(|_| lock_err("meta"))?
            .segment
            .is_some();

        if !any_space_dirty && has_segment && (blobs_dirty || aux_dirty) {
            let mut summaries = BTreeMap::new();
            let mut blooms = BTreeMap::new();
            for (sid, arc) in &shards {
                let g = arc.read().map_err(|_| lock_err("shard"))?;
                summaries.insert(sid.clone(), g.summary.clone());
                if let Some(ref b) = g.bloom {
                    blooms.insert(sid.clone(), b.clone());
                }
            }
            let (merkle_root, frame_spaces, spaces_written, segment_seq) = {
                let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
                (
                    meta.meta_merkle_root,
                    meta.frame_spaces.clone(),
                    meta.segment_space_ids.len(),
                    meta.segment
                        .as_ref()
                        .map_or(checkpoint_seq, Nmg1SegmentReader::checkpoint_seq),
                )
            };
            let aux_bytes = {
                self.inner.ensure_aux_loaded()?;
                let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
                let bytes = aux.encode()?;
                aux.dirty = false;
                bytes
            };
            let db_meta = NativeDbMeta {
                segment_seq,
                checkpoint_seq,
                merkle_root,
                space_summaries: summaries,
                frame_spaces,
                space_blooms: blooms,
                blob_count,
                blob_raw_bytes: blob_raw,
                blob_packed_bytes: blob_packed,
                aux_bytes,
            };
            db_meta.save_atomic_opts(meta_path, durable_sync)?;
            for (ws, old_idx) in rotated_slots.drain(..) {
                let _ = ws.finish_ping_pong_checkpoint(old_idx, checkpoint_seq)?;
            }
            if let Ok(mut lw) = self.inner.legacy_wal.lock()
                && let Some(ref mut w) = *lw
            {
                w.reset_after_checkpoint(checkpoint_seq)?;
            }
            let gseq_reclaimed = self.reclaim_wal_after_checkpoint(checkpoint_seq, durable_sync)?;
            wal_bytes_reclaimed = wal_bytes_reclaimed.saturating_add(gseq_reclaimed);
            self.inner
                .last_checkpoint_seq
                .store(checkpoint_seq, Ordering::Release);
            {
                let mut meta = self.inner.meta.write().map_err(|_| lock_err("meta"))?;
                meta.last_checkpoint_seq = checkpoint_seq;
            }
            let seg_bytes = std::fs::metadata(&seg_path).map_or(0, |m| m.len());
            return Ok(CheckpointReport {
                checkpoint_seq,
                spaces_written,
                segment_bytes: seg_bytes,
                blobs_bytes,
                merkle_root,
                wal_bytes_reclaimed,
            });
        }

        self.inner.load_lazy_meta_index()?;

        let (aux_prefixes, aux_synopses) = {
            self.inner.ensure_aux_loaded()?;
            let aux = self.inner.aux.read().map_err(|_| lock_err("aux"))?;
            (aux.space_prefixes.clone(), aux.synopses.clone())
        };

        let mut live_shards: Vec<(String, Arc<SpaceShardHandle>)> =
            Vec::with_capacity(shards.len());
        for (sid, arc) in &shards {
            let mut shard = arc.write_exclusive()?;
            let is_live = if shard.state.is_some() {
                if shard.state_ref().is_some_and(|s| {
                    !s.epistemic.spaces().contains_key(sid)
                        && s.epistemic.atoms().is_empty()
                        && s.epistemic.frames().is_empty()
                }) {
                    false
                } else {
                    let want_high = explicit_compact || keep_events_space != Some(sid.as_str());
                    let needs_encode = shard.state_ref().is_some_and(|s| {
                        s.dirty || !shard.in_segment || (want_high && shard.fast_compressed)
                    });
                    if needs_encode && shard.state_ref().is_some_and(|s| !s.events_loaded) {
                        self.inner.ensure_shard_events_loaded(&mut shard)?;
                    }
                    if let Some(space) = shard.state_mut() {
                        if let Some(pref) = aux_prefixes.get(sid) {
                            space.prefix_state = Some(pref.clone());
                        }
                        if let Some(syns) = aux_synopses.get(sid) {
                            space.synopses = syns.clone();
                        }
                    }
                    true
                }
            } else {
                shard.in_segment
            };
            if is_live {
                live_shards.push((sid.clone(), Arc::clone(arc)));
            }
        }

        let (header, segment_bytes, written_ids, next_catalog, old_files, encoded_ledger_lens) =
            if live_shards.len() <= 1 {
                self.write_inline_single_space(
                    &seg_path,
                    checkpoint_seq,
                    &live_shards,
                    keep_events_space,
                    explicit_compact,
                    durable_sync,
                )?
            } else {
                self.write_sharded_spaces_catalog(
                    data_dir,
                    &seg_path,
                    checkpoint_seq,
                    &live_shards,
                    keep_events_space,
                    explicit_compact,
                    durable_sync,
                )?
            };

        let new_reader = Nmg1SegmentReader::open(&seg_path)?;
        let mut summaries = BTreeMap::new();
        let mut blooms = BTreeMap::new();
        for (sid, arc) in &live_shards {
            let g = arc.read().map_err(|_| lock_err("shard"))?;
            summaries.insert(sid.clone(), g.summary.clone());
            if let Some(ref b) = g.bloom {
                blooms.insert(sid.clone(), b.clone());
            }
        }
        let frame_spaces = {
            let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
            meta.frame_spaces.clone()
        };
        let aux_bytes = {
            let mut aux = self.inner.aux.write().map_err(|_| lock_err("aux"))?;
            let bytes = aux.encode()?;
            aux.dirty = false;
            bytes
        };

        let db_meta = NativeDbMeta {
            segment_seq: header.checkpoint_seq,
            checkpoint_seq,
            merkle_root: header.merkle_root,
            space_summaries: summaries,
            frame_spaces,
            space_blooms: blooms,
            blob_count,
            blob_raw_bytes: blob_raw,
            blob_packed_bytes: blob_packed,
            aux_bytes,
        };
        db_meta.save_atomic_opts(meta_path, durable_sync)?;
        drop(db_meta);

        for (ws, old_idx) in rotated_slots.drain(..) {
            let _ = ws.finish_ping_pong_checkpoint(old_idx, checkpoint_seq)?;
        }
        if let Ok(mut lw) = self.inner.legacy_wal.lock()
            && let Some(ref mut w) = *lw
        {
            w.reset_after_checkpoint(checkpoint_seq)?;
        }
        let gseq_reclaimed = self.reclaim_wal_after_checkpoint(checkpoint_seq, durable_sync)?;
        wal_bytes_reclaimed = wal_bytes_reclaimed.saturating_add(gseq_reclaimed);
        self.inner
            .last_checkpoint_seq
            .store(checkpoint_seq, Ordering::Release);

        let checkpoints_completed = {
            let mut meta = self.inner.meta.write().map_err(|_| lock_err("meta"))?;
            meta.segment = Some(new_reader);
            meta.space_catalog = next_catalog.clone();
            meta.segment_space_ids = written_ids.clone();
            meta.last_checkpoint_seq = checkpoint_seq;
            meta.meta_merkle_root = header.merkle_root;
            meta.checkpoints_completed = meta.checkpoints_completed.saturating_add(1);
            if meta.atom_spaces.len() > ATOM_SPACES_COMPACT_THRESHOLD {
                meta.atom_spaces = BTreeMap::new();
            }
            meta.checkpoints_completed
        };

        let spaces_dir = data_dir.join(SPACES_DIR_NAME);
        if !next_catalog.is_empty() {
            let live_names: BTreeSet<String> =
                next_catalog.values().map(|e| e.file_name.clone()).collect();
            for old in old_files {
                if !live_names.contains(&old) {
                    let _ = std::fs::remove_file(spaces_dir.join(old));
                }
            }
            if checkpoints_completed == 1 {
                cleanup_orphan_space_files(&spaces_dir, &live_names);
            }
        }

        for (sid, arc) in &live_shards {
            if !written_ids.contains(sid) {
                continue;
            }
            let mut shard = arc.write_exclusive()?;
            shard.in_segment = true;
            if let Some(space) = shard.state_mut()
                && let Some(&encoded_len) = encoded_ledger_lens.get(sid)
                && !space.dirty
                && space.epistemic.ledger().len() == encoded_len
            {
                let keep = keep_events_space == Some(sid.as_str())
                    && space.epistemic.ledger().len() <= ACTIVE_SPACE_KEEP_EVENTS_MAX;
                if !keep {
                    space.unload_persisted_events();
                }
            }
        }

        Ok(CheckpointReport {
            checkpoint_seq,
            spaces_written: written_ids.len(),
            segment_bytes,
            blobs_bytes,
            merkle_root: header.merkle_root,
            wal_bytes_reclaimed,
        })
    }

    fn reclaim_wal_after_checkpoint(
        &self,
        checkpoint_seq: u64,
        durable_sync: bool,
    ) -> EpistemicResult<u64> {
        let _wg = self
            .inner
            .write_gate
            .write()
            .map_err(|_| lock_err("write_gate"))?;
        let mut reclaimed = 0u64;
        if let Ok(glog) = self.inner.global_seq.read() {
            reclaimed = reclaimed
                .saturating_add(glog.reset_after_checkpoint(checkpoint_seq, durable_sync)?);
        }
        let shards_dir = self.inner.data_dir.join(WAL_SHARDS_DIR_NAME);
        let active_hashes: BTreeSet<u64> = {
            let mut map = self
                .inner
                .wal_shards
                .write()
                .map_err(|_| lock_err("wal_shards"))?;
            let idle_hashes: Vec<u64> = map
                .iter()
                .filter_map(|(&sh, ws)| (ws.current_bytes() == 0).then_some(sh))
                .collect();
            for sh in idle_hashes {
                map.remove(&sh);
                let _ = std::fs::remove_file(shards_dir.join(format!("{sh:016x}.g0.wal")));
                let _ = std::fs::remove_file(shards_dir.join(format!("{sh:016x}.g1.wal")));
            }
            map.keys().copied().collect()
        };
        if shards_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&shards_dir)
        {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let s = fname.to_string_lossy();
                if let Some(hex_part) = s
                    .strip_suffix(".g0.wal")
                    .or_else(|| s.strip_suffix(".g1.wal"))
                    && hex_part.len() == 16
                    && let Ok(sh) = u64::from_str_radix(hex_part, 16)
                    && !active_hashes.contains(&sh)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(reclaimed)
    }

    fn write_inline_single_space(
        &self,
        seg_path: &Path,
        checkpoint_seq: u64,
        live_shards: &[(String, Arc<SpaceShardHandle>)],
        keep_events_space: Option<&str>,
        explicit_compact: bool,
        durable_sync: bool,
    ) -> EpistemicResult<PersistedSegmentBatch> {
        let mut writer = Nmg1SegmentWriter::new(checkpoint_seq);
        let mut written_ids = BTreeSet::new();
        let mut encoded_ledger_lens = BTreeMap::new();

        for (sid, arc) in live_shards {
            let mut shard = arc.write_exclusive()?;
            let want_high = explicit_compact || keep_events_space != Some(sid.as_str());
            let needs_recompress = want_high && shard.fast_compressed;
            let can_reuse = shard
                .state_ref()
                .is_some_and(|s| !s.dirty && !needs_recompress)
                && shard.in_segment;
            if can_reuse && let Some(raw) = self.inner.read_persisted_space(sid)? {
                if let Some(space) = shard.state_ref()
                    && space.events_loaded
                {
                    encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                }
                writer.put_space(sid, &raw)?;
                written_ids.insert(sid.clone());
                continue;
            }
            if needs_recompress && shard.state.is_none() {
                let _ = self.inner.ensure_shard_materialized(&mut shard)?;
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }
            if shard.state_ref().is_some_and(|s| !s.events_loaded) {
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }
            if let Some(space) = shard.state_mut() {
                if explicit_compact && space.recall.has_delta() {
                    space.recall.flush_delta_to_postings()?;
                }
                space.refresh_active_count();
                let payload = space.encode_section_bytes_opts(want_high, explicit_compact)?;
                let sum = space.summary();
                let bloom = build_space_bloom(space.epistemic.atoms().keys().map(String::as_str));
                encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                space.dirty = false;
                writer.put_space(sid, &payload)?;
                written_ids.insert(sid.clone());
                shard.summary = sum;
                shard.bloom = Some(bloom);
                shard.in_segment = true;
                shard.fast_compressed = !want_high;
            } else if let Some(raw) = self.inner.read_persisted_space(sid)? {
                writer.put_space(sid, &raw)?;
                written_ids.insert(sid.clone());
            }
        }

        let header = writer.write_to_path_opts(seg_path, durable_sync)?;
        let segment_bytes = std::fs::metadata(seg_path)?.len();
        Ok((
            header,
            segment_bytes,
            written_ids,
            BTreeMap::new(),
            Vec::new(),
            encoded_ledger_lens,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn write_sharded_spaces_catalog(
        &self,
        data_dir: &Path,
        seg_path: &Path,
        checkpoint_seq: u64,
        live_shards: &[(String, Arc<SpaceShardHandle>)],
        keep_events_space: Option<&str>,
        explicit_compact: bool,
        durable_sync: bool,
    ) -> EpistemicResult<PersistedSegmentBatch> {
        let spaces_dir = data_dir.join(SPACES_DIR_NAME);
        ensure_dir_0700_fast(&spaces_dir)?;

        let prev_catalog = {
            let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
            meta.space_catalog.clone()
        };

        let mut used_names = BTreeSet::new();
        for (sid, arc) in live_shards {
            let g = arc.read().map_err(|_| lock_err("shard"))?;
            let want_high = explicit_compact || keep_events_space != Some(sid.as_str());
            if g.state_ref()
                .is_none_or(|s| !s.dirty && !(want_high && g.fast_compressed))
                && let Some(existing) = prev_catalog.get(sid)
            {
                used_names.insert(existing.file_name.clone());
            }
        }

        let mut next_catalog = BTreeMap::new();
        let mut written_ids = BTreeSet::new();
        let mut old_files = Vec::new();
        let mut encoded_ledger_lens = BTreeMap::new();
        let mut wrote_any_space = false;

        for (sid, arc) in live_shards {
            let mut shard = arc.write_exclusive()?;
            let want_high = explicit_compact || keep_events_space != Some(sid.as_str());
            let needs_recompress = want_high && shard.fast_compressed;
            let needs_encode = shard
                .state_ref()
                .is_some_and(|s| s.dirty || !shard.in_segment || needs_recompress);
            if !needs_encode
                && !needs_recompress
                && let Some(existing) = prev_catalog.get(sid)
            {
                if let Some(space) = shard.state_ref()
                    && !space.dirty
                    && space.events_loaded
                {
                    encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                }
                next_catalog.insert(sid.clone(), existing.clone());
                written_ids.insert(sid.clone());
                continue;
            }
            if needs_recompress && shard.state.is_none() {
                let _ = self.inner.ensure_shard_materialized(&mut shard)?;
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }
            if (needs_encode || needs_recompress)
                && shard.state_ref().is_some_and(|s| !s.events_loaded)
            {
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }

            let opt_built = if needs_encode || (needs_recompress && shard.state.is_some()) {
                if let Some(space) = shard.state_mut() {
                    if explicit_compact && space.recall.has_delta() {
                        space.recall.flush_delta_to_postings()?;
                    }
                    space.refresh_active_count();
                    let bytes = space.encode_section_bytes_opts(want_high, explicit_compact)?;
                    let sum = space.summary();
                    let bloom =
                        build_space_bloom(space.epistemic.atoms().keys().map(String::as_str));
                    encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                    space.dirty = false;
                    Some((bytes, sum, bloom))
                } else {
                    None
                }
            } else {
                None
            };
            let (payload, summary) = if let Some((bytes, sum, bloom)) = opt_built {
                shard.summary = sum.clone();
                shard.bloom = Some(bloom);
                shard.in_segment = true;
                shard.fast_compressed = !want_high;
                (PersistedSpaceView::Owned(bytes), sum)
            } else if let Some(raw) = self.inner.read_persisted_space(sid)? {
                (raw, shard.summary.clone())
            } else {
                continue;
            };

            let file_blake3 = *blake3::hash(&payload).as_bytes();
            let file_len = u32::try_from(payload.len())
                .map_err(|_| EngineError::CapacityOverflow("space file_len"))?;
            let reused = prev_catalog.get(sid).and_then(|prev| {
                (prev.file_blake3 == file_blake3
                    && prev.file_len == file_len
                    && spaces_dir.join(&prev.file_name).is_file())
                .then(|| prev.file_name.clone())
            });
            let file_name = if let Some(name) = reused {
                used_names.insert(name.clone());
                name
            } else {
                let name = space_file_name_for_hash(&file_blake3, &used_names);
                used_names.insert(name.clone());
                atomic_write_space_file_opts(&spaces_dir.join(&name), &payload, durable_sync)?;
                wrote_any_space = true;
                if let Some(prev) = prev_catalog.get(sid)
                    && prev.file_name != name
                {
                    old_files.push(prev.file_name.clone());
                }
                name
            };

            next_catalog.insert(
                sid.clone(),
                CatalogSpaceEntry {
                    space_id: sid.clone(),
                    file_name,
                    file_len,
                    raw_len: 0,
                    file_blake3,
                    summary,
                },
            );
            written_ids.insert(sid.clone());
        }

        if wrote_any_space && durable_sync {
            sync_spaces_dir(&spaces_dir)?;
        }

        let (frame_spaces, blob_count, blob_raw_bytes, blob_packed_bytes) = {
            let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
            let blobs = self.inner.blobs.read().map_err(|_| lock_err("blobs"))?;
            (
                meta.frame_spaces.clone(),
                blobs.len(),
                blobs.total_raw_bytes(),
                blobs.total_packed_bytes(),
            )
        };

        let catalog = RootCatalog {
            spaces: next_catalog,
            frame_spaces,
            blob_count,
            blob_raw_bytes,
            blob_packed_bytes,
        };
        let cat_bytes = catalog.encode()?;
        let space_files_bytes = catalog.total_space_file_bytes();

        let mut writer = Nmg1SegmentWriter::new(checkpoint_seq);
        writer.put_space(ROOT_CATALOG_SPACE_KEY, &cat_bytes)?;
        let header = writer.write_to_path_opts(seg_path, durable_sync)?;
        let root_bytes = std::fs::metadata(seg_path)?.len();
        let total_seg_bytes = root_bytes.saturating_add(space_files_bytes);

        Ok((
            header,
            total_seg_bytes,
            written_ids,
            catalog.spaces,
            old_files,
            encoded_ledger_lens,
        ))
    }
}
