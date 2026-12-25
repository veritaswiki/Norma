use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use norma_core::fxhash::FxHashMap;

use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::native_db::aux::AuxState;
use crate::native_db::blobs::BlobStoreState;
use crate::native_db::catalog::RootCatalog;
use crate::native_db::wal_codec::{
    EngineDurabilityMode, GLOBAL_SEQ_FILE_NAME, GlobalSeqLog, NativeDbMeta, RingWal, SpaceWalShard,
    WAL_SHARDS_DIR_NAME, decode_wal_op, probe_ring_wal_empty_header,
};
use crate::native_db::{
    BLOBS_FILE_NAME, CatalogMetaState, NativeDbInner, SEGMENT_FILE_NAME, SpaceShard,
    SpaceShardHandle, WAL_FILE_NAME, lock_err,
};
use crate::segment::Nmg1SegmentReader;
use crate::wal::WalFrame;

pub(crate) struct DiskSnapshot {
    pub(crate) dir_map: FxHashMap<Box<str>, Arc<SpaceShardHandle>>,
    pub(crate) meta_state: CatalogMetaState,
    pub(crate) blobs: BlobStoreState,
    pub(crate) aux: AuxState,
    pub(crate) aux_loaded: bool,
    pub(crate) recovered_frames: Vec<WalFrame>,
    pub(crate) legacy_wal: Option<RingWal>,
    pub(crate) recovered_shards: FxHashMap<u64, Arc<SpaceWalShard>>,
    pub(crate) readonly_wal_bytes: u64,
    pub(crate) trunc_bytes: u64,
    pub(crate) last_checkpoint_seq: u64,
}

pub(crate) fn load_disk_snapshot(
    dir: &Path,
    meta_path: &Path,
    threshold: u64,
    ring_bytes: u64,
    durability: EngineDurabilityMode,
    read_only: bool,
) -> EpistemicResult<DiskSnapshot> {
    let seg_path = dir.join(SEGMENT_FILE_NAME);
    let wal_path = dir.join(WAL_FILE_NAME);
    let blobs_path = dir.join(BLOBS_FILE_NAME);

    let segment = match Nmg1SegmentReader::open(&seg_path) {
        Ok(reader) => Some(reader),
        Err(EngineError::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };

    let mut space_catalog = BTreeMap::new();
    let mut segment_space_ids = BTreeSet::new();
    let mut last_checkpoint_seq = 0u64;
    let mut meta_merkle_root = [0u8; 32];
    let mut space_summaries = BTreeMap::new();
    let mut frame_spaces = BTreeMap::new();
    let mut meta_atom_spaces_loaded = true;
    let mut blob_stats = None;
    let mut aux_state = AuxState::new();
    let mut aux_loaded = true;

    if let Some(ref reader) = segment {
        let seg_seq = reader.checkpoint_seq();
        last_checkpoint_seq = seg_seq;
        meta_merkle_root = reader.merkle_root();
        let has_catalog = if let Some(cat) = RootCatalog::try_load_from_segment(reader)? {
            for (sid, entry) in cat.spaces {
                segment_space_ids.insert(sid.clone());
                space_summaries.insert(sid.clone(), entry.summary.clone());
                space_catalog.insert(sid, entry);
            }
            frame_spaces = cat.frame_spaces;
            blob_stats = Some((cat.blob_count, cat.blob_raw_bytes, cat.blob_packed_bytes));
            meta_atom_spaces_loaded = false;
            true
        } else {
            for entry in reader.list_spaces()? {
                segment_space_ids.insert(entry.space_id);
            }
            false
        };
        if has_catalog {
            if let Some(meta_ckpt_seq) =
                NativeDbMeta::load_checkpoint_seq_fast(meta_path, seg_seq, meta_merkle_root)
            {
                last_checkpoint_seq = last_checkpoint_seq.max(meta_ckpt_seq);
            }
            aux_state.pending_meta_load =
                Some((meta_path.to_path_buf(), seg_seq, meta_merkle_root));
            aux_loaded = false;
        } else {
            let (hdr_opt, aux_opt) =
                NativeDbMeta::load_fast_header_and_aux(meta_path, seg_seq, meta_merkle_root, true);
            if let Some(hdr) = hdr_opt {
                space_summaries = hdr.space_summaries;
                frame_spaces = hdr.frame_spaces;
                meta_atom_spaces_loaded = !hdr.has_lazy_atoms;
                blob_stats = hdr.blob_stats;
                last_checkpoint_seq = last_checkpoint_seq.max(hdr.meta_checkpoint_seq);
            }
            if let Some((aux_bytes, meta_ckpt_seq)) = aux_opt {
                last_checkpoint_seq = last_checkpoint_seq.max(meta_ckpt_seq);
                if let Ok(decoded_aux) = AuxState::decode(&aux_bytes) {
                    aux_state = decoded_aux;
                }
            }
        }
    }

    let mut dir_map: FxHashMap<Box<str>, Arc<SpaceShardHandle>> =
        FxHashMap::with_capacity_and_hasher(segment_space_ids.len(), Default::default());
    for sid in &segment_space_ids {
        let sum = space_summaries
            .get(sid)
            .cloned()
            .unwrap_or_else(|| SpaceShard::empty_summary(sid));
        dir_map.insert(
            sid.as_str().into(),
            Arc::new(SpaceShardHandle::new(SpaceShard::lazy_from_summary(
                sid.clone(),
                sum,
            ))),
        );
    }

    let blobs = BlobStoreState::lazy_from_path(blobs_path, blob_stats)?;
    let gseq_map = GlobalSeqLog::load_stub_seq_map(&dir.join(GLOBAL_SEQ_FILE_NAME));
    let mut recovered_tagged: Vec<(bool, u64, u64, WalFrame)> = Vec::new();
    let mut trunc_bytes = 0u64;
    let mut readonly_wal_bytes = 0u64;
    let sync_flag = durability == EngineDurabilityMode::StrictDurable;

    let legacy_wal = if let Some(hdr) = probe_ring_wal_empty_header(&wal_path) {
        last_checkpoint_seq = last_checkpoint_seq.max(hdr.checkpointed_seq);
        None
    } else if fs::metadata(&wal_path).is_ok_and(|m| m.len() > 0) {
        if read_only {
            let (valid_bytes, ckpt_seq, rec) = RingWal::scan_readonly(&wal_path)?;
            last_checkpoint_seq = last_checkpoint_seq.max(ckpt_seq);
            readonly_wal_bytes = readonly_wal_bytes.saturating_add(valid_bytes);
            trunc_bytes = trunc_bytes.saturating_add(rec.truncated_tail_bytes);
            recovered_tagged.extend(
                rec.frames
                    .into_iter()
                    .filter(|f| f.seq > last_checkpoint_seq)
                    .map(|f| (false, f.seq, 0u64, f)),
            );
            None
        } else {
            let (w, rec) = RingWal::open_with_threshold(&wal_path, threshold, sync_flag)?;
            trunc_bytes = trunc_bytes.saturating_add(rec.truncated_tail_bytes);
            recovered_tagged.extend(
                rec.frames
                    .into_iter()
                    .filter(|f| f.seq > last_checkpoint_seq)
                    .map(|f| (false, f.seq, 0u64, f)),
            );
            Some(w)
        }
    } else {
        None
    };

    let mut recovered_shards = FxHashMap::default();
    let shards_dir = dir.join(WAL_SHARDS_DIR_NAME);
    if shards_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&shards_dir)
    {
        let mut hashes = BTreeSet::new();
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if let Some(hex_part) = s
                .strip_suffix(".g0.wal")
                .or_else(|| s.strip_suffix(".g1.wal"))
                && hex_part.len() == 16
                && let Ok(h) = u64::from_str_radix(hex_part, 16)
            {
                hashes.insert(h);
            }
        }
        for sh in hashes {
            let p0 = shards_dir.join(format!("{sh:016x}.g0.wal"));
            let p1 = shards_dir.join(format!("{sh:016x}.g1.wal"));
            let p0_empty = probe_ring_wal_empty_header(&p0);
            let p1_empty = probe_ring_wal_empty_header(&p1);
            if let (Some(h0), Some(h1)) = (p0_empty, p1_empty) {
                last_checkpoint_seq = last_checkpoint_seq
                    .max(h0.checkpointed_seq)
                    .max(h1.checkpointed_seq);
                continue;
            }
            if read_only {
                let (b0, c0, rec0) = RingWal::scan_readonly(&p0)?;
                let (b1, c1, rec1) = RingWal::scan_readonly(&p1)?;
                last_checkpoint_seq = last_checkpoint_seq.max(c0).max(c1);
                readonly_wal_bytes = readonly_wal_bytes.saturating_add(b0).saturating_add(b1);
                trunc_bytes = trunc_bytes
                    .saturating_add(rec0.truncated_tail_bytes)
                    .saturating_add(rec1.truncated_tail_bytes);
                let mut frames = Vec::with_capacity(rec0.frames.len() + rec1.frames.len());
                frames.extend(rec0.frames);
                frames.extend(rec1.frames);
                frames.sort_by_key(|f| f.seq);
                for f in frames {
                    if let Some(&gs) = gseq_map.get(&(sh, f.seq)) {
                        recovered_tagged.push((false, gs, sh, f));
                    } else {
                        recovered_tagged.push((true, f.seq, sh, f));
                    }
                }
            } else {
                let (shard, frames, tr) =
                    SpaceWalShard::open_paths(sh, &p0, &p1, ring_bytes, threshold, durability)?;
                trunc_bytes = trunc_bytes.saturating_add(tr);
                for f in frames {
                    if let Some(&gs) = gseq_map.get(&(sh, f.seq)) {
                        recovered_tagged.push((false, gs, sh, f));
                    } else {
                        recovered_tagged.push((true, f.seq, sh, f));
                    }
                }
                recovered_shards.insert(sh, Arc::new(shard));
            }
        }
    }
    recovered_tagged
        .sort_by_key(|(missing_gseq, order, sh, f)| (*missing_gseq, *order, *sh, f.seq));
    let recovered_frames: Vec<WalFrame> =
        recovered_tagged.into_iter().map(|(_, _, _, f)| f).collect();

    Ok(DiskSnapshot {
        dir_map,
        meta_state: CatalogMetaState {
            segment,
            space_catalog,
            segment_space_ids,
            frame_spaces,
            atom_spaces: BTreeMap::new(),
            meta_atom_spaces_loaded,
            meta_merkle_root,
            last_checkpoint_seq,
            checkpoints_completed: 0,
        },
        blobs,
        aux: aux_state,
        aux_loaded,
        recovered_frames,
        legacy_wal,
        recovered_shards,
        readonly_wal_bytes,
        trunc_bytes,
        last_checkpoint_seq,
    })
}

impl NativeDbInner {
    pub(crate) fn reload_from_disk_locked(&self) -> EpistemicResult<()> {
        let mode = self.durability_mode();
        let threshold = self.config.wal_checkpoint_threshold_bytes.max(1);
        let snap = load_disk_snapshot(
            &self.data_dir,
            &self.meta_path,
            threshold,
            self.config.wal_ring_file_bytes,
            mode,
            self.config.read_only,
        )?;
        let prev_ckpts = self
            .meta
            .read()
            .map_err(|_| lock_err("meta"))?
            .checkpoints_completed;
        {
            let _cat = self
                .catalog_lock
                .lock()
                .map_err(|_| lock_err("catalog_lock"))?;
            self.directory.store(Arc::new(snap.dir_map));
        }
        {
            let mut meta = self.meta.write().map_err(|_| lock_err("meta"))?;
            *meta = snap.meta_state;
            meta.checkpoints_completed = prev_ckpts;
        }
        {
            let mut blobs = self.blobs.write().map_err(|_| lock_err("blobs"))?;
            *blobs = snap.blobs;
        }
        {
            let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
            *aux = snap.aux;
            self.aux_loaded.store(snap.aux_loaded, Ordering::Release);
        }
        {
            let mut shards = self
                .wal_shards
                .write()
                .map_err(|_| lock_err("wal_shards"))?;
            *shards = snap.recovered_shards;
        }
        if let Ok(mut lw) = self.legacy_wal.lock() {
            *lw = snap.legacy_wal;
        }
        self.readonly_wal_bytes
            .store(snap.readonly_wal_bytes, Ordering::Release);
        self.last_checkpoint_seq
            .store(snap.last_checkpoint_seq, Ordering::Release);
        self.wal_recovery_truncated_bytes
            .store(snap.trunc_bytes, Ordering::Release);
        let glog_res = if self.config.read_only {
            GlobalSeqLog::open_readonly(&self.data_dir, snap.last_checkpoint_seq, mode)
        } else {
            GlobalSeqLog::open(&self.data_dir, snap.last_checkpoint_seq, mode)
        };
        if let Ok(glog) = glog_res {
            let mut gs = self
                .global_seq
                .write()
                .map_err(|_| lock_err("global_seq"))?;
            *gs = Arc::new(glog);
        }
        for frame in snap.recovered_frames {
            let op = decode_wal_op(frame.frame_kind, &frame.payload)?;
            self.apply_recovered_wal_op(op)?;
        }
        self.xproc_reload_gen.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}
