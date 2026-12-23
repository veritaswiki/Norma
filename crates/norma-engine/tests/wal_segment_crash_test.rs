#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::time::Instant;

use norma_engine::error::{EngineError, EngineResult};
use norma_engine::format::PAGE_SIZE;
use norma_engine::fs_perm::{
    atomic_write_0600, check_permissions, ensure_dir_0700, ensure_file_0600,
};
use norma_engine::segment::{
    Nmg1SegmentFile, Nmg1SegmentReader, Nmg1SegmentWriter, SEGMENT_HEADER_SIZE, SEGMENT_MAGIC,
    compute_spaces_merkle_root, space_id_hash,
};
use norma_engine::wal::{
    WAL_CHECKPOINT_THRESHOLD_BYTES, WAL_FRAME_HEADER_SIZE, WAL_MAGIC, decode_wal_frame_header,
    encode_wal_frame, recover_valid_frames,
};
use norma_engine::{RingWal, WAL_RING_FILE_BYTES};

#[test]
fn fs_perm_0700_0600_and_atomic_write_checks() -> EngineResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("norma-secure").join("nested");
    ensure_dir_0700(&data_dir)?;
    check_permissions(&data_dir)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o755))?;
        assert!(check_permissions(&data_dir).is_err());
        ensure_dir_0700(&data_dir)?;
        check_permissions(&data_dir)?;
    }

    let file_path = data_dir.join("segment.nmgs");
    atomic_write_0600(&file_path, b"first-atomic-payload")?;
    check_permissions(&file_path)?;
    assert_eq!(fs::read(&file_path)?, b"first-atomic-payload");

    atomic_write_0600(&file_path, b"second-atomic-payload")?;
    check_permissions(&file_path)?;
    assert_eq!(fs::read(&file_path)?, b"second-atomic-payload");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file_path, fs::Permissions::from_mode(0o644))?;
        assert!(check_permissions(&file_path).is_err());
        ensure_file_0600(&file_path)?;
        check_permissions(&file_path)?;
    }

    for entry in fs::read_dir(&data_dir)? {
        let name = entry?.file_name();
        assert!(!name.to_string_lossy().ends_with(".tmp"));
    }
    Ok(())
}

#[test]
fn wal_group_commit_and_partial_truncated_frame_recovery() -> EngineResult<()> {
    assert_eq!(WAL_MAGIC, *b"WALF");
    assert_eq!(WAL_FRAME_HEADER_SIZE, 52);
    assert_eq!(WAL_CHECKPOINT_THRESHOLD_BYTES, 256 * 1024);

    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let wal_path = tmp.path().join("crash.wal");

    let mut committed_bytes = Vec::new();
    encode_wal_frame(1, 1, 0, b"frame-01-payload", &mut committed_bytes)?;
    for i in 0u64..10 {
        let payload = format!("batch-frame-{i:02}-payload-body").into_bytes();
        encode_wal_frame(
            i + 2,
            (i as u16) + 2,
            0x0001,
            &payload,
            &mut committed_bytes,
        )?;
    }
    let committed_len = committed_bytes.len() as u64;
    let first_hdr = decode_wal_frame_header(&committed_bytes)?;
    assert_eq!(first_hdr.magic, WAL_MAGIC);

    let mut frame12 = Vec::new();
    let frame12_payload = b"frame-12-partial-crash-payload-data-0123456789";
    encode_wal_frame(12, 9, 3, frame12_payload, &mut frame12)?;

    let cut_points = [
        1usize,
        12,
        20,
        WAL_FRAME_HEADER_SIZE - 1,
        WAL_FRAME_HEADER_SIZE,
        WAL_FRAME_HEADER_SIZE + 10,
        frame12.len() - 1,
    ];
    for cut in cut_points {
        let mut crashed = committed_bytes.clone();
        crashed.extend_from_slice(&frame12[..cut]);
        fs::write(&wal_path, &crashed)?;
        ensure_file_0600(&wal_path)?;

        let rec = recover_valid_frames(&wal_path)?;
        assert_eq!(rec.frames.len(), 11);
        assert_eq!(rec.last_seq, 11);
        assert_eq!(rec.valid_bytes, committed_len);
        assert_eq!(rec.truncated_tail_bytes, cut as u64);
        assert_eq!(fs::metadata(&wal_path)?.len(), committed_len);
        check_permissions(&wal_path)?;

        let (mut reopened, rec2) = RingWal::open(&wal_path)?;
        assert_eq!(rec2.frames.len(), 11);
        assert_eq!(rec2.truncated_tail_bytes, 0);
        let next = reopened.append(9, 3, frame12_payload)?;
        assert_eq!(next, 12);
    }
    Ok(())
}

#[test]
fn wal_single_bitflip_in_header_and_payload_recovery() -> EngineResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let wal_path = tmp.path().join("bitflip.wal");

    let payloads: Vec<Vec<u8>> = (1u64..=6)
        .map(|i| format!("epistemic-record-{i:02}-content-payload-xyz").into_bytes())
        .collect();
    let mut clean = Vec::new();
    for (idx, p) in payloads.iter().enumerate() {
        encode_wal_frame((idx as u64) + 1, 4, 2, p.as_slice(), &mut clean)?;
    }
    let mut frame4_offset = 0usize;
    for p in payloads.iter().take(3) {
        frame4_offset += WAL_FRAME_HEADER_SIZE + p.len();
    }
    let expected_truncated = (clean.len() - frame4_offset) as u64;

    let flip_offsets = [
        frame4_offset,
        frame4_offset + 4,
        frame4_offset + 12,
        frame4_offset + 16,
        frame4_offset + 18,
        frame4_offset + 20,
        frame4_offset + WAL_FRAME_HEADER_SIZE + 8,
    ];
    for flip_at in flip_offsets {
        let mut corrupted = clean.clone();
        corrupted[flip_at] ^= 0x01;
        fs::write(&wal_path, &corrupted)?;

        let rec = recover_valid_frames(&wal_path)?;
        assert_eq!(rec.frames.len(), 3, "failed at flip offset {flip_at}");
        assert_eq!(rec.last_seq, 3);
        assert_eq!(rec.valid_bytes, frame4_offset as u64);
        assert_eq!(rec.truncated_tail_bytes, expected_truncated);
        assert_eq!(fs::metadata(&wal_path)?.len(), frame4_offset as u64);

        let (mut reopened, _) = RingWal::open(&wal_path)?;
        assert_eq!(reopened.next_seq(), 4);
        let resumed = reopened.append(4, 2, b"resumed-after-bitflip")?;
        assert_eq!(resumed, 4);
    }
    Ok(())
}

#[test]
fn wal_bounded_checkpoint_and_merkle_root_conservation() -> EngineResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let wal_path = tmp.path().join("bounded.wal");
    let seg_path = tmp.path().join("checkpoint.nmgs");

    let (mut wal, _) = RingWal::open_with_threshold(&wal_path, WAL_RING_FILE_BYTES - 1024, false)?;
    let mut logical_state: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    let mut round = 0u64;
    while !wal.needs_checkpoint() {
        let space = format!("space-{}", round % 8);
        let payload = format!(
            "space={space};round={round};body={}",
            "alpha-beta-".repeat(64)
        )
        .into_bytes();
        let seq = wal.append(1, 0, &payload)?;
        assert_eq!(seq, round + 1);
        logical_state.insert(space, payload);
        round += 1;
    }
    assert!(wal.current_bytes() >= WAL_RING_FILE_BYTES - 1024);

    let phi_log = compute_spaces_merkle_root(
        logical_state
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice())),
    );
    let last_seq = wal.next_seq() - 1;
    let mut writer = Nmg1SegmentWriter::new(last_seq);
    for (k, v) in &logical_state {
        writer.put_space(k, v)?;
    }
    writer.write_to_path(&seg_path)?;
    wal.reset_after_checkpoint(last_seq)?;

    assert_eq!(wal.current_bytes(), 0);
    assert!(!wal.needs_checkpoint());
    assert_eq!(fs::metadata(&wal_path)?.len(), WAL_RING_FILE_BYTES);
    check_permissions(&wal_path)?;
    check_permissions(&seg_path)?;

    let seg = Nmg1SegmentFile::open(&seg_path)?;
    assert_eq!(seg.checkpoint_seq(), last_seq);
    assert_eq!(seg.merkle_root(), phi_log);
    seg.verify_all()?;

    let mut rev_writer = Nmg1SegmentWriter::new(last_seq + 10);
    for (k, v) in logical_state.iter().rev() {
        rev_writer.put_space(k, v)?;
    }
    assert_eq!(rev_writer.merkle_root(), phi_log);

    let next_seq = wal.append(1, 0, b"post-checkpoint-mutation")?;
    assert_eq!(next_seq, last_seq + 1);
    assert!(wal.current_bytes() <= WAL_CHECKPOINT_THRESHOLD_BYTES);
    Ok(())
}

#[test]
fn segment_corrupt_header_dir_and_page_checksum_detection() -> EngineResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let seg_path = tmp.path().join("corrupt-matrix.nmgs");

    let p_a = b"{\"space\":\"alpha\",\"fact\":\"norma-native-nmg1\"}\n".repeat(48);
    let p_b = b"{\"space\":\"beta\",\"fact\":\"zero-sqlite-zero-unsafe\"}\n".repeat(48);
    let seg = Nmg1SegmentFile::write_atomic(
        &seg_path,
        42,
        &[("alpha", p_a.as_slice()), ("beta", p_b.as_slice())],
    )?;
    assert_eq!(seg.space_count(), 2);
    assert_eq!(seg.read_space("alpha")?, Some(p_a.clone()));
    assert_eq!(seg.read_space("beta")?, Some(p_b.clone()));
    assert_eq!(seg.read_space("missing")?, None);
    let beta_entry = seg
        .lookup_space("beta")?
        .ok_or(EngineError::Codec("missing beta".into()))?;
    assert_eq!(beta_entry.space_id_hash, space_id_hash("beta"));
    assert_eq!(beta_entry.section_offset % PAGE_SIZE as u64, 0);
    let clean = fs::read(&seg_path)?;
    assert_eq!(clean.len() % PAGE_SIZE, 0);
    assert_eq!(&clean[..4], &SEGMENT_MAGIC);

    let mut bad_magic = clean.clone();
    bad_magic[0] ^= 0x01;
    let p1 = tmp.path().join("bad-magic.nmgs");
    fs::write(&p1, &bad_magic)?;
    assert!(matches!(
        Nmg1SegmentReader::open(&p1),
        Err(EngineError::InvalidMagic(_))
    ));

    let mut bad_ver = clean.clone();
    bad_ver[4] ^= 0x02;
    let p2 = tmp.path().join("bad-ver.nmgs");
    fs::write(&p2, &bad_ver)?;
    assert!(matches!(
        Nmg1SegmentReader::open(&p2),
        Err(EngineError::UnsupportedVersion(_))
    ));

    let mut bad_hdr = clean.clone();
    bad_hdr[16] ^= 0x01;
    let p3 = tmp.path().join("bad-hdr.nmgs");
    fs::write(&p3, &bad_hdr)?;
    assert!(matches!(
        Nmg1SegmentReader::open(&p3),
        Err(EngineError::CorruptChecksum { page_id: 0 })
    ));

    let mut bad_dir = clean.clone();
    bad_dir[SEGMENT_HEADER_SIZE + 1] ^= 0x01;
    let p4 = tmp.path().join("bad-dir.nmgs");
    fs::write(&p4, &bad_dir)?;
    assert!(matches!(
        Nmg1SegmentReader::open(&p4),
        Err(EngineError::CorruptChecksum { page_id: 0 })
    ));

    let mut bad_page = clean.clone();
    bad_page[beta_entry.section_offset as usize + 3] ^= 0x01;
    let p5 = tmp.path().join("bad-page.nmgs");
    fs::write(&p5, &bad_page)?;
    let reader = Nmg1SegmentReader::open(&p5)?;
    assert_eq!(reader.read_space("alpha")?, Some(p_a));
    let expected_page = (beta_entry.section_offset / PAGE_SIZE as u64) as u32;
    assert!(matches!(
        reader.read_space("beta"),
        Err(EngineError::CorruptChecksum { page_id }) if page_id == expected_page
    ));

    let p6 = tmp.path().join("truncated.nmgs");
    fs::write(&p6, &clean[..PAGE_SIZE - 16])?;
    assert!(matches!(
        Nmg1SegmentReader::open(&p6),
        Err(EngineError::TruncatedInput { .. })
    ));

    let p7 = tmp.path().join("unaligned.nmgs");
    fs::write(&p7, &clean[..PAGE_SIZE + 128])?;
    assert!(matches!(
        Nmg1SegmentReader::open(&p7),
        Err(EngineError::UnalignedOffset { .. })
    ));
    Ok(())
}

#[test]
fn segment_multi_space_lazy_isolation_and_overflow_dir() -> EngineResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let seg_path = tmp.path().join("lazy-24.nmgs");

    let mut writer = Nmg1SegmentWriter::new(100);
    let mut expected_00 = Vec::new();
    for i in 0..24usize {
        let sid = format!("space-{i:02}");
        let mut payload = Vec::with_capacity(32 * 1024);
        for line in 0..512usize {
            payload.extend_from_slice(
                format!(
                    "sid={sid};line={line:04};hash={:016x}\n",
                    (i * 997 + line) as u64
                )
                .as_bytes(),
            );
        }
        if i == 0 {
            expected_00 = payload.clone();
        }
        writer.put_space(&sid, &payload)?;
    }
    writer.write_to_path(&seg_path)?;
    let total_file_len = fs::metadata(&seg_path)?.len();

    let seg_open = Nmg1SegmentFile::open(&seg_path)?;
    assert_eq!(seg_open.bytes_read(), PAGE_SIZE as u64);
    let entry_00 = seg_open
        .lookup_space("space-00")?
        .ok_or(EngineError::Codec("missing space-00".into()))?;
    let entry_23 = seg_open
        .lookup_space("space-23")?
        .ok_or(EngineError::Codec("missing space-23".into()))?;
    drop(seg_open);

    let mut f = OpenOptions::new().read(true).write(true).open(&seg_path)?;
    f.seek(SeekFrom::Start(entry_23.section_offset + 2))?;
    f.write_all(&[0xFF])?;
    f.sync_all()?;
    drop(f);

    let reader = Nmg1SegmentReader::open(&seg_path)?;
    let loaded_00 = reader
        .read_space("space-00")?
        .ok_or(EngineError::Codec("space-00 missing".into()))?;
    assert_eq!(loaded_00, expected_00);
    assert_eq!(
        reader.bytes_read(),
        PAGE_SIZE as u64 + u64::from(entry_00.section_len)
    );
    assert!(reader.bytes_read() * 4 < total_file_len);
    assert!(matches!(
        reader.read_space("space-23"),
        Err(EngineError::CorruptChecksum { .. })
    ));

    let overflow_path = tmp.path().join("overflow-100.nmgs");
    let mut big_writer = Nmg1SegmentWriter::new(200);
    for i in 0..100usize {
        let sid = format!("tenant-workspace-namespace-{i:03}");
        let body = format!("payload-for-{sid}-{}", "data-".repeat(32)).into_bytes();
        big_writer.put_space(&sid, &body)?;
    }
    big_writer.write_to_path(&overflow_path)?;
    let big_seg = Nmg1SegmentFile::open(&overflow_path)?;
    assert_eq!(big_seg.space_count(), 100);
    assert_eq!(big_seg.list_spaces()?.len(), 100);
    let s77 = big_seg
        .read_space("tenant-workspace-namespace-077")?
        .ok_or(EngineError::Codec("missing 077".into()))?;
    assert!(s77.starts_with(b"payload-for-tenant-workspace-namespace-077-"));
    big_seg.verify_all()?;
    Ok(())
}

#[test]
fn segment_cold_open_single_space_latency_benchmark() -> EngineResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let seg_path = tmp.path().join("bench-32.nmgs");

    let mut writer = Nmg1SegmentWriter::new(500);
    let mut target_expected = Vec::new();
    for i in 0..32usize {
        let sid = format!("space-{i:02}");
        let body = format!(
            "{{\"space\":\"{sid}\",\"atoms\":[{}]}}",
            (0..64)
                .map(|j| format!("{{\"id\":{j},\"fact\":\"deterministic-nmg1-entry-{i}-{j}\"}}"))
                .collect::<Vec<_>>()
                .join(",")
        )
        .into_bytes();
        if i == 17 {
            target_expected = body.clone();
        }
        writer.put_space(&sid, &body)?;
    }
    writer.write_to_path(&seg_path)?;
    let file_len = fs::metadata(&seg_path)?.len();

    for _ in 0..20 {
        let reader = Nmg1SegmentReader::open(&seg_path)?;
        let data = reader
            .read_space("space-17")?
            .ok_or(EngineError::Codec("missing space-17".into()))?;
        assert_eq!(data, target_expected);
    }

    let iters = 500usize;
    let mut samples_ns = Vec::with_capacity(iters);
    let mut last_bytes_read = 0u64;
    for _ in 0..iters {
        let t0 = Instant::now();
        let reader = Nmg1SegmentReader::open(&seg_path)?;
        let data = reader
            .read_space("space-17")?
            .ok_or(EngineError::Codec("missing space-17".into()))?;
        let elapsed_ns = t0.elapsed().as_nanos() as u64;
        assert_eq!(data.len(), target_expected.len());
        last_bytes_read = reader.bytes_read();
        samples_ns.push(elapsed_ns);
    }
    samples_ns.sort_unstable();
    let p50_us = samples_ns[iters / 2] as f64 / 1_000.0;
    let p95_us = samples_ns[(iters * 95) / 100] as f64 / 1_000.0;
    let p99_us = samples_ns[(iters * 99) / 100] as f64 / 1_000.0;
    let min_us = samples_ns[0] as f64 / 1_000.0;
    println!(
        "[NMG1-SEG-BENCH] spaces=32 file_bytes={file_len} bytes_read={last_bytes_read} min={min_us:.2}us p50={p50_us:.2}us p95={p95_us:.2}us p99={p99_us:.2}us"
    );

    #[cfg(not(debug_assertions))]
    assert!(
        p50_us <= 20.0,
        "cold open + single-space load p50 {p50_us:.2}us exceeded 20us budget"
    );
    Ok(())
}

#[test]
fn checkpoint_truncates_global_seq_and_reclaims_idle_wal_slots()
-> norma_engine::epistemic::EpistemicResult<()> {
    use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
    use norma_engine::epistemic::AssertRequest;
    use norma_engine::native_db::NativeDbConfig;
    use norma_engine::{GLOBAL_SEQ_FILE_NAME, NativeDb, WAL_SHARDS_DIR_NAME};

    let tmp = norma_engine::TempDirGuard::new("norma-wal-reclaim-test")?;
    let db = NativeDb::open(tmp.path(), NativeDbConfig::default())?;
    for i in 0..8usize {
        let mut req = AssertRequest::new(
            format!("sp-{i}"),
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("svc:{i}"),
                slot: "state".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("v-{i}")),
            },
            WitnessKind::ToolReceipt,
        );
        req.session_id = "s-reclaim".into();
        let _ = db.assert_atom(req)?;
    }

    let gseq_path = tmp.path().join(GLOBAL_SEQ_FILE_NAME);
    let shards_dir = tmp.path().join(WAL_SHARDS_DIR_NAME);
    assert!(fs::metadata(&gseq_path)?.len() > 0);
    assert!(db.wal_bytes() > 0);

    let _ = db.checkpoint_compact()?;
    assert_eq!(fs::metadata(&gseq_path)?.len(), 0);
    assert_eq!(db.wal_bytes(), 0);
    let remaining_wal_files = fs::read_dir(&shards_dir)
        .map(|rd| rd.flatten().count())
        .unwrap_or(0);
    assert_eq!(remaining_wal_files, 0);

    let mut post_req = AssertRequest::new(
        "sp-0",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:post".into(),
            slot: "state".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("post-checkpoint".into()),
        },
        WitnessKind::ToolReceipt,
    );
    post_req.session_id = "s-post".into();
    let _ = db.assert_atom(post_req)?;
    drop(db);

    let reopened = NativeDb::open(tmp.path(), NativeDbConfig::default())?;
    let reopened_atoms: usize = reopened
        .list_spaces_summary()?
        .iter()
        .map(|s| s.atom_count)
        .sum();
    assert_eq!(reopened_atoms, 9);
    assert!(reopened.verify_chain()?.valid);
    assert!(reopened.doctor_check()?.healthy);
    Ok(())
}

#[test]
fn g26_3_300_spaces_storage_and_wal_ceiling() -> norma_engine::epistemic::EpistemicResult<()> {
    use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
    use norma_engine::NativeDb;
    use norma_engine::epistemic::AssertRequest;
    use norma_engine::native_db::NativeDbConfig;

    fn walk_dir_bytes(dir: &std::path::Path) -> (u64, u64) {
        let mut total = 0u64;
        let mut wal = 0u64;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            let Ok(rd) = fs::read_dir(&cur) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    let len = meta.len();
                    total = total.saturating_add(len);
                    let name = entry.file_name();
                    let s = name.to_string_lossy();
                    if s.ends_with(".wal") || s.ends_with("-wal") {
                        wal = wal.saturating_add(len);
                    }
                }
            }
        }
        (total, wal)
    }

    let tmp = norma_engine::TempDirGuard::new("norma-g26-300q-test")?;
    let cfg = NativeDbConfig {
        wal_checkpoint_threshold_bytes: 2 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(tmp.path(), cfg)?;
    for sp_idx in 0..300usize {
        let sp = format!("q300_space_{sp_idx:03}");
        let mut batch = Vec::with_capacity(60);
        for a_idx in 0..60usize {
            let mut req = AssertRequest::new(
                sp.clone(),
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("doc:{sp_idx:03}:e{a_idx:02}"),
                    slot: "fact".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!(
                        "Turn {a_idx:02} in dialogue group {sp_idx:03}: user discussed deployment plan for service alpha-{sp_idx:03} with checkpoint cadence and audit trail."
                    )),
                },
                WitnessKind::ToolReceipt,
            );
            req.session_id = format!("sess-{sp_idx:03}");
            batch.push(req);
        }
        let _ = db.assert_atoms_batch(batch)?;
    }

    let (total_bytes, wal_bytes) = walk_dir_bytes(tmp.path());
    assert!(
        total_bytes <= 30 * 1024 * 1024,
        "G26-3 total_bytes={total_bytes} exceeded 30MB"
    );
    assert!(
        wal_bytes <= 2_500_000,
        "G26-3 wal_bytes={wal_bytes} exceeded 2.5MB"
    );
    assert!(db.verify_chain()?.valid);
    assert!(db.doctor_check()?.healthy);
    Ok(())
}

#[test]
fn segment_format_incompatibility_and_truncation_report_rebuild_required() -> EngineResult<()> {
    let dir = norma_engine::TempDirGuard::new("norma-seg-compat-errors")?;
    let seg_path = dir.path().join("compat.seg");
    let mut writer = Nmg1SegmentWriter::new(7);
    writer.put_space("compat-v042", b"synthetic-space-payload")?;
    writer.write_to_path(&seg_path)?;

    let original = fs::read(&seg_path)?;

    let bad_magic = dir.path().join("bad-magic.seg");
    let mut bytes = original.clone();
    bytes[0..4].copy_from_slice(b"NOPE");
    fs::write(&bad_magic, &bytes)?;
    let err = match Nmg1SegmentReader::open(&bad_magic) {
        Ok(_) => panic!("tampered magic must be rejected"),
        Err(err) => err,
    };
    assert!(matches!(err, EngineError::InvalidMagic(m) if m == *b"NOPE"));
    assert!(err.to_string().contains("rebuild required"));

    let bad_ver = dir.path().join("bad-ver.seg");
    let mut bytes = original.clone();
    bytes[4..6].copy_from_slice(&42u16.to_le_bytes());
    fs::write(&bad_ver, &bytes)?;
    let err = match Nmg1SegmentReader::open(&bad_ver) {
        Ok(_) => panic!("unsupported version must be rejected"),
        Err(err) => err,
    };
    assert!(matches!(err, EngineError::UnsupportedVersion(42)));
    assert!(err.to_string().contains("rebuild required"));

    let truncated = dir.path().join("truncated.seg");
    fs::write(&truncated, &original[..original.len() - 4096])?;
    let err = match Nmg1SegmentReader::open(&truncated) {
        Ok(_) => panic!("page-truncated segment must be rejected"),
        Err(err) => err,
    };
    assert!(matches!(err, EngineError::TruncatedInput { .. }));
    assert!(err.to_string().contains("rebuild required"));

    Ok(())
}
