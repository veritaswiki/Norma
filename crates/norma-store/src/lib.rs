mod blob_tile_codec;
pub mod blob_tile_postings;
pub mod bulk;
pub mod config;
pub mod deref_drilldown;
pub(crate) mod derived_cache;
pub(crate) mod derived_cache_build;
pub(crate) mod derived_cache_ops;
pub(crate) mod derived_cache_types;
pub mod error;
pub mod evolution_store;
pub mod folding_store;
pub mod fs_guard;
pub mod importers;
pub mod maintenance;
pub mod ops;
pub mod projection;
mod projection_markdown;
pub mod recall;
mod store_json;
mod store_json_bulk;
mod store_json_ops;
pub mod workspace_lint;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use norma_core::{
    Atom, BitemporalAblationConfig, DefaultNarrativeSlicingEngine, Embedder, LifecycleState,
    NarrativeSliceAblationConfig, NarrativeSlicingSubEngine, NoopEmbedder,
};
use norma_engine::native_db::{NativeDb, NativeDbConfig};

use crate::config::{NMG1_META_FILE, NMG1_SEGMENT_FILE};
use crate::derived_cache::{StoreRuntimeCache, global_event_stats_for};
use crate::derived_cache_types::{SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, extract_atom_anchor_iso};
use crate::projection::{engine_blob_id, normalize_blob_id};

pub use blob_tile_postings::{
    BlobTilePosting, BlobTilePostingHit, BlobTilePostingsIndex, BlobTileRecord,
    blob_tiles_segment_path,
};
pub use bulk::{SessionIngestReport, canonicalize_bulk_dialogue_items};
pub use config::{DurabilityMode, SnapshotStats, StoreConfig, multihop_config_from_env};
pub use error::StoreError;
pub use evolution_store::{PromotedAliasEntry, SpaceEvolutionState};
pub use folding_store::{
    BlobWindowSlice, FoldedDocumentRequest, FoldedDocumentResponse, LosslessMicroAtomRequest,
    LosslessMicroAtomResponse, NarrativeTileHit,
};
pub use fs_guard::{
    check_dir_and_db_permissions, ensure_dir_0700, ensure_file_0600, sidecar_field_path,
    sidecar_shm_path, sidecar_wal_path,
};
pub use maintenance::{
    BackupReport, ChainVerifyReport, CompactReport, CompactRequest, DoctorReport, ExportReport,
    ImportReport, ProjectionParityReport,
};
pub use norma_engine::TempDirGuard;
pub use norma_ingest::SessionFormat;
pub use ops::{
    AssertRequest, AssertResponse, BlobSlice, DerefRequest, DerefResponse, FeedbackNoteRequest,
    FeedbackRequest, FeedbackResponse, MAX_DEREF_BYTES, MAX_DEREF_ITEMS, MAX_EVENTS_AFTER_LIMIT,
    MAX_STATUS_LIST_LIMIT, PutBlobRequest, SpacePrefixInfo, SpaceSummaryRow, StatusRequest,
    StatusResponse, TransitionAction, TransitionRequest, TransitionResponse,
};
pub use projection::{
    ChronologicalTimeline, SetEnumeration, SetEnumerationItem, TimelineEntry,
    project_chronological_timeline, project_deduplicated_set_enumeration,
};
pub use projection_markdown::MarkdownWikiExportReport;
pub use recall::{
    CompileRequest, CompileResponse, DEFAULT_RECALL_LIMIT, DefaultMultiHopSubEngine,
    ExcludedCandidate, ExclusionReason, ExplainReport, MAX_RECALL_LIMIT, MultiHopRecallSubEngine,
    MultiHopSubEngineConfig, RecallHit, RecallRequest, RecallResponse, SelectedExplanation,
    derive_epistemic_signal_for_query, resolve_and_hash_file_anchor,
    validate_file_anchor_path_and_digest,
};
pub use workspace_lint::{
    BrokenWikilinkIssue, ContestedForkSummary, ExpiredLeaseIssue, FileAnchorDriftIssue,
    FrontmatterCollisionIssue, SecretPatternIssue, WorkspaceLintReport,
};

#[must_use]
pub fn optional_lexicon_pack_loaded() -> bool {
    norma_lexicon::default_lexicon().is_some()
}

struct SharedHandles {
    config: StoreConfig,
    db_path: PathBuf,
    db: Arc<NativeDb>,
    cache: Arc<StoreRuntimeCache>,
    evolution: Arc<evolution_store::EvolutionRegistry>,
    read_only: bool,
}

const DEFAULT_DROP_COMPACT_WAL_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024;

impl SharedHandles {
    fn flush_and_checkpoint(&self) {
        if self.read_only {
            return;
        }
        let threshold = self
            .db
            .config()
            .wal_checkpoint_threshold_bytes
            .clamp(1, DEFAULT_DROP_COMPACT_WAL_THRESHOLD_BYTES);
        let strict = matches!(
            self.config.durability,
            DurabilityMode::Full | DurabilityMode::StrictDurable
        ) || self.db.durability_mode()
            == norma_engine::EngineDurabilityMode::StrictDurable;
        let has_pending = self.db.wal_pending_bytes() > 0;
        let has_deferred_ckpt = self.db.has_deferred_checkpoint_pending();
        let wal_bytes = self.db.wal_bytes();
        if wal_bytes >= threshold || has_deferred_ckpt {
            let _ = self.db.checkpoint_compact();
        } else if strict && (has_pending || wal_bytes > 0) {
            let _ = self.db.sync_wal();
            if self.db.wal_bytes() >= threshold {
                let _ = self.db.checkpoint_compact();
            }
        } else if has_pending {
            let _ = self.db.flush_wal();
            if self.db.wal_bytes() >= threshold {
                let _ = self.db.checkpoint_compact();
            }
        }
        let _ = fs_guard::tighten_db_and_sidecars_0600(&self.db_path);
    }
}

struct LiveSlot {
    handles: Arc<SharedHandles>,
    refs: usize,
}

static LIVE_STORES: OnceLock<Mutex<HashMap<PathBuf, LiveSlot>>> = OnceLock::new();
static DIR_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn store_registry() -> &'static Mutex<HashMap<PathBuf, LiveSlot>> {
    LIVE_STORES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dir_lock_for(path: &Path) -> Arc<Mutex<()>> {
    let mut locks = DIR_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        locks
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

pub struct NormaStore {
    pub(crate) config: StoreConfig,
    pub(crate) db_path: PathBuf,
    pub(crate) db: Arc<NativeDb>,
    pub(crate) cache: Arc<StoreRuntimeCache>,
    pub(crate) embedder: Arc<dyn Embedder>,
    pub(crate) multihop: Arc<dyn recall::MultiHopRecallSubEngine>,
    pub(crate) narrative_slice: Arc<dyn NarrativeSlicingSubEngine>,
    pub(crate) evolution: Arc<evolution_store::EvolutionRegistry>,
    shared: Arc<SharedHandles>,
    registered_key: Option<PathBuf>,
}

impl Drop for NormaStore {
    fn drop(&mut self) {
        if let Some(key) = self.registered_key.take() {
            let dlock = dir_lock_for(&key);
            let _dir_guard = dlock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let is_last = {
                let mut reg = store_registry()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(slot) = reg.get_mut(&key) {
                    slot.refs = slot.refs.saturating_sub(1);
                    if slot.refs == 0 {
                        reg.remove(&key);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if is_last {
                self.shared.flush_and_checkpoint();
            }
        }
    }
}

impl NormaStore {
    fn from_shared(
        shared: Arc<SharedHandles>,
        embedder: Arc<dyn Embedder>,
        registered_key: Option<PathBuf>,
    ) -> Self {
        let multihop: Arc<dyn recall::MultiHopRecallSubEngine> = Arc::new(
            recall::DefaultMultiHopSubEngine::new(shared.config.multihop),
        );
        let narrative_slice: Arc<dyn NarrativeSlicingSubEngine> = Arc::new(
            DefaultNarrativeSlicingEngine::new(shared.config.narrative_slice),
        );
        Self {
            config: shared.config.clone(),
            db_path: shared.db_path.clone(),
            db: Arc::clone(&shared.db),
            cache: Arc::clone(&shared.cache),
            embedder,
            multihop,
            narrative_slice,
            evolution: Arc::clone(&shared.evolution),
            shared,
            registered_key,
        }
    }

    #[must_use]
    pub fn with_multihop_subengine(
        mut self,
        subengine: Arc<dyn recall::MultiHopRecallSubEngine>,
    ) -> Self {
        self.config.multihop = subengine.config();
        self.multihop = subengine;
        self
    }

    #[must_use]
    pub fn multihop_config(&self) -> MultiHopSubEngineConfig {
        self.multihop.config()
    }

    #[must_use]
    pub const fn bitemporal_config(&self) -> BitemporalAblationConfig {
        self.config.bitemporal
    }

    #[must_use]
    pub fn with_narrative_slicing_subengine(
        mut self,
        subengine: Arc<dyn NarrativeSlicingSubEngine>,
    ) -> Self {
        self.config.narrative_slice = subengine.config();
        self.narrative_slice = subengine;
        self
    }

    #[must_use]
    pub fn narrative_slice_config(&self) -> NarrativeSliceAblationConfig {
        self.narrative_slice.config()
    }

    pub fn open(config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with_embedder(config, Arc::new(NoopEmbedder))
    }

    pub fn open_dir(data_dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::open(StoreConfig::new(data_dir))
    }

    pub fn open_readonly(config: StoreConfig) -> Result<Self, StoreError> {
        let db_path = config.db_path();
        let eng_cfg = NativeDbConfig {
            wal_checkpoint_threshold_bytes: match config.durability {
                DurabilityMode::Full | DurabilityMode::StrictDurable => 256 * 1024,
                DurabilityMode::Normal | DurabilityMode::HostDurable => 2 * 1024 * 1024,
                DurabilityMode::BulkIngest => 32 * 1024 * 1024,
            },
            redact_mode: config.redact_mode,
            bitemporal: config.bitemporal,
            read_only: true,
            ..NativeDbConfig::default()
        };
        let db = Arc::new(NativeDb::open(&config.data_dir, eng_cfg)?);
        let shared = Arc::new(SharedHandles {
            config,
            db_path,
            db,
            cache: Arc::new(StoreRuntimeCache::new()),
            evolution: Arc::new(evolution_store::EvolutionRegistry::new()),
            read_only: true,
        });
        Ok(Self::from_shared(shared, Arc::new(NoopEmbedder), None))
    }

    pub fn open_readonly_dir(data_dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::open_readonly(StoreConfig::new(data_dir))
    }

    pub fn open_with_embedder(
        config: StoreConfig,
        embedder: Arc<dyn Embedder>,
    ) -> Result<Self, StoreError> {
        let existing_nmg1 = config.data_dir.join(NMG1_META_FILE).is_file()
            || config.data_dir.join(NMG1_SEGMENT_FILE).is_file();
        if !existing_nmg1
            || matches!(
                config.durability,
                DurabilityMode::Full | DurabilityMode::StrictDurable
            )
        {
            ensure_dir_0700(&config.data_dir)?;
        }
        let canon =
            std::fs::canonicalize(&config.data_dir).unwrap_or_else(|_| config.data_dir.clone());
        let dlock = dir_lock_for(&canon);
        let _dir_guard = dlock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let mut reg = store_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(slot) = reg.get_mut(&canon)
                && slot.handles.config.redact_mode == config.redact_mode
                && slot.handles.config.bitemporal == config.bitemporal
            {
                slot.refs = slot.refs.saturating_add(1);
                let existing = Arc::clone(&slot.handles);
                let mut st = Self::from_shared(existing, embedder, Some(canon));
                if st.config.multihop != config.multihop {
                    st.config.multihop = config.multihop;
                    st.multihop = Arc::new(recall::DefaultMultiHopSubEngine::new(config.multihop));
                }
                if st.config.narrative_slice != config.narrative_slice {
                    st.config.narrative_slice = config.narrative_slice;
                    st.narrative_slice =
                        Arc::new(DefaultNarrativeSlicingEngine::new(config.narrative_slice));
                }
                return Ok(st);
            }
        }

        let db_path = config.db_path();
        let eng_cfg = NativeDbConfig {
            wal_checkpoint_threshold_bytes: match config.durability {
                DurabilityMode::Full | DurabilityMode::StrictDurable => 256 * 1024,
                DurabilityMode::Normal | DurabilityMode::HostDurable => 2 * 1024 * 1024,
                DurabilityMode::BulkIngest => 32 * 1024 * 1024,
            },
            wal_ring_file_bytes: match config.durability {
                DurabilityMode::BulkIngest => 64 * 1024 * 1024,
                DurabilityMode::Full
                | DurabilityMode::StrictDurable
                | DurabilityMode::Normal
                | DurabilityMode::HostDurable => norma_engine::SPACE_WAL_DEFAULT_BYTES,
            },
            redact_mode: config.redact_mode,
            durability: config.durability.to_engine_mode(),
            bitemporal: config.bitemporal,
            read_only: false,
        };
        let db = Arc::new(NativeDb::open(&config.data_dir, eng_cfg)?);
        if db.total_spaces_count() == 0 && !config.data_dir.join(NMG1_SEGMENT_FILE).exists() {
            let _ = db.checkpoint_compact()?;
        }
        if !existing_nmg1
            || matches!(
                config.durability,
                DurabilityMode::Full | DurabilityMode::StrictDurable
            )
        {
            let _ = fs_guard::tighten_db_and_sidecars_0600(&db_path);
        }
        let shared = Arc::new(SharedHandles {
            config,
            db_path,
            db,
            cache: Arc::new(StoreRuntimeCache::new()),
            evolution: Arc::new(evolution_store::EvolutionRegistry::new()),
            read_only: false,
        });
        let register_key = {
            let mut reg = store_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !reg.contains_key(&canon) {
                reg.insert(
                    canon.clone(),
                    LiveSlot {
                        handles: Arc::clone(&shared),
                        refs: 1,
                    },
                );
                Some(canon)
            } else {
                None
            }
        };
        Ok(Self::from_shared(shared, embedder, register_key))
    }

    #[must_use]
    pub fn config(&self) -> &StoreConfig {
        &self.config
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    #[must_use]
    pub fn embedder(&self) -> &Arc<dyn Embedder> {
        &self.embedder
    }

    #[must_use]
    pub fn wal_bytes(&self) -> u64 {
        self.db.wal_bytes()
    }

    #[must_use]
    pub fn xproc_epoch(&self) -> u64 {
        self.db.xproc_epoch()
    }

    pub fn materialized_spaces_count(&self) -> Result<usize, StoreError> {
        Ok(self.db.materialized_spaces_count())
    }

    pub fn snapshot_stats(&self) -> Result<SnapshotStats, StoreError> {
        let st = self.db.stats();
        let spaces = self.db.list_spaces_summary()?;
        let global_head_seq = global_event_stats_for(&self.db, None)?.map_or_else(
            || spaces.iter().map(|s| s.head_seq).max().unwrap_or(0),
            |(h, _)| h,
        );
        let total_active_atoms = spaces.iter().map(|s| s.active_atom_count).sum();
        Ok(SnapshotStats {
            catalog_epoch: self.db.catalog_epoch().unwrap_or(1),
            global_head_seq,
            spaces_count: st.total_spaces,
            total_active_atoms,
            total_delta_entries: 0,
            total_blobs_indexed: self.db.blob_count().unwrap_or(0),
        })
    }

    pub fn refresh_snapshot(&self) -> Result<SnapshotStats, StoreError> {
        for sp in self.db.list_spaces_summary()? {
            let _ = self.db.check_space_sheaf_consistency(&sp.space_id);
        }
        let _ = self.db.checkpoint_compact()?;
        let _ = fs_guard::tighten_db_and_sidecars_0600(&self.db_path);
        self.cache.invalidate_all();
        let _ = self.db.bump_catalog_epoch();
        self.snapshot_stats()
    }

    pub fn check_space_sheaf_consistency(
        &self,
        space_id: &str,
    ) -> Result<norma_engine::SheafConsistencyReport, StoreError> {
        Ok(self.db.check_space_sheaf_consistency(space_id.trim())?)
    }

    pub fn list_all_atoms_in_space(&self, space_id: &str) -> Result<Vec<Atom>, StoreError> {
        let mut out = match self.db.with_space_soa(space_id, |soa, ep| {
            let mut list = Vec::with_capacity(soa.len());
            for idx in 0..soa.len() {
                if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid)) {
                    list.push(atom.clone());
                }
            }
            list
        }) {
            Ok(list) => list,
            Err(norma_engine::epistemic::EpistemicError::NotFound {
                entity: "space", ..
            }) => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        out.sort_by(|a, b| (a.origin_seq, &a.atom_id).cmp(&(b.origin_seq, &b.atom_id)));
        Ok(out)
    }

    #[must_use]
    pub fn blob_count(&self) -> usize {
        self.db.blob_count().unwrap_or(0)
    }

    #[must_use]
    pub fn list_blob_ids(&self) -> Vec<String> {
        self.db.list_blob_ids().unwrap_or_default()
    }

    pub fn blob_ref_count(&self, blob_id: &str) -> Result<Option<i64>, StoreError> {
        let norm = normalize_blob_id(blob_id);
        let eng = engine_blob_id(&norm);
        if eng.is_empty() || !self.db.blob_exists(eng) {
            return Ok(None);
        }
        let mut refs = 0i64;
        for sp in self.db.list_spaces_summary()? {
            let cnt = self.db.with_space_soa(&sp.space_id, |soa, ep| {
                let mut local = 0i64;
                for idx in 0..soa.len() {
                    if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                        && atom.status != LifecycleState::Tombstone
                        && norma_core::collect_atom_blob_refs(atom)
                            .iter()
                            .any(|b| engine_blob_id(b) == eng)
                    {
                        local = local.saturating_add(1);
                    }
                }
                local
            })?;
            refs = refs.saturating_add(cnt);
        }
        Ok(Some(refs))
    }

    pub fn compile_g26_equal_budget(
        &self,
        req: &CompileRequest,
    ) -> Result<norma_core::EqualBudgetPack, StoreError> {
        let space_id = req.space_id.trim();
        let pinned_facts = self.db.with_space_soa(space_id, |soa, ep| {
            let mut active: Vec<&Atom> = Vec::new();
            for idx in 0..soa.len() {
                let f = soa.flag(idx);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0
                    && let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                {
                    active.push(atom);
                }
            }
            norma_core::collect_deterministic_frozen_anchors(&active)
        })?;
        let mut rreq = RecallRequest::new(space_id, &req.query);
        rreq.target_scope = req.target_scope.clone();
        rreq.active_symbols = req.active_symbols.clone();
        rreq.limit = 48;
        rreq.include_quarantine = req.include_quarantine;
        rreq.now_ms = req.now_ms;
        let recall = self.recall(&rreq)?;
        let sessions: Vec<String> = self.db.with_space_soa(space_id, |soa, ep| {
            let mut out = Vec::with_capacity(recall.hits.len());
            for h in &recall.hits {
                let mut found = soa.doc_id_of(h.atom.atom_id.as_str()).map_or_else(
                    || "default".to_owned(),
                    |doc_id| soa.session_str(doc_id).to_owned(),
                );
                if found == "default"
                    && let Some(atom) = ep.get_atom(&h.atom.atom_id)
                    && let Some(s) = atom.scope.session.as_deref()
                {
                    found = s.to_owned();
                }
                out.push(found);
            }
            out
        })?;
        let candidates: Vec<norma_core::EvidenceCandidate> = recall
            .hits
            .into_iter()
            .zip(sessions)
            .map(|(h, session_id)| norma_core::EvidenceCandidate {
                session_id,
                timestamp_iso: extract_atom_anchor_iso(&h.atom),
                pinned: h.atom.is_hard_pin(),
                id: h.atom.atom_id,
                text: h.clause,
                relevance_milli: h.score_milli,
            })
            .collect();
        let max_tokens = if req.budget_tokens == 0 {
            norma_core::G26_EQUAL_BUDGET_TOKENS
        } else {
            req.budget_tokens
        };
        Ok(norma_core::pack_planned_evidence(
            &req.query,
            &candidates,
            &pinned_facts,
            max_tokens,
            space_id,
            req.known_prefix_hash.as_deref(),
        ))
    }

    pub fn soa_meta_rebuild_count(&self) -> u64 {
        self.db.soa_meta_rebuild_count()
    }

    pub fn checkpoints_completed(&self) -> u64 {
        self.db.stats().checkpoints_completed
    }
}

#[cfg(test)]
mod wave3_durability_config_tests {
    use norma_engine::{SPACE_WAL_DEFAULT_BYTES, TempDirGuard};

    use super::{DurabilityMode, NormaStore, StoreConfig};

    #[test]
    fn durability_modes_preserve_full_normal_and_map_bulk_ingest_32_64_mib() {
        assert_eq!(
            norma_engine::wal::WAL_CHECKPOINT_THRESHOLD_BYTES,
            256 * 1024
        );
        assert_eq!(SPACE_WAL_DEFAULT_BYTES, 4 * 1024 * 1024);

        let dir_full = TempDirGuard::new("wave3_cfg_full").expect("tempdir full");
        let st_full = NormaStore::open(
            StoreConfig::new(dir_full.path()).with_durability(DurabilityMode::Full),
        )
        .expect("open full");
        assert_eq!(st_full.db.stats().wal_threshold_bytes, 256 * 1024);
        assert_eq!(
            st_full.db.stats().wal_threshold_bytes,
            norma_engine::wal::WAL_CHECKPOINT_THRESHOLD_BYTES
        );
        drop(st_full);

        let dir_norm = TempDirGuard::new("wave3_cfg_normal").expect("tempdir normal");
        let st_norm = NormaStore::open(
            StoreConfig::new(dir_norm.path()).with_durability(DurabilityMode::Normal),
        )
        .expect("open normal");
        assert_eq!(st_norm.db.stats().wal_threshold_bytes, 2 * 1024 * 1024);
        drop(st_norm);

        let dir_bulk = TempDirGuard::new("wave3_cfg_bulk").expect("tempdir bulk");
        let st_bulk = NormaStore::open(
            StoreConfig::new(dir_bulk.path()).with_durability(DurabilityMode::BulkIngest),
        )
        .expect("open bulk");
        assert_eq!(st_bulk.db.stats().wal_threshold_bytes, 32 * 1024 * 1024);
        // Verify checkpoint_threshold <= safe_write_capacity(64 MiB).
        assert!(
            st_bulk.db.stats().wal_threshold_bytes
                <= norma_engine::RingWal::safe_write_capacity_for_ring(64 * 1024 * 1024)
        );
    }
}
