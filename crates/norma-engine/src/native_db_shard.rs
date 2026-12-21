use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};

use arc_swap::ArcSwapOption;
use norma_core::LifecycleState;

use crate::epistemic::{AssertRequest, AssertResponse, EpistemicError, EpistemicResult};
use crate::ledger::EventRecord;
use crate::ledger::codec::BinaryWriter;
use crate::native_db::lock_err;
use crate::native_db::space::{SpaceState, SpaceSummary};
use crate::native_db::wal_codec::{
    WAL_KIND_ASSERT_BIN, WalOp, encode_wal_op, write_committed_assert_bin,
};

pub(crate) const QUIET_WRITE_RECLAIM_THRESHOLD: u16 = 32;
const CONTENDED_PROMOTE_THRESHOLD: u16 = 1;
const MAX_STANDBY_SLOTS: usize = 3;

type WalPayload = (u16, Vec<u8>);

pub(crate) struct StandbyReplica {
    pub(crate) state: Arc<SpaceState>,
    pub(crate) pending: Vec<AssertRequest>,
}

pub(crate) struct SpaceShard {
    pub(crate) space_id: String,
    pub(crate) state: Option<Arc<SpaceState>>,
    pub(crate) standby_pool: Vec<StandbyReplica>,
    pub(crate) contended_writes: u16,
    pub(crate) quiet_writes: u16,
    pub(crate) summary: SpaceSummary,
    pub(crate) bloom: Option<Vec<u8>>,
    pub(crate) in_segment: bool,
    pub(crate) fast_compressed: bool,
}

impl SpaceShard {
    pub(crate) fn lazy_from_summary(space_id: String, summary: SpaceSummary) -> Self {
        Self {
            space_id,
            state: None,
            standby_pool: Vec::new(),
            contended_writes: 0,
            quiet_writes: 0,
            summary,
            bloom: None,
            in_segment: true,
            fast_compressed: false,
        }
    }

    pub(crate) fn new_materialized(
        space_id: String,
        space: SpaceState,
        summary: SpaceSummary,
    ) -> Self {
        Self {
            space_id,
            state: Some(Arc::new(space)),
            standby_pool: Vec::new(),
            contended_writes: 0,
            quiet_writes: 0,
            summary,
            bloom: None,
            in_segment: false,
            fast_compressed: false,
        }
    }

    pub(crate) fn empty_summary(space_id: &str) -> SpaceSummary {
        SpaceSummary {
            space_id: space_id.to_owned(),
            head_seq: 0,
            atom_count: 0,
            active_atom_count: 0,
            event_count: 0,
            frame_count: 0,
            created_at_ms: 0,
        }
    }

    #[inline]
    pub(crate) fn state_ref(&self) -> Option<&SpaceState> {
        self.state.as_deref()
    }

    #[inline]
    pub(crate) fn state_mut(&mut self) -> Option<&mut SpaceState> {
        self.state.as_mut().map(Arc::make_mut)
    }

    #[inline]
    pub(crate) fn set_state(&mut self, space: SpaceState) {
        self.state = Some(Arc::new(space));
    }

    #[inline]
    pub(crate) fn clear_mirror(&mut self) {
        self.standby_pool.clear();
        self.contended_writes = 0;
        self.quiet_writes = 0;
    }
}

#[inline]
pub(crate) fn space_is_read_snap_ready(space: &SpaceState) -> bool {
    !space.soa.meta.dirty && !space.needs_postings_sync()
}

#[inline]
pub(crate) fn wait_arc_unique(arc: &Arc<SpaceState>) {
    if Arc::strong_count(arc) <= 1 {
        return;
    }
    for _ in 0..512 {
        std::hint::spin_loop();
        if Arc::strong_count(arc) <= 1 {
            return;
        }
    }
    for _ in 0..64 {
        std::thread::yield_now();
        if Arc::strong_count(arc) <= 1 {
            return;
        }
    }
}

pub(crate) struct SpaceShardHandle {
    pub(crate) lock: RwLock<SpaceShard>,
    pub(crate) read_snap: ArcSwapOption<SpaceState>,
    contended_read_seen: AtomicBool,
}

impl SpaceShardHandle {
    pub(crate) fn new(shard: SpaceShard) -> Self {
        let initial_snap = shard
            .state
            .as_ref()
            .filter(|s| space_is_read_snap_ready(s))
            .cloned();
        Self {
            lock: RwLock::new(shard),
            read_snap: ArcSwapOption::new(initial_snap),
            contended_read_seen: AtomicBool::new(false),
        }
    }

    #[inline]
    pub(crate) fn load_read_snap(&self) -> arc_swap::Guard<Option<Arc<SpaceState>>> {
        self.read_snap.load()
    }

    #[inline]
    pub(crate) fn record_slow_path_hit(&self) {}

    #[inline]
    pub(crate) fn read_or_note_contention(
        &self,
    ) -> EpistemicResult<RwLockReadGuard<'_, SpaceShard>> {
        match self.lock.try_read() {
            Ok(g) => Ok(g),
            Err(TryLockError::WouldBlock) => {
                self.contended_read_seen.store(true, Ordering::Release);
                self.lock.read().map_err(|_| lock_err("shard"))
            }
            Err(TryLockError::Poisoned(_)) => Err(lock_err("shard")),
        }
    }

    #[inline]
    pub(crate) fn read(
        &self,
    ) -> Result<
        RwLockReadGuard<'_, SpaceShard>,
        std::sync::PoisonError<RwLockReadGuard<'_, SpaceShard>>,
    > {
        self.lock.read()
    }

    #[inline]
    pub(crate) fn write_lock(&self) -> EpistemicResult<RwLockWriteGuard<'_, SpaceShard>> {
        self.lock.write().map_err(|_| lock_err("shard"))
    }

    #[inline]
    pub(crate) fn publish_if_ready(&self, shard: &SpaceShard) {
        if let Some(ref arc) = shard.state
            && space_is_read_snap_ready(arc)
        {
            self.read_snap.store(Some(Arc::clone(arc)));
        }
    }

    #[inline]
    pub(crate) fn detach_for_mutation(&self, guard: &mut SpaceShard) {
        guard.clear_mirror();
        let prev = self.read_snap.swap(None);
        drop(prev);
        if let Some(ref arc) = guard.state {
            wait_arc_unique(arc);
        }
    }

    pub(crate) fn write_exclusive(&self) -> EpistemicResult<SpaceShardWriteGuard<'_>> {
        let mut guard = self.lock.write().map_err(|_| lock_err("shard"))?;
        self.detach_for_mutation(&mut guard);
        Ok(SpaceShardWriteGuard {
            handle: self,
            guard,
        })
    }
}

pub(crate) struct SpaceShardWriteGuard<'a> {
    handle: &'a SpaceShardHandle,
    guard: RwLockWriteGuard<'a, SpaceShard>,
}

impl Deref for SpaceShardWriteGuard<'_> {
    type Target = SpaceShard;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for SpaceShardWriteGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for SpaceShardWriteGuard<'_> {
    fn drop(&mut self) {
        self.handle.publish_if_ready(&self.guard);
    }
}

pub(crate) fn sanitize_wal_req_from_resp(
    wal_req: &mut AssertRequest,
    resp: &AssertResponse,
    last_ev: Option<&EventRecord>,
) {
    if resp.redact_hits.is_empty() {
        return;
    }
    wal_req.scope = resp.atom.scope.clone();
    wal_req.kind = resp.atom.kind.clone();
    wal_req.anchors = resp.atom.anchors.clone();
    wal_req.deref_blobs = resp.atom.deref_blobs.clone();
    if let Some(ev) = last_ev {
        wal_req.actor_harness = ev.actor_harness.clone();
        wal_req.actor_agent = ev.actor_agent.clone();
        wal_req.session_id = ev.session_id.clone();
        wal_req.evidence_ref = ev.evidence_ref.clone();
    }
}

pub(crate) fn apply_assert_to_space(
    space: &mut SpaceState,
    req: AssertRequest,
    pure_create_hint: bool,
    fast_wal: bool,
    fallback_wal_req: &mut Option<AssertRequest>,
    ensure_read_ready: bool,
) -> EpistemicResult<(AssertResponse, Option<WalPayload>, bool)> {
    let prev_len = space.epistemic.ledger().len();
    let resp = space.epistemic.assert_atom(req)?;
    let committed = space.epistemic.ledger().len() > prev_len;
    let wal_payload = if committed {
        let touched = space.record_ingested_events(prev_len);
        space.sync_soa_atoms(&touched)?;
        if space.recall_built
            && space.lazy_v6_recall.is_none()
            && !space.index_dirty
            && space.indexed_ledger_len == prev_len
        {
            space.index_touched_delta(&touched)?;
            space.indexed_ledger_len = space.epistemic.ledger().len();
        }
        if pure_create_hint
            && !resp.merged_existing
            && resp.superseded_ids.is_empty()
            && resp.atom.conflict_group.is_none()
        {
            if resp.atom.status == LifecycleState::Active {
                space.active_atom_count = space.active_atom_count.saturating_add(1);
            }
        } else {
            space.refresh_active_count();
        }
        if ensure_read_ready {
            if space.needs_postings_sync() {
                space.ensure_postings_ready()?;
            }
            if space.soa.meta.dirty {
                space.soa.ensure_meta_fresh(&space.epistemic);
            }
        }
        let last_ev = space.epistemic.ledger().records().last();
        if fast_wal && let Some(ev) = last_ev {
            let mut w = BinaryWriter::with_capacity(192);
            write_committed_assert_bin(&mut w, &resp.atom, ev, !resp.merged_existing)?;
            Some((WAL_KIND_ASSERT_BIN, w.into_bytes()))
        } else if let Some(wreq) = fallback_wal_req.as_mut() {
            sanitize_wal_req_from_resp(wreq, &resp, last_ev);
            wreq.now_ms = Some(resp.atom.updated_at_ms);
            if wreq.update_atom_id.is_none() && !resp.merged_existing {
                wreq.custom_atom_id = Some(resp.atom.atom_id.clone());
            }
            Some(encode_wal_op(&WalOp::AssertAtom(Box::new(wreq.clone())))?)
        } else {
            None
        }
    } else {
        None
    };
    Ok((resp, wal_payload, committed))
}

fn replay_assert_on_mirror(space: &mut SpaceState, req: AssertRequest) -> EpistemicResult<()> {
    let pure_create_hint = req.update_atom_id.is_none() && req.supersedes_id.is_none();
    let prev_len = space.epistemic.ledger().len();
    let resp = space.epistemic.assert_atom(req)?;
    if space.epistemic.ledger().len() > prev_len {
        let touched = space.record_ingested_events(prev_len);
        space.sync_soa_atoms(&touched)?;
        if space.recall_built
            && space.lazy_v6_recall.is_none()
            && !space.index_dirty
            && space.indexed_ledger_len == prev_len
        {
            space.index_touched_delta(&touched)?;
            space.indexed_ledger_len = space.epistemic.ledger().len();
        }
        if pure_create_hint
            && !resp.merged_existing
            && resp.superseded_ids.is_empty()
            && resp.atom.conflict_group.is_none()
        {
            if resp.atom.status == LifecycleState::Active {
                space.active_atom_count = space.active_atom_count.saturating_add(1);
            }
        } else {
            space.refresh_active_count();
        }
        if space.needs_postings_sync() {
            space.ensure_postings_ready()?;
        }
        if space.soa.meta.dirty {
            space.soa.ensure_meta_fresh(&space.epistemic);
        }
    }
    Ok(())
}

fn pin_mirror_req(mirror_req: &mut AssertRequest, resp: &AssertResponse) {
    mirror_req.now_ms = Some(resp.atom.updated_at_ms);
    if mirror_req.update_atom_id.is_none() && !resp.merged_existing {
        mirror_req.custom_atom_id = Some(resp.atom.atom_id.clone());
    }
}

impl SpaceShardHandle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_assert_locked(
        &self,
        shard: &mut SpaceShard,
        sp: &str,
        req: AssertRequest,
        pure_create_hint: bool,
        fast_wal: bool,
        fallback_wal_req: &mut Option<AssertRequest>,
    ) -> EpistemicResult<(AssertResponse, Option<WalPayload>)> {
        if !shard.standby_pool.is_empty() {
            self.contended_read_seen.store(false, Ordering::Relaxed);
            let mut slot = if let Some(idx) = shard
                .standby_pool
                .iter()
                .position(|s| Arc::strong_count(&s.state) == 1)
            {
                shard.standby_pool.remove(idx)
            } else if shard.standby_pool.len() < MAX_STANDBY_SLOTS {
                let live_arc = shard
                    .state
                    .as_ref()
                    .ok_or_else(|| EpistemicError::NotFound {
                        entity: "space",
                        id: sp.to_owned(),
                    })?;
                StandbyReplica {
                    state: Arc::new((**live_arc).clone()),
                    pending: Vec::new(),
                }
            } else {
                let s = shard.standby_pool.remove(0);
                wait_arc_unique(&s.state);
                s
            };

            let standby = Arc::make_mut(&mut slot.state);
            for prev_req in slot.pending.drain(..) {
                if let Err(err) = replay_assert_on_mirror(standby, prev_req) {
                    shard.clear_mirror();
                    return Err(err);
                }
            }
            let mut mirror_req = req.clone();
            let res = apply_assert_to_space(
                standby,
                req,
                pure_create_hint,
                fast_wal,
                fallback_wal_req,
                true,
            );
            let (resp, wal_payload, committed) = match res {
                Ok(v) => v,
                Err(err) => {
                    shard.standby_pool.push(slot);
                    return Err(err);
                }
            };
            if committed {
                pin_mirror_req(&mut mirror_req, &resp);
                shard.summary = standby.summary();
                let new_live = Arc::clone(&slot.state);
                let old_snap = self.read_snap.swap(Some(new_live));
                let had_readers = old_snap.as_ref().is_some_and(|a| Arc::strong_count(a) > 2);
                drop(old_snap);
                let old_state = shard.state.replace(slot.state);
                for existing in &mut shard.standby_pool {
                    existing.pending.push(mirror_req.clone());
                }
                if had_readers {
                    shard.quiet_writes = 0;
                    if let Some(old_arc) = old_state {
                        shard.standby_pool.push(StandbyReplica {
                            state: old_arc,
                            pending: vec![mirror_req],
                        });
                    }
                } else {
                    shard.quiet_writes = shard.quiet_writes.saturating_add(1);
                    if shard.quiet_writes >= QUIET_WRITE_RECLAIM_THRESHOLD {
                        shard.clear_mirror();
                    } else if let Some(old_arc) = old_state {
                        shard.standby_pool.push(StandbyReplica {
                            state: old_arc,
                            pending: vec![mirror_req],
                        });
                    }
                }
            } else {
                shard.standby_pool.push(slot);
            }
            return Ok((resp, wal_payload));
        }

        let cur_snap = self.read_snap.swap(None);
        let was_snap_ready = cur_snap.is_some();
        let had_readers = cur_snap.as_ref().is_some_and(|a| Arc::strong_count(a) > 2)
            || self.contended_read_seen.swap(false, Ordering::AcqRel);
        if had_readers && was_snap_ready {
            shard.contended_writes = shard.contended_writes.saturating_add(1);
            if shard.contended_writes >= CONTENDED_PROMOTE_THRESHOLD {
                self.read_snap.store(cur_snap);
                let live_arc = shard
                    .state
                    .as_ref()
                    .ok_or_else(|| EpistemicError::NotFound {
                        entity: "space",
                        id: sp.to_owned(),
                    })?;
                let mut standby_arc = Arc::new((**live_arc).clone());
                let mut mirror_req = req.clone();
                let standby = Arc::make_mut(&mut standby_arc);
                let (resp, wal_payload, committed) = apply_assert_to_space(
                    standby,
                    req,
                    pure_create_hint,
                    fast_wal,
                    fallback_wal_req,
                    true,
                )?;
                if committed {
                    pin_mirror_req(&mut mirror_req, &resp);
                    shard.summary = standby.summary();
                    let new_live = Arc::clone(&standby_arc);
                    let old_snap = self.read_snap.swap(Some(new_live));
                    drop(old_snap);
                    let old_state = shard.state.replace(standby_arc);
                    shard.quiet_writes = 0;
                    if let Some(old_arc) = old_state {
                        shard.standby_pool.push(StandbyReplica {
                            state: old_arc,
                            pending: vec![mirror_req],
                        });
                    }
                }
                return Ok((resp, wal_payload));
            }
        } else {
            shard.contended_writes = 0;
        }

        drop(cur_snap);
        if let Some(ref arc) = shard.state {
            wait_arc_unique(arc);
        }
        let space = shard.state_mut().ok_or_else(|| EpistemicError::NotFound {
            entity: "space",
            id: sp.to_owned(),
        })?;
        let (resp, wal_payload, _) = apply_assert_to_space(
            space,
            req,
            pure_create_hint,
            fast_wal,
            fallback_wal_req,
            was_snap_ready,
        )?;
        shard.summary = space.summary();
        self.publish_if_ready(shard);
        Ok((resp, wal_payload))
    }
}
