use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::config::NMG1_SEGMENT_FILE;
use norma_store::{AssertRequest, NormaStore, PutBlobRequest, sidecar_shm_path, sidecar_wal_path};

use crate::harness::{DeterministicRng, TempWorkDir};

use super::db_io::{
    clone_db_readonly_to_workdir, count_blobs_readonly, inspect_active_atoms_readonly,
    resolve_db_arg, stream_corpus_samples_readonly,
};
use super::db_stream::BoundedCohortReservoir;

#[test]
fn bounded_cohort_reservoir_handles_zero_limit_dedup_and_eviction() {
    let mut zero: BoundedCohortReservoir<String, usize> = BoundedCohortReservoir::new(0);
    assert!(!zero.accepts_prio(0));
    zero.insert(0, "k".into(), 1);
    assert!(zero.into_sorted_values().is_empty());

    let mut res: BoundedCohortReservoir<&str, &str> = BoundedCohortReservoir::new(2);
    res.insert(50, "a", "a50");
    res.insert(30, "b", "b30");
    assert!(!res.accepts_prio(60));
    assert!(res.accepts_prio(40));
    res.insert(10, "a", "a10");
    res.insert(20, "c", "c20");
    assert_eq!(res.into_sorted_values(), vec!["a10", "c20"]);
}

#[test]
fn resolve_db_arg_and_clone_enforce_0600_and_clean_stale_sidecars()
-> Result<(), Box<dyn std::error::Error>> {
    let src_dir = TempWorkDir::new("dbio-src")?;
    assert!(resolve_db_arg(src_dir.path()).is_err());

    let store = NormaStore::open_dir(src_dir.path())?;
    store.assert_atom(AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:dbio".into(),
            slot: "addr".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("10.0.0.1:8443".into()),
        },
        WitnessKind::ToolReceipt,
    ))?;
    drop(store);

    let (resolved_dir, resolved_db) = resolve_db_arg(src_dir.path())?;
    assert_eq!(resolved_dir, src_dir.path());
    assert_eq!(resolved_db, src_dir.path().join(NMG1_SEGMENT_FILE));
    let (file_dir, file_db) = resolve_db_arg(&resolved_db)?;
    assert_eq!(file_dir, src_dir.path());
    assert_eq!(file_db, resolved_db);
    assert!(resolve_db_arg(&src_dir.path().join("missing.seg")).is_err());

    let dst_dir = TempWorkDir::new("dbio-dst")?;
    let dst_db = dst_dir.path().join(NMG1_SEGMENT_FILE);
    let stale_wal = sidecar_wal_path(&dst_db);
    let stale_shm = sidecar_shm_path(&dst_db);
    if !sidecar_wal_path(&resolved_db).is_file() {
        fs::write(&stale_wal, b"stale")?;
    }
    if !sidecar_shm_path(&resolved_db).is_file() {
        fs::write(&stale_shm, b"stale")?;
    }

    clone_db_readonly_to_workdir(&resolved_db, dst_dir.path())?;
    assert!(dst_db.is_file());
    #[cfg(unix)]
    {
        let mode = fs::metadata(&dst_db)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    if !sidecar_wal_path(&resolved_db).is_file() {
        assert!(!stale_wal.exists());
    }
    if !sidecar_shm_path(&resolved_db).is_file() {
        assert!(!stale_shm.exists());
    }
    Ok(())
}

#[test]
fn inspect_and_stream_skip_quarantine_redacted_clauses_and_are_deterministic()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempWorkDir::new("dbio-stream")?;
    let store = NormaStore::open_dir(dir.path())?;

    let b1 = store.put_blob(PutBlobRequest {
        space_id: "infra-lab".into(),
        kind: BlobKind::TextUtf8,
        hint: "b1".into(),
        data: b"blob payload one".to_vec(),
        actor_harness: "test".into(),
        actor_agent: "test".into(),
        session_id: "s1".into(),
        now_ms: None,
    })?;
    let b2 = store.put_blob(PutBlobRequest {
        space_id: "infra-lab".into(),
        kind: BlobKind::TextUtf8,
        hint: "b2".into(),
        data: b"blob payload two".to_vec(),
        actor_harness: "test".into(),
        actor_agent: "test".into(),
        session_id: "s1".into(),
        now_ms: None,
    })?;

    store.assert_atom(AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:gateway".into(),
            slot: "endpoint".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("ops-edge 10.2.3.4:9443".into()),
        },
        WitnessKind::ToolReceipt,
    ))?;

    store.assert_atom(AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:quarantine".into(),
            slot: "endpoint".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("ops-q 10.7.7.7:9443".into()),
        },
        WitnessKind::ModelAssertion,
    ))?;

    let mut red_req = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:secret".into(),
            slot: "token".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("10.9.9.9:8080 [REDACTED:SECRET]".into()),
        },
        WitnessKind::ToolReceipt,
    );
    red_req.deref_blobs = vec![b1.blob_id];
    store.assert_atom(red_req)?;

    let mut op_req = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::Operator {
            domain: "ops".into(),
            match_terms: vec!["restart".into()],
            steps: Vec::new(),
            postcondition: "reloaded".into(),
        },
        WitnessKind::ToolReceipt,
    );
    op_req.deref_blobs = vec![b2.blob_id];
    store.assert_atom(op_req)?;

    let db_path = store.db_path().to_path_buf();
    drop(store);

    assert_eq!(count_blobs_readonly(&db_path)?, 2);
    let inspected = inspect_active_atoms_readonly(&db_path)?;
    assert_eq!(inspected.len(), 3);

    let mut rng1 = DeterministicRng::new(42);
    let mut rng2 = DeterministicRng::new(42);
    let s1 = stream_corpus_samples_readonly(&db_path, &mut rng1)?;
    let s2 = stream_corpus_samples_readonly(&db_path, &mut rng2)?;
    assert_eq!(s1.initial_active_atoms, 3);
    assert_eq!(s1.g13_existing_ops, 1);
    assert_eq!(s1.g13_real_blob_samples.len(), 2);
    assert_eq!(s1.g11_ip.len(), 1);
    assert_eq!(s1.g11_ip[0].expected_literal, "10.2.3.4:9443");
    assert_eq!(s1.g11_ip[0].source_atom_id, s2.g11_ip[0].source_atom_id);
    Ok(())
}
