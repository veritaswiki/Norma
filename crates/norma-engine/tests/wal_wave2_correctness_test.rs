use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_engine::epistemic::{AssertRequest, EpistemicResult};
use norma_engine::fs_perm::{ensure_dir_0700, ensure_file_0600};
use norma_engine::graph_recall::RecallConfig;
use norma_engine::native_db::NativeDbConfig;
use norma_engine::wal::WAL_CHECKPOINT_THRESHOLD_BYTES;
use norma_engine::{
    EngineDurabilityMode, EngineError, GLOBAL_SEQ_FILE_NAME, GLOBAL_SEQ_STUB_BYTES, GlobalSeqLog,
    GlobalSeqStub, NativeDb, RingWal, TempDirGuard, WAL_RING_FRAME_HEADER_SIZE,
    WAL_RING_HEADER_SIZE, WAL_SHARDS_DIR_NAME, encoded_batch_bytes, encoded_frame_bytes,
};

fn space_atom_count(db: &NativeDb, space_id: &str) -> EpistemicResult<usize> {
    let summaries = db.list_spaces_summary()?;
    Ok(summaries
        .into_iter()
        .find(|s| s.space_id == space_id)
        .map_or(0, |s| s.atom_count))
}

fn make_state_req(
    space_id: &str,
    session_id: &str,
    subject: &str,
    slot: &str,
    value: &str,
) -> AssertRequest {
    let mut req = AssertRequest::new(
        space_id,
        ScopeKey::global(),
        AtomKind::State {
            subject: subject.to_owned(),
            slot: slot.to_owned(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.to_owned()),
        },
        WitnessKind::ToolReceipt,
    );
    req.session_id = session_id.to_owned();
    req.evidence_ref = format!("ev:{space_id}:{subject}:{slot}:{value}");
    req.now_ms = Some(1_750_000_000_000);
    req
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> EpistemicResult<()> {
    ensure_dir_0700(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "nmg1.lock" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            fs::copy(&from, &to)?;
            ensure_file_0600(&to)?;
        }
    }
    Ok(())
}

#[test]
fn ring_preflight_exact_fit_plus_one_oversized_wrap_and_reopen() -> EpistemicResult<()> {
    let tmp = TempDirGuard::new("norma-w2-ring-preflight")?;
    let wal_path = tmp.path().join("preflight.wal");
    let ring_file_bytes = 4096u64;
    let ring_cap = ring_file_bytes - WAL_RING_HEADER_SIZE;

    // Intentionally pass a threshold much larger than ring_capacity; RingWal must clamp it.
    let (mut wal, rec0) = RingWal::open_with_capacity(&wal_path, ring_file_bytes, 64 * 1024, true)?;
    assert!(rec0.frames.is_empty());
    assert_eq!(wal.safe_write_capacity(), ring_cap);
    assert!(
        wal.checkpoint_threshold() <= wal.safe_write_capacity(),
        "checkpoint_threshold {} must be <= safe_write_capacity {}",
        wal.checkpoint_threshold(),
        wal.safe_write_capacity()
    );

    // Phase 1: write one frame and checkpoint so active_start_off advances past WAL_RING_HEADER_SIZE.
    let p1 = vec![0x11u8; 1800];
    let s1 = wal.append(1, 0, &p1)?;
    assert_eq!(s1, 1);
    wal.reset_after_checkpoint(s1)?;
    assert!(
        wal.active_start_off() > WAL_RING_HEADER_SIZE,
        "preallocated ring must wrap active_start_off past header, got {}",
        wal.active_start_off()
    );
    assert_eq!(wal.current_bytes(), 0);

    // Phase 2: write a frame that wraps across the end of the 4096B ring file.
    let p2 = vec![0x22u8; 2500];
    let s2 = wal.append(2, 0, &p2)?;
    assert_eq!(s2, 2);
    let p2_enc = encoded_frame_bytes(p2.len())?;
    assert_eq!(wal.current_bytes(), p2_enc);
    let rem = wal.remaining_ring_capacity();
    assert_eq!(rem, ring_cap - p2_enc);
    let exact_payload_len = usize::try_from(rem - WAL_RING_FRAME_HEADER_SIZE as u64)
        .expect("remaining payload fits usize");

    // Phase 3: +1B past ring capacity must fail in preflight BEFORE mutating header/file/next_seq.
    let plus_one = vec![0x33u8; exact_payload_len + 1];
    let plus_one_enc = encoded_frame_bytes(plus_one.len())?;
    assert!(wal.would_overflow_batch(&[(3, 0, plus_one.as_slice())]));
    assert!(!wal.can_append_bytes(plus_one_enc));
    let seq_before = wal.next_seq();
    let bytes_before = wal.current_bytes();
    let err = wal
        .append_batch_frames(&[(3, 0, plus_one.as_slice())], true)
        .expect_err("+1B over wrapped ring capacity must fail");
    assert!(
        matches!(err, EngineError::CapacityOverflow(_)),
        "expected CapacityOverflow, got {err:?}"
    );
    assert_eq!(wal.next_seq(), seq_before);
    assert_eq!(wal.current_bytes(), bytes_before);

    // Phase 4: multi-frame batch whose sum exceeds remaining capacity must fail atomically.
    let half_a = vec![0x44u8; 800];
    let half_b = vec![0x55u8; 800];
    let batch_items = [
        (4u16, 0u16, half_a.as_slice()),
        (5u16, 0u16, half_b.as_slice()),
    ];
    assert!(encoded_batch_bytes(&batch_items)? > rem);
    assert!(wal.would_overflow_batch(&batch_items));
    let err_batch = wal
        .append_batch_frames(&batch_items, true)
        .expect_err("overflowing multi-frame batch must fail atomically");
    assert!(matches!(err_batch, EngineError::CapacityOverflow(_)));
    assert_eq!(wal.next_seq(), seq_before);
    assert_eq!(wal.current_bytes(), bytes_before);

    // Verify reopening after rejected writes recovers frame 2 intact with zero truncation.
    drop(wal);
    let (mut wal, rec_after_reject) =
        RingWal::open_with_capacity(&wal_path, ring_file_bytes, 64 * 1024, true)?;
    assert_eq!(rec_after_reject.truncated_tail_bytes, 0);
    assert_eq!(rec_after_reject.frames.len(), 1);
    assert_eq!(rec_after_reject.frames[0].seq, s2);
    assert_eq!(rec_after_reject.frames[0].payload, p2);

    // Phase 5: exact-fit write fills remaining ring capacity to the exact byte and survives reopen.
    let exact = vec![0x66u8; exact_payload_len];
    assert!(!wal.would_overflow_batch(&[(6, 0, exact.as_slice())]));
    assert!(wal.can_append_bytes(encoded_frame_bytes(exact.len())?));
    let exact_seqs = wal.append_batch_frames(&[(6, 0, exact.as_slice())], true)?;
    assert_eq!(exact_seqs, vec![3]);
    assert_eq!(wal.current_bytes(), ring_cap);
    assert_eq!(wal.remaining_ring_capacity(), 0);
    assert!(wal.needs_checkpoint());
    drop(wal);

    let (mut wal, rec_exact) =
        RingWal::open_with_capacity(&wal_path, ring_file_bytes, 64 * 1024, true)?;
    assert_eq!(rec_exact.truncated_tail_bytes, 0);
    assert_eq!(rec_exact.frames.len(), 2);
    assert_eq!(rec_exact.frames[0].payload, p2);
    assert_eq!(rec_exact.frames[1].payload, exact);

    // Phase 6: oversized single frame on a wrapped empty ring rebases to ext-mode and recovers cleanly.
    wal.reset_after_checkpoint(3)?;
    let nudge = vec![0x77u8; 500];
    let s4 = wal.append(7, 0, &nudge)?;
    wal.reset_after_checkpoint(s4)?;
    assert!(wal.active_start_off() > WAL_RING_HEADER_SIZE);
    assert_eq!(wal.current_bytes(), 0);

    let oversized = vec![0x88u8; 6000];
    let over_enc = encoded_frame_bytes(oversized.len())?;
    assert!(over_enc > ring_cap);
    assert!(wal.can_append_bytes(over_enc));
    let over_seqs = wal.append_batch_frames(&[(8, 0, oversized.as_slice())], true)?;
    assert_eq!(over_seqs, vec![s4 + 1]);
    assert_eq!(wal.active_start_off(), WAL_RING_HEADER_SIZE);
    assert_eq!(wal.current_bytes(), over_enc);
    assert!(wal.needs_checkpoint());
    drop(wal);

    let (mut wal, rec_over) =
        RingWal::open_with_capacity(&wal_path, ring_file_bytes, 64 * 1024, true)?;
    assert_eq!(rec_over.truncated_tail_bytes, 0);
    assert_eq!(rec_over.frames.len(), 1);
    assert_eq!(rec_over.frames[0].seq, s4 + 1);
    assert_eq!(rec_over.frames[0].payload, oversized);

    // Checkpoint after ext-mode shrinks file back to fixed ring size.
    wal.reset_after_checkpoint(s4 + 1)?;
    assert_eq!(wal.current_bytes(), 0);
    assert_eq!(fs::metadata(&wal_path)?.len(), ring_file_bytes);
    Ok(())
}

#[test]
fn native_db_wrapped_preallocated_ring_checkpoints_without_overflow() -> EpistemicResult<()> {
    let tmp = TempDirGuard::new("norma-w2-db-ring-wrap")?;
    let cfg = NativeDbConfig {
        wal_ring_file_bytes: 8 * 1024,
        wal_checkpoint_threshold_bytes: 64 * 1024,
        durability: EngineDurabilityMode::StrictDurable,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(tmp.path(), cfg.clone())?;

    // Trigger preallocate=true via StrictDurable, wrap across multiple checkpoints,
    // and mix single writes, oversized single WAL frame (> 8 KiB ring), and batch writes.
    for round in 0..12usize {
        let val = format!("round-{round}-{}", "x".repeat(400));
        let _ = db.assert_atom(make_state_req(
            "wrap-sp",
            &format!("s-{round}"),
            &format!("subj-{round}"),
            "blob",
            &val,
        ))?;
        if round % 3 == 0 {
            let _ = db.checkpoint_compact()?;
        }
    }

    // Oversized single WAL frame (> 8 KiB ring) via put_blob on a wrapped ring must not overflow.
    let huge_blob = vec![b'z'; 10_000];
    let huge_blob_id = db.put_blob("wrap-sp", &huge_blob)?;

    // Multi-item batch on the wrapped ring.
    let mut batch = Vec::new();
    for i in 0..24usize {
        batch.push(make_state_req(
            "wrap-sp",
            "s-batch",
            &format!("b-{i}"),
            "k",
            &format!("v-{i}-{}", "q".repeat(200)),
        ));
    }
    let res = db.assert_atoms_batch(batch)?;
    assert!(res.iter().all(Result::is_ok));
    let _ = db.checkpoint_compact()?;
    drop(db);

    let reopened = NativeDb::open(tmp.path(), cfg)?;
    let atoms = reopened.list_active_atoms("wrap-sp", 256)?;
    assert_eq!(atoms.len(), 12 + 24);
    let recovered_blob = reopened
        .get_blob(Some("wrap-sp"), &huge_blob_id)?
        .expect("huge blob recovered");
    assert_eq!(recovered_blob.len(), huge_blob.len());
    let doc = reopened.doctor_check()?;
    assert!(doc.healthy, "doctor failed after wrap stress: {doc:?}");
    assert_eq!(doc.persisted_wal_bytes, 0);
    assert_eq!(doc.pending_wal_bytes, 0);
    Ok(())
}

#[test]
fn bulk_ingest_monotonic_seq_zero_phantom_stubs_doctor_split_and_crash_recovery()
-> EpistemicResult<()> {
    let tmp = TempDirGuard::new("norma-w2-bulk-crash")?;
    let cfg = NativeDbConfig {
        durability: EngineDurabilityMode::BulkIngest,
        wal_checkpoint_threshold_bytes: 2 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(tmp.path(), cfg.clone())?;

    // Step 1: write < 64 items across 3 spaces so frames remain pending in memory.
    let spaces = ["bulk-a", "bulk-b", "bulk-c"];
    for i in 0..15usize {
        let sp = spaces[i % spaces.len()];
        let _ = db.assert_atom(make_state_req(
            sp,
            "s-init",
            &format!("k-{i}"),
            "val",
            &format!("init-{i}"),
        ))?;
    }
    let pending_before = db.wal_pending_bytes();
    assert!(
        pending_before > 0,
        "BulkIngest must report pending WAL bytes before flush"
    );
    let doc_pending = db.doctor_check()?;
    assert!(
        doc_pending.healthy,
        "doctor should pass under threshold: {doc_pending:?}"
    );
    assert_eq!(doc_pending.pending_wal_bytes, pending_before);
    assert_eq!(doc_pending.persisted_wal_bytes, db.wal_persisted_bytes());
    assert!(doc_pending.pending_wal_bytes > 0);

    // Step 2: verify doctor reports wal_ok=false & healthy=false when WAL exceeds threshold.
    {
        let tight_tmp = TempDirGuard::new("norma-w2-bulk-doctor-tight")?;
        {
            let writer_db = NativeDb::open(
                tight_tmp.path(),
                NativeDbConfig {
                    durability: EngineDurabilityMode::BulkIngest,
                    wal_checkpoint_threshold_bytes: 2 * 1024 * 1024,
                    ..NativeDbConfig::default()
                },
            )?;
            for i in 0..8usize {
                let _ = writer_db.assert_atom(make_state_req(
                    "tight",
                    "s1",
                    &format!("k-{i}"),
                    "v",
                    &format!("payload-{i}"),
                ))?;
            }
            writer_db.flush_wal()?;
        }
        let tight_db = NativeDb::open(
            tight_tmp.path(),
            NativeDbConfig {
                durability: EngineDurabilityMode::BulkIngest,
                wal_checkpoint_threshold_bytes: 256,
                ..NativeDbConfig::default()
            },
        )?;
        let tight_doc = tight_db.doctor_check()?;
        assert_eq!(
            tight_doc.persisted_wal_bytes,
            tight_db.wal_persisted_bytes()
        );
        assert_eq!(tight_doc.pending_wal_bytes, tight_db.wal_pending_bytes());
        assert!(tight_doc.persisted_wal_bytes > 256);
        assert!(
            !tight_doc.wal_ok,
            "expected wal_ok=false when WAL exceeds threshold: {tight_doc:?}"
        );
        assert!(
            !tight_doc.healthy,
            "expected healthy=false when wal_ok=false: {tight_doc:?}"
        );
        assert!(
            tight_doc
                .issues
                .iter()
                .any(|m| m.contains("persisted=") && m.contains("pending=")),
            "expected persisted/pending breakdown in doctor issues: {:?}",
            tight_doc.issues
        );
    }

    // Step 3: write 75 more interleaved items (90 total across 3 spaces = 30 per space < 64 per space).
    // GlobalSeqLog flushes at 64 stubs while no single space shard has reached 64 frames!
    // Also supersede the same slot per space to verify causal ordering on replay.
    let mut prev_slot_id: BTreeMap<&str, String> = BTreeMap::new();
    for i in 15..90usize {
        let sp = spaces[i % spaces.len()];
        let mut req = make_state_req(
            sp,
            &format!("s-{i}"),
            "causal-slot",
            "seq",
            &format!("v-{i}"),
        );
        if let Some(prev) = prev_slot_id.get(sp) {
            req.supersedes_id = Some(prev.clone());
        }
        let resp = db.assert_atom(req)?;
        prev_slot_id.insert(sp, resp.atom.atom_id);
    }

    // Inspect on-disk global_seq.log and wal_shards BEFORE calling flush_wal()!
    let gseq_raw = fs::read(tmp.path().join(GLOBAL_SEQ_FILE_NAME))?;
    assert!(
        gseq_raw.len() >= 64 * GLOBAL_SEQ_STUB_BYTES,
        "expected GlobalSeqLog auto-flush of >= 64 stubs, got {} bytes",
        gseq_raw.len()
    );

    // Collect persisted frame seqs for every space shard on disk.
    let mut persisted_shard_seqs: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    let shards_dir = tmp.path().join(WAL_SHARDS_DIR_NAME);
    for entry in fs::read_dir(&shards_dir)? {
        let entry = entry?;
        let fname = entry.file_name();
        let s = fname.to_string_lossy();
        if let Some(hex) = s
            .strip_suffix(".g0.wal")
            .or_else(|| s.strip_suffix(".g1.wal"))
            && hex.len() == 16
            && let Ok(sh) = u64::from_str_radix(hex, 16)
        {
            let (_, rec) = RingWal::open_sparse_with_capacity(
                entry.path(),
                cfg.wal_ring_file_bytes,
                cfg.wal_checkpoint_threshold_bytes,
                false,
            )?;
            let set = persisted_shard_seqs.entry(sh).or_default();
            for f in rec.frames {
                assert!(
                    set.insert(f.seq),
                    "duplicate persisted space_wal_seq {} in shard {sh:016x}",
                    f.seq
                );
            }
        }
    }

    // Verify every stub in global_seq.log has monotonic space_wal_seq and exists on disk (ZERO phantom stubs).
    let mut last_seq_by_space: BTreeMap<u64, u64> = BTreeMap::new();
    let mut last_gseq = 0u64;
    let mut stub_count = 0usize;
    for chunk in gseq_raw.as_chunks::<GLOBAL_SEQ_STUB_BYTES>().0 {
        let stub = GlobalSeqStub::from_bytes(chunk).expect("valid persisted gseq stub");
        assert!(
            stub.global_seq > last_gseq,
            "non-monotonic global_seq: {} <= {}",
            stub.global_seq,
            last_gseq
        );
        last_gseq = stub.global_seq;
        let prev_sp_seq = last_seq_by_space
            .get(&stub.space_hash)
            .copied()
            .unwrap_or(0);
        assert!(
            stub.space_wal_seq > prev_sp_seq,
            "duplicate/stale space_wal_seq for shard {:016x}: {} <= {}",
            stub.space_hash,
            stub.space_wal_seq,
            prev_sp_seq
        );
        last_seq_by_space.insert(stub.space_hash, stub.space_wal_seq);
        let persisted = persisted_shard_seqs
            .get(&stub.space_hash)
            .expect("shard referenced by gseq stub must exist on disk");
        assert!(
            persisted.contains(&stub.space_wal_seq),
            "PHANTOM STUB detected: gseq={} references ({:016x}, seq={}) not persisted in shard (persisted={:?})",
            stub.global_seq,
            stub.space_hash,
            stub.space_wal_seq,
            persisted
        );
        stub_count += 1;
    }
    assert!(stub_count >= 64);

    // Crash copy 1: mid-flight crash BEFORE final flush_wal() — must recover clean prefix!
    let crash_mid = TempDirGuard::new("norma-w2-bulk-crash-mid")?;
    copy_dir_recursive(tmp.path(), crash_mid.path())?;
    {
        let rec_db = NativeDb::open(crash_mid.path(), cfg.clone())?;
        let doc = rec_db.doctor_check()?;
        assert!(doc.healthy, "mid-flight crash recovery unhealthy: {doc:?}");
        assert!(doc.event_chain.valid);
        assert!(doc.projection_parity_ok);
        let mut recovered_total = 0usize;
        for sp in spaces {
            recovered_total += space_atom_count(&rec_db, sp)?;
        }
        assert!(
            recovered_total >= 64,
            "expected >= 64 recovered atoms from persisted prefix, got {recovered_total}"
        );
    }

    // Step 4: explicit flush_wal() drains all pending bytes (space shards before gseq).
    db.flush_wal()?;
    assert_eq!(db.wal_pending_bytes(), 0);
    assert!(db.wal_persisted_bytes() > 0);

    // Crash copy 2: SIGKILL right after flush_wal() (no checkpoint) — all 90 atoms must recover!
    let crash_post = TempDirGuard::new("norma-w2-bulk-crash-post")?;
    copy_dir_recursive(tmp.path(), crash_post.path())?;
    {
        let rec_db = NativeDb::open(crash_post.path(), cfg.clone())?;
        let doc = rec_db.doctor_check()?;
        assert!(doc.healthy, "post-flush crash recovery unhealthy: {doc:?}");
        for sp in spaces {
            assert_eq!(
                space_atom_count(&rec_db, sp)?,
                30,
                "space {sp} expected 30 atoms after crash"
            );
            let atoms = rec_db.list_active_atoms(sp, 256)?;
            let active_causal: Vec<_> = atoms
                .iter()
                .filter(|a| {
                    a.status == norma_core::LifecycleState::Active
                        && matches!(&a.kind, AtomKind::State { subject, .. } if subject == "causal-slot")
                })
                .collect();
            assert_eq!(
                active_causal.len(),
                1,
                "space {sp} causal supersession chain must have 1 active head"
            );
            assert_eq!(
                Some(&active_causal[0].atom_id),
                prev_slot_id.get(sp),
                "space {sp} active head must match final superseded write"
            );
        }
    }

    // Crash copy 3: space shards flushed, but gseq tail truncated + corrupt stub appended.
    let crash_gseq_tail = TempDirGuard::new("norma-w2-bulk-crash-gseq-tail")?;
    copy_dir_recursive(tmp.path(), crash_gseq_tail.path())?;
    {
        let gseq_path = crash_gseq_tail.path().join(GLOBAL_SEQ_FILE_NAME);
        let raw = fs::read(&gseq_path)?;
        let keep = (raw.len() / GLOBAL_SEQ_STUB_BYTES).saturating_sub(10) * GLOBAL_SEQ_STUB_BYTES;
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&gseq_path)?;
        f.write_all(&raw[..keep])?;
        f.write_all(&[0xDEu8; GLOBAL_SEQ_STUB_BYTES + 7])?;
        f.sync_data()?;
    }
    {
        let rec_db = NativeDb::open(crash_gseq_tail.path(), cfg)?;
        let doc = rec_db.doctor_check()?;
        assert!(
            doc.healthy,
            "truncated gseq tail recovery unhealthy: {doc:?}"
        );
        for sp in spaces {
            assert_eq!(
                space_atom_count(&rec_db, sp)?,
                30,
                "space {sp} must still recover all 30 persisted shard frames despite truncated gseq tail"
            );
            let atoms = rec_db.list_active_atoms(sp, 256)?;
            let active_causal: Vec<_> = atoms
                .iter()
                .filter(|a| {
                    a.status == norma_core::LifecycleState::Active
                        && matches!(&a.kind, AtomKind::State { subject, .. } if subject == "causal-slot")
                })
                .collect();
            assert_eq!(active_causal.len(), 1);
            assert_eq!(Some(&active_causal[0].atom_id), prev_slot_id.get(sp));
        }
    }
    Ok(())
}

#[test]
fn events_loaded_state_machine_lazy_tail_unload_write_reopen_and_doctor() -> EpistemicResult<()> {
    let tmp = TempDirGuard::new("norma-w2-events-sm")?;
    let cfg = NativeDbConfig {
        durability: EngineDurabilityMode::HostDurable,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(tmp.path(), cfg.clone())?;
    let sp = "ev-sm";

    // Write 6 atoms including a supersession so active_atom_count < total_atoms.
    let first = db.assert_atom(make_state_req(sp, "s1", "svc:port", "v", "8080"))?;
    let mut sup = make_state_req(sp, "s2", "svc:port", "v", "9090");
    sup.supersedes_id = Some(first.atom.atom_id);
    let _ = db.assert_atom(sup)?;
    let mut persisted_source_seqs = Vec::new();
    for i in 0..4usize {
        let resp = db.assert_atom(make_state_req(
            sp,
            &format!("s-init-{i}"),
            &format!("item-{i}"),
            "k",
            &format!("val-{i}"),
        ))?;
        persisted_source_seqs.push(resp.event_seq);
    }

    // Checkpoint unloads persisted events (events_loaded: true -> false, base_seq = 6).
    let _ = db.checkpoint_compact()?;

    // Write 3 more atoms AFTER unload without forcing full history load (tail seqs 7, 8, 9).
    for i in 0..3usize {
        let _ = db.assert_atom(make_state_req(
            sp,
            &format!("s-tail-{i}"),
            &format!("tail-item-{i}"),
            "k",
            &format!("tail-val-{i}"),
        ))?;
    }

    // Verify events_after merges persisted + in-memory tail while events_loaded is still false!
    let tail_only = db.events_after(Some(sp), 6, 10)?;
    let tail_seqs: Vec<u64> = tail_only.iter().map(|e| e.event_seq).collect();
    assert_eq!(tail_seqs, vec![7, 8, 9]);

    let cross_boundary = db.events_after(Some(sp), 4, 10)?;
    let cross_seqs: Vec<u64> = cross_boundary.iter().map(|e| e.event_seq).collect();
    assert_eq!(cross_seqs, vec![5, 6, 7, 8, 9]);

    let exact_limit = db.events_after(Some(sp), 4, 2)?;
    let limit_seqs: Vec<u64> = exact_limit.iter().map(|e| e.event_seq).collect();
    assert_eq!(limit_seqs, vec![5, 6]);

    // Recall must see both persisted and post-unload tail atoms.
    let hits = db.recall_space(sp, "tail-val-2", &RecallConfig::default())?;
    assert!(
        !hits.is_empty(),
        "recall after post-unload write must find tail atom"
    );

    // Corroboration forces need_history=true -> lazy decode false -> true WITH existing tail!
    let mut corr = make_state_req(sp, "s-corr", "corroborated-fact", "k", "confirmed");
    corr.witness_kind = WitnessKind::Corroboration;
    corr.corroboration_sources = vec![persisted_source_seqs[0], persisted_source_seqs[1]];
    let _ = db.assert_atom(corr)?;

    let all_10 = db.events_after(Some(sp), 0, 20)?;
    let all_10_seqs: Vec<u64> = all_10.iter().map(|e| e.event_seq).collect();
    assert_eq!(all_10_seqs, (1..=10).collect::<Vec<_>>());
    let chain10 = db.verify_space_chain(sp)?;
    assert!(chain10.valid && chain10.event_count == 10);

    // Checkpoint + explicit release_clean_space_events -> write 2 more -> full doctor().
    let _ = db.checkpoint_compact()?;
    db.release_clean_space_events(sp)?;
    let _ = db.assert_atom(make_state_req(sp, "s-11", "after-rel-1", "k", "r1"))?;
    let _ = db.assert_atom(make_state_req(sp, "s-12", "after-rel-2", "k", "r2"))?;

    let doc_pre = db.doctor_check()?;
    assert!(
        doc_pre.healthy,
        "doctor after unload+write failed: {doc_pre:?}"
    );
    assert_eq!(doc_pre.event_chain.event_count, 12);
    assert!(doc_pre.projection_parity_ok);

    let _ = db.checkpoint_compact()?;
    drop(db);

    // Cold reopen: space is unmaterialized (state == None); verify cold events_after, preload, doctor.
    let reopened = NativeDb::open(tmp.path(), cfg)?;
    let cold_slice = reopened.events_after(Some(sp), 9, 10)?;
    let cold_seqs: Vec<u64> = cold_slice.iter().map(|e| e.event_seq).collect();
    assert_eq!(cold_seqs, vec![10, 11, 12]);

    let preloaded = reopened.preload_space_events_if_needed(sp)?;
    assert!(
        preloaded,
        "space with superseded atom should preload unloaded events"
    );
    let doc_post = reopened.doctor_check()?;
    assert!(doc_post.healthy, "doctor after reopen failed: {doc_post:?}");
    assert_eq!(doc_post.event_chain.event_count, 12);
    assert!(doc_post.projection_parity_ok);
    Ok(())
}

struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self.0.as_mut() {
            Some(c) => c.try_wait(),
            None => Ok(None),
        }
    }

    fn wait_with_output(mut self) -> std::io::Result<std::process::Output> {
        self.0
            .take()
            .expect("child present for wait_with_output")
            .wait_with_output()
    }

    fn kill_and_wait(mut self) -> std::io::Result<std::process::ExitStatus> {
        let mut child = self.0.take().expect("child present for kill_and_wait");
        let _ = child.kill();
        child.wait()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_xproc_child(role: &str, dir: &Path, ready_file: Option<&Path>) -> ChildGuard {
    let exe = std::env::current_exe().expect("locate test binary");
    let mut cmd = Command::new(exe);
    cmd.arg("--exact")
        .arg("xproc_dual_process_writer_reader_checkpoint_and_sigkill_matrix")
        .arg("--nocapture")
        .env("NORMA_XPROC_CHILD_ROLE", role)
        .env("NORMA_XPROC_DIR", dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(rf) = ready_file {
        cmd.env("NORMA_XPROC_READY_FILE", rf);
    }
    ChildGuard(Some(cmd.spawn().expect("spawn xproc child process")))
}

fn run_xproc_child_role(role: &str, dir: &Path) -> EpistemicResult<()> {
    match role {
        "writer_phase1" => {
            let db = NativeDb::open(
                dir,
                NativeDbConfig {
                    durability: EngineDurabilityMode::HostDurable,
                    ..NativeDbConfig::default()
                },
            )?;
            for i in 0..20usize {
                let sp = if i % 2 == 0 { "xp-a" } else { "xp-b" };
                let _ = db.assert_atom(make_state_req(
                    sp,
                    "p1",
                    &format!("p1-{i}"),
                    "v",
                    &format!("val-{i}"),
                ))?;
            }
            let _ = db.checkpoint_compact()?;
            for i in 20..40usize {
                let sp = if i % 2 == 0 { "xp-a" } else { "xp-b" };
                let _ = db.assert_atom(make_state_req(
                    sp,
                    "p1-wal",
                    &format!("p1-{i}"),
                    "v",
                    &format!("val-{i}"),
                ))?;
            }
            db.sync_wal()?;
            Ok(())
        }
        "writer_concurrent_a" => {
            let db = NativeDb::open(
                dir,
                NativeDbConfig {
                    durability: EngineDurabilityMode::HostDurable,
                    ..NativeDbConfig::default()
                },
            )?;
            for i in 0..25usize {
                let _ = db.assert_atom(make_state_req(
                    "xp-a",
                    "ca",
                    &format!("ca-{i}"),
                    "v",
                    &format!("ca-val-{i}"),
                ))?;
                if i == 12 {
                    let _ = db.checkpoint_compact()?;
                }
            }
            db.sync_wal()?;
            Ok(())
        }
        "writer_concurrent_b" => {
            let db = NativeDb::open(
                dir,
                NativeDbConfig {
                    durability: EngineDurabilityMode::HostDurable,
                    ..NativeDbConfig::default()
                },
            )?;
            for i in 0..25usize {
                let _ = db.assert_atom(make_state_req(
                    "xp-b",
                    "cb",
                    &format!("cb-{i}"),
                    "v",
                    &format!("cb-val-{i}"),
                ))?;
                let _ = db.list_active_atoms("xp-a", 256)?;
            }
            db.sync_wal()?;
            Ok(())
        }
        "crasher_sigkill" => {
            let db = NativeDb::open(
                dir,
                NativeDbConfig {
                    durability: EngineDurabilityMode::StrictDurable,
                    ..NativeDbConfig::default()
                },
            )?;
            for i in 0..10usize {
                let _ = db.assert_atom(make_state_req(
                    "xp-crash",
                    "crash-s",
                    &format!("crash-{i}"),
                    "v",
                    &format!("durable-{i}"),
                ))?;
            }
            if let Ok(ready) = std::env::var("NORMA_XPROC_READY_FILE") {
                fs::write(ready, b"READY")?;
            }
            // Keep writing in a loop until the parent kills us with SIGKILL.
            let mut idx = 10usize;
            loop {
                let _ = db.assert_atom(make_state_req(
                    "xp-crash",
                    "crash-loop",
                    &format!("extra-{idx}"),
                    "v",
                    &format!("extra-val-{idx}"),
                ))?;
                idx += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        other => panic!("unknown xproc child role: {other}"),
    }
}

#[test]
fn xproc_dual_process_writer_reader_checkpoint_and_sigkill_matrix() -> EpistemicResult<()> {
    if let Ok(role) = std::env::var("NORMA_XPROC_CHILD_ROLE") {
        let dir = std::env::var("NORMA_XPROC_DIR").expect("NORMA_XPROC_DIR set for child");
        return run_xproc_child_role(&role, Path::new(&dir));
    }

    let tmp = TempDirGuard::new("norma-w2-xproc-matrix")?;
    let cfg = NativeDbConfig {
        durability: EngineDurabilityMode::HostDurable,
        ..NativeDbConfig::default()
    };

    // Parent keeps a live reader/writer handle across the entire dual-process matrix.
    let parent_db = NativeDb::open(tmp.path(), cfg.clone())?;
    let _ = parent_db.checkpoint_compact()?;

    // Scenario 1: Child writes + checkpoints + leaves WAL tail while Parent reads live.
    let mut c1 = spawn_xproc_child("writer_phase1", tmp.path(), None);
    let deadline = Instant::now() + Duration::from_secs(30);
    while c1.try_wait()?.is_none() {
        let _ = parent_db.list_active_atoms("xp-a", 256)?;
        let _ = parent_db.list_active_atoms("xp-b", 256)?;
        assert!(Instant::now() < deadline, "writer_phase1 timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    let out1 = c1.wait_with_output()?;
    assert!(
        out1.status.success(),
        "writer_phase1 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(parent_db.list_active_atoms("xp-a", 256)?.len(), 20);
    assert_eq!(parent_db.list_active_atoms("xp-b", 256)?.len(), 20);

    // Scenario 2: Two concurrent writer processes (one checkpointing mid-flight) + live parent reader.
    let mut ca = spawn_xproc_child("writer_concurrent_a", tmp.path(), None);
    let mut cb = spawn_xproc_child("writer_concurrent_b", tmp.path(), None);
    let deadline2 = Instant::now() + Duration::from_secs(30);
    while ca.try_wait()?.is_none() || cb.try_wait()?.is_none() {
        let _ = parent_db.list_active_atoms("xp-a", 256)?;
        let _ = parent_db.list_active_atoms("xp-b", 256)?;
        assert!(Instant::now() < deadline2, "concurrent writers timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    let out_a = ca.wait_with_output()?;
    let out_b = cb.wait_with_output()?;
    assert!(
        out_a.status.success(),
        "writer_concurrent_a failed: {}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(
        out_b.status.success(),
        "writer_concurrent_b failed: {}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    assert_eq!(parent_db.list_active_atoms("xp-a", 256)?.len(), 45);
    assert_eq!(parent_db.list_active_atoms("xp-b", 256)?.len(), 45);
    let doc2 = parent_db.doctor_check()?;
    assert!(doc2.healthy, "doctor failed after dual writers: {doc2:?}");

    // Scenario 3: Abnormal termination (SIGKILL) of an active writer process.
    let ready_file = tmp.path().join("crasher.ready");
    let mut c_crash = spawn_xproc_child("crasher_sigkill", tmp.path(), Some(&ready_file));
    let ready_deadline = Instant::now() + Duration::from_secs(20);
    while !ready_file.exists() {
        if let Some(st) = c_crash.try_wait()? {
            panic!("crasher exited unexpectedly before READY: {st:?}");
        }
        assert!(Instant::now() < ready_deadline, "crasher READY timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Give the crasher a brief window to execute active writes, then SIGKILL it.
    std::thread::sleep(Duration::from_millis(30));
    let crash_status = c_crash.kill_and_wait()?;
    assert!(!crash_status.success(), "SIGKILL child must not exit 0");

    // Existing parent handle must observe durable writes without deadlock and stay healthy.
    let crash_atoms_parent = parent_db.list_active_atoms("xp-crash", 1024)?;
    assert!(
        crash_atoms_parent.len() >= 10,
        "expected >= 10 durable atoms before SIGKILL, got {}",
        crash_atoms_parent.len()
    );
    let doc_parent = parent_db.doctor_check()?;
    assert!(
        doc_parent.healthy,
        "parent doctor failed after child SIGKILL: {doc_parent:?}"
    );

    // Fresh reopen after SIGKILL must recover cleanly, accept new writes, and checkpoint.
    let fresh = NativeDb::open(tmp.path(), cfg)?;
    let crash_atoms_fresh = fresh.list_active_atoms("xp-crash", 1024)?;
    assert_eq!(crash_atoms_fresh.len(), crash_atoms_parent.len());
    let _ = fresh.assert_atom(make_state_req(
        "xp-crash",
        "post-kill",
        "after-sigkill",
        "v",
        "recovered-ok",
    ))?;
    let _ = fresh.checkpoint_compact()?;
    let doc_fresh = fresh.doctor_check()?;
    assert!(
        doc_fresh.healthy,
        "fresh doctor after SIGKILL failed: {doc_fresh:?}"
    );
    assert_eq!(doc_fresh.persisted_wal_bytes, 0);
    assert_eq!(doc_fresh.pending_wal_bytes, 0);
    assert_eq!(parent_db.list_active_atoms("xp-a", 256)?.len(), 45);
    assert_eq!(parent_db.list_active_atoms("xp-b", 256)?.len(), 45);
    assert_eq!(
        parent_db.list_active_atoms("xp-crash", 1024)?.len(),
        crash_atoms_parent.len() + 1
    );
    Ok(())
}

fn assert_disk_zero_phantom_stubs(dir: &Path, cfg: &NativeDbConfig) -> EpistemicResult<usize> {
    let gseq_path = dir.join(GLOBAL_SEQ_FILE_NAME);
    if !gseq_path.is_file() {
        return Ok(0);
    }
    let gseq_raw = fs::read(&gseq_path)?;
    let mut persisted_shard_seqs: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    let shards_dir = dir.join(WAL_SHARDS_DIR_NAME);
    if shards_dir.is_dir() {
        for entry in fs::read_dir(&shards_dir)? {
            let entry = entry?;
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if let Some(hex) = s
                .strip_suffix(".g0.wal")
                .or_else(|| s.strip_suffix(".g1.wal"))
                && hex.len() == 16
                && let Ok(sh) = u64::from_str_radix(hex, 16)
            {
                let (_, rec) = RingWal::open_sparse_with_capacity(
                    entry.path(),
                    cfg.wal_ring_file_bytes,
                    cfg.wal_checkpoint_threshold_bytes,
                    false,
                )?;
                let set = persisted_shard_seqs.entry(sh).or_default();
                for f in rec.frames {
                    set.insert(f.seq);
                }
            }
        }
    }
    let mut checked = 0usize;
    let mut last_by_space: BTreeMap<u64, u64> = BTreeMap::new();
    for chunk in gseq_raw.as_chunks::<GLOBAL_SEQ_STUB_BYTES>().0 {
        let Some(stub) = GlobalSeqStub::from_bytes(chunk) else {
            break;
        };
        let prev = last_by_space.get(&stub.space_hash).copied().unwrap_or(0);
        assert!(
            stub.space_wal_seq > prev,
            "duplicate/non-monotonic space_wal_seq for {:016x}: {} <= {}",
            stub.space_hash,
            stub.space_wal_seq,
            prev
        );
        last_by_space.insert(stub.space_hash, stub.space_wal_seq);
        let persisted = persisted_shard_seqs.get(&stub.space_hash);
        assert!(
            persisted.is_some_and(|set| set.contains(&stub.space_wal_seq)),
            "PHANTOM STUB: gseq={} references ({:016x}, seq={}) missing on disk (persisted={persisted:?})",
            stub.global_seq,
            stub.space_hash,
            stub.space_wal_seq,
        );
        checked += 1;
    }
    Ok(checked)
}

#[test]
fn strict_durable_single_write_and_sigkill_reopen_wal_bytes_excludes_prealloc()
-> EpistemicResult<()> {
    let tmp = TempDirGuard::new("norma-w2-p0-1-prealloc")?;
    let cfg = NativeDbConfig {
        durability: EngineDurabilityMode::StrictDurable,
        wal_checkpoint_threshold_bytes: WAL_CHECKPOINT_THRESHOLD_BYTES,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(tmp.path(), cfg.clone())?;
    let _ = db.assert_atom(make_state_req("strict-1", "s1", "k1", "v", "one"))?;

    // P0-1: 256 KiB zero-padded preallocation in global_seq.wal must NOT inflate wal_persisted_bytes.
    assert!(
        db.wal_persisted_bytes() < 4096,
        "single StrictDurable write reported inflated wal_persisted_bytes={}",
        db.wal_persisted_bytes()
    );
    let doc_live = db.doctor_check()?;
    assert!(
        doc_live.wal_ok && doc_live.healthy,
        "StrictDurable single write failed doctor: {doc_live:?}"
    );

    // Simulate SIGKILL right after single StrictDurable write (no checkpoint).
    let crash_dir = TempDirGuard::new("norma-w2-p0-1-crash")?;
    copy_dir_recursive(tmp.path(), crash_dir.path())?;
    let reopened = NativeDb::open(crash_dir.path(), cfg)?;
    assert!(
        reopened.wal_persisted_bytes() < 4096,
        "reopened StrictDurable DB reported inflated wal_persisted_bytes={}",
        reopened.wal_persisted_bytes()
    );
    let doc_reopened = reopened.doctor_check()?;
    assert!(
        doc_reopened.wal_ok && doc_reopened.healthy,
        "reopened StrictDurable DB failed doctor (P0-1 regression): {doc_reopened:?}"
    );

    // Checkpoint must still truncate the preallocated global_seq.wal file to 0 bytes on disk.
    let _ = reopened.checkpoint_compact()?;
    assert_eq!(reopened.wal_persisted_bytes(), 0);
    assert_eq!(
        fs::metadata(crash_dir.path().join(GLOBAL_SEQ_FILE_NAME))?.len(),
        0
    );
    Ok(())
}

#[test]
fn checkpoint_reset_and_concurrent_bulk_ingest_never_emit_phantom_stubs() -> EpistemicResult<()> {
    // Part A: unit-level check that GlobalSeqLog::reset_after_checkpoint keeps > checkpoint_seq
    // in-memory pending stubs in memory instead of flushing them to disk ahead of space shards.
    {
        let tmp = TempDirGuard::new("norma-w2-p0-2-gseq-unit")?;
        let glog = GlobalSeqLog::open(tmp.path(), 0, EngineDurabilityMode::HostDurable)?;
        glog.append_stub(GlobalSeqStub::new(1, 1, 0x1111, 1, 100, [1u8; 32]))?;
        assert_eq!(glog.current_bytes(), GLOBAL_SEQ_STUB_BYTES as u64);

        glog.set_durability(EngineDurabilityMode::BulkIngest);
        glog.append_stub(GlobalSeqStub::new(1, 2, 0x2222, 1, 101, [2u8; 32]))?;
        glog.append_stub(GlobalSeqStub::new(1, 3, 0x3333, 1, 102, [3u8; 32]))?;
        assert_eq!(glog.pending_bytes(), 2 * GLOBAL_SEQ_STUB_BYTES as u64);

        let _ = glog.reset_after_checkpoint(2, true)?;
        assert_eq!(glog.current_bytes(), 0);
        assert_eq!(
            fs::metadata(tmp.path().join(GLOBAL_SEQ_FILE_NAME))?.len(),
            0,
            "pending stub > checkpoint_seq must NOT be flushed to disk during reset_after_checkpoint"
        );
        assert_eq!(glog.pending_bytes(), GLOBAL_SEQ_STUB_BYTES as u64);
    }

    // Part B: concurrent BulkIngest writers + checkpoint_compact() across 4 spaces.
    let tmp = TempDirGuard::new("norma-w2-p0-2-concurrent")?;
    let cfg = NativeDbConfig {
        durability: EngineDurabilityMode::BulkIngest,
        wal_checkpoint_threshold_bytes: 2 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db = std::sync::Arc::new(NativeDb::open(tmp.path(), cfg.clone())?);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    std::thread::scope(|s| {
        for t in 0..4usize {
            let db_w = std::sync::Arc::clone(&db);
            let stop_w = std::sync::Arc::clone(&stop);
            s.spawn(move || {
                let sp = format!("ckpt-bulk-{t}");
                let mut i = 0usize;
                while !stop_w.load(std::sync::atomic::Ordering::Acquire) && i < 120 {
                    let _ = db_w
                        .assert_atom(make_state_req(
                            &sp,
                            &format!("s-{t}"),
                            &format!("k-{i}"),
                            "v",
                            &format!("val-{i}"),
                        ))
                        .expect("concurrent BulkIngest write");
                    i += 1;
                }
            });
        }
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(5));
            let _ = db.checkpoint_compact().expect("concurrent checkpoint");
        }
        stop.store(true, std::sync::atomic::Ordering::Release);
    });

    // Snapshot immediately after concurrent checkpoint+BulkIngest WITHOUT calling flush_wal!
    let crash_dir = TempDirGuard::new("norma-w2-p0-2-crash")?;
    copy_dir_recursive(tmp.path(), crash_dir.path())?;
    let _ = assert_disk_zero_phantom_stubs(crash_dir.path(), &cfg)?;
    let rec = NativeDb::open(crash_dir.path(), cfg)?;
    let doc = rec.doctor_check()?;
    assert!(
        doc.healthy,
        "crash recovery after concurrent checkpoint+BulkIngest unhealthy: {doc:?}"
    );
    Ok(())
}

#[test]
fn set_durability_concurrent_mode_switch_preserves_zero_phantom_stubs() -> EpistemicResult<()> {
    let tmp = TempDirGuard::new("norma-w2-p1-2-mode-switch")?;
    let cfg = NativeDbConfig {
        durability: EngineDurabilityMode::BulkIngest,
        wal_checkpoint_threshold_bytes: 2 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db = std::sync::Arc::new(NativeDb::open(tmp.path(), cfg.clone())?);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    std::thread::scope(|s| {
        for t in 0..3usize {
            let db_w = std::sync::Arc::clone(&db);
            let stop_w = std::sync::Arc::clone(&stop);
            s.spawn(move || {
                let sp = format!("mode-sp-{t}");
                let mut i = 0usize;
                while !stop_w.load(std::sync::atomic::Ordering::Acquire) && i < 80 {
                    let _ = db_w
                        .assert_atom(make_state_req(
                            &sp,
                            &format!("ms-{t}"),
                            &format!("m-{i}"),
                            "v",
                            &format!("mv-{i}"),
                        ))
                        .expect("concurrent write across set_durability");
                    i += 1;
                }
            });
        }
        let modes = [
            EngineDurabilityMode::StrictDurable,
            EngineDurabilityMode::HostDurable,
            EngineDurabilityMode::BulkIngest,
        ];
        for step in 0..15usize {
            db.set_durability(modes[step % modes.len()])
                .expect("set_durability");
            std::thread::sleep(Duration::from_millis(2));
        }
        db.set_durability(EngineDurabilityMode::HostDurable)
            .expect("final set_durability HostDurable");
        stop.store(true, std::sync::atomic::Ordering::Release);
    });

    assert_eq!(db.wal_pending_bytes(), 0);
    let crash_dir = TempDirGuard::new("norma-w2-p1-2-crash")?;
    copy_dir_recursive(tmp.path(), crash_dir.path())?;
    let stubs_checked = assert_disk_zero_phantom_stubs(crash_dir.path(), &cfg)?;
    assert!(stubs_checked > 0, "expected persisted gseq stubs to verify");
    let rec = NativeDb::open(crash_dir.path(), cfg)?;
    let doc = rec.doctor_check()?;
    assert!(
        doc.healthy,
        "crash recovery after set_durability churn unhealthy: {doc:?}"
    );
    Ok(())
}
