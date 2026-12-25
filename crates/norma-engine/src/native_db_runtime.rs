use std::ops::Deref;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use norma_sys::mmap_ro::{MmapAdvice, SealedMmapRo};

use crate::epistemic::helpers::current_unix_ms;
use crate::epistemic::{EpistemicError, EpistemicResult, TransitionRequest};
use crate::error::EngineError;
use crate::native_db::catalog::SPACES_DIR_NAME;
use crate::native_db::codec::{decode_space_events_into, space_section_contains_atom_id};
use crate::native_db::space::SpaceState;
use crate::native_db::wal_codec::{
    EngineDurabilityMode, GlobalSeqStub, LazyMetaIndex, NativeDbMeta, SpaceWalShard,
    StrictWalTicket, bloom_may_contain,
};

pub(crate) enum PersistedSpaceView {
    Mmap(SealedMmapRo),
    Owned(Vec<u8>),
}

impl Deref for PersistedSpaceView {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Mmap(m) => m.as_slice(),
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn space_mmap_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("NORMA_DISABLE_MMAP").as_deref(),
            Ok("1" | "true" | "TRUE" | "yes")
        )
    })
}

pub(crate) enum PendingWalFlush {
    Done {
        needs_ckpt: bool,
        overflowed: bool,
    },
    Strict {
        shard: Arc<SpaceWalShard>,
        ticket: StrictWalTicket,
        space_hash: u64,
        frame_kind: u16,
        payload_hash: [u8; 32],
    },
}
use crate::native_db::{NativeDb, NativeDbInner, SpaceShard, SpaceShardHandle, lock_err};
use crate::segment::space_id_hash;

impl NativeDbInner {
    pub(crate) fn snapshot_shards_relaxed(&self) -> Vec<Arc<SpaceShardHandle>> {
        self.directory.load().values().cloned().collect()
    }

    pub(crate) fn snapshot_shards_sorted(
        &self,
    ) -> EpistemicResult<Vec<(String, Arc<SpaceShardHandle>)>> {
        let dir = self.directory.load();
        let mut out: Vec<(String, Arc<SpaceShardHandle>)> = dir
            .iter()
            .map(|(k, v)| (k.as_ref().to_owned(), Arc::clone(v)))
            .collect();
        drop(dir);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    #[inline]
    pub(crate) fn get_shard(
        &self,
        space_id: &str,
    ) -> EpistemicResult<Option<Arc<SpaceShardHandle>>> {
        Ok(self.directory.load().get(space_id).cloned())
    }

    pub(crate) fn get_or_create_shard(
        &self,
        space_id: &str,
    ) -> EpistemicResult<Arc<SpaceShardHandle>> {
        if let Some(arc) = self.directory.load().get(space_id) {
            return Ok(Arc::clone(arc));
        }
        let _cat = self
            .catalog_lock
            .lock()
            .map_err(|_| lock_err("catalog_lock"))?;
        let cur = self.directory.load();
        if let Some(existing) = cur.get(space_id) {
            return Ok(Arc::clone(existing));
        }
        let mut space = SpaceState::new(space_id, self.config.redact_mode);
        space.bitemporal_cfg = self.config.bitemporal;
        let summary = space.summary();
        let shard = Arc::new(SpaceShardHandle::new(SpaceShard::new_materialized(
            space_id.to_owned(),
            space,
            summary,
        )));
        let mut next = (**cur).clone();
        next.insert(space_id.into(), Arc::clone(&shard));
        self.directory.store(Arc::new(next));
        Ok(shard)
    }

    pub(crate) fn read_persisted_space(
        &self,
        space_id: &str,
    ) -> EpistemicResult<Option<PersistedSpaceView>> {
        let cat_entry = {
            let meta = self.meta.read().map_err(|_| lock_err("meta"))?;
            meta.space_catalog.get(space_id).cloned()
        };
        if let Some(entry) = cat_entry {
            let path = self.data_dir.join(SPACES_DIR_NAME).join(&entry.file_name);
            let view = if space_mmap_enabled() {
                match SealedMmapRo::open(&path, MmapAdvice::Normal) {
                    Ok(map) => PersistedSpaceView::Mmap(map),
                    Err(_) => PersistedSpaceView::Owned(std::fs::read(&path)?),
                }
            } else {
                PersistedSpaceView::Owned(std::fs::read(&path)?)
            };
            let bytes: &[u8] = &view;
            self.space_files_bytes_read
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            if bytes.len() < entry.file_len as usize {
                return Err(EngineError::TruncatedInput {
                    expected: entry.file_len as usize,
                    actual: bytes.len(),
                }
                .into());
            }
            if bytes.len() != entry.file_len as usize {
                return Err(EngineError::Codec("space segment file length mismatch".into()).into());
            }
            if blake3::hash(bytes).as_bytes() != &entry.file_blake3 {
                return Err(EngineError::CorruptChecksum { page_id: 0 }.into());
            }
            return Ok(Some(view));
        }
        let meta = self.meta.read().map_err(|_| lock_err("meta"))?;
        if let Some(ref reader) = meta.segment {
            return Ok(reader.read_space(space_id)?.map(PersistedSpaceView::Owned));
        }
        Ok(None)
    }

    pub(crate) fn ensure_shard_materialized(
        &self,
        shard: &mut SpaceShard,
    ) -> EpistemicResult<bool> {
        if shard.state.is_some() {
            return Ok(true);
        }
        if shard.in_segment
            && let Some(raw) = self.read_persisted_space(&shard.space_id)?
        {
            let mut space = SpaceState::decode_section_bytes(&raw, self.config.redact_mode)?;
            space.bitemporal_cfg = self.config.bitemporal;
            if space.prefix_state.is_some() || !space.synopses.is_empty() {
                self.ensure_aux_loaded()?;
                let mut aux = self.aux.write().map_err(|_| lock_err("aux"))?;
                if let Some((ep, ref h)) = space.prefix_state
                    && !aux.space_prefixes.contains_key(&space.space_id)
                {
                    aux.space_prefixes
                        .insert(space.space_id.clone(), (ep, h.clone()));
                }
                if !space.synopses.is_empty() && !aux.synopses.contains_key(&space.space_id) {
                    aux.synopses
                        .insert(space.space_id.clone(), space.synopses.clone());
                }
            }
            shard.summary = space.summary();
            shard.set_state(space);
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn ensure_shard_events_loaded(&self, shard: &mut SpaceShard) -> EpistemicResult<()> {
        let needs_load = shard.state_ref().is_some_and(|s| !s.events_loaded);
        if !needs_load {
            return Ok(());
        }
        if let Some(raw) = self.read_persisted_space(&shard.space_id)? {
            if let Some(space) = shard.state_mut() {
                let persisted_count = if space.epistemic.ledger().base_seq() > 0 {
                    let mut tail = std::mem::take(space.epistemic.ledger_mut());
                    if let Err(err) = decode_space_events_into(&raw, &mut space.epistemic) {
                        *space.epistemic.ledger_mut() = tail;
                        return Err(err);
                    }
                    let persisted = std::mem::take(space.epistemic.ledger_mut()).into_records();
                    let p_len = persisted.len();
                    if let Err(err) = tail.prepend_persisted_prefix(persisted) {
                        *space.epistemic.ledger_mut() = tail;
                        return Err(err.into());
                    }
                    *space.epistemic.ledger_mut() = tail;
                    p_len
                } else {
                    decode_space_events_into(&raw, &mut space.epistemic)?;
                    space.epistemic.ledger().len()
                };
                space.events_loaded = true;
                space.persisted_event_count = persisted_count as u64;
                if (space.recall_built || space.lazy_v6_recall.is_some())
                    && space.persisted_events_indexed
                {
                    space.indexed_ledger_len = space.indexed_ledger_len.max(persisted_count);
                } else {
                    space.recall_built = false;
                    space.persisted_events_indexed = false;
                    space.indexed_ledger_len = 0;
                }
            }
            return Ok(());
        }
        if let Some(space) = shard.state_mut() {
            if space.persisted_event_count > 0 || space.epistemic.ledger().base_seq() > 0 {
                return Err(EngineError::Codec(format!(
                    "missing persisted space '{}' for unloaded events",
                    shard.space_id
                ))
                .into());
            }
            space.events_loaded = true;
        }
        Ok(())
    }

    pub(crate) fn ensure_shard_ledger_ready_for_write(
        &self,
        shard: &mut SpaceShard,
        need_history: bool,
    ) -> EpistemicResult<()> {
        let must_load = shard.state.as_ref().is_some_and(|s| {
            !s.events_loaded
                && (need_history
                    || (s.epistemic.ledger().base_seq() == 0 && s.persisted_event_count > 0))
        });
        if must_load {
            self.ensure_shard_events_loaded(shard)?;
        }
        Ok(())
    }

    pub(crate) fn ensure_all_spaces_materialized(&self) -> EpistemicResult<()> {
        let shards = self.snapshot_shards_sorted()?;
        for (_, arc) in shards {
            let already = {
                let g = arc.read().map_err(|_| lock_err("shard"))?;
                g.state.is_some()
            };
            if !already {
                let mut g = arc.write_exclusive()?;
                let _ = self.ensure_shard_materialized(&mut g)?;
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_all_spaces_events_loaded(&self) -> EpistemicResult<()> {
        let shards = self.snapshot_shards_sorted()?;
        for (_, arc) in shards {
            let needs = {
                let g = arc.read().map_err(|_| lock_err("shard"))?;
                g.state_ref().is_none_or(|s| !s.events_loaded)
            };
            if needs {
                let mut g = arc.write_exclusive()?;
                let _ = self.ensure_shard_materialized(&mut g)?;
                self.ensure_shard_events_loaded(&mut g)?;
            }
        }
        Ok(())
    }

    pub(crate) fn load_lazy_meta_index(&self) -> EpistemicResult<()> {
        let (seq, merkle, already) = {
            let meta = self.meta.read().map_err(|_| lock_err("meta"))?;
            (
                meta.last_checkpoint_seq,
                meta.meta_merkle_root,
                meta.meta_atom_spaces_loaded,
            )
        };
        if already {
            return Ok(());
        }
        if let Some(idx) = NativeDbMeta::load_lazy_index(&self.meta_path, seq, merkle) {
            match idx {
                LazyMetaIndex::Blooms(map) => {
                    let shards = self.snapshot_shards_sorted()?;
                    for (sid, arc) in shards {
                        if let Some(filter) = map.get(&sid)
                            && let Ok(mut g) = arc.write_lock()
                            && g.bloom.is_none()
                        {
                            g.bloom = Some(filter.clone());
                        }
                    }
                    let mut meta = self.meta.write().map_err(|_| lock_err("meta"))?;
                    meta.meta_atom_spaces_loaded = true;
                }
                LazyMetaIndex::AtomSpaces(map) => {
                    let mut meta = self.meta.write().map_err(|_| lock_err("meta"))?;
                    for (aid, sid) in map {
                        meta.atom_spaces.entry(aid).or_insert(sid);
                    }
                    meta.meta_atom_spaces_loaded = true;
                }
            }
        } else {
            let mut meta = self.meta.write().map_err(|_| lock_err("meta"))?;
            meta.meta_atom_spaces_loaded = true;
        }
        Ok(())
    }

    pub(crate) fn index_atom_space(
        &self,
        atom_ids: &[String],
        space_id: &str,
    ) -> EpistemicResult<()> {
        if atom_ids.is_empty() {
            return Ok(());
        }
        let mut meta = self.meta.write().map_err(|_| lock_err("meta"))?;
        for aid in atom_ids {
            meta.atom_spaces.insert(aid.clone(), space_id.to_owned());
        }
        Ok(())
    }

    pub(crate) fn index_frame_space(&self, frame_id: &str, space_id: &str) -> EpistemicResult<()> {
        let mut meta = self.meta.write().map_err(|_| lock_err("meta"))?;
        meta.frame_spaces
            .insert(frame_id.to_owned(), space_id.to_owned());
        Ok(())
    }

    pub(crate) fn resolve_space_for_atom(&self, atom_id: &str) -> EpistemicResult<Option<String>> {
        let aid = atom_id.trim();
        if aid.is_empty() {
            return Ok(None);
        }
        {
            let meta = self.meta.read().map_err(|_| lock_err("meta"))?;
            if let Some(sp) = meta.atom_spaces.get(aid) {
                return Ok(Some(sp.clone()));
            }
        }
        let shards = self.snapshot_shards_sorted()?;
        let mut unmaterialized = Vec::new();
        for (sid, arc) in shards {
            let shard = arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(ref space) = shard.state {
                if space.epistemic.get_atom(aid).is_some() {
                    drop(shard);
                    self.index_atom_space(&[aid.to_owned()], &sid)?;
                    return Ok(Some(sid));
                }
            } else {
                unmaterialized.push((sid, Arc::clone(&arc)));
            }
        }
        if unmaterialized.is_empty() {
            return Ok(None);
        }
        self.load_lazy_meta_index()?;
        {
            let meta = self.meta.read().map_err(|_| lock_err("meta"))?;
            if let Some(sp) = meta.atom_spaces.get(aid) {
                return Ok(Some(sp.clone()));
            }
        }
        for (sid, arc) in unmaterialized {
            let bloom_allows = {
                let shard = arc.read().map_err(|_| lock_err("shard"))?;
                shard
                    .bloom
                    .as_deref()
                    .is_none_or(|f| bloom_may_contain(f, aid))
            };
            if !bloom_allows {
                continue;
            }
            if let Some(raw) = self.read_persisted_space(&sid)?
                && space_section_contains_atom_id(&raw, aid)?
            {
                let mut shard = arc.write_exclusive()?;
                if shard.state.is_none() {
                    let mut space =
                        SpaceState::decode_section_bytes(&raw, self.config.redact_mode)?;
                    space.bitemporal_cfg = self.config.bitemporal;
                    shard.summary = space.summary();
                    shard.set_state(space);
                }
                let found = shard
                    .state_ref()
                    .is_some_and(|s| s.epistemic.get_atom(aid).is_some());
                drop(shard);
                if found {
                    self.index_atom_space(&[aid.to_owned()], &sid)?;
                    return Ok(Some(sid));
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn resolve_space_for_frame(
        &self,
        frame_id: &str,
    ) -> EpistemicResult<Option<String>> {
        let fid = frame_id.trim();
        if fid.is_empty() {
            return Ok(None);
        }
        {
            let meta = self.meta.read().map_err(|_| lock_err("meta"))?;
            if let Some(sp) = meta.frame_spaces.get(fid) {
                return Ok(Some(sp.clone()));
            }
        }
        let shards = self.snapshot_shards_sorted()?;
        let mut pending = Vec::new();
        for (sid, arc) in shards {
            let shard = arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(ref space) = shard.state {
                if space.epistemic.frames().peek(fid).is_some() {
                    drop(shard);
                    self.index_frame_space(fid, &sid)?;
                    return Ok(Some(sid));
                }
            } else {
                pending.push((sid, Arc::clone(&arc)));
            }
        }
        for (sid, arc) in pending {
            let mut shard = arc.write_exclusive()?;
            let _ = self.ensure_shard_materialized(&mut shard)?;
            let found = shard
                .state_ref()
                .is_some_and(|s| s.epistemic.frames().peek(fid).is_some());
            drop(shard);
            if found {
                self.index_frame_space(fid, &sid)?;
                return Ok(Some(sid));
            }
        }
        Ok(None)
    }

    pub(crate) fn resolve_space_for_transition(
        &self,
        req: &TransitionRequest,
    ) -> EpistemicResult<String> {
        let sp = req.space_id.trim();
        if !sp.is_empty() {
            return Ok(sp.to_owned());
        }
        self.resolve_space_for_atom(&req.atom_id)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "atom",
                id: req.atom_id.clone(),
            })
    }

    pub(crate) fn get_or_open_space_wal(
        &self,
        space_hash: u64,
    ) -> EpistemicResult<Arc<SpaceWalShard>> {
        {
            let map = self.wal_shards.read().map_err(|_| lock_err("wal_shards"))?;
            if let Some(existing) = map.get(&space_hash) {
                return Ok(Arc::clone(existing));
            }
        }
        let mut map = self
            .wal_shards
            .write()
            .map_err(|_| lock_err("wal_shards"))?;
        if let Some(existing) = map.get(&space_hash) {
            return Ok(Arc::clone(existing));
        }
        let (shard, _, _) = SpaceWalShard::open_for_space(
            &self.data_dir,
            space_hash,
            self.config.wal_ring_file_bytes,
            self.config.wal_checkpoint_threshold_bytes.max(1),
            self.durability_mode(),
        )?;
        let arc = Arc::new(shard);
        map.insert(space_hash, Arc::clone(&arc));
        Ok(arc)
    }

    pub(crate) fn snapshot_wal_shards(&self) -> Vec<Arc<SpaceWalShard>> {
        match self.wal_shards.read() {
            Ok(g) => g.values().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().values().cloned().collect(),
        }
    }

    pub(crate) fn wal_persisted_bytes_total(&self) -> u64 {
        let mut total = match self.wal_shards.read() {
            Ok(g) => g.values().map(|s| s.current_bytes()).sum::<u64>(),
            Err(poisoned) => poisoned
                .into_inner()
                .values()
                .map(|s| s.current_bytes())
                .sum::<u64>(),
        };
        if let Ok(lw) = self.legacy_wal.lock()
            && let Some(ref w) = *lw
        {
            total = total.saturating_add(w.current_bytes());
        }
        if let Ok(glog) = self.global_seq.read() {
            total = total.saturating_add(glog.current_bytes());
        }
        total = total.saturating_add(self.readonly_wal_bytes.load(Ordering::Acquire));
        total
    }

    pub(crate) fn wal_pending_bytes_total(&self) -> u64 {
        let mut total = match self.wal_shards.read() {
            Ok(g) => g.values().map(|s| s.pending_bytes()).sum::<u64>(),
            Err(poisoned) => poisoned
                .into_inner()
                .values()
                .map(|s| s.pending_bytes())
                .sum::<u64>(),
        };
        if let Ok(glog) = self.global_seq.read() {
            total = total.saturating_add(glog.pending_bytes());
        }
        total
    }

    pub(crate) fn wal_current_bytes_total(&self) -> u64 {
        self.wal_persisted_bytes_total()
            .saturating_add(self.wal_pending_bytes_total())
    }

    pub(crate) fn flush_wal_shards_for_hashes(
        &self,
        hashes: &[u64],
        sync: bool,
    ) -> EpistemicResult<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let targets: Vec<Arc<SpaceWalShard>> = {
            let map = self.wal_shards.read().map_err(|_| lock_err("wal_shards"))?;
            let mut out = Vec::with_capacity(hashes.len());
            for sh in hashes {
                if let Some(shard) = map.get(sh) {
                    out.push(Arc::clone(shard));
                }
            }
            out
        };
        for shard in targets {
            if shard.pending_bytes() > 0 {
                let _ = shard.flush_pending(sync)?;
            }
        }
        Ok(())
    }

    pub(crate) fn flush_pending_wal(&self, sync: bool) -> EpistemicResult<(bool, bool)> {
        let shards = self.snapshot_wal_shards();
        let mut flushed_any = false;
        let mut needs_ckpt = false;
        for shard in shards {
            if sync || shard.pending_bytes() > 0 {
                let (shard_flushed, ckpt) = shard.flush_pending(sync)?;
                if shard_flushed {
                    flushed_any = true;
                }
                if ckpt {
                    needs_ckpt = true;
                }
            }
        }
        let glog = self
            .global_seq
            .read()
            .map_err(|_| lock_err("global_seq"))?
            .clone();
        if glog.flush_with_preflush(sync, |hashes| {
            self.flush_wal_shards_for_hashes(hashes, sync)
        })? {
            flushed_any = true;
        }
        if sync
            && let Ok(mut lw) = self.legacy_wal.lock()
            && let Some(ref mut w) = *lw
            && w.current_bytes() > 0
        {
            w.sync()?;
        }
        Ok((
            flushed_any,
            needs_ckpt
                || self.wal_current_bytes_total()
                    >= self.config.wal_checkpoint_threshold_bytes.max(1),
        ))
    }

    pub(crate) fn prepare_wal_append_for_space(
        &self,
        space_id: Option<&str>,
        frame_kind: u16,
        flags: u16,
        payload: &[u8],
    ) -> EpistemicResult<PendingWalFlush> {
        if self.durability_mode() == EngineDurabilityMode::StrictDurable {
            let sh = space_id.map_or(0, space_id_hash);
            let shard = self.get_or_open_space_wal(sh)?;
            let payload_hash = *blake3::hash(payload).as_bytes();
            let Some(ticket) = shard.try_enqueue_strict(frame_kind, flags, payload.to_vec())?
            else {
                return Ok(PendingWalFlush::Done {
                    needs_ckpt: true,
                    overflowed: true,
                });
            };
            return Ok(PendingWalFlush::Strict {
                shard,
                ticket,
                space_hash: sh,
                frame_kind,
                payload_hash,
            });
        }
        let (appended, needs_ckpt) =
            self.wal_append_for_space(space_id, frame_kind, flags, payload)?;
        Ok(PendingWalFlush::Done {
            needs_ckpt,
            overflowed: !appended,
        })
    }

    pub(crate) fn finish_wal_append(
        &self,
        pending: PendingWalFlush,
    ) -> EpistemicResult<(bool, bool)> {
        match pending {
            PendingWalFlush::Done {
                needs_ckpt,
                overflowed,
            } => Ok((needs_ckpt, overflowed)),
            PendingWalFlush::Strict {
                shard,
                ticket,
                space_hash,
                frame_kind,
                payload_hash,
            } => {
                let (space_wal_seq, shard_ckpt) = shard.wait_strict(ticket)?;
                let glog = self
                    .global_seq
                    .read()
                    .map_err(|_| lock_err("global_seq"))?
                    .clone();
                let gseq = glog.next_ticket();
                let ts_ms = u64::try_from(current_unix_ms().max(0)).unwrap_or(0);
                glog.append_stub_with_preflush(
                    GlobalSeqStub::new(
                        frame_kind,
                        gseq,
                        space_hash,
                        space_wal_seq,
                        ts_ms,
                        payload_hash,
                    ),
                    |hashes| self.flush_wal_shards_for_hashes(hashes, true),
                )?;
                Ok((
                    shard_ckpt
                        || self.wal_current_bytes_total()
                            >= self.config.wal_checkpoint_threshold_bytes.max(1),
                    false,
                ))
            }
        }
    }

    pub(crate) fn wal_append_for_space(
        &self,
        space_id: Option<&str>,
        frame_kind: u16,
        flags: u16,
        payload: &[u8],
    ) -> EpistemicResult<(bool, bool)> {
        let sh = space_id.map_or(0, space_id_hash);
        let shard = self.get_or_open_space_wal(sh)?;
        let (seq_opt, shard_ckpt) = shard.try_append_frame(frame_kind, flags, payload)?;
        let Some(space_wal_seq) = seq_opt else {
            return Ok((false, true));
        };
        let glog = self
            .global_seq
            .read()
            .map_err(|_| lock_err("global_seq"))?
            .clone();
        let gseq = glog.next_ticket();
        let ts_ms = u64::try_from(current_unix_ms().max(0)).unwrap_or(0);
        let p_hash = *blake3::hash(payload).as_bytes();
        glog.append_stub_with_preflush(
            GlobalSeqStub::new(frame_kind, gseq, sh, space_wal_seq, ts_ms, p_hash),
            |hashes| self.flush_wal_shards_for_hashes(hashes, false),
        )?;
        let needs_ckpt = shard_ckpt
            || self.wal_current_bytes_total() >= self.config.wal_checkpoint_threshold_bytes.max(1);
        Ok((true, needs_ckpt))
    }

    pub(crate) fn wal_append_or_overflow(
        &self,
        frame_kind: u16,
        flags: u16,
        payload: &[u8],
    ) -> EpistemicResult<(bool, bool)> {
        self.wal_append_for_space(None, frame_kind, flags, payload)
    }
}

impl NativeDb {
    pub(crate) fn read_space_with<R>(
        &self,
        space_id: &str,
        need_recall: bool,
        f: impl Fn(&SpaceState) -> EpistemicResult<R>,
    ) -> EpistemicResult<Option<R>> {
        let _xg = self.inner.enter_xproc_read()?;
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(None);
        }
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(None);
        };
        if let Some(ref space) = *shard_arc.load_read_snap()
            && (!need_recall || !space.needs_recall_sync())
        {
            return Ok(Some(f(space)?));
        }
        {
            let shard = shard_arc.read_or_note_contention()?;
            if let Some(space) = shard.state_ref()
                && (!need_recall || !space.needs_recall_sync())
            {
                return Ok(Some(f(space)?));
            }
        }
        shard_arc.record_slow_path_hit();
        let mut shard = shard_arc.write_lock()?;
        if let Some(space) = shard.state_ref()
            && (!need_recall || !space.needs_recall_sync())
        {
            return Ok(Some(f(space)?));
        }
        shard_arc.detach_for_mutation(&mut shard);
        if !self.inner.ensure_shard_materialized(&mut shard)? {
            return Ok(None);
        }
        if need_recall && let Some(space) = shard.state_mut() {
            space.ensure_recall_ready()?;
        }
        let res = shard.state_ref().map(f).transpose()?;
        shard_arc.publish_if_ready(&shard);
        Ok(res)
    }

    pub(crate) fn read_space_relation_state<R>(
        &self,
        space_id: &str,
        f: impl Fn(&SpaceState) -> EpistemicResult<R>,
    ) -> EpistemicResult<Option<R>> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(None);
        }
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap
                    && !space.needs_relation_state_sync()
                {
                    return Ok(Some(f(space)?));
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(None);
        };
        if let Some(ref space) = *shard_arc.load_read_snap()
            && !space.needs_relation_state_sync()
        {
            return Ok(Some(f(space)?));
        }
        let mut shard = shard_arc.write_lock()?;
        if let Some(space) = shard.state_ref()
            && !space.needs_relation_state_sync()
        {
            return Ok(Some(f(space)?));
        }
        shard_arc.detach_for_mutation(&mut shard);
        if !self.inner.ensure_shard_materialized(&mut shard)? {
            return Ok(None);
        }
        if let Some(space) = shard.state_mut() {
            space.ensure_relation_state_ready()?;
        }
        let res = shard.state_ref().map(f).transpose()?;
        shard_arc.publish_if_ready(&shard);
        Ok(res)
    }

    pub(crate) fn read_space_with_hot<R>(
        &self,
        space_id: &str,
        need_recall: bool,
        f: impl Fn(&SpaceState) -> EpistemicResult<R>,
    ) -> EpistemicResult<Option<R>> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(None);
        }
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            let Some(shard_arc) = dir.get(sp) else {
                return Ok(None);
            };
            let snap = shard_arc.load_read_snap();
            if let Some(ref space) = *snap
                && (!need_recall || !space.needs_recall_sync())
            {
                return Ok(Some(f(space)?));
            }
            drop(snap);
            let shard = shard_arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(space) = shard.state_ref()
                && (!need_recall || !space.needs_recall_sync())
            {
                return Ok(Some(f(space)?));
            }
        }
        self.read_space_with(sp, need_recall, f)
    }

    pub(crate) fn read_space_postings<R>(
        &self,
        space_id: &str,
        f: impl Fn(&SpaceState) -> EpistemicResult<R>,
    ) -> EpistemicResult<Option<R>> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(None);
        }
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap {
                    return Ok(Some(f(space)?));
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(None);
        };
        if let Some(ref space) = *shard_arc.load_read_snap() {
            return Ok(Some(f(space)?));
        }
        {
            let shard = shard_arc.read_or_note_contention()?;
            if let Some(space) = shard.state_ref()
                && !space.needs_postings_sync()
            {
                return Ok(Some(f(space)?));
            }
        }
        shard_arc.record_slow_path_hit();
        let space_arc = {
            let mut shard = shard_arc.write_lock()?;
            if !shard
                .state_ref()
                .is_some_and(|space| !space.needs_postings_sync())
            {
                shard_arc.detach_for_mutation(&mut shard);
                if !self.inner.ensure_shard_materialized(&mut shard)? {
                    return Ok(None);
                }
                if let Some(space) = shard.state_mut() {
                    space.ensure_postings_ready()?;
                }
            }
            shard_arc.publish_if_ready(&shard);
            shard.state.clone()
        };
        space_arc.as_deref().map(f).transpose()
    }
}
