use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arc_swap::ArcSwap;

use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::fs_perm::ensure_dir_0700;
use crate::wal::WalFrame;

pub use super::wal_gseq::{
    EngineDurabilityMode, GLOBAL_SEQ_FILE_NAME, GLOBAL_SEQ_MAGIC, GLOBAL_SEQ_STUB_BYTES,
    GlobalSeqLog, GlobalSeqStub,
};
use super::wal_io::{RingWal, SPACE_WAL_DEFAULT_BYTES};

pub const WAL_SHARDS_DIR_NAME: &str = "wal_shards";

pub struct StrictWalTicket {
    slot: Arc<WalGenSlot>,
    my_batch: u64,
    my_idx: usize,
}

struct CompletedBatch {
    seqs: Vec<u64>,
    needs_ckpt: bool,
    waiters_left: usize,
    err: Option<String>,
}

struct SlotQueue {
    pending: Vec<(u16, u16, Vec<u8>)>,
    flushing: bool,
    in_flight: usize,
    retired: bool,
    next_batch_id: u64,
    last_done_batch: u64,
    completed: BTreeMap<u64, CompletedBatch>,
}

pub struct WalGenSlot {
    pub slot_idx: usize,
    queue: Mutex<SlotQueue>,
    cv: Condvar,
    io: Mutex<RingWal>,
    current_bytes: AtomicU64,
    next_seq: AtomicU64,
    strict_inflight: AtomicUsize,
}

impl WalGenSlot {
    fn from_ring(slot_idx: usize, ring: RingWal) -> Arc<Self> {
        let cur = ring.current_bytes();
        let nseq = ring.next_seq();
        Arc::new(Self {
            slot_idx,
            queue: Mutex::new(SlotQueue {
                pending: Vec::with_capacity(32),
                flushing: false,
                in_flight: 0,
                retired: false,
                next_batch_id: 1,
                last_done_batch: 0,
                completed: BTreeMap::new(),
            }),
            cv: Condvar::new(),
            io: Mutex::new(ring),
            current_bytes: AtomicU64::new(cur),
            next_seq: AtomicU64::new(nseq),
            strict_inflight: AtomicUsize::new(0),
        })
    }
}

struct StrictSlotGuard<'a>(&'a AtomicUsize);

impl Drop for StrictSlotGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct SpaceWalShard {
    pub space_hash: u64,
    slots: [Arc<WalGenSlot>; 2],
    active: ArcSwap<WalGenSlot>,
    durability: AtomicU8,
    threshold: u64,
}

impl SpaceWalShard {
    pub fn shard_paths(data_dir: &Path, space_hash: u64) -> EpistemicResult<(PathBuf, PathBuf)> {
        let dir = data_dir.join(WAL_SHARDS_DIR_NAME);
        ensure_dir_0700(&dir)?;
        let p0 = dir.join(format!("{space_hash:016x}.g0.wal"));
        let p1 = dir.join(format!("{space_hash:016x}.g1.wal"));
        Ok((p0, p1))
    }

    pub fn open_for_space(
        data_dir: &Path,
        space_hash: u64,
        ring_file_bytes: u64,
        checkpoint_threshold: u64,
        mode: EngineDurabilityMode,
    ) -> EpistemicResult<(Self, Vec<WalFrame>, u64)> {
        let (p0, p1) = Self::shard_paths(data_dir, space_hash)?;
        Self::open_paths(
            space_hash,
            &p0,
            &p1,
            ring_file_bytes,
            checkpoint_threshold,
            mode,
        )
    }

    pub fn open_paths(
        space_hash: u64,
        p0: &Path,
        p1: &Path,
        ring_file_bytes: u64,
        checkpoint_threshold: u64,
        mode: EngineDurabilityMode,
    ) -> EpistemicResult<(Self, Vec<WalFrame>, u64)> {
        let sync_flag = mode == EngineDurabilityMode::StrictDurable;
        let ring_cap = ring_file_bytes.max(SPACE_WAL_DEFAULT_BYTES.min(ring_file_bytes));
        let (mut r0, rec0) =
            RingWal::open_sparse_with_capacity(p0, ring_cap, checkpoint_threshold, sync_flag)?;
        let (mut r1, rec1) =
            RingWal::open_sparse_with_capacity(p1, ring_cap, checkpoint_threshold, sync_flag)?;

        let mut recovered = Vec::with_capacity(rec0.frames.len() + rec1.frames.len());
        recovered.extend(rec0.frames);
        recovered.extend(rec1.frames);
        recovered.sort_by_key(|f| f.seq);

        let max_next = r0.next_seq().max(r1.next_seq());
        r0.set_min_next_seq(max_next);
        r1.set_min_next_seq(max_next);

        let choose_one =
            r1.ring_gen() > r0.ring_gen() || (r1.current_bytes() > 0 && r0.current_bytes() == 0);
        let trunc = rec0
            .truncated_tail_bytes
            .saturating_add(rec1.truncated_tail_bytes);
        let s0 = WalGenSlot::from_ring(0, r0);
        let s1 = WalGenSlot::from_ring(1, r1);
        let active_arc = if choose_one {
            Arc::clone(&s1)
        } else {
            Arc::clone(&s0)
        };
        Ok((
            Self {
                space_hash,
                slots: [s0, s1],
                active: ArcSwap::from(active_arc),
                durability: AtomicU8::new(mode.to_u8()),
                threshold: checkpoint_threshold.max(1),
            },
            recovered,
            trunc,
        ))
    }

    pub fn set_durability(&self, mode: EngineDurabilityMode) {
        self.durability.store(mode.to_u8(), Ordering::Release);
        let sync = mode == EngineDurabilityMode::StrictDurable;
        for slot in &self.slots {
            if let Ok(mut io) = slot.io.lock() {
                io.set_sync_on_commit(sync);
            }
        }
    }

    pub fn current_bytes(&self) -> u64 {
        self.slots
            .iter()
            .map(|s| s.current_bytes.load(Ordering::Acquire))
            .sum()
    }

    pub fn wal_threshold(&self) -> u64 {
        self.threshold
    }

    pub fn next_seq_hint(&self) -> u64 {
        self.active.load().next_seq.load(Ordering::Acquire)
    }

    pub fn active_wal_gen(&self) -> u64 {
        self.active.load().io.lock().map_or(1, |io| io.ring_gen())
    }

    pub fn append_frame(
        &self,
        frame_kind: u16,
        flags: u16,
        payload: &[u8],
    ) -> EpistemicResult<(u64, bool)> {
        let mode = EngineDurabilityMode::from_u8(self.durability.load(Ordering::Acquire));
        loop {
            let slot = self.active.load_full();
            match mode {
                EngineDurabilityMode::HostDurable => {
                    {
                        let mut q = slot
                            .queue
                            .lock()
                            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                        if q.retired {
                            continue;
                        }
                        q.in_flight = q.in_flight.saturating_add(1);
                    }
                    let res = {
                        let mut io = slot
                            .io
                            .lock()
                            .map_err(|_| EngineError::Codec("wal io lock".into()))?;
                        let seqs =
                            io.append_batch_frames(&[(frame_kind, flags, payload)], false)?;
                        slot.current_bytes
                            .store(io.current_bytes(), Ordering::Release);
                        slot.next_seq.store(io.next_seq(), Ordering::Release);
                        (seqs.first().copied().unwrap_or(0), io.needs_checkpoint())
                    };
                    let mut q = slot
                        .queue
                        .lock()
                        .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                    q.in_flight = q.in_flight.saturating_sub(1);
                    if q.retired && q.in_flight == 0 {
                        slot.cv.notify_all();
                    }
                    return Ok(res);
                }
                EngineDurabilityMode::BulkIngest => {
                    let batch = {
                        let mut q = slot
                            .queue
                            .lock()
                            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                        if q.retired {
                            continue;
                        }
                        q.pending.push((frame_kind, flags, payload.to_vec()));
                        if q.pending.len() >= 64 {
                            q.in_flight = q.in_flight.saturating_add(1);
                            Some(std::mem::take(&mut q.pending))
                        } else {
                            None
                        }
                    };
                    if let Some(items) = batch {
                        let res = self.write_slot_batch(&slot, &items, false);
                        let mut q = slot
                            .queue
                            .lock()
                            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                        q.in_flight = q.in_flight.saturating_sub(1);
                        if q.retired && q.in_flight == 0 {
                            slot.cv.notify_all();
                        }
                        let (seqs, ckpt) = res?;
                        return Ok((seqs.last().copied().unwrap_or(0), ckpt));
                    }
                    return Ok((slot.next_seq.load(Ordering::Acquire), false));
                }
                EngineDurabilityMode::StrictDurable => {
                    drop(slot);
                    let ticket = self.enqueue_strict(frame_kind, flags, payload.to_vec())?;
                    return self.wait_strict(ticket);
                }
            }
        }
    }

    pub fn enqueue_strict(
        &self,
        frame_kind: u16,
        flags: u16,
        payload: Vec<u8>,
    ) -> EpistemicResult<StrictWalTicket> {
        loop {
            let slot = self.active.load_full();
            let mut q = slot
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            if q.retired {
                continue;
            }
            let my_batch = q.next_batch_id;
            let my_idx = q.pending.len();
            q.pending.push((frame_kind, flags, payload));
            let entry = q
                .completed
                .entry(my_batch)
                .or_insert_with(|| CompletedBatch {
                    seqs: Vec::new(),
                    needs_ckpt: false,
                    waiters_left: 0,
                    err: None,
                });
            entry.waiters_left = entry.waiters_left.saturating_add(1);
            slot.strict_inflight.fetch_add(1, Ordering::AcqRel);
            drop(q);
            return Ok(StrictWalTicket {
                slot,
                my_batch,
                my_idx,
            });
        }
    }

    pub fn wait_strict(&self, ticket: StrictWalTicket) -> EpistemicResult<(u64, bool)> {
        let slot = ticket.slot;
        let _inflight_guard = StrictSlotGuard(&slot.strict_inflight);
        let my_batch = ticket.my_batch;
        let my_idx = ticket.my_idx;
        let mut q = slot
            .queue
            .lock()
            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
        loop {
            if q.last_done_batch >= my_batch {
                let (seq, ckpt, err_opt) = if let Some(done) = q.completed.get_mut(&my_batch) {
                    let s = done.seqs.get(my_idx).copied().unwrap_or(0);
                    let c = done.needs_ckpt;
                    let e = done.err.clone();
                    done.waiters_left = done.waiters_left.saturating_sub(1);
                    if done.waiters_left == 0 {
                        q.completed.remove(&my_batch);
                    }
                    (s, c, e)
                } else {
                    (0, false, Some("missing group commit batch".into()))
                };
                return match err_opt {
                    Some(msg) => Err(EngineError::Codec(msg).into()),
                    None => Ok((seq, ckpt)),
                };
            }
            if !q.flushing {
                q.flushing = true;
                if slot.strict_inflight.load(Ordering::Acquire) > 1 && q.pending.len() < 4 {
                    let deadline = std::time::Instant::now() + Duration::from_micros(250);
                    while q.pending.len() < 4 {
                        let rem = deadline.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        let (next_q, timed) = slot
                            .cv
                            .wait_timeout(q, rem)
                            .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
                        q = next_q;
                        if timed.timed_out() {
                            break;
                        }
                    }
                }
                let items = std::mem::take(&mut q.pending);
                let active_batch = q.next_batch_id;
                q.next_batch_id = q.next_batch_id.saturating_add(1);
                drop(q);
                let res = self.write_slot_batch(&slot, &items, true);
                let mut q2 = slot
                    .queue
                    .lock()
                    .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                if let Some(done) = q2.completed.get_mut(&active_batch) {
                    match res {
                        Ok((seqs, ckpt)) => {
                            done.seqs = seqs;
                            done.needs_ckpt = ckpt;
                        }
                        Err(err) => {
                            done.err = Some(err.to_string());
                        }
                    }
                }
                q2.flushing = false;
                q2.last_done_batch = active_batch;
                slot.cv.notify_all();
                q = q2;
                continue;
            }
            q = slot
                .cv
                .wait(q)
                .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
        }
    }

    fn write_slot_batch(
        &self,
        slot: &WalGenSlot,
        items: &[(u16, u16, Vec<u8>)],
        sync_now: bool,
    ) -> EpistemicResult<(Vec<u64>, bool)> {
        if items.is_empty() {
            return Ok((Vec::new(), false));
        }
        let refs: Vec<(u16, u16, &[u8])> = items
            .iter()
            .map(|(k, f, p)| (*k, *f, p.as_slice()))
            .collect();
        let mut io = slot
            .io
            .lock()
            .map_err(|_| EngineError::Codec("wal io lock".into()))?;
        let seqs = io.append_batch_frames(&refs, sync_now)?;
        let ckpt = io.needs_checkpoint();
        slot.current_bytes
            .store(io.current_bytes(), Ordering::Release);
        slot.next_seq.store(io.next_seq(), Ordering::Release);
        Ok((seqs, ckpt))
    }

    pub fn flush_and_sync(&self) -> EpistemicResult<()> {
        for slot in &self.slots {
            let pending = {
                let mut q = slot
                    .queue
                    .lock()
                    .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                std::mem::take(&mut q.pending)
            };
            let mut io = slot
                .io
                .lock()
                .map_err(|_| EngineError::Codec("wal io lock".into()))?;
            if !pending.is_empty() {
                let refs: Vec<(u16, u16, &[u8])> = pending
                    .iter()
                    .map(|(k, f, p)| (*k, *f, p.as_slice()))
                    .collect();
                let _ = io.append_batch_frames(&refs, true)?;
                slot.current_bytes
                    .store(io.current_bytes(), Ordering::Release);
                slot.next_seq.store(io.next_seq(), Ordering::Release);
            } else {
                io.sync()?;
            }
        }
        Ok(())
    }

    pub fn begin_ping_pong_checkpoint(&self) -> EpistemicResult<(usize, u64)> {
        let old = self.active.load_full();
        let new_idx = 1usize.saturating_sub(old.slot_idx);
        let new_slot = Arc::clone(&self.slots[new_idx]);
        let min_next = old.next_seq.load(Ordering::Acquire);
        {
            let mut nq = new_slot
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            nq.retired = false;
            if let Ok(mut nio) = new_slot.io.lock() {
                nio.set_min_next_seq(min_next);
                new_slot.next_seq.store(nio.next_seq(), Ordering::Release);
            }
        }
        self.active.store(new_slot);

        let pending = {
            let mut oq = old
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            oq.retired = true;
            while oq.flushing || oq.in_flight > 0 {
                oq = old
                    .cv
                    .wait(oq)
                    .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
            }
            std::mem::take(&mut oq.pending)
        };
        if !pending.is_empty() {
            let _ = self.write_slot_batch(&old, &pending, false)?;
        }
        let max_seq = old.next_seq.load(Ordering::Acquire).saturating_sub(1);
        Ok((old.slot_idx, max_seq))
    }

    pub fn finish_ping_pong_checkpoint(
        &self,
        slot_idx: usize,
        checkpointed_seq: u64,
    ) -> EpistemicResult<u64> {
        let slot = &self.slots[slot_idx];
        let reclaimed = {
            let mut io = slot
                .io
                .lock()
                .map_err(|_| EngineError::Codec("wal io lock".into()))?;
            let bytes = io.current_bytes();
            io.reset_after_checkpoint(checkpointed_seq)?;
            slot.current_bytes.store(0, Ordering::Release);
            slot.next_seq.store(io.next_seq(), Ordering::Release);
            bytes
        };
        let mut q = slot
            .queue
            .lock()
            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
        q.retired = false;
        Ok(reclaimed)
    }

    pub fn reset_all_after_checkpoint(&self, checkpointed_seq: u64) -> EpistemicResult<u64> {
        let mut reclaimed = 0u64;
        for slot in &self.slots {
            let mut q = slot
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            while q.flushing || q.in_flight > 0 {
                q = slot
                    .cv
                    .wait(q)
                    .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
            }
            q.pending.clear();
            let mut io = slot
                .io
                .lock()
                .map_err(|_| EngineError::Codec("wal io lock".into()))?;
            reclaimed = reclaimed.saturating_add(io.current_bytes());
            io.reset_after_checkpoint(checkpointed_seq)?;
            slot.current_bytes.store(0, Ordering::Release);
            slot.next_seq.store(io.next_seq(), Ordering::Release);
            q.retired = false;
        }
        Ok(reclaimed)
    }
}
