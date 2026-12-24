use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_engine::epistemic::AssertRequest as EngineAssertRequest;
use norma_engine::native_db::{NativeDb, NativeDbConfig};
use norma_engine::{EngineDurabilityMode, GLOBAL_SEQ_FILE_NAME, TempDirGuard, WAL_SHARDS_DIR_NAME};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{DurabilityMode, NormaStore, RecallRequest, StoreConfig};

const BASE_TS_MS: i64 = 1_760_000_000_000;

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(0o700));
    }
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else if path.is_file() {
            fs::copy(&path, &target).expect("copy file");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
            }
        }
    }
}

fn snapshot_space_files(dir: &Path) -> BTreeMap<String, [u8; 32]> {
    let spaces_dir = dir.join("spaces");
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(&spaces_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.ends_with(".nmgs")
        {
            let bytes = fs::read(&path).expect("read .sp file");
            map.insert(name.to_owned(), *blake3::hash(&bytes).as_bytes());
        }
    }
    map
}

fn make_bulk_atom(space_id: &str, idx: usize) -> BulkIngestItem {
    let mut inp = BulkAtomInput::new(
        space_id,
        ScopeKey::global(),
        AtomKind::State {
            subject: format!("entity:svc_{:05}", idx),
            slot: format!("metric_{:02}", idx % 16),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(format!(
                "cluster={} region=us-west-{} build={} checksum={:08x}",
                idx % 32,
                idx % 4,
                10_000 + idx,
                idx.wrapping_mul(2654435761) & 0xffff_ffff
            )),
        },
        WitnessKind::ToolReceipt,
    );
    inp.session_id = format!("bulk_sess_{:03}", idx % 64);
    inp.evidence_ref = format!("wave3:bulk:ev:{idx:05}");
    inp.now_ms = Some(BASE_TS_MS + idx as i64);
    BulkIngestItem::Atom(Box::new(inp))
}

fn make_engine_req(space_id: &str, idx: usize) -> EngineAssertRequest {
    let mut req = EngineAssertRequest::new(
        space_id,
        ScopeKey::global(),
        AtomKind::State {
            subject: format!("entity:svc_{:05}", idx),
            slot: format!("metric_{:02}", idx % 16),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(format!(
                "cluster={} region=us-west-{} build={} checksum={:08x}",
                idx % 32,
                idx % 4,
                10_000 + idx,
                idx.wrapping_mul(2654435761) & 0xffff_ffff
            )),
        },
        WitnessKind::ToolReceipt,
    );
    req.session_id = format!("bulk_sess_{:03}", idx % 64);
    req.evidence_ref = format!("wave3:bulk:ev:{idx:05}");
    req.now_ms = Some(BASE_TS_MS + idx as i64);
    req
}

#[test]
fn auto_checkpoint_skips_fast_compressed_recompress_until_explicit_compact() {
    let dir = TempDirGuard::new("wave3_auto_ckpt_fast").expect("tempdir");
    let cfg = NativeDbConfig {
        wal_checkpoint_threshold_bytes: 4 * 1024,
        wal_ring_file_bytes: 256 * 1024,
        durability: EngineDurabilityMode::HostDurable,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(dir.path(), cfg.clone()).expect("open db");

    // Seed both spaces in one batch so sharded `spaces/*.sp` layout is active on the first auto-checkpoint.
    let mut seed_both: Vec<EngineAssertRequest> =
        (0..260).map(|i| make_engine_req("space_a", i)).collect();
    seed_both.extend((0..180).map(|i| make_engine_req("space_b", i)));
    let res_seed = db.assert_atoms_batch(seed_both).expect("seed both spaces");
    assert!(res_seed.iter().all(Result::is_ok));

    let ckpts_after_seed = db.stats().checkpoints_completed;
    assert!(
        ckpts_after_seed >= 1,
        "expected auto-checkpoint during seed, got {ckpts_after_seed}"
    );
    let files_before_b_burst = snapshot_space_files(dir.path());
    assert_eq!(
        files_before_b_burst.len(),
        2,
        "expected 2 sharded .sp files, got {files_before_b_burst:?}"
    );

    // Trigger another auto-checkpoint by writing ONLY to space_b.
    // Clean persisted fast_compressed space_a MUST be reused untouched (no high-compress storm).
    let burst_b: Vec<EngineAssertRequest> =
        (180..420).map(|i| make_engine_req("space_b", i)).collect();
    let res_b2 = db.assert_atoms_batch(burst_b).expect("burst space_b");
    assert!(res_b2.iter().all(Result::is_ok));
    let ckpts_after_b = db.stats().checkpoints_completed;
    assert!(
        ckpts_after_b > ckpts_after_seed,
        "expected auto-checkpoint after space_b burst"
    );
    let files_after_b_burst = snapshot_space_files(dir.path());
    let preserved_unchanged = files_before_b_burst
        .iter()
        .filter(|(k, h)| files_after_b_burst.get(*k) == Some(*h))
        .count();
    assert_eq!(
        preserved_unchanged, 1,
        "auto-checkpoint must reuse clean fast_compressed space_a untouched; before={files_before_b_burst:?}, after={files_after_b_burst:?}"
    );

    // Now test hard invariant: mutate space_a (which has >128 events so its events were unloaded
    // after auto-checkpoint: dirty=true && !events_loaded) and trigger auto-checkpoint.
    let mut extra_a = make_engine_req("space_a", 260);
    extra_a.now_ms = Some(BASE_TS_MS + 999);
    let _ = db.assert_atom(extra_a).expect("mutate unloaded space_a");
    let more_a: Vec<EngineAssertRequest> =
        (261..340).map(|i| make_engine_req("space_a", i)).collect();
    let res_a2 = db.assert_atoms_batch(more_a).expect("more space_a");
    assert!(res_a2.iter().all(Result::is_ok));

    // Explicit compact MUST recompress fast_compressed shards with high compression + recall index.
    let files_before_compact = snapshot_space_files(dir.path());
    let _ = db.checkpoint_compact().expect("explicit compact");
    let files_after_compact = snapshot_space_files(dir.path());
    assert_ne!(
        files_before_compact, files_after_compact,
        "explicit compact must upgrade fast_compressed shards to high compression"
    );
    drop(db);

    let reopened = NativeDb::open(dir.path(), cfg).expect("reopen after compact");
    let doc = reopened.doctor_check().expect("doctor after compact");
    assert!(doc.healthy, "doctor unhealthy: {doc:?}");
    assert_eq!(
        reopened
            .list_active_atoms("space_a", 1_000)
            .expect("list a")
            .len(),
        340
    );
    assert_eq!(
        reopened
            .list_active_atoms("space_b", 1_000)
            .expect("list b")
            .len(),
        420
    );
}

#[test]
fn ingest_batch_adaptive_batches_oversized_blobs_and_reopens_cleanly() {
    let dir = TempDirGuard::new("wave3_adaptive_blobs").expect("tempdir");
    let mut blob_ids_seen = Vec::new();
    {
        let store = NormaStore::open(
            StoreConfig::new(dir.path()).with_durability(DurabilityMode::BulkIngest),
        )
        .expect("open store");
        let mut items = Vec::new();
        for i in 0..16usize {
            // Plain prose > 4 KiB (not structured markdown/json) triggers adaptive blob offload + tiling.
            let body = format!(
                "plain adaptive payload number {i} with repeated telemetry sentence {}",
                "observability pipeline throughput latency stability ".repeat(110)
            );
            assert!(body.len() > 4_096);
            let mut inp = BulkAtomInput::new(
                "adaptive_sp",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("doc_{i:02}"),
                    slot: "notes".to_owned(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(body),
                },
                WitnessKind::ToolReceipt,
            );
            inp.session_id = format!("adaptive_s_{i}");
            inp.now_ms = Some(BASE_TS_MS + i as i64);
            items.push(BulkIngestItem::Atom(Box::new(inp)));
        }
        let rep = store.assert_batch(items).expect("assert_batch adaptive");
        assert_eq!(rep.blobs_inserted, 16);
        assert!(rep.atoms_inserted >= 16);
        let atoms = store
            .list_all_atoms_in_space("adaptive_sp")
            .expect("list adaptive atoms");
        assert!(!atoms.is_empty());
        for a in &atoms {
            for b in &a.deref_blobs {
                if !blob_ids_seen.contains(b) {
                    blob_ids_seen.push(b.clone());
                }
            }
        }
        assert_eq!(
            blob_ids_seen.len(),
            16,
            "all 16 oversized atoms must attach distinct @blob handles"
        );
        for bid in &blob_ids_seen {
            let slice = store
                .get_blob_slice(bid, 0, 256)
                .expect("deref adaptive blob");
            assert!(slice.total_bytes > 4_096);
            assert!(
                slice
                    .text_utf8
                    .as_deref()
                    .is_some_and(|t| t.contains("plain adaptive payload number"))
            );
        }
        let doc = store.doctor().expect("doctor after adaptive batch");
        assert!(doc.healthy, "doctor unhealthy: {doc:?}");
        assert_eq!(doc.pending_wal_bytes, 0);
    }

    // Reopen without prior explicit compact to prove WAL recovery of batched adaptive blobs.
    let reopened = NormaStore::open_dir(dir.path()).expect("reopen adaptive store");
    let doc = reopened.doctor().expect("doctor after reopen");
    assert!(doc.healthy, "doctor unhealthy after reopen: {doc:?}");
    for bid in &blob_ids_seen {
        let slice = reopened
            .get_blob_slice(bid, 0, 128)
            .expect("deref adaptive blob after reopen");
        assert!(slice.total_bytes > 4_096);
    }
}

#[test]
fn bulk_ingest_50k_single_space_crash_reopen_and_doctor_healthy() {
    const TOTAL_ATOMS: usize = 50_000;
    const CHUNK_SIZE: usize = 5_000;
    const SPACE_ID: &str = "bulk_50k_single";

    let live_dir = TempDirGuard::new("wave3_50k_live").expect("live tempdir");
    let crash_clean = TempDirGuard::new("wave3_50k_crash_clean").expect("clean crash tempdir");
    let crash_torn = TempDirGuard::new("wave3_50k_crash_torn").expect("torn crash tempdir");

    {
        let store = NormaStore::open(
            StoreConfig::new(live_dir.path()).with_durability(DurabilityMode::BulkIngest),
        )
        .expect("open BulkIngest store");

        let report = store
            .ingest_batch_chunked(
                (0..TOTAL_ATOMS).map(|i| make_bulk_atom(SPACE_ID, i)),
                CHUNK_SIZE,
            )
            .expect("ingest 50k atoms");
        assert_eq!(report.atoms_inserted, TOTAL_ATOMS as u64);

        let doc_live = store.doctor().expect("doctor after 50k bulk ingest");
        assert!(
            doc_live.healthy && doc_live.pending_wal_bytes == 0,
            "live store doctor failed: {doc_live:?}"
        );

        // Snapshot live directory BEFORE any explicit compact() to simulate abrupt crash.
        copy_dir_recursive(live_dir.path(), crash_clean.path());
        copy_dir_recursive(live_dir.path(), crash_torn.path());

        // Inject torn tail bytes into global.seq (if present) and any active WAL shard on crash_torn.
        let gseq_path = crash_torn.path().join(GLOBAL_SEQ_FILE_NAME);
        if gseq_path.is_file() {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&gseq_path)
                .expect("open gseq");
            f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x42])
                .expect("append torn gseq tail");
        }
        let wal_dir = crash_torn.path().join(WAL_SHARDS_DIR_NAME);
        if wal_dir.is_dir() {
            for entry in fs::read_dir(&wal_dir).expect("read wal_shards").flatten() {
                let p = entry.path();
                if p.is_file() {
                    let mut f = OpenOptions::new().append(true).open(&p).expect("open wal");
                    f.write_all(&[0xBA, 0xAD, 0xF0, 0x0D])
                        .expect("append torn wal tail");
                }
            }
        }
    }

    for (label, path) in [
        ("crash-uncompacted", crash_clean.path()),
        ("crash-torn-tail", crash_torn.path()),
    ] {
        let recovered =
            NormaStore::open(StoreConfig::new(path).with_durability(DurabilityMode::BulkIngest))
                .expect("reopen crashed 50k store");
        let doc = recovered.doctor().expect("doctor after 50k reopen");
        assert!(
            doc.healthy
                && doc.segment_integrity_ok
                && doc.event_chain.valid
                && doc.projection_parity_ok,
            "{label}: doctor unhealthy after 50k reopen: {doc:?}"
        );

        let atoms = recovered
            .list_all_atoms_in_space(SPACE_ID)
            .expect("list 50k atoms");
        assert_eq!(
            atoms.len(),
            TOTAL_ATOMS,
            "{label}: expected 0 lost atoms out of {TOTAL_ATOMS}, got {}",
            atoms.len()
        );

        // Spot-check recall at start, middle, and tail of corpus.
        for probe in ["svc_00000", "svc_25000", "svc_49999"] {
            let rec = recovered
                .recall(&RecallRequest::new(SPACE_ID, probe))
                .expect("recall probe");
            assert!(
                !rec.hits.is_empty(),
                "{label}: recall missing probe {probe}"
            );
        }

        // Compact after crash recovery and confirm clean readonly reopen.
        recovered
            .refresh_snapshot()
            .expect("compact recovered 50k store");
        let doc_post = recovered.doctor().expect("doctor post compact");
        assert!(
            doc_post.healthy
                && doc_post.persisted_wal_bytes == 0
                && doc_post.pending_wal_bytes == 0,
            "{label}: post-compact doctor unhealthy: {doc_post:?}"
        );
        drop(recovered);

        let ro = NormaStore::open_readonly_dir(path).expect("reopen readonly 50k");
        assert_eq!(
            ro.list_all_atoms_in_space(SPACE_ID)
                .expect("list readonly")
                .len(),
            TOTAL_ATOMS
        );
        let doc_ro = ro.doctor().expect("doctor readonly");
        assert!(
            doc_ro.healthy && doc_ro.persisted_wal_bytes == 0 && doc_ro.pending_wal_bytes == 0,
            "{label}: readonly doctor unhealthy: {doc_ro:?}"
        );
    }
}

fn read_proc_status_kib(key: &str) -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|txt| {
            txt.lines().find_map(|line| {
                let rest = line.strip_prefix(key)?;
                rest.split_whitespace().next()?.parse::<u64>().ok()
            })
        })
        .unwrap_or(0)
}

#[test]
#[ignore = "manual isolated-process throughput & RSS benchmark for Wave 3"]
fn wave3_50k_throughput_and_rss_benchmark() {
    const TOTAL_ATOMS: usize = 50_000;
    const CHUNK_SIZE: usize = 5_000;
    const SPACE_ID: &str = "bench_50k_single";

    let arm = std::env::var("NORMA_WAVE3_BENCH_ARM").unwrap_or_else(|_| "bulk_32_64".to_owned());
    let dir = TempDirGuard::new(&format!("wave3_bench_{arm}")).expect("bench tempdir");

    let t0 = Instant::now();
    let (ingest_ms, peak_rss_after_ingest_mib, checkpoints, wal_bytes) = match arm.as_str() {
        "normal_2m" => {
            let store = NormaStore::open(
                StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal),
            )
            .expect("open normal_2m");
            let rep = store
                .ingest_batch_chunked(
                    (0..TOTAL_ATOMS).map(|i| make_bulk_atom(SPACE_ID, i)),
                    CHUNK_SIZE,
                )
                .expect("ingest normal_2m");
            assert_eq!(rep.atoms_inserted, TOTAL_ATOMS as u64);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let peak = read_proc_status_kib("VmHWM:") as f64 / 1024.0;
            let doc = store.doctor().expect("doctor");
            assert!(doc.healthy);
            (ms, peak, 0u64, doc.persisted_wal_bytes)
        }
        "bulk_32_64" => {
            let store = NormaStore::open(
                StoreConfig::new(dir.path()).with_durability(DurabilityMode::BulkIngest),
            )
            .expect("open bulk_32_64");
            let rep = store
                .ingest_batch_chunked(
                    (0..TOTAL_ATOMS).map(|i| make_bulk_atom(SPACE_ID, i)),
                    CHUNK_SIZE,
                )
                .expect("ingest bulk_32_64");
            assert_eq!(rep.atoms_inserted, TOTAL_ATOMS as u64);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let peak = read_proc_status_kib("VmHWM:") as f64 / 1024.0;
            let doc = store.doctor().expect("doctor");
            assert!(doc.healthy);
            (ms, peak, 0u64, doc.persisted_wal_bytes)
        }
        "engine_normal_2m" | "engine_normal_8m" | "engine_bulk_32_64" => {
            let cfg = match arm.as_str() {
                "engine_normal_2m" => NativeDbConfig {
                    wal_checkpoint_threshold_bytes: 2 * 1024 * 1024,
                    wal_ring_file_bytes: 4 * 1024 * 1024,
                    durability: EngineDurabilityMode::HostDurable,
                    ..NativeDbConfig::default()
                },
                "engine_normal_8m" => NativeDbConfig {
                    wal_checkpoint_threshold_bytes: 8 * 1024 * 1024,
                    wal_ring_file_bytes: 16 * 1024 * 1024,
                    durability: EngineDurabilityMode::HostDurable,
                    ..NativeDbConfig::default()
                },
                _ => NativeDbConfig {
                    wal_checkpoint_threshold_bytes: 32 * 1024 * 1024,
                    wal_ring_file_bytes: 64 * 1024 * 1024,
                    durability: EngineDurabilityMode::BulkIngest,
                    ..NativeDbConfig::default()
                },
            };
            let db = NativeDb::open(dir.path(), cfg).expect("open engine bench");
            for chunk_start in (0..TOTAL_ATOMS).step_by(CHUNK_SIZE) {
                let chunk_end = (chunk_start + CHUNK_SIZE).min(TOTAL_ATOMS);
                let reqs: Vec<EngineAssertRequest> = (chunk_start..chunk_end)
                    .map(|i| make_engine_req(SPACE_ID, i))
                    .collect();
                let res = db.assert_atoms_batch(reqs).expect("assert_atoms_batch");
                assert!(res.iter().all(Result::is_ok));
            }
            db.flush_wal().expect("flush_wal");
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let peak = read_proc_status_kib("VmHWM:") as f64 / 1024.0;
            let st = db.stats();
            (ms, peak, st.checkpoints_completed, st.wal_bytes)
        }
        other => panic!("unknown NORMA_WAVE3_BENCH_ARM: {other}"),
    };
    let atoms_per_sec = (TOTAL_ATOMS as f64) / (ingest_ms / 1000.0);
    let vm_rss_mib = read_proc_status_kib("VmRSS:") as f64 / 1024.0;
    println!(
        "WAVE3_BENCH arm={arm} atoms={TOTAL_ATOMS} wall_ms={ingest_ms:.2} atoms_per_sec={atoms_per_sec:.1} peak_rss_mib={peak_rss_after_ingest_mib:.2} cur_rss_mib={vm_rss_mib:.2} checkpoints={checkpoints} wal_bytes={wal_bytes}"
    );
}

#[test]
fn bulk_ingest_b1_skips_implicit_soa_meta_rebuilds_across_batches() {
    let dir = TempDirGuard::new("wave5_b1_no_soa_rebuild").expect("tempdir");
    let store =
        NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::BulkIngest))
            .expect("open bulk-ingest store");
    let space = "b1_single_space";

    let before_ingest = store.soa_meta_rebuild_count();
    let ckpts_before = store.checkpoints_completed();
    // 10 consecutive batches into the same space, each containing alias-like values
    // ("is also known as") that mark `space.soa.meta.dirty = true` on write.
    for batch_idx in 0..10usize {
        let mut items = Vec::with_capacity(64);
        for j in 0..64usize {
            let idx = batch_idx * 64 + j;
            let mut inp = BulkAtomInput::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("doc:{batch_idx}"),
                    slot: if j == 0 {
                        "alias".to_owned()
                    } else {
                        format!("c{j}")
                    },
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!(
                        "Project Orion{idx} is also known as Codename{idx} in batch {batch_idx}"
                    )),
                },
                WitnessKind::ToolReceipt,
            );
            inp.evidence_ref = format!("b1:{batch_idx}:{j}");
            inp.actor_harness = "b1_test".to_owned();
            inp.actor_agent = "b1_agent".to_owned();
            inp.session_id = format!("s{batch_idx}");
            inp.now_ms = Some(1_700_000_000_000 + idx as i64);
            inp.custom_atom_id = Some(format!("b1_atom_{idx:05}"));
            items.push(BulkIngestItem::Atom(Box::new(inp)));
        }
        let rep = store.ingest_batch(items).expect("ingest_batch");
        assert_eq!(rep.atoms_inserted, 64);
    }
    let after_ingest = store.soa_meta_rebuild_count();
    let ckpts = store.checkpoints_completed();
    assert_eq!(
        ckpts, ckpts_before,
        "test fixture should stay below 32 MiB WAL checkpoint threshold"
    );
    assert_eq!(
        after_ingest, before_ingest,
        "multi-batch bulk ingest must not trigger implicit SOA metadata rebuilds via preflight/contested read paths"
    );

    // First recall on the dirty space should trigger metadata rebuild exactly once;
    // second recall must reuse the fresh metadata with 0 additional rebuilds.
    let mut rreq = RecallRequest::new(space, "Codename500");
    rreq.limit = 8;
    let first = store.recall(&rreq).expect("first recall");
    assert!(!first.hits.is_empty());
    let after_first_recall = store.soa_meta_rebuild_count();
    assert_eq!(
        after_first_recall,
        after_ingest + 1,
        "first recall after dirty bulk ingest should rebuild SOA metadata once"
    );
    let second = store.recall(&rreq).expect("second recall");
    assert!(!second.hits.is_empty());
    assert_eq!(
        store.soa_meta_rebuild_count(),
        after_first_recall,
        "subsequent recall must not rebuild SOA metadata again"
    );
}
