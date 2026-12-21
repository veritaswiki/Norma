use std::fs;
use std::panic::catch_unwind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use norma_core::compact_codec::{
    compress_frame, decode_cas_manifest, decode_compact_json, decode_pack_ref, decompress_frame,
    encode_cas_manifest, encode_compact_json, encode_pack_ref, read_u32_leb128, read_u64_leb128,
    write_u32_leb128, write_u64_leb128,
};
use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::{
    AssertRequest, CompileRequest, NormaStore, PutBlobRequest, RecallRequest, StoreConfig,
};

use crate::eval_json as json;

use crate::harness::{DeterministicRng, GateOutcome, GateResult, TempWorkDir, execute_gate};

const FUZZ_CASES: usize = 320;
const LINEAR_WRITERS: usize = 4;
const LINEAR_READERS: usize = 2;
const WRITES_PER_THREAD: usize = 24;

fn run_codec_fuzz_phase(rng: &mut DeterministicRng) -> Result<(usize, usize), String> {
    let sample_payload = b"norma-v5-chaos-payload-deterministic-zero-embed-0123456789abcdef";
    let valid_frame = compress_frame(sample_payload);
    let valid_pack = encode_pack_ref([0x5Au8; 32], 128, 64);
    let valid_manifest = encode_cas_manifest(64, &[([0xA5u8; 32], 64)]);
    let valid_json = encode_compact_json(r#"{"k":"norma","v":19420}"#);

    if decompress_frame(&valid_frame)
        .map_err(|e| format!("valid frame roundtrip: {e}"))?
        .as_ref()
        != sample_payload.as_slice()
    {
        return Err("valid NCZ1 roundtrip mismatch".to_string());
    }
    if decode_pack_ref(&valid_pack)
        .map_err(|e| format!("valid pack roundtrip: {e}"))?
        .is_none()
    {
        return Err("valid NCP1 roundtrip missing".to_string());
    }
    if decode_cas_manifest(&valid_manifest)
        .map_err(|e| format!("valid manifest roundtrip: {e}"))?
        .is_none()
    {
        return Err("valid NCC1 roundtrip missing".to_string());
    }
    if decode_compact_json(&valid_json)
        .map_err(|e| format!("valid compact json roundtrip: {e}"))?
        .as_ref()
        != r#"{"k":"norma","v":19420}"#
    {
        return Err("valid compact json roundtrip mismatch".to_string());
    }

    let mut panics = 0usize;
    for case in 0..FUZZ_CASES {
        let len = usize::try_from(rng.next_u64() % 256).unwrap_or(0);
        let mut buf = Vec::with_capacity(len.saturating_add(4));
        match case % 6 {
            0 => buf.extend_from_slice(b"NCZ1"),
            1 => buf.extend_from_slice(b"NCC1"),
            2 => buf.extend_from_slice(b"NCP1"),
            3 => {
                buf.extend_from_slice(valid_frame.get(..valid_frame.len().min(len)).unwrap_or(&[]))
            }
            4 => buf.extend_from_slice(
                valid_manifest
                    .get(..valid_manifest.len().min(len))
                    .unwrap_or(&[]),
            ),
            _ => {}
        }
        while buf.len() < len {
            buf.push((rng.next_u64() & 0xFF) as u8);
        }
        if !buf.is_empty() {
            let flip_idx = usize::try_from(rng.next_u64()).unwrap_or(0) % buf.len();
            if let Some(slot) = buf.get_mut(flip_idx) {
                *slot ^= 0xFF;
            }
        }
        let s_input = format!("NCZ1:{}", rng.alnum(len.min(64)));
        let res = catch_unwind(|| {
            let _ = decompress_frame(&buf);
            let _ = decode_cas_manifest(&buf);
            let _ = decode_pack_ref(&buf);
            let _ = decode_compact_json(&s_input);
            let mut p1 = 0usize;
            let _ = read_u64_leb128(&buf, &mut p1);
            let mut p2 = 0usize;
            let _ = read_u32_leb128(&buf, &mut p2);
        });
        if res.is_err() {
            panics = panics.saturating_add(1);
        }
    }

    let mut leb_buf = Vec::new();
    for v in [0u64, 1, 127, 128, 16_384, u64::from(u32::MAX), u64::MAX] {
        leb_buf.clear();
        write_u64_leb128(&mut leb_buf, v);
        let mut pos = 0usize;
        if read_u64_leb128(&leb_buf, &mut pos) != Some(v) || pos != leb_buf.len() {
            return Err(format!("u64 leb128 roundtrip failed for {v}"));
        }
    }
    for v in [0u32, 1, 127, 128, u32::MAX] {
        leb_buf.clear();
        write_u32_leb128(&mut leb_buf, v);
        let mut pos = 0usize;
        if read_u32_leb128(&leb_buf, &mut pos) != Some(v) || pos != leb_buf.len() {
            return Err(format!("u32 leb128 roundtrip failed for {v}"));
        }
    }

    Ok((FUZZ_CASES, panics))
}

fn run_crash_recovery_phase() -> Result<(usize, usize), String> {
    let dir = TempWorkDir::new("g22-crash")?;
    let data_dir = dir.path().join("store");
    let db_path = data_dir.join(norma_store::config::NMG1_SEGMENT_FILE);
    let wal_path = norma_store::sidecar_wal_path(&db_path);
    let aux_path = data_dir.join(norma_store::config::NMG1_AUX_FILE);
    let mut expected_ids = Vec::with_capacity(16);

    {
        let store = NormaStore::open(StoreConfig::new(&data_dir))
            .map_err(|e| format!("open initial store: {e}"))?;
        let blob = store
            .put_blob(PutBlobRequest {
                space_id: "g22-chaos".to_string(),
                kind: BlobKind::TextUtf8,
                hint: "g22_atomic_blob".to_string(),
                data: b"atomic_recovery_blob_payload_v5".to_vec(),
                actor_harness: "eval".to_string(),
                actor_agent: "g22".to_string(),
                session_id: "g22-s0".to_string(),
                now_ms: Some(1_700_000_000_000),
            })
            .map_err(|e| format!("put_blob: {e}"))?;
        for i in 0..16usize {
            let mut req = AssertRequest::new(
                "g22-chaos",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("svc:chaos_{i:02}"),
                    slot: "endpoint".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("node_{i:02}_sentinel")),
                },
                WitnessKind::ToolReceipt,
            );
            if i == 0 {
                req.deref_blobs = vec![blob.blob_id.clone()];
            }
            let r = store
                .assert_atom(req)
                .map_err(|e| format!("assert {i}: {e}"))?;
            expected_ids.push(r.atom.atom_id);
        }
    }

    let original_seg = fs::read(&db_path)
        .map_err(|e| format!("read initial segment '{}': {e}", db_path.display()))?;
    if original_seg.len() < 64 {
        return Err("initial NMG1 segment unexpectedly short".to_string());
    }

    let scenarios: [&str; 4] = [
        "zero_byte_wal",
        "truncated_wal_tail",
        "corrupt_aux_sidecar",
        "orphan_tmp_and_wal_garbage",
    ];
    let mut recovered = 0usize;
    for (idx, label) in scenarios.iter().enumerate() {
        match idx {
            0 => fs::write(&wal_path, b"").map_err(|e| format!("{label}: {e}"))?,
            1 => fs::write(&wal_path, b"NMW1\x01\x02\x03").map_err(|e| format!("{label}: {e}"))?,
            2 => fs::write(&aux_path, b"BADAUX").map_err(|e| format!("{label}: {e}"))?,
            _ => {
                let orphan = data_dir.join(".nmg1.seg.999999.0.tmp");
                fs::write(&orphan, b"partial-write-crash").map_err(|e| format!("{label}: {e}"))?;
                fs::write(&wal_path, b"\xFF\xFE\xFD\xFC").map_err(|e| format!("{label}: {e}"))?;
            }
        }
        let _ = norma_store::ensure_file_0600(&wal_path);
        if aux_path.exists() {
            let _ = norma_store::ensure_file_0600(&aux_path);
        }

        let store = NormaStore::open(StoreConfig::new(&data_dir))
            .map_err(|e| format!("reopen after {label}: {e}"))?;
        let doc = store.doctor().map_err(|e| format!("doctor {label}: {e}"))?;
        if !doc.healthy || !doc.permissions_ok {
            return Err(format!("doctor unhealthy after {label}: {:?}", doc.issues));
        }
        let rec = store
            .recall(&RecallRequest::new("g22-chaos", "sentinel"))
            .map_err(|e| format!("recall after {label}: {e}"))?;
        if rec.hits.len() < expected_ids.len() {
            return Err(format!(
                "lost atoms after {label}: got {} expected {}",
                rec.hits.len(),
                expected_ids.len()
            ));
        }
        recovered = recovered.saturating_add(1);
    }

    Ok((scenarios.len(), recovered))
}

fn run_linearizability_phase() -> Result<(usize, usize, usize), String> {
    let dir = TempWorkDir::new("g22-linear")?;
    let store = Arc::new(
        NormaStore::open(StoreConfig::new(dir.path().join("store")))
            .map_err(|e| format!("open linear store: {e}"))?,
    );
    let seed_atom = store
        .assert_atom(AssertRequest::new(
            "g22-lin",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:shared_counter".to_string(),
                slot: "epoch".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Int(0),
            },
            WitnessKind::ToolReceipt,
        ))
        .map_err(|e| format!("seed shared slot: {e}"))?;
    let shared_id = Arc::new(seed_atom.atom.atom_id);

    let total_threads = LINEAR_WRITERS + LINEAR_READERS;
    let barrier = Arc::new(Barrier::new(total_threads));
    let committed_unique = Arc::new(AtomicUsize::new(0));
    let cas_commits = Arc::new(AtomicUsize::new(0));
    let read_ops = Arc::new(AtomicUsize::new(0));
    let thread_panics = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(total_threads);
    for wid in 0..LINEAR_WRITERS {
        let st = Arc::clone(&store);
        let bar = Arc::clone(&barrier);
        let uniq = Arc::clone(&committed_unique);
        let cas_ok = Arc::clone(&cas_commits);
        let shared = Arc::clone(&shared_id);
        let panics = Arc::clone(&thread_panics);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            let res = catch_unwind(std::panic::AssertUnwindSafe(|| {
                for step in 0..WRITES_PER_THREAD {
                    let req = AssertRequest::new(
                        "g22-lin",
                        ScopeKey::global(),
                        AtomKind::State {
                            subject: format!("svc:w{wid}_item_{step:02}"),
                            slot: "val".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Int(i64::try_from(wid * 100 + step).unwrap_or(0)),
                        },
                        WitnessKind::ToolReceipt,
                    );
                    if st.assert_atom(req).is_ok() {
                        uniq.fetch_add(1, Ordering::Relaxed);
                    }

                    if let Ok(Some(cur)) = st.get_atom(&shared) {
                        let mut cas_req = AssertRequest::new(
                            "g22-lin",
                            ScopeKey::global(),
                            AtomKind::State {
                                subject: "svc:shared_counter".to_string(),
                                slot: "epoch".to_string(),
                                cardinality: Cardinality::Single,
                                value: AtomValue::Int(
                                    i64::try_from(cur.revision.saturating_add(1)).unwrap_or(1),
                                ),
                            },
                            WitnessKind::ToolReceipt,
                        );
                        cas_req.update_atom_id = Some(shared.as_str().to_owned());
                        cas_req.expected_rev = Some(cur.revision);
                        if st.assert_atom(cas_req).is_ok() {
                            cas_ok.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }));
            if res.is_err() {
                panics.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    for rid in 0..LINEAR_READERS {
        let st = Arc::clone(&store);
        let bar = Arc::clone(&barrier);
        let reads = Arc::clone(&read_ops);
        let panics = Arc::clone(&thread_panics);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            let res = catch_unwind(std::panic::AssertUnwindSafe(|| {
                for step in 0..WRITES_PER_THREAD {
                    let _ = st.recall(&RecallRequest::new("g22-lin", "shared_counter"));
                    let mut creq = CompileRequest::new("g22-lin");
                    creq.query = format!("w{} item", step % LINEAR_WRITERS);
                    let _ = st.compile(creq);
                    if rid == 0 && step % 8 == 0 {
                        let _ = st.refresh_snapshot();
                    }
                    reads.fetch_add(1, Ordering::Relaxed);
                }
            }));
            if res.is_err() {
                panics.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    for h in handles {
        if h.join().is_err() {
            thread_panics.fetch_add(1, Ordering::Relaxed);
        }
    }

    let panics = thread_panics.load(Ordering::Relaxed);
    if panics > 0 {
        return Err(format!(
            "linearizability chaos saw {panics} thread panic(s)"
        ));
    }

    let doc = store
        .doctor()
        .map_err(|e| format!("post-chaos doctor: {e}"))?;
    if !doc.healthy || !doc.permissions_ok {
        return Err(format!("post-chaos doctor unhealthy: {:?}", doc.issues));
    }

    let expected_unique = LINEAR_WRITERS * WRITES_PER_THREAD;
    let got_unique = committed_unique.load(Ordering::Relaxed);
    if got_unique != expected_unique {
        return Err(format!(
            "unique committed writes mismatch: got {got_unique} expected {expected_unique}"
        ));
    }

    let final_shared = store
        .get_atom(&shared_id)
        .map_err(|e| format!("read final shared atom: {e}"))?
        .ok_or_else(|| "shared atom missing".to_string())?;
    let expected_rev =
        1u64.saturating_add(u64::try_from(cas_commits.load(Ordering::Relaxed)).unwrap_or(0));
    if final_shared.revision != expected_rev {
        return Err(format!(
            "CAS revision drift: got {} expected {expected_rev}",
            final_shared.revision
        ));
    }

    Ok((
        got_unique,
        cas_commits.load(Ordering::Relaxed),
        read_ops.load(Ordering::Relaxed),
    ))
}

pub fn run_g22() -> GateResult {
    execute_gate(
        "G22",
        "Crash, Fuzz & Linearizability Chaos Resilience",
        || {
            let mut rng = DeterministicRng::for_gate(22);
            let (fuzz_cases, fuzz_panics) = run_codec_fuzz_phase(&mut rng)?;
            let (crash_total, crash_recovered) = run_crash_recovery_phase()?;
            let (unique_writes, cas_commits, read_ops) = run_linearizability_phase()?;
            let passed = fuzz_panics == 0 && crash_recovered == crash_total;
            let metrics = json!({
                "fuzz_cases": fuzz_cases,
                "fuzz_panics": fuzz_panics,
                "crash_scenarios": crash_total,
                "crash_recovered": crash_recovered,
                "linear_unique_writes": unique_writes,
                "linear_cas_commits": cas_commits,
                "linear_read_ops": read_ops
            });
            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "0 panics across {fuzz_cases} fuzz inputs, {crash_recovered}/{crash_total} atomic crash recoveries, {unique_writes} linear writes + {cas_commits} CAS commits"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "chaos failure: fuzz_panics={fuzz_panics}, crash_recovered={crash_recovered}/{crash_total}"
                    ),
                ))
            }
        },
    )
}
