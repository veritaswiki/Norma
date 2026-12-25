use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::{
    AssertRequest, DurabilityMode, NormaStore, RecallRequest, StoreConfig, TempDirGuard,
};

fn state_req(space: &str, subject: &str, slot: &str, value: &str) -> AssertRequest {
    AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: subject.into(),
            slot: slot.into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.into()),
        },
        WitnessKind::PrincipalDirective,
    )
}

#[test]
fn drop_flushes_without_compacting_across_durability_modes() {
    for (label, mode) in [
        ("bulk", DurabilityMode::BulkIngest),
        ("host", DurabilityMode::HostDurable),
        ("strict", DurabilityMode::StrictDurable),
    ] {
        let dir = TempDirGuard::new(&format!("drop_wal_{label}")).expect("tempdir");
        let space = format!("sp_{label}");
        let mut inserted_ids = Vec::new();
        {
            let store =
                NormaStore::open(StoreConfig::new(dir.path()).with_durability(mode)).expect("open");
            for i in 0..5 {
                let resp = store
                    .assert_atom(state_req(
                        &space,
                        &format!("svc:{label}:{i}"),
                        "port",
                        &format!("{}", 9000 + i),
                    ))
                    .expect("assert");
                inserted_ids.push(resp.atom.atom_id);
            }
        }

        let reopened = NormaStore::open_readonly_dir(dir.path()).expect("reopen readonly");
        let doc = reopened.doctor().expect("doctor after drop");
        assert!(
            doc.healthy,
            "{label}: expected healthy doctor report after drop without compaction: {doc:?}"
        );
        assert!(
            doc.persisted_wal_bytes > 0,
            "{label}: expected WAL frames to remain uncompacted below threshold, got 0"
        );
        assert_eq!(
            doc.pending_wal_bytes, 0,
            "{label}: expected 0 pending WAL bytes on reopened store"
        );

        for (i, id) in inserted_ids.iter().enumerate() {
            let atom = reopened
                .get_atom(id)
                .expect("get_atom")
                .unwrap_or_else(|| panic!("{label}: missing atom {i} ({id}) after drop"));
            assert_eq!(atom.space_id, space);
        }

        let recall = reopened
            .recall(&RecallRequest::new(&space, "port"))
            .expect("recall");
        assert_eq!(
            recall.hits.len(),
            5,
            "{label}: expected all 5 atoms visible via WAL replay"
        );
    }
}

#[test]
fn cross_instance_bulk_ingest_drop_flushes_and_replays_cleanly() {
    let dir = TempDirGuard::new("drop_wal_xproc").expect("tempdir");
    {
        let init = NormaStore::open(StoreConfig::new(dir.path())).expect("init");
        let _ = init
            .assert_atom(state_req("shared", "svc:seed", "version", "v1"))
            .expect("seed");
    }

    // Separate reader handle (not in LIVE_STORES registry because open_readonly_dir is unregistered)
    let reader = NormaStore::open_readonly_dir(dir.path()).expect("reader");
    assert_eq!(
        reader
            .recall(&RecallRequest::new("shared", "version"))
            .expect("initial recall")
            .hits
            .len(),
        1
    );

    // Writer opens in BulkIngest, writes 4 atoms (below flush batch size of 64), and drops.
    {
        let writer = NormaStore::open(
            StoreConfig::new(dir.path()).with_durability(DurabilityMode::BulkIngest),
        )
        .expect("writer");
        for i in 0..4 {
            let _ = writer
                .assert_atom(state_req(
                    "shared",
                    &format!("svc:bulk:{i}"),
                    "version",
                    &format!("v2-{i}"),
                ))
                .expect("bulk assert");
        }
        // Reader reads mid-flight before writer drops (forces reader to sync to writer's pre-flush epoch)
        let _ = reader
            .recall(&RecallRequest::new("shared", "version"))
            .expect("mid-flight recall");
    }

    // After writer drop, flush_wal() must have persisted pending frames and bumped xproc epoch
    // so reader sees all 5 atoms immediately via cross-process WAL replay.
    let after = reader
        .recall(&RecallRequest::new("shared", "version"))
        .expect("after-drop recall");
    assert_eq!(
        after.hits.len(),
        5,
        "expected reader to observe all 4 bulk-ingested atoms after writer drop"
    );
    let doc = reader.doctor().expect("doctor");
    assert!(doc.healthy, "doctor unhealthy after xproc replay: {doc:?}");
    assert!(
        doc.persisted_wal_bytes > 0,
        "expected WAL replay without unnecessary compaction"
    );
}

#[test]
fn bulk_ingest_drop_above_default_threshold_compacts_for_default_readonly_doctor() {
    let dir = TempDirGuard::new("drop_wal_bulk_over_2mb").expect("tempdir");
    let space = "bulk_over_2mb";
    let payload = "x".repeat(600);
    let mut inserted_ids = Vec::new();
    {
        let store = NormaStore::open(
            StoreConfig::new(dir.path()).with_durability(DurabilityMode::BulkIngest),
        )
        .expect("open bulk");
        // Write > 2 MiB of WAL frames while staying well below the 32 MiB BulkIngest threshold.
        for i in 0..3_500usize {
            let req = state_req(
                space,
                &format!("svc:bulk2m:{i}"),
                "blob_note",
                &format!("entry-{i}-{payload}"),
            );
            let resp = store.assert_atom(req).expect("assert bulk >2MiB");
            if i < 5 || i == 3_499 {
                inserted_ids.push(resp.atom.atom_id);
            }
        }
        assert!(
            store.wal_bytes() > 2 * 1024 * 1024,
            "expected BulkIngest WAL bytes > 2 MiB before drop, got {}",
            store.wal_bytes()
        );
    }

    let ro = NormaStore::open_readonly_dir(dir.path()).expect("open default readonly");
    let doc = ro.doctor().expect("default readonly doctor");
    assert!(
        doc.healthy && doc.wal_ok,
        "cleanly closed BulkIngest store (>2 MiB) must pass default readonly doctor(): {doc:?}"
    );
    assert_eq!(doc.pending_wal_bytes, 0);
    for id in &inserted_ids {
        assert!(
            ro.get_atom(id).expect("get_atom").is_some(),
            "missing atom {id} after drop compaction"
        );
    }
}
