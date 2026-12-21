use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompactRequest, DerefRequest, NormaStore, PutBlobRequest, StoreConfig,
};

fn sample_large_body(idx: usize) -> String {
    format!(
        "W2A_BODY_SENTINEL_{idx:04}::{}",
        "repeated structured telemetry clause payload for deduplication verification. ".repeat(4)
    )
}

#[test]
fn w2a_nmg1_ledger_compact_roundtrip_and_projection_parity() {
    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");

    let blob_body = format!(
        "W2A_BLOB_SENTINEL_01\n{}",
        "session transcript line for blob deduplication check\n".repeat(80)
    );
    let blob_meta = store
        .put_blob(PutBlobRequest {
            space_id: "w2a".into(),
            kind: BlobKind::DiagnosticLog,
            hint: "w2a dedup test blob".into(),
            data: blob_body.as_bytes().to_vec(),
            actor_agent: "w2a-test".into(),
            actor_harness: "cargo-test".into(),
            session_id: "sess-w2a".into(),
            now_ms: None,
        })
        .expect("put_blob");

    let mut single_req = AssertRequest::new(
        "w2a",
        ScopeKey::global(),
        AtomKind::State {
            subject: "w2a_single".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(sample_large_body(9999)),
        },
        WitnessKind::ToolReceipt,
    );
    single_req.deref_blobs = vec![blob_meta.blob_id.clone()];
    let single_res = store.assert_atom(single_req).expect("assert_atom");

    let mut bulk_items = Vec::with_capacity(64);
    for i in 0..64usize {
        let mut inp = BulkAtomInput::new(
            "w2a",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("w2a_bulk_{i:03}"),
                slot: "summary".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(sample_large_body(i)),
            },
            WitnessKind::ToolReceipt,
        );
        inp.evidence_ref = format!("receipt://w2a/bulk-{i:03}");
        if i % 8 == 0 {
            inp.deref_blobs = vec![blob_meta.blob_id.clone()];
        }
        bulk_items.push(BulkIngestItem::Atom(Box::new(inp)));
    }
    let bulk_rep = store.ingest_batch(bulk_items).expect("ingest_batch");
    assert_eq!(bulk_rep.atoms_inserted, 64);

    let events = store
        .inspect_events(Some("w2a"), None, 500)
        .expect("events");
    assert!(!events.is_empty());
    for ev in &events {
        assert!(!ev.payload_json.contains("W2A_BLOB_SENTINEL_01"));
        assert!(ev.verify_hash());
    }

    assert!(store.verify_event_chain().expect("verify chain").valid);
    let parity = store.rebuild_projection_and_verify().expect("parity");
    assert!(
        parity.parity_ok,
        "parity mismatch: {:?}",
        parity.first_mismatch
    );
    assert!(store.doctor().expect("doctor").healthy);

    let jsonl_path = tmp.path().join("w2a_export.jsonl");
    let exp = store.export_jsonl(&jsonl_path, None).expect("export_jsonl");
    assert!(exp.event_count >= 2);

    let import_dir = norma_store::TempDirGuard::new("norma-store-test").expect("import dir");
    let imported = NormaStore::open(StoreConfig::new(import_dir.path())).expect("open import");
    let imp = imported
        .import_jsonl(&jsonl_path, false)
        .expect("import_jsonl");
    assert!(imp.integrity_ok);
    assert_eq!(imp.atoms_count, 65);
    assert!(
        imported
            .rebuild_projection_and_verify()
            .expect("imported parity")
            .parity_ok
    );

    let deref = imported
        .deref(DerefRequest {
            space_id: Some("w2a".into()),
            atom_ids: vec![single_res.atom.atom_id.clone()],
            blob_ids: Vec::new(),
            byte_offset: 0,
            byte_limit: 4096,
            include_quarantined: false,
            include_superseded: false,
            include_provenance: false,
            ..DerefRequest::default()
        })
        .expect("deref imported");
    assert_eq!(deref.atoms.len(), 1);

    let compact_rep = store
        .compact(CompactRequest {
            keep_events: true,
            prune_diagnostic_logs: false,
            dry_run: false,
        })
        .expect("compact keep_events");
    assert!(compact_rep.after_bytes > 0);
    assert!(
        store
            .rebuild_projection_and_verify()
            .expect("post-compact parity")
            .parity_ok
    );
}
