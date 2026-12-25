use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use arc_swap::ArcSwap;
use norma_core::fxhash::FxHashMap;
use norma_core::{BitemporalAblationConfig, RedactMode};

#[path = "native_db_aux.rs"]
pub mod aux;
#[path = "native_db_aux_ops.rs"]
mod aux_ops;
#[path = "native_db_blob_ops.rs"]
mod blob_ops;
#[path = "native_db_blobs.rs"]
pub mod blobs;
#[path = "native_db_catalog.rs"]
pub(crate) mod catalog;
#[path = "native_db_checkpoint.rs"]
mod checkpoint;
#[path = "native_db_codec.rs"]
pub(crate) mod codec;
#[path = "native_db_index.rs"]
mod index;
#[path = "native_db_json.rs"]
pub(crate) mod json;
#[path = "native_db_json_ops.rs"]
mod json_ops;
#[path = "native_db_maint.rs"]
mod maint;
#[path = "native_db_open.rs"]
mod open;
#[path = "native_db_ops.rs"]
mod ops;
#[path = "native_db_query.rs"]
mod query;
#[path = "native_db_recall_view.rs"]
mod recall_view;
#[path = "native_db_recovery.rs"]
mod recovery;
#[path = "native_db_runtime.rs"]
mod runtime;
#[path = "native_db_shard.rs"]
pub(crate) mod shard;
#[path = "native_db_soa.rs"]
pub mod soa;
#[path = "native_db_soa_codec.rs"]
mod soa_codec;
#[path = "native_db_soa_helpers.rs"]
pub mod soa_helpers;
#[path = "native_db_soa_meta.rs"]
pub mod soa_meta;
#[path = "native_db_soa_meta_codec.rs"]
pub(crate) mod soa_meta_codec;
#[path = "native_db_soa_slab.rs"]
pub mod soa_slab;
#[path = "native_db_space.rs"]
pub mod space;
#[path = "native_db_wal.rs"]
pub(crate) mod wal_codec;
#[path = "native_db_xproc.rs"]
mod xproc;

pub use aux::{AuxBlobRecord, AuxIdempotencyReceipt, GlobalEventInput};
pub use blobs::{BlobRecordMeta, BlobSlice, BlobSweepReport};
pub use recall_view::SpaceRecallView;
pub use soa::{SoaBlockHeader, SpaceSoaArena};
pub use space::{RecallMatch, ResolvedChainHop, ResolvedRelationChain, SpaceSummary};

use aux::AuxState;
use blobs::BlobStoreState;
use catalog::CatalogSpaceEntry;
use open::load_disk_snapshot;
pub(crate) use shard::{SpaceShard, SpaceShardHandle};
use wal_codec::{
    EngineDurabilityMode, GlobalSeqLog, NativeDbMeta, RingWal, SPACE_WAL_DEFAULT_BYTES,
    SpaceWalShard, decode_wal_op,
};
use xproc::CrossProcSync;

use crate::epistemic::{EpistemicError, EpistemicResult, EpistemicState};
use crate::error::EngineError;
use crate::fs_perm::{DIR_MODE_0700, ensure_dir_0700};
use crate::ledger::ChainVerifyReport;
use crate::segment::Nmg1SegmentReader;
use crate::wal::WAL_CHECKPOINT_THRESHOLD_BYTES;

pub(crate) const SEGMENT_FILE_NAME: &str = "nmg1.seg";
pub(crate) const WAL_FILE_NAME: &str = "nmg1.wal";
pub(crate) const BLOBS_FILE_NAME: &str = "nmg1.blobs";
pub(crate) const META_FILE_NAME: &str = "nmg1.meta";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDbConfig {
    pub wal_checkpoint_threshold_bytes: u64,
    pub wal_ring_file_bytes: u64,
    pub durability: EngineDurabilityMode,
    pub redact_mode: RedactMode,
    pub bitemporal: BitemporalAblationConfig,
    pub read_only: bool,
}

impl Default for NativeDbConfig {
    fn default() -> Self {
        Self {
            wal_checkpoint_threshold_bytes: WAL_CHECKPOINT_THRESHOLD_BYTES,
            wal_ring_file_bytes: SPACE_WAL_DEFAULT_BYTES,
            durability: EngineDurabilityMode::HostDurable,
            redact_mode: RedactMode::Redact,
            bitemporal: BitemporalAblationConfig::from_env(),
            read_only: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointReport {
    pub checkpoint_seq: u64,
    pub spaces_written: usize,
    pub segment_bytes: u64,
    pub blobs_bytes: u64,
    pub merkle_root: [u8; 32],
    pub wal_bytes_reclaimed: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorReport {
    pub healthy: bool,
    pub permissions_ok: bool,
    pub segment_ok: bool,
    pub wal_ok: bool,
    pub persisted_wal_bytes: u64,
    pub pending_wal_bytes: u64,
    pub event_chain: ChainVerifyReport,
    pub projection_parity_ok: bool,
    pub redactor_self_test_ok: bool,
    pub issues: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupReport {
    pub dest_dir: PathBuf,
    pub segment_bytes: u64,
    pub blobs_bytes: u64,
    pub space_count: usize,
    pub checkpoint_seq: u64,
    pub merkle_root: [u8; 32],
    pub integrity_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDbStats {
    pub total_spaces: usize,
    pub materialized_spaces: usize,
    pub wal_bytes: u64,
    pub wal_threshold_bytes: u64,
    pub last_checkpoint_seq: u64,
    pub checkpoints_completed: u64,
    pub wal_recovery_truncated_bytes: u64,
    pub segment_bytes_read: u64,
    pub blob_count: usize,
    pub blob_raw_bytes: usize,
    pub blob_packed_bytes: usize,
}

pub(crate) type SpaceDirectory = ArcSwap<FxHashMap<Box<str>, Arc<SpaceShardHandle>>>;

pub(crate) struct CatalogMetaState {
    pub(crate) segment: Option<Nmg1SegmentReader>,
    pub(crate) space_catalog: BTreeMap<String, CatalogSpaceEntry>,
    pub(crate) segment_space_ids: BTreeSet<String>,
    pub(crate) frame_spaces: BTreeMap<String, String>,
    pub(crate) atom_spaces: BTreeMap<String, String>,
    pub(crate) meta_atom_spaces_loaded: bool,
    pub(crate) meta_merkle_root: [u8; 32],
    pub(crate) last_checkpoint_seq: u64,
    pub(crate) checkpoints_completed: u64,
}

pub(crate) struct NativeDbInner {
    pub(crate) data_dir: PathBuf,
    pub(crate) meta_path: PathBuf,
    pub(crate) config: NativeDbConfig,
    pub(crate) checkpoint_lock: Mutex<()>,
    pub(crate) write_gate: RwLock<()>,
    pub(crate) catalog_lock: Mutex<()>,
    pub(crate) directory: SpaceDirectory,
    pub(crate) meta: RwLock<CatalogMetaState>,
    pub(crate) blobs: RwLock<BlobStoreState>,
    pub(crate) aux: RwLock<AuxState>,
    pub(crate) aux_loaded: AtomicBool,
    pub(crate) wal_shards: RwLock<FxHashMap<u64, Arc<SpaceWalShard>>>,
    pub(crate) legacy_wal: Mutex<Option<RingWal>>,
    pub(crate) readonly_wal_bytes: AtomicU64,
    pub(crate) global_seq: RwLock<Arc<GlobalSeqLog>>,
    pub(crate) durability: AtomicU8,
    pub(crate) last_checkpoint_seq: AtomicU64,
    pub(crate) wal_recovery_truncated_bytes: AtomicU64,
    pub(crate) space_files_bytes_read: AtomicU64,
    pub(crate) auto_ckpt_defer_depth: AtomicUsize,
    pub(crate) auto_ckpt_deferred_pending: AtomicBool,
    pub(crate) xproc_reload_gen: AtomicU64,
    pub(crate) xproc: CrossProcSync,
}

impl NativeDbInner {
    pub(crate) fn durability_mode(&self) -> EngineDurabilityMode {
        EngineDurabilityMode::from_u8(self.durability.load(Ordering::Acquire))
    }

    pub(crate) fn ensure_aux_loaded(&self) -> EpistemicResult<()> {
        if self.aux_loaded.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
        if self.aux_loaded.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some((path, seg_seq, merkle)) = aux.pending_meta_load.take()
            && let Some((bytes, _)) = NativeDbMeta::load_aux_bytes_only(&path, seg_seq, merkle)
            && let Ok(decoded) = AuxState::decode(&bytes)
        {
            let bump = aux.catalog_epoch.saturating_sub(1);
            *aux = decoded;
            aux.catalog_epoch = aux.catalog_epoch.saturating_add(bump);
        }
        self.aux_loaded.store(true, Ordering::Release);
        Ok(())
    }
}

#[derive(Clone)]
pub struct NativeDb {
    pub(crate) inner: Arc<NativeDbInner>,
}

pub(crate) fn lock_err(label: &str) -> EpistemicError {
    EpistemicError::Engine(EngineError::Codec(format!("lock poisoned: {label}")))
}

pub(crate) fn ensure_dir_0700_fast(dir: &Path) -> EpistemicResult<()> {
    if let Ok(meta) = fs::metadata(dir)
        && meta.is_dir()
    {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if (meta.permissions().mode() & 0o777) == DIR_MODE_0700 {
                return Ok(());
            }
        }
        #[cfg(not(unix))]
        {
            return Ok(());
        }
    }
    ensure_dir_0700(dir)?;
    Ok(())
}

impl NativeDb {
    pub fn open(data_dir: impl AsRef<Path>, config: NativeDbConfig) -> EpistemicResult<Self> {
        let dir = data_dir.as_ref().to_path_buf();
        if !config.read_only {
            ensure_dir_0700_fast(&dir)?;
        }

        let meta_path = dir.join(META_FILE_NAME);
        let threshold = config.wal_checkpoint_threshold_bytes.max(1);
        let ring_bytes = config.wal_ring_file_bytes.max(4096);
        let xproc = CrossProcSync::open_locked_with_mode(&dir, config.read_only)?;

        let snap = load_disk_snapshot(
            &dir,
            &meta_path,
            threshold,
            ring_bytes,
            config.durability,
            config.read_only,
        )?;
        let last_checkpoint_seq = snap.last_checkpoint_seq;
        let gseq_log = if config.read_only {
            GlobalSeqLog::open_readonly(&dir, last_checkpoint_seq, config.durability)?
        } else {
            GlobalSeqLog::open(&dir, last_checkpoint_seq, config.durability)?
        };

        let db = Self {
            inner: Arc::new(NativeDbInner {
                data_dir: dir,
                meta_path,
                config: NativeDbConfig {
                    wal_checkpoint_threshold_bytes: threshold,
                    wal_ring_file_bytes: ring_bytes,
                    durability: config.durability,
                    redact_mode: config.redact_mode,
                    bitemporal: config.bitemporal,
                    read_only: config.read_only,
                },
                checkpoint_lock: Mutex::new(()),
                write_gate: RwLock::new(()),
                catalog_lock: Mutex::new(()),
                directory: ArcSwap::from_pointee(snap.dir_map),
                meta: RwLock::new(snap.meta_state),
                blobs: RwLock::new(snap.blobs),
                aux: RwLock::new(snap.aux),
                aux_loaded: AtomicBool::new(snap.aux_loaded),
                wal_shards: RwLock::new(snap.recovered_shards),
                legacy_wal: Mutex::new(snap.legacy_wal),
                readonly_wal_bytes: AtomicU64::new(snap.readonly_wal_bytes),
                global_seq: RwLock::new(Arc::new(gseq_log)),
                durability: AtomicU8::new(config.durability as u8),
                last_checkpoint_seq: AtomicU64::new(last_checkpoint_seq),
                wal_recovery_truncated_bytes: AtomicU64::new(snap.trunc_bytes),
                space_files_bytes_read: AtomicU64::new(0),
                auto_ckpt_defer_depth: AtomicUsize::new(0),
                auto_ckpt_deferred_pending: AtomicBool::new(false),
                xproc_reload_gen: AtomicU64::new(0),
                xproc,
            }),
        };

        let mut replayed_any = false;
        for frame in snap.recovered_frames {
            let op = decode_wal_op(frame.frame_kind, &frame.payload)?;
            db.inner.apply_recovered_wal_op(op)?;
            replayed_any = true;
        }
        if !config.read_only && !replayed_any && db.wal_bytes() >= threshold {
            let _ = db.checkpoint_compact_internal(None, false)?;
        }

        db.inner.xproc.finish_open_lock();
        Ok(db)
    }

    pub fn open_default(data_dir: impl AsRef<Path>) -> EpistemicResult<Self> {
        Self::open(data_dir, NativeDbConfig::default())
    }

    pub fn set_durability(&self, mode: EngineDurabilityMode) -> EpistemicResult<()> {
        let mut xg = (!self.inner.config.read_only && mode != EngineDurabilityMode::BulkIngest)
            .then(|| self.inner.enter_xproc_flush())
            .transpose()?;
        let _wg = self
            .inner
            .write_gate
            .write()
            .map_err(|_| lock_err("write_gate"))?;
        let prev = self.inner.durability_mode();
        if (prev == EngineDurabilityMode::BulkIngest || self.inner.wal_pending_bytes_total() > 0)
            && mode != EngineDurabilityMode::BulkIngest
        {
            let (flushed_any, _) = self
                .inner
                .flush_pending_wal(mode == EngineDurabilityMode::StrictDurable)?;
            if flushed_any && let Some(ref mut guard) = xg {
                guard.mark_mutated();
            }
        }
        if let Ok(shards) = self.inner.wal_shards.read() {
            for shard in shards.values() {
                shard.set_durability(mode);
            }
        }
        if let Ok(mut lw) = self.inner.legacy_wal.lock()
            && let Some(ref mut w) = *lw
        {
            w.set_sync_on_commit(mode == EngineDurabilityMode::StrictDurable);
        }
        if let Ok(glog) = self.inner.global_seq.read() {
            glog.set_durability(mode);
        }
        self.inner.durability.store(mode as u8, Ordering::Release);
        Ok(())
    }

    pub fn set_sync_on_commit(&self, enabled: bool) -> EpistemicResult<()> {
        let mode = if enabled {
            EngineDurabilityMode::StrictDurable
        } else {
            EngineDurabilityMode::HostDurable
        };
        self.set_durability(mode)
    }

    pub fn flush_wal(&self) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_flush()?;
        let _wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let (flushed_any, needs_ckpt) = self.inner.flush_pending_wal(false)?;
        if flushed_any {
            xg.mark_mutated();
        }
        if needs_ckpt && self.inner.auto_ckpt_defer_depth.load(Ordering::Acquire) > 0 {
            self.inner
                .auto_ckpt_deferred_pending
                .store(true, Ordering::Release);
        }
        Ok(())
    }

    pub fn defer_auto_checkpoint(&self) -> AutoCheckpointDeferGuard<'_> {
        self.inner
            .auto_ckpt_defer_depth
            .fetch_add(1, Ordering::AcqRel);
        AutoCheckpointDeferGuard {
            db: self,
            finished: false,
        }
    }

    pub(crate) fn maybe_auto_checkpoint(
        &self,
        keep_events_space: Option<&str>,
        needs_ckpt: bool,
        forced_overflow: bool,
    ) -> EpistemicResult<bool> {
        if !needs_ckpt && !forced_overflow {
            return Ok(false);
        }
        if !forced_overflow && self.inner.auto_ckpt_defer_depth.load(Ordering::Acquire) > 0 {
            self.inner
                .auto_ckpt_deferred_pending
                .store(true, Ordering::Release);
            return Ok(false);
        }
        let _ = self.checkpoint_compact_internal(keep_events_space, false)?;
        Ok(true)
    }

    pub fn sync_wal(&self) -> EpistemicResult<()> {
        let mut xg = self.inner.enter_xproc_flush()?;
        let _wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let (flushed_any, _) = self.inner.flush_pending_wal(true)?;
        if flushed_any {
            xg.mark_mutated();
        }
        Ok(())
    }

    #[must_use]
    pub fn durability_mode(&self) -> EngineDurabilityMode {
        self.inner.durability_mode()
    }

    #[must_use]
    pub fn has_deferred_checkpoint_pending(&self) -> bool {
        self.inner
            .auto_ckpt_deferred_pending
            .load(Ordering::Acquire)
    }

    #[must_use]
    pub fn xproc_epoch(&self) -> u64 {
        self.inner.xproc.load_epoch()
    }

    #[must_use]
    pub fn xproc_reload_gen(&self) -> u64 {
        self.inner.xproc_reload_gen.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    #[must_use]
    pub fn config(&self) -> &NativeDbConfig {
        &self.inner.config
    }

    #[must_use]
    pub fn materialized_spaces_count(&self) -> usize {
        let shards = self.inner.snapshot_shards_relaxed();
        shards
            .iter()
            .filter(|arc| arc.read().is_ok_and(|g| g.state.is_some()))
            .count()
    }

    #[must_use]
    pub fn total_spaces_count(&self) -> usize {
        self.inner.directory.load().len()
    }

    #[must_use]
    pub fn wal_bytes(&self) -> u64 {
        self.inner.wal_current_bytes_total()
    }

    #[must_use]
    pub fn wal_persisted_bytes(&self) -> u64 {
        self.inner.wal_persisted_bytes_total()
    }

    #[must_use]
    pub fn wal_pending_bytes(&self) -> u64 {
        self.inner.wal_pending_bytes_total()
    }

    #[must_use]
    pub fn stats(&self) -> NativeDbStats {
        let total_spaces = self.total_spaces_count();
        let materialized_spaces = self.materialized_spaces_count();
        let wal_bytes = self.inner.wal_current_bytes_total();
        let wal_threshold_bytes = self.inner.config.wal_checkpoint_threshold_bytes;
        let wal_recovery_truncated_bytes = self
            .inner
            .wal_recovery_truncated_bytes
            .load(Ordering::Acquire);
        let (last_checkpoint_seq, checkpoints_completed, seg_read) = match self.inner.meta.read() {
            Ok(g) => (
                g.last_checkpoint_seq,
                g.checkpoints_completed,
                g.segment.as_ref().map_or(0, Nmg1SegmentReader::bytes_read),
            ),
            Err(poisoned) => {
                let g = poisoned.into_inner();
                (
                    g.last_checkpoint_seq,
                    g.checkpoints_completed,
                    g.segment.as_ref().map_or(0, Nmg1SegmentReader::bytes_read),
                )
            }
        };
        let (blob_count, blob_raw_bytes, blob_packed_bytes) = match self.inner.blobs.read() {
            Ok(g) => (g.len(), g.total_raw_bytes(), g.total_packed_bytes()),
            Err(poisoned) => {
                let g = poisoned.into_inner();
                (g.len(), g.total_raw_bytes(), g.total_packed_bytes())
            }
        };
        NativeDbStats {
            total_spaces,
            materialized_spaces,
            wal_bytes,
            wal_threshold_bytes,
            last_checkpoint_seq,
            checkpoints_completed,
            wal_recovery_truncated_bytes,
            segment_bytes_read: seg_read
                .saturating_add(self.inner.space_files_bytes_read.load(Ordering::Relaxed)),
            blob_count,
            blob_raw_bytes,
            blob_packed_bytes,
        }
    }

    pub fn preload_space_events_if_needed(&self, space_id: &str) -> EpistemicResult<bool> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(false);
        }
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(false);
        };
        let needs = {
            let shard = shard_arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(ref space) = shard.state {
                !space.events_loaded && space.epistemic.atoms().len() != space.active_atom_count
            } else {
                shard.summary.atom_count != shard.summary.active_atom_count
            }
        };
        if !needs {
            return Ok(false);
        }
        let mut shard = shard_arc.write_exclusive()?;
        if shard.state_ref().is_some_and(|s| s.events_loaded) {
            return Ok(false);
        }
        if !self.inner.ensure_shard_materialized(&mut shard)? {
            return Ok(false);
        }
        let was_loaded = shard.state_ref().is_some_and(|s| s.events_loaded);
        self.inner.ensure_shard_events_loaded(&mut shard)?;
        Ok(!was_loaded && shard.state_ref().is_some_and(|s| s.events_loaded))
    }

    pub fn release_clean_space_events(&self, space_id: &str) -> EpistemicResult<()> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(());
        }
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(());
        };
        let mut shard = shard_arc.write_exclusive()?;
        if shard.in_segment
            && let Some(space) = shard.state_mut()
            && !space.dirty
            && space.events_loaded
        {
            space.unload_persisted_events();
        }
        Ok(())
    }

    pub fn filter_existing_blobs(&self, blob_ids: &[String]) -> EpistemicResult<Vec<bool>> {
        if blob_ids.is_empty() {
            return Ok(Vec::new());
        }
        {
            let blobs = self.inner.blobs.read().map_err(|_| lock_err("blobs"))?;
            if blobs.len() == 0 {
                return Ok(vec![false; blob_ids.len()]);
            }
            if let Some(first_id) = blob_ids.first()
                && let Some(first) = blobs.exists_readonly(first_id)
            {
                let mut out = Vec::with_capacity(blob_ids.len());
                out.push(first);
                for id in blob_ids.iter().skip(1) {
                    out.push(blobs.exists_readonly(id).unwrap_or(false));
                }
                return Ok(out);
            }
        }
        let mut blobs = self.inner.blobs.write().map_err(|_| lock_err("blobs"))?;
        let mut out = Vec::with_capacity(blob_ids.len());
        for id in blob_ids {
            out.push(blobs.exists(id)?);
        }
        Ok(out)
    }

    pub fn soa_meta_rebuild_count(&self) -> u64 {
        soa_meta::soa_meta_rebuild_count()
    }

    /// Read-only access to a space's `EpistemicState` without triggering lazy
    /// `SpaceSoaArena` metadata rebuilds (`ensure_meta_fresh` / `rebuild_from_arena`).
    pub fn with_space_epistemic<R>(
        &self,
        space_id: &str,
        f: impl FnOnce(&EpistemicState) -> R,
    ) -> EpistemicResult<R> {
        let sp = space_id.trim();
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap {
                    return Ok(f(&space.epistemic));
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let shard_arc = self
            .inner
            .get_shard(sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })?;
        {
            let snap = shard_arc.load_read_snap();
            if let Some(ref space) = *snap {
                return Ok(f(&space.epistemic));
            }
        }
        {
            let shard = shard_arc.read_or_note_contention()?;
            if let Some(space) = shard.state_ref() {
                return Ok(f(&space.epistemic));
            }
        }
        shard_arc.record_slow_path_hit();
        let space_arc = {
            let mut shard = shard_arc.write_lock()?;
            if shard.state_ref().is_none() {
                shard_arc.detach_for_mutation(&mut shard);
                if !self.inner.ensure_shard_materialized(&mut shard)? {
                    return Err(EpistemicError::NotFound {
                        entity: "space",
                        id: sp.to_owned(),
                    });
                }
            }
            shard
                .state
                .clone()
                .ok_or_else(|| EpistemicError::NotFound {
                    entity: "space",
                    id: sp.to_owned(),
                })?
        };
        Ok(f(&space_arc.epistemic))
    }

    pub fn checkpoint_compact(&self) -> EpistemicResult<CheckpointReport> {
        let mut xg = self.inner.enter_xproc_write()?;
        let rep = self.checkpoint_compact_internal(None, true)?;
        xg.mark_mutated();
        Ok(rep)
    }
}

pub struct AutoCheckpointDeferGuard<'a> {
    db: &'a NativeDb,
    finished: bool,
}

impl AutoCheckpointDeferGuard<'_> {
    pub fn finish(mut self, keep_events_space: Option<&str>) -> EpistemicResult<bool> {
        self.finished = true;
        let prev = self
            .db
            .inner
            .auto_ckpt_defer_depth
            .fetch_sub(1, Ordering::AcqRel);
        if prev != 1 {
            return Ok(false);
        }
        let was_pending = self
            .db
            .inner
            .auto_ckpt_deferred_pending
            .swap(false, Ordering::AcqRel);
        let over_threshold = self.db.inner.wal_current_bytes_total()
            >= self.db.inner.config.wal_checkpoint_threshold_bytes.max(1);
        if was_pending || over_threshold {
            let mut xg = self.db.inner.enter_xproc_write()?;
            let _ = self
                .db
                .checkpoint_compact_internal(keep_events_space, false)?;
            xg.mark_mutated();
            return Ok(true);
        }
        Ok(false)
    }
}

impl Drop for AutoCheckpointDeferGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.db
                .inner
                .auto_ckpt_defer_depth
                .fetch_sub(1, Ordering::AcqRel);
        }
    }
}
