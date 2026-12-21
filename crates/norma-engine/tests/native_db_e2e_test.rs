#![forbid(unsafe_code)]

use std::fs;
use std::sync::Arc;
use std::time::Instant;

use norma_core::{
    AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, OutcomeVerdict, ScopeKey,
    WitnessKind,
};
use norma_engine::NativeDb;
use norma_engine::epistemic::{
    AssertRequest, EpistemicResult, FeedbackRequest, TransitionAction, TransitionRequest,
};
use norma_engine::frame_store::FrameRecord;
use norma_engine::fs_perm::check_permissions;
use norma_engine::graph_recall::RecallConfig;
use norma_engine::native_db::NativeDbConfig;
use norma_engine::wal::{WAL_CHECKPOINT_THRESHOLD_BYTES, encode_wal_frame};

fn state_req(
    space_id: &str,
    session_id: &str,
    subject: &str,
    slot: &str,
    value: &str,
    witness: WitnessKind,
) -> AssertRequest {
    let mut req = AssertRequest::new(
        space_id,
        ScopeKey {
            workspace: Some("ws-norma".into()),
            repo: Some("norma".into()),
            task: None,
            session: Some(session_id.into()),
        },
        AtomKind::State {
            subject: subject.into(),
            slot: slot.into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Sym(value.into()),
        },
        witness,
    );
    req.session_id = session_id.into();
    req.evidence_ref = format!("ev:{space_id}:{subject}:{slot}");
    req
}

#[test]
fn multi_space_lazy_materialization_and_cold_open_latency() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-lazy");

    let db = NativeDb::open(&data_dir, NativeDbConfig::default())?;
    check_permissions(&data_dir)?;

    let mut sample_atom_sp3 = String::new();
    let mut sample_atom_sp7 = String::new();

    for sp_idx in 0..16usize {
        let sp = format!("space-{sp_idx:02}");
        let mut batch = Vec::with_capacity(200);
        for i in 0..200usize {
            let req = state_req(
                &sp,
                &format!("sess-{}", i % 4),
                &format!("service_{sp_idx:02}_{i:03}"),
                "deployed_region",
                &format!("region_{}_{}", sp_idx, i % 10),
                WitnessKind::ToolReceipt,
            );
            batch.push(req);
        }
        let responses = db.assert_atoms_batch(batch)?;
        assert_eq!(responses.len(), 200);
        for (i, res) in responses.into_iter().enumerate() {
            let r = res?;
            if sp_idx == 3 && i == 42 {
                sample_atom_sp3 = r.atom.atom_id;
            } else if sp_idx == 7 && i == 99 {
                sample_atom_sp7 = r.atom.atom_id;
            }
        }
        assert!(
            db.wal_bytes() <= WAL_CHECKPOINT_THRESHOLD_BYTES,
            "WAL exceeded 256 KiB steady-state bound: {}",
            db.wal_bytes()
        );
    }

    let ckpt = db.checkpoint_compact()?;
    assert_eq!(ckpt.spaces_written, 16);
    assert_eq!(db.wal_bytes(), 0);
    assert_eq!(db.total_spaces_count(), 16);

    check_permissions(&data_dir)?;
    check_permissions(&data_dir.join("nmg1.seg"))?;
    check_permissions(&data_dir.join("global_seq.wal"))?;
    check_permissions(&data_dir.join("wal_shards"))?;
    check_permissions(&data_dir.join("nmg1.meta"))?;
    drop(db);

    let t_open = Instant::now();
    let reopened = NativeDb::open(&data_dir, NativeDbConfig::default())?;
    let cold_open_us = t_open.elapsed().as_micros();

    assert_eq!(reopened.total_spaces_count(), 16);
    assert_eq!(reopened.materialized_spaces_count(), 0);

    let summaries = reopened.list_spaces_summary()?;
    assert_eq!(summaries.len(), 16);
    assert!(summaries.iter().all(|s| s.active_atom_count == 200));
    assert_eq!(reopened.materialized_spaces_count(), 0);

    let t_q1 = Instant::now();
    let active_sp7 = reopened.list_active_atoms("space-07", 500)?;
    let q1_us = t_q1.elapsed().as_micros();
    assert_eq!(active_sp7.len(), 200);
    assert_eq!(reopened.materialized_spaces_count(), 1);

    let hits = reopened.recall_space("space-07", "service_07_099", &RecallConfig::default())?;
    assert!(!hits.is_empty());
    assert_eq!(hits[0].atom.atom_id, sample_atom_sp7);
    assert_eq!(reopened.materialized_spaces_count(), 1);

    let sp3_atom = reopened.get_atom(&sample_atom_sp3)?;
    assert!(sp3_atom.is_some());
    assert_eq!(reopened.materialized_spaces_count(), 2);

    println!(
        "[nmg1-nativedb] 16x200 lazy open: cold_open={}us, first_space_load={}us, materialized_after_1_space=1, seg_bytes={}",
        cold_open_us, q1_us, ckpt.segment_bytes
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            cold_open_us <= 2_500,
            "cold_open regression: {}us > 2500us",
            cold_open_us
        );
        assert!(
            q1_us <= 5_000,
            "first_space_load regression: {}us > 5000us",
            q1_us
        );
        assert!(
            ckpt.segment_bytes <= 256 * 1024,
            "segment compression regression: {}B > 256 KiB",
            ckpt.segment_bytes
        );
    }
    Ok(())
}

#[test]
fn wal_crash_recovery_corrupt_tail_healing() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-crash");
    let cfg = NativeDbConfig {
        wal_checkpoint_threshold_bytes: WAL_CHECKPOINT_THRESHOLD_BYTES,
        ..NativeDbConfig::default()
    };

    let db = NativeDb::open(&data_dir, cfg.clone())?;
    let base_resp = db.assert_atom(state_req(
        "crash-sp",
        "s0",
        "cluster_alpha",
        "status",
        "healthy",
        WitnessKind::ToolReceipt,
    ))?;
    let _ = db.checkpoint_compact()?;

    let mut wal_atom_ids = Vec::new();
    for i in 0..25usize {
        let resp = db.assert_atom(state_req(
            "crash-sp",
            "s1",
            &format!("node_{i:02}"),
            "role",
            "worker",
            WitnessKind::TestPass,
        ))?;
        wal_atom_ids.push(resp.atom.atom_id);
    }
    let blob_id = db.put_blob(
        "crash-sp",
        b"crash-safe-blob-payload-ncz1-compressible-data",
    )?;
    db.record_frame(FrameRecord {
        frame_id: "frame-crash-1".into(),
        space_id: "crash-sp".into(),
        session_id: "s1".into(),
        epoch_num: 1,
        epoch_base_seq: 1,
        read_seq: 26,
        prefix_hash: "ph-crash".into(),
        pinned_atoms: vec![(base_resp.atom.atom_id.clone(), 1)],
        delta_exposed: vec![wal_atom_ids[0].clone()],
        used_tokens: 120,
        budget_tokens: 4000,
        created_at_ms: 1_700_000_000_000,
        expires_at_ms: 1_700_003_600_000,
    })?;
    assert!(db.wal_bytes() > 0);
    let _ = db.assert_atom(state_req(
        "crash-sp",
        "s1",
        "torn_victim",
        "state",
        "transient",
        WitnessKind::TestPass,
    ))?;
    drop(db);

    let (wal_path, mut g0_bytes, active_start, active_len) =
        fs::read_dir(data_dir.join("wal_shards"))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("wal"))
            .filter_map(|p| {
                let bytes = fs::read(&p).ok()?;
                if bytes.len() < 64 {
                    return None;
                }
                let a_start = u64::from_le_bytes(bytes[24..32].try_into().ok()?) as usize;
                let a_len = u64::from_le_bytes(bytes[32..40].try_into().ok()?) as usize;
                Some((p, bytes, a_start, a_len))
            })
            .max_by_key(|x| x.3)
            .expect("crash-sp active wal shard present");
    assert!(active_len > 64);
    let corrupt_pos = active_start + active_len - 1;
    g0_bytes[corrupt_pos] ^= 0xFF;
    fs::write(&wal_path, &g0_bytes)?;

    let recovered = NativeDb::open(&data_dir, cfg.clone())?;
    assert!(recovered.stats().wal_recovery_truncated_bytes > 0);
    assert!(recovered.get_atom(&base_resp.atom.atom_id)?.is_some());
    for aid in &wal_atom_ids {
        assert!(
            recovered.get_atom(aid)?.is_some(),
            "missing recovered atom {aid}"
        );
    }
    assert_eq!(
        recovered.get_blob(Some("crash-sp"), &blob_id)?,
        Some(b"crash-safe-blob-payload-ncz1-compressible-data".to_vec())
    );
    assert_eq!(
        recovered.frame_space_id("frame-crash-1")?,
        Some("crash-sp".into())
    );
    assert!(recovered.get_frame("frame-crash-1")?.is_some());

    let post_crash = recovered.assert_atom(state_req(
        "crash-sp",
        "s2",
        "post_recovery_node",
        "state",
        "online",
        WitnessKind::ToolReceipt,
    ))?;
    assert!(recovered.get_atom(&post_crash.atom.atom_id)?.is_some());
    let _ = recovered.checkpoint_compact()?;
    let doctor = recovered.doctor_check()?;
    assert!(doctor.healthy, "doctor issues: {:?}", doctor.issues);

    let mut flipped_frame = Vec::new();
    encode_wal_frame(
        recovered.stats().last_checkpoint_seq + 1,
        1,
        0,
        b"corrupted-checksum-payload",
        &mut flipped_frame,
    )?;
    if let Some(last) = flipped_frame.last_mut() {
        *last ^= 0xFF;
    }
    drop(recovered);
    fs::write(&wal_path, &flipped_frame)?;
    let healed = NativeDb::open(&data_dir, cfg)?;
    assert_eq!(
        healed.stats().wal_recovery_truncated_bytes,
        flipped_frame.len() as u64
    );
    assert_eq!(healed.list_active_atoms("crash-sp", 100)?.len(), 27);
    assert!(healed.doctor_check()?.healthy);
    Ok(())
}

#[test]
fn epistemic_hypergraph_turn_chain_blob_backup_jsonl_merkle_roundtrip() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-full");
    let db = NativeDb::open_default(&data_dir)?;

    let kept_blob = db.put_blob("eng", b"alpha-beta-gamma-delta-epsilon-zeta-eta-theta")?;
    let dup_blob = db.put_blob("other", b"alpha-beta-gamma-delta-epsilon-zeta-eta-theta")?;
    assert_eq!(kept_blob, dup_blob);
    let orphan_blob = db.put_blob("eng", b"unreferenced-orphan-blob-to-sweep")?;
    assert!(db.blob_exists(&kept_blob));
    assert!(db.blob_exists(&orphan_blob));

    let slice = db
        .get_blob_slice(Some("reader-sp"), &kept_blob, 6, 10)?
        .expect("slice present");
    assert_eq!(slice.data, b"beta-gamma");
    assert!(slice.truncated);
    let meta = db.blob_meta(&kept_blob).expect("blob meta");
    assert!(meta.spaces.contains("eng"));
    assert!(meta.spaces.contains("other"));
    assert!(meta.spaces.contains("reader-sp"));

    let mut hyp_req = state_req(
        "eng",
        "sess-a",
        "alice",
        "member_of",
        "team_legacy",
        WitnessKind::ModelAssertion,
    );
    hyp_req.deref_blobs = vec![kept_blob.clone()];
    let hyp = db.assert_atom(hyp_req)?;
    assert_eq!(hyp.atom.tier, EpistemicTier::E0Hypothesis);
    assert_eq!(hyp.atom.status, LifecycleState::Quarantine);

    let promoted = db.transition_atom(TransitionRequest {
        space_id: String::new(),
        atom_id: hyp.atom.atom_id.clone(),
        expected_rev: Some(hyp.atom.revision),
        action: TransitionAction::Promote {
            target_tier: EpistemicTier::E2Verified,
        },
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: "ci:promote-1".into(),
        reason: Some("verified by CI".into()),
        actor_harness: "test".into(),
        actor_agent: "agent".into(),
        session_id: "sess-a".into(),
        read_cut_seq: hyp.event_seq,
        causal_parents: vec![hyp.event_seq],
        now_ms: None,
    })?;
    assert_eq!(promoted.atom.status, LifecycleState::Active);
    assert_eq!(promoted.atom.tier, EpistemicTier::E2Verified);

    let mut overwrite_req = state_req(
        "eng",
        "sess-a",
        "alice",
        "member_of",
        "team_core",
        WitnessKind::PrincipalDirective,
    );
    overwrite_req.deref_blobs = vec![kept_blob.clone()];
    let r1 = db.assert_atom(overwrite_req)?;
    assert!(r1.superseded_ids.contains(&hyp.atom.atom_id));

    let r2 = db.assert_atom(state_req(
        "eng",
        "sess-a",
        "team_core",
        "hosted_in",
        "dc_zurich",
        WitnessKind::ToolReceipt,
    ))?;
    let r3 = db.assert_atom(state_req(
        "eng",
        "sess-a",
        "dc_zurich",
        "located_in",
        "eu_central",
        WitnessKind::ToolReceipt,
    ))?;
    let r4 = db.assert_atom(state_req(
        "eng",
        "sess-b",
        "bob",
        "owns",
        "billing_gateway",
        WitnessKind::ToolReceipt,
    ))?;
    let r5 = db.assert_atom(state_req(
        "eng",
        "sess-b",
        "billing_gateway",
        "runtime",
        "rust_native",
        WitnessKind::ToolReceipt,
    ))?;

    let chain = db
        .resolve_relation_chain("eng", "alice", &["member_of", "hosted_in", "located_in"])?
        .expect("3-hop chain");
    assert_eq!(chain.final_object, "eu_central");
    assert_eq!(chain.hops.len(), 3);
    assert_eq!(chain.hops[0].object, "team_core");

    db.add_hyperedge(
        "eng",
        &r1.atom.atom_id,
        "relates_to",
        &r3.atom.atom_id,
        60_000,
    )?;
    let recall_hits = db.recall_space("eng", "alice", &RecallConfig::default())?;
    let hit_ids: Vec<&str> = recall_hits
        .iter()
        .map(|h| h.atom.atom_id.as_str())
        .collect();
    assert!(hit_ids.contains(&r1.atom.atom_id.as_str()));
    assert!(
        hit_ids.contains(&r2.atom.atom_id.as_str()) || hit_ids.contains(&r3.atom.atom_id.as_str()),
        "expected multi-hop hyperedge diffusion from alice to team_core/dc_zurich: {hit_ids:?}"
    );
    assert!(
        !hit_ids.contains(&hyp.atom.atom_id.as_str()),
        "superseded atom must not appear in active recall"
    );

    let neighbors = db.turn_neighbors("eng", &r2.atom.atom_id, 1)?;
    let nb_ids: Vec<&str> = neighbors.iter().map(|a| a.atom_id.as_str()).collect();
    assert!(nb_ids.contains(&r1.atom.atom_id.as_str()));
    assert!(nb_ids.contains(&r3.atom.atom_id.as_str()));

    let rr = db.round_robin_sessions(
        "eng",
        &[
            (r1.atom.atom_id.clone(), 900),
            (r2.atom.atom_id.clone(), 850),
            (r3.atom.atom_id.clone(), 800),
            (r4.atom.atom_id.clone(), 700),
            (r5.atom.atom_id.clone(), 650),
        ],
        1,
        2,
    )?;
    assert_eq!(rr.len(), 2);
    assert_eq!(rr[0].0, r1.atom.atom_id);
    assert_eq!(rr[1].0, r4.atom.atom_id);

    let frame = FrameRecord {
        frame_id: "frame-eng-1".into(),
        space_id: "eng".into(),
        session_id: "sess-a".into(),
        epoch_num: 1,
        epoch_base_seq: 1,
        read_seq: r5.event_seq,
        prefix_hash: "prefix-1".into(),
        pinned_atoms: vec![(r1.atom.atom_id.clone(), r1.atom.revision)],
        delta_exposed: vec![r2.atom.atom_id.clone(), r3.atom.atom_id.clone()],
        used_tokens: 200,
        budget_tokens: 4000,
        created_at_ms: 1_700_000_000_000,
        expires_at_ms: 1_700_003_600_000,
    };
    db.record_frame(frame.clone())?;
    assert_eq!(
        db.latest_frame_for_session("eng", "sess-a")?
            .map(|f| f.frame_id),
        Some("frame-eng-1".into())
    );
    assert_eq!(db.frame_space_id("frame-eng-1")?, Some("eng".into()));

    let fb = db.apply_feedback(FeedbackRequest {
        frame_id: "frame-eng-1".into(),
        cited_atoms: vec![r1.atom.atom_id.clone()],
        verdict: OutcomeVerdict::VerifiedSuccess,
        evidence_ref: "test:ok".into(),
        actor_harness: "test".into(),
        actor_agent: "agent".into(),
        session_id: "sess-a".into(),
        now_ms: None,
    })?;
    assert_eq!(fb.cited_updated, vec![r1.atom.atom_id.clone()]);
    assert!(!fb.rent_charged.is_empty());

    let sweep = db.sweep_unreferenced_blobs()?;
    assert_eq!(sweep.swept_count, 1);
    assert_eq!(sweep.referenced_count, 1);
    assert!(db.blob_exists(&kept_blob));
    assert!(!db.blob_exists(&orphan_blob));

    let batch_atoms = db.get_atoms_batch(&[&r1.atom.atom_id, &r4.atom.atom_id])?;
    assert_eq!(batch_atoms.len(), 2);
    let evs = db.events_after(Some("eng"), 0, 50)?;
    assert!(evs.len() >= 7);

    assert!(db.verify_chain()?.valid);
    let parity = db.verify_projection_parity(None)?;
    assert!(
        parity.parity_ok,
        "parity mismatch: {:?}",
        parity.first_mismatch
    );
    let doctor = db.doctor_check()?;
    assert!(doctor.healthy, "doctor issues: {:?}", doctor.issues);

    let backup_dir = tmp.path().join("native-db-backup");
    let bak = db.backup_to(&backup_dir)?;
    assert!(bak.integrity_ok);
    let restored = NativeDb::open_default(&backup_dir)?;
    assert!(restored.verify_chain()?.valid);
    assert!(restored.verify_projection_parity(None)?.parity_ok);
    assert_eq!(
        restored
            .resolve_relation_chain("eng", "alice", &["member_of", "hosted_in", "located_in"])?
            .map(|c| c.final_object),
        Some("eu_central".into())
    );
    assert_eq!(
        restored.get_blob(Some("eng"), &kept_blob)?,
        Some(b"alpha-beta-gamma-delta-epsilon-zeta-eta-theta".to_vec())
    );

    let jsonl_path = tmp.path().join("export.jsonl");
    let exp = db.export_jsonl(&jsonl_path, None)?;
    assert!(exp.event_count >= 7);
    assert_eq!(exp.frame_count, 1);
    check_permissions(&jsonl_path)?;

    let imported_dir = tmp.path().join("native-db-imported");
    let imported_db = NativeDb::open_default(&imported_dir)?;
    let imp = imported_db.import_jsonl(&jsonl_path)?;
    assert!(imp.integrity_ok);
    assert_eq!(imp.active_merkle_root, exp.active_merkle_root);
    assert_eq!(imp.events_imported, exp.event_count);
    assert!(imported_db.verify_chain()?.valid);
    let imp_parity = imported_db.verify_projection_parity(None)?;
    assert!(
        imp_parity.parity_ok,
        "imported parity mismatch: {:?}",
        imp_parity.first_mismatch
    );
    assert_eq!(
        imported_db
            .resolve_relation_chain("eng", "alice", &["member_of", "hosted_in", "located_in"])?
            .map(|c| c.final_object),
        Some("eu_central".into())
    );
    Ok(())
}

#[test]
fn concurrent_readers_and_writers_thread_safety() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let db = Arc::new(NativeDb::open_default(tmp.path().join("native-db-mt"))?);

    for i in 0..40usize {
        let _ = db.assert_atom(state_req(
            "mt-space",
            "seed-sess",
            &format!("init_entity_{i:02}"),
            "kind",
            "service",
            WitnessKind::ToolReceipt,
        ))?;
    }
    let _ = db.checkpoint_compact()?;

    std::thread::scope(|s| {
        for w in 0..4usize {
            let db_w = Arc::clone(&db);
            s.spawn(move || {
                for j in 0..25usize {
                    let req = state_req(
                        "mt-space",
                        &format!("writer-{w}"),
                        &format!("mt_node_{w}_{j:02}"),
                        "status",
                        "active",
                        WitnessKind::TestPass,
                    );
                    assert!(db_w.assert_atom(req).is_ok());
                }
            });
        }
        for _r in 0..4usize {
            let db_r = Arc::clone(&db);
            s.spawn(move || {
                for _ in 0..30 {
                    let active = db_r.list_active_atoms("mt-space", 200);
                    assert!(active.is_ok());
                    let hits =
                        db_r.recall_space("mt-space", "init_entity_10", &RecallConfig::default());
                    assert!(hits.is_ok());
                    let _ = db_r.stats();
                }
            });
        }
    });

    assert_eq!(db.list_active_atoms("mt-space", 500)?.len(), 140);
    assert!(db.verify_chain()?.valid);
    assert!(db.verify_projection_parity(None)?.parity_ok);
    assert!(db.doctor_check()?.healthy);
    Ok(())
}

#[test]
fn release_mode_batch_ingest_and_warm_recall_throughput() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-perf");
    let db = NativeDb::open_default(&data_dir)?;

    let total_atoms = 2_000usize;
    let t_ingest = Instant::now();
    for sp_idx in 0..8usize {
        let sp = format!("perf-sp-{sp_idx:02}");
        let mut batch = Vec::with_capacity(250);
        for i in 0..250usize {
            batch.push(state_req(
                &sp,
                &format!("sess-{}", i % 8),
                &format!("component_{sp_idx}_{i:03}"),
                "tier_owner",
                &format!("squad_{}", i % 25),
                WitnessKind::ToolReceipt,
            ));
        }
        let res = db.assert_atoms_batch(batch)?;
        assert_eq!(res.len(), 250);
        assert!(res.into_iter().all(|r| r.is_ok()));
        assert!(db.wal_bytes() <= WAL_CHECKPOINT_THRESHOLD_BYTES);
    }
    let ingest_ms = t_ingest.elapsed().as_secs_f64() * 1000.0;
    let ckpt = db.checkpoint_compact()?;
    drop(db);

    let t_open = Instant::now();
    let reopened = NativeDb::open_default(&data_dir)?;
    let open_us = t_open.elapsed().as_micros();
    assert_eq!(reopened.materialized_spaces_count(), 0);
    assert_eq!(reopened.total_spaces_count(), 8);

    let cfg = RecallConfig::default();
    let warm_first = reopened.recall_space("perf-sp-03", "component_3_120", &cfg)?;
    assert!(!warm_first.is_empty());
    assert_eq!(reopened.materialized_spaces_count(), 1);

    let queries = 500usize;
    let mut recall_latencies_us = Vec::with_capacity(queries);
    let t_recall = Instant::now();
    for q in 0..queries {
        let query = format!("component_3_{:03}", q % 250);
        let t_one = Instant::now();
        let hits = reopened.recall_space("perf-sp-03", &query, &cfg)?;
        let elapsed_us = t_one.elapsed().as_micros();
        assert!(!hits.is_empty());
        recall_latencies_us.push(elapsed_us);
    }
    let recall_total_us = t_recall.elapsed().as_micros();
    recall_latencies_us.sort_unstable();
    let p50_recall_us = recall_latencies_us[queries / 2];
    let p99_recall_us = recall_latencies_us[(queries * 99) / 100];
    let avg_recall_us = recall_total_us as f64 / queries as f64;
    let ingest_rate = (total_atoms as f64) / (ingest_ms / 1000.0).max(0.000_001);
    assert!(reopened.wal_bytes() <= WAL_CHECKPOINT_THRESHOLD_BYTES);

    println!(
        "[nmg1-nativedb-perf] ingest={} atoms in {:.2}ms ({:.0} atoms/s), seg={}B, wal={}B, cold_open={}us, warm_recall_avg={:.1}us p50={}us p99={}us ({} queries)",
        total_atoms,
        ingest_ms,
        ingest_rate,
        ckpt.segment_bytes,
        reopened.wal_bytes(),
        open_us,
        avg_recall_us,
        p50_recall_us,
        p99_recall_us,
        queries
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            open_us <= 2_500,
            "cold_open regression: {}us > 2500us",
            open_us
        );
        assert!(
            ingest_rate >= 8_000.0,
            "batch_ingest regression: {:.0} atoms/s < 8,000 atoms/s",
            ingest_rate
        );
        assert!(
            p50_recall_us <= 80,
            "warm_recall p50 regression: {}us > 80us",
            p50_recall_us
        );
        assert!(
            ckpt.segment_bytes <= 256 * 1024,
            "segment size regression: {}B > 256 KiB",
            ckpt.segment_bytes
        );
    }
    Ok(())
}

#[test]
fn assert_p99_lazy_blob_open_batch_blobs_and_wal_redaction() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-speed");
    let db = NativeDb::open_default(&data_dir)?;

    let mut secret_req = state_req(
        "sec-sp",
        "s0",
        "cred_node",
        "token",
        &format!("{}TESTCANARY987654", ["AK", "IA"].concat()),
        WitnessKind::ToolReceipt,
    );
    secret_req.evidence_ref = "ev:sec".into();
    let secret_resp = db.assert_atom(secret_req)?;
    assert!(!secret_resp.redact_hits.is_empty());
    let mut wal_raw = fs::read(data_dir.join("global_seq.wal")).unwrap_or_default();
    if let Ok(entries) = fs::read_dir(data_dir.join("wal_shards")) {
        for entry in entries.flatten() {
            if let Ok(bytes) = fs::read(entry.path()) {
                wal_raw.extend_from_slice(&bytes);
            }
        }
    }
    assert!(
        !wal_raw.windows(16).any(|w| w == b"TESTCANARY987654"),
        "raw secret canary leaked into WAL"
    );

    let single_ops = 500usize;
    let mut assert_lat_us = Vec::with_capacity(single_ops);
    let t_single = Instant::now();
    for i in 0..single_ops {
        let t0 = Instant::now();
        let _ = db.assert_atom(state_req(
            "lat-sp",
            &format!("s{}", i % 4),
            &format!("entity_{i:04}"),
            "status",
            "ready",
            WitnessKind::ToolReceipt,
        ))?;
        assert_lat_us.push(t0.elapsed().as_micros());
    }
    let single_wall_s = t_single.elapsed().as_secs_f64().max(0.000_001);
    let single_wps = single_ops as f64 / single_wall_s;
    assert_lat_us.sort_unstable();
    let assert_p50_us = assert_lat_us[single_ops / 2];
    let assert_p99_us = assert_lat_us[(single_ops * 99) / 100];

    let blob_payloads: Vec<Vec<u8>> = (0..200usize)
        .map(|i| format!("blob-doc-{i:04}-{}", "compressible-payload-".repeat(24)).into_bytes())
        .collect();
    let blob_refs: Vec<(&str, &[u8])> = blob_payloads
        .iter()
        .map(|b| ("lat-sp", b.as_slice()))
        .collect();
    let blob_ids = db.put_blobs_batch(&blob_refs)?;
    assert_eq!(blob_ids.len(), 200);
    db.sync_wal()?;

    let _ = db.checkpoint_compact()?;
    drop(db);

    let t_open = Instant::now();
    let reopened = NativeDb::open_default(&data_dir)?;
    let open_with_blobs_us = t_open.elapsed().as_micros();
    assert_eq!(reopened.stats().blob_count, 200);
    assert_eq!(
        reopened.get_blob(Some("lat-sp"), &blob_ids[42])?,
        Some(blob_payloads[42].clone())
    );

    let t_ev = Instant::now();
    let evs = reopened.events_after(Some("lat-sp"), 0, 1_000)?;
    let ev_load_us = t_ev.elapsed().as_micros();
    assert_eq!(evs.len(), single_ops);

    reopened.set_sync_on_commit(true)?;
    let strict_resp = reopened.assert_atom(state_req(
        "lat-sp",
        "strict",
        "strict_node",
        "mode",
        "sync",
        WitnessKind::ToolReceipt,
    ))?;
    assert!(reopened.get_atom(&strict_resp.atom.atom_id)?.is_some());
    assert!(reopened.verify_chain()?.valid);
    assert!(reopened.verify_projection_parity(None)?.parity_ok);
    let doc = reopened.doctor_check()?;
    assert!(doc.healthy, "doctor issues: {:?}", doc.issues);

    println!(
        "[nmg1-nativedb-speed] assert_single={} ops: p50={}us p99={}us ({:.0} w/s), lazy_open_200_blobs={}us, cold_events_500={}us",
        single_ops, assert_p50_us, assert_p99_us, single_wps, open_with_blobs_us, ev_load_us
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            assert_p99_us <= 1_000,
            "assert_atom p99 regression: {}us > 1000us",
            assert_p99_us
        );
        assert!(
            single_wps >= 500.0,
            "single writer throughput regression: {:.0} w/s < 500 w/s",
            single_wps
        );
    }
    Ok(())
}

fn dir_total_bytes(dir: &std::path::Path) -> std::io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            total = total.saturating_add(dir_total_bytes(&path)?);
        } else if path.is_file() {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}

#[test]
fn multi_space_120_os_scaling_and_compression_test() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-120-spaces");
    let db = NativeDb::open_default(&data_dir)?;

    let spaces_count = 120usize;
    let atoms_per_space = 100usize;
    let mut raw_text_bytes = 0usize;
    let mut expected_sp67_values = Vec::with_capacity(atoms_per_space);
    let mut expected_sp119_values = Vec::with_capacity(atoms_per_space);

    let t_start = Instant::now();
    for sp_idx in 0..spaces_count {
        let sp = format!("os-space-{sp_idx:03}");
        let mut batch = Vec::with_capacity(atoms_per_space);
        for a_idx in 0..atoms_per_space {
            let literal = format!(
                "Session dialogue turn {a_idx:03} for workspace {sp_idx:03}: engineer observed regional gateway latency p99={}ms on cluster shard-{:02} after deploying immutable segment release v4.{} with deterministic verification token_ref=tk_{sp_idx:03}_{a_idx:03}.",
                12 + ((sp_idx * 7 + a_idx * 3) % 85),
                (sp_idx + a_idx) % 16,
                a_idx % 9,
            );
            raw_text_bytes = raw_text_bytes.saturating_add(literal.len());
            if sp_idx == 67 {
                expected_sp67_values.push(literal.clone());
            } else if sp_idx == 119 {
                expected_sp119_values.push(literal.clone());
            }
            let mut req = AssertRequest::new(
                &sp,
                ScopeKey {
                    workspace: Some("ws-scale".into()),
                    repo: Some(format!("repo-{:02}", sp_idx % 12)),
                    task: Some(format!("task-{:03}", sp_idx)),
                    session: Some(format!("sess-{}", a_idx % 5)),
                },
                AtomKind::State {
                    subject: format!("node_{sp_idx:03}_{a_idx:03}"),
                    slot: "observation_note".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(literal),
                },
                WitnessKind::ToolReceipt,
            );
            req.session_id = format!("sess-{}", a_idx % 5);
            req.evidence_ref = format!("ev:os:{sp_idx:03}:{a_idx:03}");
            batch.push(req);
        }
        let res = db.assert_atoms_batch(batch)?;
        assert_eq!(res.len(), atoms_per_space);
        assert!(res.into_iter().all(|r| r.is_ok()));
        assert!(
            db.wal_bytes() <= WAL_CHECKPOINT_THRESHOLD_BYTES,
            "WAL exceeded 256 KiB bound after space {sp}: {}",
            db.wal_bytes()
        );
    }
    let ckpt = db.checkpoint_compact()?;
    let wall_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(ckpt.spaces_written, spaces_count);
    assert_eq!(db.wal_bytes(), 0);
    assert!(
        raw_text_bytes >= 2_400_000,
        "expected >= 2.4 MB raw text, got {raw_text_bytes}"
    );

    let seg_header_bytes = fs::read(data_dir.join("nmg1.seg"))?;
    assert!(seg_header_bytes.starts_with(b"NMGS"));
    let spaces_dir = data_dir.join("spaces");
    check_permissions(&spaces_dir)?;
    let nmgs_count = fs::read_dir(&spaces_dir)?
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("nmgs"))
        .count();
    assert_eq!(nmgs_count, spaces_count);

    let total_disk_bytes = dir_total_bytes(&data_dir)?;
    assert!(
        total_disk_bytes < 1_572_864,
        "120-space persistent storage {} bytes exceeded 1.5 MiB ceiling (raw={raw_text_bytes}B)",
        total_disk_bytes
    );

    drop(db);

    let t_open = Instant::now();
    let reopened = NativeDb::open_default(&data_dir)?;
    let open_us = t_open.elapsed().as_micros();
    assert_eq!(reopened.total_spaces_count(), spaces_count);
    assert_eq!(reopened.materialized_spaces_count(), 0);

    let t_load = Instant::now();
    let sp67_atoms = reopened.list_active_atoms("os-space-067", 200)?;
    let load_us = t_load.elapsed().as_micros();
    assert_eq!(sp67_atoms.len(), atoms_per_space);
    assert_eq!(reopened.materialized_spaces_count(), 1);
    for (idx, atom) in sp67_atoms.iter().enumerate() {
        match &atom.kind {
            AtomKind::State {
                value: AtomValue::Literal(v),
                ..
            } => assert_eq!(v, &expected_sp67_values[idx]),
            other => panic!("unexpected atom kind at {idx}: {other:?}"),
        }
    }

    let recall = reopened.recall_space("os-space-067", "tk_067_042", &RecallConfig::default())?;
    assert!(!recall.is_empty());
    assert_eq!(reopened.materialized_spaces_count(), 1);

    let chain = reopened.verify_chain()?;
    assert!(chain.valid, "chain invalid: {:?}", chain.reason);
    assert_eq!(chain.event_count, (spaces_count * atoms_per_space) as u64);

    let backup_dir = tmp.path().join("native-db-120-backup");
    let bak = reopened.backup_to(&backup_dir)?;
    assert!(bak.integrity_ok);
    assert_eq!(bak.space_count, spaces_count);
    let restored = NativeDb::open_default(&backup_dir)?;
    assert_eq!(restored.total_spaces_count(), spaces_count);
    assert_eq!(restored.materialized_spaces_count(), 0);
    let sp119_atoms = restored.list_active_atoms("os-space-119", 200)?;
    assert_eq!(sp119_atoms.len(), atoms_per_space);
    assert_eq!(restored.materialized_spaces_count(), 1);
    for (idx, atom) in sp119_atoms.iter().enumerate() {
        match &atom.kind {
            AtomKind::State {
                value: AtomValue::Literal(v),
                ..
            } => assert_eq!(v, &expected_sp119_values[idx]),
            other => panic!("unexpected restored atom kind at {idx}: {other:?}"),
        }
    }
    assert!(restored.verify_chain()?.valid);

    println!(
        "[nmg1-nativedb-120os] spaces={} atoms={} raw={}B disk={}B ratio={:.2}x wall={:.1}ms root_seg={}B cold_open={}us first_space_load={}us",
        spaces_count,
        spaces_count * atoms_per_space,
        raw_text_bytes,
        total_disk_bytes,
        raw_text_bytes as f64 / total_disk_bytes.max(1) as f64,
        wall_ms,
        seg_header_bytes.len(),
        open_us,
        load_us
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            wall_ms < 3_000.0,
            "120-space wall time regression: {:.1}ms >= 3000ms",
            wall_ms
        );
    }
    Ok(())
}

#[test]
fn v5_multi_thousand_turn_compression_vs_ncz2_and_wal_bound() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("native-db-v5-turns");
    let cfg = NativeDbConfig {
        wal_checkpoint_threshold_bytes: 1_048_576,
        ..Default::default()
    };
    let db = NativeDb::open(&data_dir, cfg.clone())?;

    const VOCAB: [&str; 64] = [
        "architecture",
        "benchmark",
        "latency",
        "throughput",
        "memory",
        "kernel",
        "storage",
        "columnar",
        "compression",
        "deflate",
        "huffman",
        "segment",
        "checkpoint",
        "snapshot",
        "session",
        "recall",
        "evidence",
        "timeline",
        "calendar",
        "preference",
        "deployment",
        "cluster",
        "gateway",
        "routing",
        "verification",
        "invariant",
        "budget",
        "container",
        "pipeline",
        "schedule",
        "experiment",
        "notebook",
        "library",
        "compiler",
        "database",
        "index",
        "query",
        "vector",
        "graph",
        "entity",
        "window",
        "offset",
        "buffer",
        "stream",
        "frame",
        "header",
        "payload",
        "checksum",
        "replay",
        "recovery",
        "bounds",
        "threshold",
        "metric",
        "report",
        "summary",
        "context",
        "history",
        "message",
        "speaker",
        "project",
        "feature",
        "release",
        "module",
        "worker",
    ];

    let sessions = 50usize;
    let turns_per_session = 50usize;
    let total_turns = sessions * turns_per_session;
    let mut raw_corpus = Vec::with_capacity(total_turns * 360);
    let mut expected = Vec::with_capacity(total_turns);
    let mut max_live_wal = 0u64;

    for s in 0..sessions {
        let mut batch = Vec::with_capacity(turns_per_session);
        let sess_id = format!("sess_{s:02}");
        for t in 0..turns_per_session {
            let role = if t % 2 == 0 { "user" } else { "assistant" };
            let mut rng = (s as u64 + 1).wrapping_mul(6_364_136_223_846_793_005)
                ^ (t as u64 + 17).wrapping_mul(1_442_695_040_888_963_407);
            let mut words = Vec::with_capacity(42);
            for w in 0..42 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let pick = ((rng as usize) ^ (w * 11)) % VOCAB.len();
                words.push(VOCAB[pick]);
            }
            let literal = format!(
                "[2023-05-{:02} {:02}:{:02} | {sess_id} | {role}] Discussed {} {} {} {} and planned {} {} for milestone-{}. {}",
                1 + ((s + t) % 28),
                8 + ((s * 3 + t) % 12),
                (t * 7) % 60,
                words[0],
                words[1],
                words[2],
                words[3],
                words[4],
                words[5],
                (s + t) % 9,
                words[6..].join(" "),
            );
            raw_corpus.extend_from_slice(literal.as_bytes());
            raw_corpus.push(b'\n');
            let subject = format!("session:{sess_id}:{role}");
            let slot = format!("turn_{s:02}_{t:03}");
            expected.push((subject.clone(), slot.clone(), literal.clone()));

            let mut req = AssertRequest::new(
                "r5-ctx0-sim",
                ScopeKey {
                    workspace: Some("eval".into()),
                    repo: Some("bench".into()),
                    task: None,
                    session: Some(sess_id.clone()),
                },
                AtomKind::State {
                    subject,
                    slot,
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(literal),
                },
                WitnessKind::ToolReceipt,
            );
            req.session_id = sess_id.clone();
            req.evidence_ref = format!("conv:{sess_id}:t_{t:03}");
            batch.push(req);
        }
        let res = db.assert_atoms_batch(batch)?;
        assert!(res.into_iter().all(|r| r.is_ok()));
        max_live_wal = max_live_wal.max(db.wal_bytes());
        assert!(
            db.wal_bytes() <= cfg.wal_checkpoint_threshold_bytes + 262_144,
            "live WAL {} exceeded 1 MiB + headroom",
            db.wal_bytes()
        );
    }

    let _ = db.checkpoint_compact()?;
    assert_eq!(db.wal_bytes(), 0);
    drop(db);

    let mut wal_file_len =
        fs::metadata(data_dir.join(norma_engine::GLOBAL_SEQ_FILE_NAME)).map_or(0, |m| m.len());
    let wal_shards_dir = data_dir.join(norma_engine::WAL_SHARDS_DIR_NAME);
    if wal_shards_dir.is_dir() {
        for entry in fs::read_dir(&wal_shards_dir)? {
            let p = entry?.path();
            if p.is_file() {
                let len = fs::metadata(&p)?.len();
                assert!(
                    len == 64 || len == norma_engine::SPACE_WAL_DEFAULT_BYTES,
                    "unexpected shard wal size {len}"
                );
                wal_file_len = wal_file_len.saturating_add(len);
            }
        }
    }
    let total_disk_bytes = dir_total_bytes(&data_dir)?;
    let persisted_disk_bytes = total_disk_bytes.saturating_sub(wal_file_len);
    let ncz2_raw_bytes = norma_core::compact_codec::compress_frame_high(&raw_corpus).len() as u64;
    let ratio_vs_ncz2 = persisted_disk_bytes as f64 / ncz2_raw_bytes.max(1) as f64;
    let ratio_vs_raw = raw_corpus.len() as f64 / persisted_disk_bytes.max(1) as f64;

    println!(
        "[v5-2500-turns] turns={total_turns} raw_text={}B ncz2_raw={}B persisted_disk={}B total_disk={}B ratio_vs_ncz2={ratio_vs_ncz2:.3}x ratio_vs_raw={ratio_vs_raw:.2}x max_live_wal={}B",
        raw_corpus.len(),
        ncz2_raw_bytes,
        persisted_disk_bytes,
        total_disk_bytes,
        max_live_wal
    );

    assert!(
        ratio_vs_ncz2 <= 1.25,
        "v5 persisted disk storage {persisted_disk_bytes}B exceeded 1.25x of NCZ2 raw text ({ncz2_raw_bytes}B, ratio={ratio_vs_ncz2:.3}x)"
    );

    let reopened = NativeDb::open(&data_dir, cfg)?;
    let loaded = reopened.list_active_atoms("r5-ctx0-sim", total_turns + 100)?;
    assert_eq!(loaded.len(), total_turns);
    assert!(reopened.verify_chain()?.valid);
    let doc = reopened.doctor_check()?;
    assert!(doc.healthy, "doctor issues: {:?}", doc.issues);
    check_permissions(&data_dir)?;
    Ok(())
}

#[test]
fn parallel_batch_assert_preserves_redaction_idempotency_and_order() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let data_dir = tmp.path().join("par-batch-parity");
    let db = NativeDb::open(&data_dir, NativeDbConfig::default())?;

    let secret_body = ["AK", "IAIOSFODNN7PARALLELX"].concat();
    let mut reqs = Vec::with_capacity(160);
    for i in 0..160usize {
        let val = if i == 17 || i == 141 {
            format!("token={secret_body}")
        } else {
            format!("clean endpoint=10.70.1.{}:{}", 10 + i, 8080 + i)
        };
        let mut req = AssertRequest::new(
            "par-sp",
            ScopeKey {
                workspace: Some(format!("ws-{}", i % 3)),
                repo: None,
                task: None,
                session: None,
            },
            AtomKind::State {
                subject: format!("svc:{i:03}"),
                slot: "endpoint".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(val),
            },
            if i == 50 {
                WitnessKind::SystemGc
            } else {
                WitnessKind::ToolReceipt
            },
        );
        req.session_id = "s-par".into();
        req.evidence_ref = "ev:par".into();
        if i == 10 || i == 12 {
            req.idempotency_key = Some("dup-key".into());
        }
        reqs.push(req);
    }

    let res = db.assert_atoms_batch(reqs)?;
    assert_eq!(res.len(), 160);
    assert!(res[50].is_err());
    let first_idem = res[10].as_ref().expect("idem first");
    let second_idem = res[12].as_ref().expect("idem replay");
    assert_eq!(first_idem.atom.atom_id, second_idem.atom.atom_id);
    assert_eq!(first_idem.event_seq, second_idem.event_seq);

    let r17 = res[17].as_ref().expect("redacted 17");
    assert!(!r17.redact_hits.is_empty());
    let r141 = res[141].as_ref().expect("redacted 141");
    assert!(!r141.redact_hits.is_empty());
    assert!(db.verify_chain()?.valid);
    Ok(())
}

#[test]
fn g22_concurrent_writes_and_checkpoint_never_drop_events() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-g22-race-test")?;
    let db = Arc::new(NativeDb::open(tmp.path(), NativeDbConfig::default())?);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let mut handles = Vec::new();
    for worker in 0..4usize {
        let db_c = Arc::clone(&db);
        handles.push(std::thread::spawn(move || -> EpistemicResult<usize> {
            let mut ok_count = 0usize;
            for i in 0..80usize {
                let sp = format!("race-sp-{}", (worker + i) % 4);
                let req = state_req(
                    &sp,
                    &format!("s-w{worker}"),
                    &format!("svc:w{worker}_{i:03}"),
                    "state",
                    &format!("val-{worker}-{i:03}"),
                    WitnessKind::ToolReceipt,
                );
                let _ = db_c.assert_atom(req)?;
                ok_count += 1;
            }
            Ok(ok_count)
        }));
    }

    let db_ckpt = Arc::clone(&db);
    let stop_ckpt = Arc::clone(&stop);
    let ckpt_handle = std::thread::spawn(move || -> EpistemicResult<usize> {
        let mut ckpts = 0usize;
        while !stop_ckpt.load(std::sync::atomic::Ordering::Acquire) {
            let _ = db_ckpt.checkpoint_compact()?;
            ckpts += 1;
        }
        Ok(ckpts)
    });

    let mut total_written = 0usize;
    for h in handles {
        total_written += h.join().expect("writer thread")?;
    }
    stop.store(true, std::sync::atomic::Ordering::Release);
    let _ = ckpt_handle.join().expect("ckpt thread")?;

    assert_eq!(total_written, 320);
    assert!(db.verify_chain()?.valid);
    assert!(db.doctor_check()?.healthy);
    let total_atoms: usize = db.list_spaces_summary()?.iter().map(|s| s.atom_count).sum();
    assert_eq!(total_atoms, 320);
    let _ = db.checkpoint_compact()?;
    drop(db);

    let reopened = NativeDb::open(tmp.path(), NativeDbConfig::default())?;
    assert!(reopened.verify_chain()?.valid);
    assert!(reopened.doctor_check()?.healthy);
    let reopened_atoms: usize = reopened
        .list_spaces_summary()?
        .iter()
        .map(|s| s.atom_count)
        .sum();
    assert_eq!(reopened_atoms, 320);
    Ok(())
}

#[test]
fn g21_assert_atoms_batch_groups_interleaved_spaces_and_preserves_order() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-g21-batch-test")?;
    let db = NativeDb::open(tmp.path(), NativeDbConfig::default())?;
    let total = 2_000usize;
    let mut reqs = Vec::with_capacity(total);
    for i in 0..total {
        let sp = format!("batch_sp_{}", i % 4);
        let mut req = AssertRequest::new(
            sp,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("node:batch_{i:04}"),
                slot: "probe".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("delta_probe_{i:04} synthetic batch payload")),
            },
            if i == 50 {
                WitnessKind::SystemGc
            } else {
                WitnessKind::ToolReceipt
            },
        );
        req.session_id = "s-batch".into();
        req.evidence_ref = "ev:batch".into();
        if i == 12 || i == 20 {
            req.idempotency_key = Some("same-space-idem".into());
        }
        reqs.push(req);
    }

    let res = db.assert_atoms_batch(reqs)?;
    assert_eq!(res.len(), total);
    assert!(res[50].is_err());
    let r12 = res[12].as_ref().expect("idem first");
    let r20 = res[20].as_ref().expect("idem replay");
    assert_eq!(r12.atom.atom_id, r20.atom.atom_id);
    assert_eq!(r12.event_seq, r20.event_seq);
    for (i, item) in res.iter().enumerate() {
        if i == 50 {
            continue;
        }
        let resp = item.as_ref().expect("valid batch item");
        assert_eq!(resp.atom.space_id, format!("batch_sp_{}", i % 4));
    }
    assert!(db.verify_chain()?.valid);
    Ok(())
}
