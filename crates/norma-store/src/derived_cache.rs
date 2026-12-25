use std::collections::VecDeque;
use std::sync::{Arc, Mutex, RwLock};

use arc_swap::ArcSwap;
use norma_core::fxhash::FxHashMap;
use norma_core::{
    Atom, CompiledContext, PreformattedAtomMeta, Redactor, ScopeKey, format_pre_redacted_atom,
    hash_term_u64,
};
use norma_engine::NativeDb;
use norma_engine::epistemic::EpistemicError;

pub(crate) use crate::derived_cache_ops::{
    build_empty_query_order, collect_all_space_events, collect_doc_blob_refs_from_soa,
    global_event_stats_for, global_events_after_via_db, inspect_global_events_via_db,
    populate_blob_doc_tile_index, resolve_atom_id_or_prefix_via_db, resolve_blob_id_via_db,
};
use crate::derived_cache_types::{
    BlobTokenCache, CachedBlobMeta, CachedFrame, CachedPrefix, PrefixCacheKey,
};
use crate::error::StoreError;
use crate::projection::{egress_redact_atom, normalize_blob_id, strip_handle_prefix};
use crate::recall::EntityStateTable;

const FRAME_CACHE_STRIPES: usize = 64;
const EGRESS_CACHE_STRIPES: usize = 64;
const MAX_EGRESS_PER_STRIPE: usize = 64;
const SPACE_WRITE_STRIPES: usize = 16;
const MAX_CACHED_FRAMES_PER_STRIPE: usize = 16;
const MAX_CACHED_BLOB_METAS: usize = 256;
const MAX_CACHED_SPACES: usize = 256;
const MAX_PREFIX_CACHE_PER_SPACE: usize = 16;
const SC_CACHE_STRIPES: usize = 64;
const MAX_SC_ENTRIES_PER_STRIPE: usize = 4;
const MAX_IDEMPOTENT_CACHED: usize = 1_024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScCompileKey {
    pub(crate) hash: u64,
    pub(crate) head_seq: u64,
    pub(crate) prefix_epoch: u64,
    pub(crate) prefix_hash: Arc<str>,
    pub(crate) query: Box<str>,
    pub(crate) scope_key: ScopeKey,
    pub(crate) budget_tokens: u32,
    pub(crate) prefix_ratio_milli: u32,
    pub(crate) include_quarantine: bool,
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn hash_sc_compile_key(
    head_seq: u64,
    prefix_epoch: u64,
    prefix_hash: &str,
    query: &str,
    scope_key: &ScopeKey,
    budget_tokens: u32,
    prefix_ratio_milli: u32,
    include_quarantine: bool,
) -> u64 {
    let mut h = head_seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h = (h ^ prefix_epoch).wrapping_mul(0x517c_c1b7_2722_0a95);
    h = (h ^ hash_term_u64(prefix_hash)).wrapping_mul(0x517c_c1b7_2722_0a95);
    h = (h ^ hash_term_u64(query)).wrapping_mul(0x517c_c1b7_2722_0a95);
    if let Some(ref w) = scope_key.workspace {
        h = (h ^ hash_term_u64(w)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    if let Some(ref r) = scope_key.repo {
        h = (h ^ hash_term_u64(r)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    if let Some(ref t) = scope_key.task {
        h = (h ^ hash_term_u64(t)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    if let Some(ref s) = scope_key.session {
        h = (h ^ hash_term_u64(s)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    let packed = (u64::from(budget_tokens) << 32)
        | (u64::from(prefix_ratio_milli) << 1)
        | u64::from(include_quarantine);
    (h ^ packed).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

type EgressMap = FxHashMap<(u32, u64), Arc<(Atom, PreformattedAtomMeta)>>;
type ScStripeEntries = Vec<Arc<(ScCompileKey, CompiledContext)>>;

pub(crate) struct SpaceRuntimeCache {
    pub(crate) space_id: Arc<str>,
    pub(crate) prefix_epoch: u64,
    pub(crate) head_seq: u64,
    pub(crate) prefix_cache: ArcSwap<FxHashMap<PrefixCacheKey, Arc<CachedPrefix>>>,
    pub(crate) synopsis_lines: ArcSwap<FxHashMap<u32, Arc<Vec<String>>>>,
    sc_cache: [ArcSwap<ScStripeEntries>; SC_CACHE_STRIPES],
    sc_write: [Mutex<()>; SC_CACHE_STRIPES],
    egress: [ArcSwap<EgressMap>; EGRESS_CACHE_STRIPES],
    egress_write: [Mutex<VecDeque<(u32, u64)>>; EGRESS_CACHE_STRIPES],
    synced_prefix: ArcSwap<Option<(u32, Box<str>)>>,
    blob_tiles: ArcSwap<Option<(u64, Arc<BlobTokenCache>)>>,
    blob_tiles_build: Mutex<()>,
    entity_state: ArcSwap<Option<(u64, Arc<EntityStateTable>)>>,
    entity_state_build: Mutex<()>,
}

impl SpaceRuntimeCache {
    pub(crate) fn new(space_id: &str, prefix_epoch: u64, head_seq: u64, _doc_count: usize) -> Self {
        Self {
            space_id: Arc::from(space_id),
            prefix_epoch,
            head_seq,
            prefix_cache: ArcSwap::from_pointee(FxHashMap::default()),
            synopsis_lines: ArcSwap::from_pointee(FxHashMap::default()),
            sc_cache: std::array::from_fn(|_| ArcSwap::from_pointee(Vec::new())),
            sc_write: std::array::from_fn(|_| Mutex::new(())),
            egress: std::array::from_fn(|_| ArcSwap::from_pointee(FxHashMap::default())),
            egress_write: std::array::from_fn(|_| Mutex::new(VecDeque::new())),
            synced_prefix: ArcSwap::from_pointee(None),
            blob_tiles: ArcSwap::from_pointee(None),
            blob_tiles_build: Mutex::new(()),
            entity_state: ArcSwap::from_pointee(None),
            entity_state_build: Mutex::new(()),
        }
    }

    #[inline]
    pub(crate) fn get_or_format_egress_atom(
        &self,
        doc_id: u32,
        atom: &Atom,
    ) -> Arc<(Atom, PreformattedAtomMeta)> {
        let stripe = (doc_id as usize) & (EGRESS_CACHE_STRIPES - 1);
        let key = (doc_id, atom.revision);
        {
            let map = self.egress[stripe].load();
            if let Some(hit) = map.get(&key)
                && hit.0.atom_id == atom.atom_id
            {
                return Arc::clone(hit);
            }
        }
        let redactor = Redactor::global();
        let redacted = egress_redact_atom(atom, redactor);
        let pre = format_pre_redacted_atom(atom, redactor);
        let entry = Arc::new((redacted, pre));
        if let Ok(mut order) = self.egress_write[stripe].try_lock() {
            let cur = self.egress[stripe].load();
            let mut next = (**cur).clone();
            if !next.contains_key(&key) {
                if order.len() >= MAX_EGRESS_PER_STRIPE
                    && let Some(evict) = order.pop_front()
                {
                    next.remove(&evict);
                }
                order.push_back(key);
            }
            next.insert(key, Arc::clone(&entry));
            self.egress[stripe].store(Arc::new(next));
        }
        entry
    }

    pub(crate) fn get_cached_blob_tiles(&self, blob_sig: u64) -> Option<Arc<BlobTokenCache>> {
        if let Some((sig, hit)) = self.blob_tiles.load().as_ref()
            && *sig == blob_sig
        {
            return Some(Arc::clone(hit));
        }
        None
    }

    pub(crate) fn get_or_build_blob_tiles(
        &self,
        blob_sig: u64,
        build: impl FnOnce() -> BlobTokenCache,
    ) -> Arc<BlobTokenCache> {
        if let Some((sig, hit)) = self.blob_tiles.load().as_ref()
            && *sig == blob_sig
        {
            return Arc::clone(hit);
        }
        let _guard = self.blob_tiles_build.lock();
        if let Some((sig, hit)) = self.blob_tiles.load().as_ref()
            && *sig == blob_sig
        {
            return Arc::clone(hit);
        }
        let built = Arc::new(build());
        self.blob_tiles
            .store(Arc::new(Some((blob_sig, Arc::clone(&built)))));
        built
    }

    pub(crate) fn get_or_build_entity_state_table(
        &self,
        head_seq: u64,
        build: impl FnOnce() -> EntityStateTable,
    ) -> Arc<EntityStateTable> {
        if let Some((seq, hit)) = self.entity_state.load().as_ref()
            && *seq == head_seq
        {
            return Arc::clone(hit);
        }
        let _guard = self.entity_state_build.lock();
        if let Some((seq, hit)) = self.entity_state.load().as_ref()
            && *seq == head_seq
        {
            return Arc::clone(hit);
        }
        let built = Arc::new(build());
        self.entity_state
            .store(Arc::new(Some((head_seq, Arc::clone(&built)))));
        built
    }

    pub(crate) fn is_prefix_state_synced(&self, epoch: u32, hash: &str) -> bool {
        self.synced_prefix
            .load()
            .as_ref()
            .as_ref()
            .is_some_and(|(ep, h)| *ep == epoch && h.as_ref() == hash)
    }

    pub(crate) fn mark_prefix_state_synced(&self, epoch: u32, hash: &str) {
        self.synced_prefix
            .store(Arc::new(Some((epoch, Box::from(hash)))));
    }

    pub(crate) fn get_cached_prefix_ref(
        &self,
        scope_key: &ScopeKey,
        prefix_budget: u32,
        prefix_ratio_milli: u32,
    ) -> Option<Arc<CachedPrefix>> {
        self.prefix_cache
            .load()
            .iter()
            .find(|(k, _)| {
                k.prefix_budget == prefix_budget
                    && k.prefix_ratio_milli == prefix_ratio_milli
                    && &k.scope_key == scope_key
            })
            .map(|(_, v)| Arc::clone(v))
    }

    pub(crate) fn insert_cached_prefix(&self, key: PrefixCacheKey, state: Arc<CachedPrefix>) {
        self.prefix_cache.rcu(|cur| {
            let mut next = (**cur).clone();
            if next.len() >= MAX_PREFIX_CACHE_PER_SPACE
                && !next.contains_key(&key)
                && let Some(evict) = next.keys().next().cloned()
            {
                next.remove(&evict);
            }
            next.insert(key.clone(), Arc::clone(&state));
            next
        });
    }

    pub(crate) fn get_cached_synopsis(&self, budget: u32) -> Option<Arc<Vec<String>>> {
        self.synopsis_lines.load().get(&budget).cloned()
    }

    pub(crate) fn insert_cached_synopsis(&self, budget: u32, lines: Arc<Vec<String>>) {
        self.synopsis_lines.rcu(|cur| {
            let mut next = (**cur).clone();
            if next.len() >= 8 && !next.contains_key(&budget) {
                next.clear();
            }
            next.insert(budget, Arc::clone(&lines));
            next
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn get_cached_sc(
        &self,
        head_seq: u64,
        prefix_epoch: u64,
        prefix_hash: &str,
        query: &str,
        scope_key: &ScopeKey,
        budget_tokens: u32,
        prefix_ratio_milli: u32,
        include_quarantine: bool,
    ) -> Option<Arc<(ScCompileKey, CompiledContext)>> {
        let h = hash_sc_compile_key(
            head_seq,
            prefix_epoch,
            prefix_hash,
            query,
            scope_key,
            budget_tokens,
            prefix_ratio_milli,
            include_quarantine,
        );
        let stripe = (h as usize) & (SC_CACHE_STRIPES - 1);
        let guard = self.sc_cache[stripe].load();
        for hit in guard.iter() {
            let k = &hit.0;
            if k.hash == h
                && k.head_seq == head_seq
                && k.prefix_epoch == prefix_epoch
                && k.budget_tokens == budget_tokens
                && k.prefix_ratio_milli == prefix_ratio_milli
                && k.include_quarantine == include_quarantine
                && k.prefix_hash.as_ref() == prefix_hash
                && k.query.as_ref() == query
                && &k.scope_key == scope_key
            {
                return Some(Arc::clone(hit));
            }
        }
        None
    }

    pub(crate) fn insert_cached_sc(&self, key: ScCompileKey, compiled: CompiledContext) {
        let stripe = (key.hash as usize) & (SC_CACHE_STRIPES - 1);
        let Ok(_wg) = self.sc_write[stripe].try_lock() else {
            return;
        };
        let head_seq = key.head_seq;
        let prefix_epoch = key.prefix_epoch;
        let cur = self.sc_cache[stripe].load();
        let mut next: ScStripeEntries = cur
            .iter()
            .filter(|v| v.0.head_seq == head_seq && v.0.prefix_epoch == prefix_epoch && v.0 != key)
            .cloned()
            .collect();
        if next.len() >= MAX_SC_ENTRIES_PER_STRIPE {
            next.remove(0);
        }
        next.push(Arc::new((key, compiled)));
        self.sc_cache[stripe].store(Arc::new(next));
    }
}

#[derive(Default)]
struct FrameCacheInner {
    by_id: FxHashMap<Arc<str>, Arc<CachedFrame>>,
    order: VecDeque<Arc<str>>,
}

#[derive(Default)]
struct BlobMetaCacheInner {
    by_id: FxHashMap<Box<str>, Arc<CachedBlobMeta>>,
    order: VecDeque<Box<str>>,
}

#[derive(Default)]
struct IdempotentCacheInner {
    by_key: FxHashMap<Box<str>, ([u8; 32], String)>,
    order: VecDeque<Box<str>>,
}

pub(crate) struct StoreRuntimeCache {
    spaces: ArcSwap<FxHashMap<Box<str>, Arc<SpaceRuntimeCache>>>,
    spaces_write: [Mutex<()>; SPACE_WRITE_STRIPES],
    frames: [Mutex<FrameCacheInner>; FRAME_CACHE_STRIPES],
    blobs: RwLock<BlobMetaCacheInner>,
    idempotent: Mutex<IdempotentCacheInner>,
    observed_reload_gen: std::sync::atomic::AtomicU64,
    reload_sync_lock: RwLock<()>,
}

impl Default for StoreRuntimeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreRuntimeCache {
    pub(crate) fn new() -> Self {
        Self {
            spaces: ArcSwap::from_pointee(FxHashMap::default()),
            spaces_write: std::array::from_fn(|_| Mutex::new(())),
            frames: std::array::from_fn(|_| Mutex::new(FrameCacheInner::default())),
            blobs: RwLock::new(BlobMetaCacheInner::default()),
            idempotent: Mutex::new(IdempotentCacheInner::default()),
            observed_reload_gen: std::sync::atomic::AtomicU64::new(0),
            reload_sync_lock: RwLock::new(()),
        }
    }

    #[inline]
    pub(crate) fn sync_xproc_reload_gen(&self, reload_gen: u64) {
        use std::sync::atomic::Ordering::{Acquire, Release};
        if reload_gen <= self.observed_reload_gen.load(Acquire) {
            return;
        }
        let _g = self
            .reload_sync_lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if reload_gen > self.observed_reload_gen.load(Acquire) {
            self.invalidate_all();
            self.observed_reload_gen.store(reload_gen, Release);
        }
    }

    #[inline]
    fn space_write_stripe(space_id: &str) -> usize {
        (hash_term_u64(space_id) as usize) & (SPACE_WRITE_STRIPES - 1)
    }

    #[inline]
    pub(crate) fn peek_space(&self, sid: &str, rgen: u64) -> Option<Arc<SpaceRuntimeCache>> {
        self.sync_xproc_reload_gen(rgen);
        if rgen
            < self
                .observed_reload_gen
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        self.spaces.load().get(sid).cloned()
    }

    pub(crate) fn get_or_sync(
        &self,
        db: &NativeDb,
        space_id: &str,
    ) -> Result<Arc<SpaceRuntimeCache>, StoreError> {
        let stats = match db.space_soa_stats(space_id) {
            Ok(s) => s,
            Err(EpistemicError::NotFound {
                entity: "space", ..
            }) => {
                self.sync_xproc_reload_gen(db.xproc_reload_gen());
                return Ok(Arc::new(SpaceRuntimeCache::new(space_id, 0, 0, 0)));
            }
            Err(e) => return Err(e.into()),
        };
        let reload_gen = db.xproc_reload_gen();
        self.sync_xproc_reload_gen(reload_gen);
        if reload_gen
            == self
                .observed_reload_gen
                .load(std::sync::atomic::Ordering::Acquire)
            && let Some(existing) = self.spaces.load().get(space_id)
        {
            return Ok(Arc::clone(existing));
        }
        Ok(self.sync_space_epoch(space_id, 0, stats.head_seq, stats.atom_count, reload_gen))
    }

    pub(crate) fn get_or_sync_prefix_epoch(
        &self,
        db: &NativeDb,
        sid: &str,
        ep: u64,
        head: u64,
        docs: usize,
    ) -> Arc<SpaceRuntimeCache> {
        self.sync_space_epoch(sid, ep, head, docs, db.xproc_reload_gen())
    }

    fn sync_space_epoch(
        &self,
        space_id: &str,
        prefix_epoch: u64,
        head_seq: u64,
        doc_count: usize,
        reload_gen: u64,
    ) -> Arc<SpaceRuntimeCache> {
        use std::sync::atomic::Ordering::Acquire;
        self.sync_xproc_reload_gen(reload_gen);
        if reload_gen == self.observed_reload_gen.load(Acquire)
            && let Some(existing) = self.spaces.load().get(space_id)
            && existing.prefix_epoch == prefix_epoch
        {
            return Arc::clone(existing);
        }
        let _rguard = self
            .reload_sync_lock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if reload_gen < self.observed_reload_gen.load(Acquire) {
            return Arc::new(SpaceRuntimeCache::new(
                space_id,
                prefix_epoch,
                head_seq,
                doc_count,
            ));
        }
        let stripe = Self::space_write_stripe(space_id);
        let _wguard = self.spaces_write[stripe].lock();
        if let Some(existing) = self.spaces.load().get(space_id)
            && existing.prefix_epoch == prefix_epoch
        {
            return Arc::clone(existing);
        }
        let fresh = Arc::new(SpaceRuntimeCache::new(
            space_id,
            prefix_epoch,
            head_seq,
            doc_count,
        ));
        if let Some(prev) = self.spaces.load().get(space_id) {
            fresh.blob_tiles.store(prev.blob_tiles.load_full());
        }
        self.spaces.rcu(|cur| {
            let mut next = (**cur).clone();
            if next.len() >= MAX_CACHED_SPACES
                && !next.contains_key(space_id)
                && let Some(evict) = next.keys().next().cloned()
            {
                next.remove(&evict);
            }
            next.insert(space_id.into(), Arc::clone(&fresh));
            next
        });
        fresh
    }

    #[inline]
    pub(crate) fn mark_space_seen(&self, space_id: &str, head_seq: u64, doc_count: usize) {
        if self.spaces.load().contains_key(space_id) {
            return;
        }
        let _ = self.get_or_sync_with_meta(space_id, head_seq, doc_count);
    }

    pub(crate) fn get_or_sync_with_meta(
        &self,
        space_id: &str,
        head_seq: u64,
        doc_count: usize,
    ) -> Arc<SpaceRuntimeCache> {
        if let Some(existing) = self.spaces.load().get(space_id) {
            return Arc::clone(existing);
        }
        let rgen = self
            .observed_reload_gen
            .load(std::sync::atomic::Ordering::Acquire);
        self.sync_space_epoch(space_id, 0, head_seq, doc_count, rgen)
    }

    pub(crate) fn invalidate_space(&self, space_id: &str) {
        let _wguard = self.spaces_write[Self::space_write_stripe(space_id)].lock();
        self.spaces.rcu(|cur| {
            if !cur.contains_key(space_id) {
                return (**cur).clone();
            }
            let mut next = (**cur).clone();
            next.remove(space_id);
            next
        });
    }

    pub(crate) fn invalidate_all(&self) {
        self.spaces.store(Arc::new(FxHashMap::default()));
    }

    #[inline]
    fn frame_stripe(frame_id: &str) -> usize {
        (hash_term_u64(frame_id) as usize) & (FRAME_CACHE_STRIPES - 1)
    }

    pub(crate) fn cache_frame(&self, frame: CachedFrame) {
        let stripe = Self::frame_stripe(&frame.frame_id);
        let evicted = {
            let Ok(mut guard) = self.frames[stripe].lock() else {
                return;
            };
            let fid = Arc::clone(&frame.frame_id);
            let mut old = None;
            if !guard.by_id.contains_key(&fid) {
                if guard.order.len() >= MAX_CACHED_FRAMES_PER_STRIPE
                    && let Some(evict) = guard.order.pop_front()
                {
                    old = guard.by_id.remove(&evict);
                }
                guard.order.push_back(Arc::clone(&fid));
            }
            let prev = guard.by_id.insert(fid, Arc::new(frame));
            (old, prev)
        };
        drop(evicted);
    }

    pub(crate) fn get_cached_frame(&self, frame_id: &str) -> Option<Arc<CachedFrame>> {
        let stripe = Self::frame_stripe(frame_id);
        let guard = self.frames[stripe].lock().ok()?;
        guard.by_id.get(frame_id).cloned()
    }

    pub(crate) fn frame_space_id(&self, frame_id: &str) -> Option<String> {
        let stripe = Self::frame_stripe(frame_id);
        let guard = self.frames[stripe].lock().ok()?;
        guard.by_id.get(frame_id).map(|f| f.space_id.to_string())
    }

    pub(crate) fn cache_blob_meta(&self, meta: norma_core::BlobMeta) -> Arc<CachedBlobMeta> {
        let key: Box<str> = normalize_blob_id(&meta.blob_id).into_boxed_str();
        let entry = Arc::new(CachedBlobMeta::from_meta(meta));
        if let Ok(mut guard) = self.blobs.write() {
            if !guard.by_id.contains_key(&key) {
                if guard.order.len() >= MAX_CACHED_BLOB_METAS
                    && let Some(evict) = guard.order.pop_front()
                {
                    guard.by_id.remove(&evict);
                }
                guard.order.push_back(key.clone());
            }
            guard.by_id.insert(key, Arc::clone(&entry));
        }
        entry
    }

    pub(crate) fn get_cached_blob_meta_only(&self, raw_id: &str) -> Option<Arc<CachedBlobMeta>> {
        let clean = strip_handle_prefix(raw_id, "@blob:");
        let norm = normalize_blob_id(clean);
        let guard = self.blobs.read().ok()?;
        guard.by_id.get(norm.as_str()).cloned()
    }

    pub(crate) fn warm_blob_metas_for_ids(&self, db: &NativeDb, blob_ids: &[String]) {
        for raw_id in blob_ids {
            let _ = self.get_cached_blob_meta(db, raw_id);
        }
    }

    pub(crate) fn get_cached_blob_meta(
        &self,
        db: &NativeDb,
        raw_id: &str,
    ) -> Option<Arc<CachedBlobMeta>> {
        let clean = strip_handle_prefix(raw_id, "@blob:");
        let norm = normalize_blob_id(clean);
        if let Ok(guard) = self.blobs.read()
            && let Some(hit) = guard.by_id.get(norm.as_str())
        {
            return Some(Arc::clone(hit));
        }
        let rec = db.get_aux_blob_record(&norm).ok().flatten();
        let meta = match rec {
            Some(mut r) => {
                r.meta.blob_id = normalize_blob_id(&r.meta.blob_id);
                r.meta.hint = Redactor::global().redact_text(&r.meta.hint);
                Some(r.meta)
            }
            None => {
                let eng = crate::projection::engine_blob_id(&norm);
                db.blob_meta(eng).map(|bm| {
                    crate::derived_cache_types::default_blob_meta_from_engine(
                        norm.clone(),
                        bm.raw_len,
                        bm.created_at_ms,
                    )
                })
            }
        }?;
        Some(self.cache_blob_meta(meta))
    }

    pub(crate) fn remove_blobs(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.blobs.write() {
            for id in ids {
                let norm = normalize_blob_id(id);
                guard.by_id.remove(norm.as_str());
            }
        }
    }

    pub(crate) fn get_idempotent_json(&self, key: &str, digest: &[u8; 32]) -> Option<String> {
        let guard = self.idempotent.lock().ok()?;
        let (d, json) = guard.by_key.get(key)?;
        (d == digest).then(|| json.clone())
    }

    pub(crate) fn put_idempotent_json(&self, key: &str, digest: [u8; 32], json: String) {
        if let Ok(mut guard) = self.idempotent.lock() {
            let k: Box<str> = key.into();
            if !guard.by_key.contains_key(&k) {
                if guard.order.len() >= MAX_IDEMPOTENT_CACHED
                    && let Some(evict) = guard.order.pop_front()
                {
                    guard.by_key.remove(&evict);
                }
                guard.order.push_back(k.clone());
            }
            guard.by_key.insert(k, (digest, json));
        }
    }
}

#[cfg(test)]
#[path = "derived_cache_test.rs"]
mod tests;
