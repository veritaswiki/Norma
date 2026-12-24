use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::epistemic::EpistemicResult;
use crate::error::EngineError;

use super::{QueuedWalFrame, SpaceWalShard, WAL_RING_HEADER_SIZE, WalGenSlot};

#[derive(Clone, Copy)]
pub(super) enum FlushErrorPolicy {
    RollbackIfIdle,
    RestorePending,
    RestorePendingAndUnretire,
}

impl SpaceWalShard {
    pub(super) fn finish_slot_flush(
        &self,
        slot: &WalGenSlot,
        items: Vec<QueuedWalFrame>,
        batch_bytes: u64,
        strict_batch: Option<u64>,
        err_policy: FlushErrorPolicy,
        res: &EpistemicResult<bool>,
    ) -> EpistemicResult<()> {
        let mut q = slot
            .queue
            .lock()
            .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
        if res.is_err() {
            if !items.is_empty() {
                let restore = !matches!(err_policy, FlushErrorPolicy::RollbackIfIdle);
                if restore || !q.pending.is_empty() {
                    let mut restored = items;
                    restored.append(&mut q.pending);
                    q.pending = restored;
                } else if let Some(first) = items.first() {
                    q.next_alloc_seq = first.seq;
                    slot.next_seq.store(first.seq, Ordering::Release);
                    slot.pending_bytes.fetch_sub(batch_bytes, Ordering::AcqRel);
                }
            }
            if matches!(err_policy, FlushErrorPolicy::RestorePendingAndUnretire) {
                q.retired = false;
            }
        }
        if let Some(active_batch) = strict_batch {
            if let Some(done) = q.completed.get_mut(&active_batch) {
                match res {
                    Ok(ckpt) => {
                        done.needs_ckpt = *ckpt;
                    }
                    Err(err) => {
                        done.err = Some(err.to_string());
                    }
                }
            }
            q.last_done_batch = active_batch;
        }
        q.flushing = false;
        slot.cv.notify_all();
        Ok(())
    }

    pub(super) fn write_slot_batch(
        &self,
        slot: &WalGenSlot,
        items: &[QueuedWalFrame],
        batch_bytes: u64,
        sync_now: bool,
    ) -> EpistemicResult<bool> {
        if items.is_empty() {
            return Ok(false);
        }
        let refs: Vec<(u16, u16, &[u8])> = items
            .iter()
            .map(|it| (it.frame_kind, it.flags, it.payload.as_slice()))
            .collect();
        let mut io = slot
            .io
            .lock()
            .map_err(|_| EngineError::Codec("wal io lock".into()))?;
        if let Some(first) = items.first()
            && io.next_seq() != first.seq
        {
            return Err(EngineError::Codec(format!(
                "wal sequence discontinuity: expected {}, got {}",
                first.seq,
                io.next_seq()
            ))
            .into());
        }
        let _seqs = io.append_batch_frames(&refs, sync_now)?;
        let ckpt = io.needs_checkpoint();
        slot.current_bytes
            .store(io.current_bytes(), Ordering::Release);
        slot.at_ring_start.store(
            io.active_start_off() == WAL_RING_HEADER_SIZE,
            Ordering::Release,
        );
        slot.next_seq.fetch_max(io.next_seq(), Ordering::AcqRel);
        slot.pending_bytes.fetch_sub(batch_bytes, Ordering::AcqRel);
        Ok(ckpt)
    }

    pub fn flush_pending(&self, sync: bool) -> EpistemicResult<(bool, bool)> {
        let mut flushed_any = false;
        let mut needs_ckpt = false;
        for slot in &self.slots {
            let taken = {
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
                if q.pending.is_empty() {
                    None
                } else {
                    q.flushing = true;
                    let items = std::mem::take(&mut q.pending);
                    let batch_bytes: u64 = items.iter().map(|it| it.encoded_bytes).sum();
                    let strict_batch = q.take_strict_batch_if_any();
                    Some((items, batch_bytes, strict_batch))
                }
            };
            if let Some((items, batch_bytes, strict_batch)) = taken {
                let res = self.write_slot_batch(slot, &items, batch_bytes, sync);
                self.finish_slot_flush(
                    slot,
                    items,
                    batch_bytes,
                    strict_batch,
                    FlushErrorPolicy::RestorePending,
                    &res,
                )?;
                let ckpt = res?;
                flushed_any = true;
                if ckpt {
                    needs_ckpt = true;
                }
            } else if sync {
                let mut io = slot
                    .io
                    .lock()
                    .map_err(|_| EngineError::Codec("wal io lock".into()))?;
                io.sync()?;
                if io.needs_checkpoint() {
                    needs_ckpt = true;
                }
            }
        }
        Ok((flushed_any, needs_ckpt))
    }

    pub fn flush_and_sync(&self) -> EpistemicResult<()> {
        let _ = self.flush_pending(true)?;
        Ok(())
    }

    pub fn begin_ping_pong_checkpoint(&self) -> EpistemicResult<(usize, u64)> {
        let old = self.active.load_full();
        let new_idx = 1usize.saturating_sub(old.slot_idx);
        let new_slot = Arc::clone(&self.slots[new_idx]);
        let (min_next, pending, batch_bytes, strict_batch) = {
            let mut oq = old
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            while oq.flushing {
                oq = old
                    .cv
                    .wait(oq)
                    .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
            }
            oq.retired = true;
            let min_next = oq.next_alloc_seq;
            let pending = std::mem::take(&mut oq.pending);
            let batch_bytes: u64 = pending.iter().map(|it| it.encoded_bytes).sum();
            let strict_batch = if pending.is_empty() {
                None
            } else {
                oq.flushing = true;
                oq.take_strict_batch_if_any()
            };
            (min_next, pending, batch_bytes, strict_batch)
        };

        if !pending.is_empty() {
            let res = self.write_slot_batch(&old, &pending, batch_bytes, false);
            self.finish_slot_flush(
                &old,
                pending,
                batch_bytes,
                strict_batch,
                FlushErrorPolicy::RestorePendingAndUnretire,
                &res,
            )?;
            let _ = res?;
        }

        let prep_res: EpistemicResult<()> = (|| {
            let mut nq = new_slot
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("wal queue lock".into()))?;
            while nq.flushing {
                nq = new_slot
                    .cv
                    .wait(nq)
                    .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
            }
            nq.retired = false;
            if let Ok(mut nio) = new_slot.io.lock() {
                nio.set_min_next_seq(min_next);
                let next = nio.next_seq().max(min_next);
                nq.next_alloc_seq = next;
                new_slot.next_seq.store(next, Ordering::Release);
            } else {
                nq.next_alloc_seq = nq.next_alloc_seq.max(min_next);
                new_slot
                    .next_seq
                    .store(nq.next_alloc_seq, Ordering::Release);
            }
            Ok(())
        })();
        if let Err(err) = prep_res {
            if let Ok(mut oq) = old.queue.lock() {
                oq.retired = false;
                old.cv.notify_all();
            }
            return Err(err);
        }

        self.active.store(new_slot);
        old.cv.notify_all();
        let max_seq = min_next.saturating_sub(1);
        Ok((old.slot_idx, max_seq))
    }

    pub fn finish_ping_pong_checkpoint(
        &self,
        slot_idx: usize,
        checkpointed_seq: u64,
    ) -> EpistemicResult<u64> {
        let slot = &self.slots[slot_idx];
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
        let reclaimed = {
            let mut io = slot
                .io
                .lock()
                .map_err(|_| EngineError::Codec("wal io lock".into()))?;
            let bytes = io.current_bytes();
            io.reset_after_checkpoint(checkpointed_seq)?;
            slot.current_bytes.store(0, Ordering::Release);
            slot.at_ring_start.store(
                io.active_start_off() == WAL_RING_HEADER_SIZE,
                Ordering::Release,
            );
            q.next_alloc_seq = io.next_seq();
            slot.next_seq.store(q.next_alloc_seq, Ordering::Release);
            bytes
        };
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
            while q.flushing {
                q = slot
                    .cv
                    .wait(q)
                    .map_err(|_| EngineError::Codec("wal cv lock".into()))?;
            }
            let cleared_bytes: u64 = q.pending.iter().map(|it| it.encoded_bytes).sum();
            q.pending.clear();
            slot.pending_bytes
                .fetch_sub(cleared_bytes, Ordering::AcqRel);
            let mut io = slot
                .io
                .lock()
                .map_err(|_| EngineError::Codec("wal io lock".into()))?;
            reclaimed = reclaimed.saturating_add(io.current_bytes());
            io.reset_after_checkpoint(checkpointed_seq)?;
            slot.current_bytes.store(0, Ordering::Release);
            slot.at_ring_start.store(
                io.active_start_off() == WAL_RING_HEADER_SIZE,
                Ordering::Release,
            );
            q.next_alloc_seq = io.next_seq();
            slot.next_seq.store(q.next_alloc_seq, Ordering::Release);
            q.retired = false;
        }
        Ok(reclaimed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_db::wal_codec::{EngineDurabilityMode, RingWal, encoded_frame_bytes};
    use crate::tempdir::TempDirGuard;

    #[test]
    fn write_slot_batch_failure_recovers_next_alloc_seq_without_discontinuity()
    -> EpistemicResult<()> {
        let tmp = TempDirGuard::new("norma-shard-p1-1")?;
        let (shard, _, _) = SpaceWalShard::open_for_space(
            tmp.path(),
            0xABCD,
            64 * 1024,
            32 * 1024,
            EngineDurabilityMode::BulkIngest,
        )?;
        let slot = shard.active.load_full();

        // Case 1: single unacknowledged batch fails with empty q.pending -> rolls back next_alloc_seq.
        let (items1, bytes1) = {
            let mut q = slot.queue.lock().expect("queue lock");
            let seq = q.alloc_next_seq(&slot)?;
            assert_eq!(seq, 1);
            let enc = encoded_frame_bytes(5)?;
            slot.pending_bytes.fetch_add(enc, Ordering::AcqRel);
            q.flushing = true;
            (
                vec![QueuedWalFrame {
                    seq,
                    frame_kind: 1,
                    flags: 0,
                    payload: b"hello".to_vec(),
                    encoded_bytes: enc,
                }],
                enc,
            )
        };
        let injected: EpistemicResult<bool> =
            Err(EngineError::CapacityOverflow("injected write failure").into());
        shard.finish_slot_flush(
            &slot,
            items1,
            bytes1,
            None,
            FlushErrorPolicy::RollbackIfIdle,
            &injected,
        )?;
        assert_eq!(shard.pending_bytes(), 0);
        let (seq_after_rollback, _) = shard.append_frame(1, 0, b"first-real")?;
        assert_eq!(seq_after_rollback, 1);
        let _ = shard.flush_pending(false)?;
        assert_eq!(shard.pending_bytes(), 0);

        // Case 2: BulkIngest batch fails while newer frame (seq 4) already queued -> prepends [2, 3] ahead of [4].
        let (s2, _) = shard.append_frame(1, 0, b"frame-2")?;
        let (s3, _) = shard.append_frame(1, 0, b"frame-3")?;
        assert_eq!((s2, s3), (2, 3));
        let (taken_items, taken_bytes) = {
            let mut q = slot.queue.lock().expect("queue lock");
            q.flushing = true;
            let items = std::mem::take(&mut q.pending);
            let bb: u64 = items.iter().map(|it| it.encoded_bytes).sum();
            (items, bb)
        };
        // Concurrent frame 4 arrives while [2, 3] are in-flight.
        let (s4, _) = shard.append_frame(1, 0, b"frame-4")?;
        assert_eq!(s4, 4);
        let injected2: EpistemicResult<bool> =
            Err(EngineError::CapacityOverflow("injected transient failure").into());
        shard.finish_slot_flush(
            &slot,
            taken_items,
            taken_bytes,
            None,
            FlushErrorPolicy::RestorePending,
            &injected2,
        )?;

        // Subsequent flush must succeed in exact order 2, 3, 4 with zero sequence discontinuity.
        let (flushed, _) = shard.flush_pending(true)?;
        assert!(flushed);
        assert_eq!(shard.pending_bytes(), 0);

        let (p0, p1) = SpaceWalShard::shard_paths(tmp.path(), 0xABCD)?;
        let (_, rec, _) = SpaceWalShard::open_paths(
            0xABCD,
            &p0,
            &p1,
            64 * 1024,
            32 * 1024,
            EngineDurabilityMode::BulkIngest,
        )?;
        let seqs: Vec<u64> = rec.iter().map(|f| f.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        Ok(())
    }

    #[test]
    fn begin_ping_pong_checkpoint_failure_preserves_active_slot_and_recovers() -> EpistemicResult<()>
    {
        let tmp = TempDirGuard::new("norma-shard-p1-2")?;
        let (shard, _, _) = SpaceWalShard::open_for_space(
            tmp.path(),
            0xBEEF,
            64 * 1024,
            32 * 1024,
            EngineDurabilityMode::BulkIngest,
        )?;
        let (s1, _) = shard.append_frame(1, 0, b"pending-1")?;
        let (s2, _) = shard.append_frame(1, 0, b"pending-2")?;
        assert_eq!((s1, s2), (1, 2));
        assert_eq!(shard.active.load().slot_idx, 0);

        // Inject a transient flush failure on slot 0's RingWal during begin_ping_pong_checkpoint.
        let bad_path = tmp.path().join("bad_inject.wal");
        let (mut bad_ring, _) =
            RingWal::open_sparse_with_capacity(&bad_path, 64 * 1024, 32 * 1024, false)?;
        bad_ring.set_min_next_seq(99);
        {
            let mut io = shard.slots[0].io.lock().expect("io lock");
            std::mem::swap(&mut *io, &mut bad_ring);
        }

        let err = shard.begin_ping_pong_checkpoint();
        assert!(err.is_err(), "expected checkpoint flush failure");

        // Active slot must NOT have switched; slot 0 must be un-retired with pending intact; slot 1 untouched.
        assert_eq!(shard.active.load().slot_idx, 0);
        {
            let q0 = shard.slots[0].queue.lock().expect("q0 lock");
            assert!(!q0.retired, "failed checkpoint must un-retire old slot");
            assert!(!q0.flushing);
            assert_eq!(q0.pending.len(), 2);
        }
        assert_eq!(shard.slots[1].next_seq.load(Ordering::Acquire), 1);

        // Restore healthy RingWal on slot 0 and verify full recovery + round-trip ping-pong reuse.
        {
            let mut io = shard.slots[0].io.lock().expect("io lock");
            std::mem::swap(&mut *io, &mut bad_ring);
        }

        let (s3, _) = shard.append_frame(1, 0, b"pending-3")?;
        assert_eq!(s3, 3);
        let (old_idx_0, max_seq_0) = shard.begin_ping_pong_checkpoint()?;
        assert_eq!((old_idx_0, max_seq_0), (0, 3));
        assert_eq!(shard.active.load().slot_idx, 1);

        // Reopen before finishing checkpoint to confirm frames [1, 2, 3] flushed cleanly.
        let (p0, p1) = SpaceWalShard::shard_paths(tmp.path(), 0xBEEF)?;
        let (_, rec0, _) = SpaceWalShard::open_paths(
            0xBEEF,
            &p0,
            &p1,
            64 * 1024,
            32 * 1024,
            EngineDurabilityMode::BulkIngest,
        )?;
        let seqs0: Vec<u64> = rec0.iter().map(|f| f.seq).collect();
        assert_eq!(seqs0, vec![1, 2, 3]);

        let _ = shard.finish_ping_pong_checkpoint(old_idx_0, max_seq_0)?;

        // Write on slot 1, rotate back to slot 0, and write + flush on reused slot 0 without discontinuity.
        let (s4, _) = shard.append_frame(1, 0, b"slot1-4")?;
        assert_eq!(s4, 4);
        let (old_idx_1, max_seq_1) = shard.begin_ping_pong_checkpoint()?;
        assert_eq!((old_idx_1, max_seq_1), (1, 4));
        assert_eq!(shard.active.load().slot_idx, 0);
        let _ = shard.finish_ping_pong_checkpoint(old_idx_1, max_seq_1)?;

        let (s5, _) = shard.append_frame(1, 0, b"reused-slot0-5")?;
        assert_eq!(s5, 5);
        let (flushed, _) = shard.flush_pending(true)?;
        assert!(flushed);
        assert_eq!(shard.pending_bytes(), 0);

        let (_, rec1, _) = SpaceWalShard::open_paths(
            0xBEEF,
            &p0,
            &p1,
            64 * 1024,
            32 * 1024,
            EngineDurabilityMode::BulkIngest,
        )?;
        let seqs1: Vec<u64> = rec1.iter().map(|f| f.seq).collect();
        assert_eq!(seqs1, vec![5]);
        Ok(())
    }
}
