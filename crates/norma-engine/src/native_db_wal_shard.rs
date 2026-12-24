use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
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
use super::wal_io::{RingWal, SPACE_WAL_DEFAULT_BYTES, WAL_RING_HEADER_SIZE, encoded_frame_bytes};

#[path = "native_db_wal_shard_ckpt.rs"]
mod ckpt;

use ckpt::FlushErrorPolicy;

pub const WAL_SHARDS_DIR_NAME: &str = "wal_shards";

pub struct StrictWalTicket {
    slot: Arc<WalGenSlot>,
    my_batch: u64,
    seq: u64,
}

struct QueuedWalFrame {
    seq: u64,
    frame_kind: u16,
    flags: u16,
    payload: Vec<u8>,
    encoded_bytes: u64,
}

struct CompletedBatch {
    needs_ckpt: bool,
    waiters_left: usize,
    err: Option<String>,
}

struct SlotQueue {
    pending: Vec<QueuedWalFrame>,
    next_alloc_seq: u64,
    flushing: bool,
    retired: bool,
    next_batch_id: u64,
    last_done_batch: u64,
    completed: BTreeMap<u64, CompletedBatch>,
}

impl SlotQueue {
    fn alloc_next_seq(&mut self, slot: &WalGenSlot) -> EpistemicResult<u64> {
        let seq = self.next_alloc_seq;
        let next = seq
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("wal sequence overflow"))?;
        self.next_alloc_seq = next;
        slot.next_seq.store(next, Ordering::Release);
        Ok(seq)
    }

    fn take_strict_batch_if_any(&mut self) -> Option<u64> {
        let batch_id = self.next_batch_id;
        if self.completed.contains_key(&batch_id) {
            self.next_batch_id = self.next_batch_id.saturating_add(1);
            Some(batch_id)
        } else {
            None
        }
    }
}

pub struct WalGenSlot {
    pub slot_idx: usize,
    ring_cap: u64,
    queue: Mutex<SlotQueue>,
    cv: Condvar,
    io: Mutex<RingWal>,
    current_bytes: AtomicU64,
    pending_bytes: AtomicU64,
    at_ring_start: AtomicBool,
    next_seq: AtomicU64,
    strict_inflight: AtomicUsize,
}

impl WalGenSlot {
    fn from_ring(slot_idx: usize, ring: RingWal) -> Arc<Self> {
        let cur = ring.current_bytes();
        let nseq = ring.next_seq();
        let ring_cap = ring.safe_write_capacity();
        let at_start = ring.active_start_off() == WAL_RING_HEADER_SIZE;
        Arc::new(Self {
            slot_idx,
            ring_cap,
            queue: Mutex::new(SlotQueue {
                pending: Vec::with_capacity(32),
                next_alloc_seq: nseq,
                flushing: false,
                retired: false,
                next_batch_id: 1,
                last_done_batch: 0,
                completed: BTreeMap::new(),
            }),
            cv: Condvar::new(),
            io: Mutex::new(ring),
            current_bytes: AtomicU64::new(cur),
            pending_bytes: AtomicU64::new(0),
            at_ring_start: AtomicBool::new(at_start),
            next_seq: AtomicU64::new(nseq),
            strict_inflight: AtomicUsize::new(0),
        })
    }

    fn can_admit(&self, encoded_bytes: u64) -> bool {
        let cur_persisted = self.current_bytes.load(Ordering::Acquire);
        let cur_pending = self.pending_bytes.load(Ordering::Acquire);
        let Some(projected) = cur_persisted
            .checked_add(cur_pending)
            .and_then(|v| v.checked_add(encoded_bytes))
        else {
            return false;
        };
        if projected <= self.ring_cap {
            return true;
        }
        self.at_ring_start.load(Ordering::Acquire) || (cur_persisted == 0 && cur_pending == 0)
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
        let effective_threshold =
            checkpoint_threshold.clamp(1, r0.safe_write_capacity().min(r1.safe_write_capacity()));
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
                threshold: effective_threshold,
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

    pub fn pending_bytes(&self) -> u64 {
        self.slots
            .iter()
            .map(|s| s.pending_bytes.load(Ordering::Acquire))
            .sum()
    }

    pub fn total_bytes(&self) -> u64 {
        self.current_bytes().saturating_add(self.pending_bytes())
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
        match self.try_append_frame(frame_kind, flags, payload)? {
            (Some(seq), ckpt) => Ok((seq, ckpt)),
            (None, _) => Err(EngineError::CapacityOverflow("wal ring full").into()),
        }
    }

    pub fn try_append_frame(
        &self,
        frame_kind: u16,
        flags: u16,
        payload: &[u8],
    ) -> EpistemicResult<(Option<u64>, bool)> {
        let enc = encoded_frame_bytes(payload.len())?;
        let mode = EngineDurabilityMode::from_u8(self.durability.load(Ordering::Acquire));
        loop {
            let slot = self.active.load_full();
            match mode {
                EngineDurabilityMode::HostDurable => {
                    let action = {
                        let mut q = slot
                            .queue
                            .lock()
                            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                        while q.flushing {
                            q = slot
                                .cv
                                .wait(q)
                                .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
                        }
                        if q.retired {
                            continue;
                        }
                        if !slot.can_admit(enc) {
                            if !q.pending.is_empty() {
                                q.flushing = true;
                                let items = std::mem::take(&mut q.pending);
                                let batch_bytes: u64 =
                                    items.iter().map(|it| it.encoded_bytes).sum();
                                let strict_batch = q.take_strict_batch_if_any();
                                Some((None, items, batch_bytes, strict_batch))
                            } else {
                                None
                            }
                        } else {
                            let seq = q.alloc_next_seq(&slot)?;
                            q.pending.push(QueuedWalFrame {
                                seq,
                                frame_kind,
                                flags,
                                payload: payload.to_vec(),
                                encoded_bytes: enc,
                            });
                            slot.pending_bytes.fetch_add(enc, Ordering::AcqRel);
                            q.flushing = true;
                            let items = std::mem::take(&mut q.pending);
                            let batch_bytes: u64 = items.iter().map(|it| it.encoded_bytes).sum();
                            let strict_batch = q.take_strict_batch_if_any();
                            Some((Some(seq), items, batch_bytes, strict_batch))
                        }
                    };
                    let Some((seq_opt, items, batch_bytes, strict_batch)) = action else {
                        return Ok((None, true));
                    };
                    let err_policy = if seq_opt.is_none() || items.len() > 1 {
                        FlushErrorPolicy::RestorePending
                    } else {
                        FlushErrorPolicy::RollbackIfIdle
                    };
                    let res = self.write_slot_batch(&slot, &items, batch_bytes, false);
                    self.finish_slot_flush(
                        &slot,
                        items,
                        batch_bytes,
                        strict_batch,
                        err_policy,
                        &res,
                    )?;
                    let ckpt = res?;
                    return match seq_opt {
                        Some(seq) => Ok((Some(seq), ckpt)),
                        None => Ok((None, true)),
                    };
                }
                EngineDurabilityMode::BulkIngest => {
                    enum BulkAction {
                        OverflowNoFlush,
                        OverflowFlushFirst(Vec<QueuedWalFrame>, u64, Option<u64>),
                        Queued(u64, bool),
                        FlushNow(u64, Vec<QueuedWalFrame>, u64, Option<u64>),
                    }
                    let action = {
                        let mut q = slot
                            .queue
                            .lock()
                            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                        if q.retired {
                            continue;
                        }
                        if !slot.can_admit(enc) && q.flushing {
                            while q.flushing {
                                q = slot
                                    .cv
                                    .wait(q)
                                    .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
                            }
                            if q.retired {
                                continue;
                            }
                        }
                        if !slot.can_admit(enc) {
                            if !q.pending.is_empty() && !q.flushing {
                                q.flushing = true;
                                let items = std::mem::take(&mut q.pending);
                                let batch_bytes: u64 =
                                    items.iter().map(|it| it.encoded_bytes).sum();
                                let strict_batch = q.take_strict_batch_if_any();
                                BulkAction::OverflowFlushFirst(items, batch_bytes, strict_batch)
                            } else {
                                BulkAction::OverflowNoFlush
                            }
                        } else {
                            let seq = q.alloc_next_seq(&slot)?;
                            q.pending.push(QueuedWalFrame {
                                seq,
                                frame_kind,
                                flags,
                                payload: payload.to_vec(),
                                encoded_bytes: enc,
                            });
                            let cur_pending = slot
                                .pending_bytes
                                .fetch_add(enc, Ordering::AcqRel)
                                .saturating_add(enc);
                            let cur_persisted = slot.current_bytes.load(Ordering::Acquire);
                            let total_bytes = cur_persisted.saturating_add(cur_pending);
                            let over_count = q.pending.len() >= 64;
                            let over_bytes = total_bytes >= self.threshold;
                            if (over_count || over_bytes) && !q.flushing {
                                q.flushing = true;
                                let items = std::mem::take(&mut q.pending);
                                let batch_bytes: u64 =
                                    items.iter().map(|it| it.encoded_bytes).sum();
                                let strict_batch = q.take_strict_batch_if_any();
                                BulkAction::FlushNow(seq, items, batch_bytes, strict_batch)
                            } else {
                                BulkAction::Queued(seq, over_bytes)
                            }
                        }
                    };
                    match action {
                        BulkAction::OverflowNoFlush => return Ok((None, true)),
                        BulkAction::OverflowFlushFirst(items, batch_bytes, strict_batch) => {
                            let res = self.write_slot_batch(&slot, &items, batch_bytes, false);
                            self.finish_slot_flush(
                                &slot,
                                items,
                                batch_bytes,
                                strict_batch,
                                FlushErrorPolicy::RestorePending,
                                &res,
                            )?;
                            let _ = res?;
                            return Ok((None, true));
                        }
                        BulkAction::Queued(seq, needs_ckpt) => {
                            return Ok((Some(seq), needs_ckpt));
                        }
                        BulkAction::FlushNow(seq, items, batch_bytes, strict_batch) => {
                            let err_policy = if items.len() > 1 {
                                FlushErrorPolicy::RestorePending
                            } else {
                                FlushErrorPolicy::RollbackIfIdle
                            };
                            let res = self.write_slot_batch(&slot, &items, batch_bytes, false);
                            self.finish_slot_flush(
                                &slot,
                                items,
                                batch_bytes,
                                strict_batch,
                                err_policy,
                                &res,
                            )?;
                            let ckpt = res?;
                            return Ok((Some(seq), ckpt));
                        }
                    }
                }
                EngineDurabilityMode::StrictDurable => {
                    drop(slot);
                    let Some(ticket) =
                        self.try_enqueue_strict(frame_kind, flags, payload.to_vec())?
                    else {
                        return Ok((None, true));
                    };
                    let (seq, ckpt) = self.wait_strict(ticket)?;
                    return Ok((Some(seq), ckpt));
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
        self.try_enqueue_strict(frame_kind, flags, payload)?
            .ok_or_else(|| EngineError::CapacityOverflow("wal ring full").into())
    }

    pub fn try_enqueue_strict(
        &self,
        frame_kind: u16,
        flags: u16,
        payload: Vec<u8>,
    ) -> EpistemicResult<Option<StrictWalTicket>> {
        let enc = encoded_frame_bytes(payload.len())?;
        loop {
            let slot = self.active.load_full();
            let mut q = slot
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            if q.retired {
                continue;
            }
            if !slot.can_admit(enc) && q.flushing {
                while q.flushing {
                    q = slot
                        .cv
                        .wait(q)
                        .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
                }
                if q.retired {
                    continue;
                }
            }
            if !slot.can_admit(enc) {
                return Ok(None);
            }
            let seq = q.alloc_next_seq(&slot)?;
            let my_batch = q.next_batch_id;
            q.pending.push(QueuedWalFrame {
                seq,
                frame_kind,
                flags,
                payload,
                encoded_bytes: enc,
            });
            slot.pending_bytes.fetch_add(enc, Ordering::AcqRel);
            let entry = q
                .completed
                .entry(my_batch)
                .or_insert_with(|| CompletedBatch {
                    needs_ckpt: false,
                    waiters_left: 0,
                    err: None,
                });
            entry.waiters_left = entry.waiters_left.saturating_add(1);
            slot.strict_inflight.fetch_add(1, Ordering::AcqRel);
            drop(q);
            return Ok(Some(StrictWalTicket {
                slot,
                my_batch,
                seq,
            }));
        }
    }

    pub fn wait_strict(&self, ticket: StrictWalTicket) -> EpistemicResult<(u64, bool)> {
        let slot = ticket.slot;
        let _inflight_guard = StrictSlotGuard(&slot.strict_inflight);
        let my_batch = ticket.my_batch;
        let my_seq = ticket.seq;
        let mut q = slot
            .queue
            .lock()
            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
        loop {
            if q.last_done_batch >= my_batch {
                let (ckpt, err_opt) = if let Some(done) = q.completed.get_mut(&my_batch) {
                    let c = done.needs_ckpt;
                    let e = done.err.clone();
                    done.waiters_left = done.waiters_left.saturating_sub(1);
                    if done.waiters_left == 0 {
                        q.completed.remove(&my_batch);
                    }
                    (c, e)
                } else {
                    (false, Some("missing group commit batch".into()))
                };
                return match err_opt {
                    Some(msg) => Err(EngineError::Codec(msg).into()),
                    None => Ok((my_seq, ckpt)),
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
                let batch_bytes: u64 = items.iter().map(|it| it.encoded_bytes).sum();
                let active_batch = q.next_batch_id;
                q.next_batch_id = q.next_batch_id.saturating_add(1);
                drop(q);
                let res = self.write_slot_batch(&slot, &items, batch_bytes, true);
                self.finish_slot_flush(
                    &slot,
                    items,
                    batch_bytes,
                    Some(active_batch),
                    FlushErrorPolicy::RollbackIfIdle,
                    &res,
                )?;
                q = slot
                    .queue
                    .lock()
                    .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
                continue;
            }
            q = slot
                .cv
                .wait(q)
                .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
        }
    }
}
