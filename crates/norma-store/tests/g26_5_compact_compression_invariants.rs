#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkAtomStatus, BulkIngestItem};
use norma_store::config::{NMG1_BLOBS_FILE, NMG1_META_FILE, NMG1_SEGMENT_FILE, NMG1_WAL_FILE};
use norma_store::{
    AssertRequest, CompactRequest, DerefRequest, NormaStore, PutBlobRequest, RecallRequest,
    StatusRequest, StoreConfig,
};

fn total_store_bytes(dir: &Path) -> u64 {
    let mut total: u64 = [
        NMG1_SEGMENT_FILE,
        NMG1_WAL_FILE,
        NMG1_BLOBS_FILE,
        NMG1_META_FILE,
        norma_engine::GLOBAL_SEQ_FILE_NAME,
    ]
    .iter()
    .filter_map(|name| fs::metadata(dir.join(name)).ok().map(|m| m.len()))
    .sum();
    for sub in ["spaces", norma_engine::WAL_SHARDS_DIR_NAME] {
        if let Ok(entries) = fs::read_dir(dir.join(sub)) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    total
}

fn make_repetitive_blob(idx: usize, repeats: usize) -> Vec<u8> {
    let template = idx % 8;
    let space = match idx % 3 {
        0 => "prod-alpha",
        1 => "prod-beta",
        _ => "prod-gamma",
    };
    let mut out = String::with_capacity(repeats * 144 + 128);
    out.push_str(&format!(
        "# Transcript record={idx:05} template={template:02} space={space}\n"
    ));
    for line in 0..repeats {
        out.push_str(&format!(
            "[step:{line:03}] svc=norma-kernel-v2 shard={template:02} space={space} op=reconcile_epistemic_slot status=verified latency_us=412\n"
        ));
    }
    out.into_bytes()
}

fn deref_slice(
    space: &str,
    blob_id: String,
    byte_offset: usize,
    byte_limit: usize,
) -> DerefRequest {
    DerefRequest {
        space_id: Some(space.into()),
        atom_ids: Vec::new(),
        blob_ids: vec![blob_id],
        byte_offset,
        byte_limit,
        include_quarantined: false,
        include_superseded: false,
        include_provenance: false,
        ..DerefRequest::default()
    }
}

fn status_counts(store: &NormaStore) -> BTreeMap<String, u64> {
    store
        .status(StatusRequest::default())
        .expect("status")
        .counts_by_status
}

#[test]
fn g26_5_nmg1_compact_sweeps_orphans_and_preserves_recall_and_blobs() {
    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let seg_path = tmp.path().join(NMG1_SEGMENT_FILE);
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");

    let spaces = ["prod-alpha", "prod-beta", "prod-gamma"];
    let mut live_blobs = Vec::new();
    let mut live_raw_bytes = 0u64;

    for i in 0..120usize {
        let sp = spaces[i % spaces.len()];
        let data = make_repetitive_blob(i, 64);
        live_raw_bytes += data.len() as u64;
        let meta = store
            .put_blob(PutBlobRequest {
                space_id: sp.into(),
                kind: BlobKind::DiagnosticLog,
                hint: format!("live blob {i:03}"),
                data: data.clone(),
                actor_agent: "g26".into(),
                actor_harness: "test".into(),
                session_id: format!("s-{i}"),
                now_ms: None,
            })
            .expect("put live blob");
        live_blobs.push((sp.to_owned(), meta.blob_id, data));
    }

    let mut bulk = Vec::with_capacity(180);
    for (i, (sp, bid, _)) in live_blobs.iter().enumerate() {
        let mut inp = BulkAtomInput::new(
            sp.as_str(),
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("svc:g26_{i:04}"),
                slot: "endpoint".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("norma_g26_token_{i:04} verified_ok")),
            },
            WitnessKind::ToolReceipt,
        );
        inp.deref_blobs = vec![bid.clone()];
        if i % 10 == 9 {
            inp.target_status = BulkAtomStatus::Quarantine;
        }
        bulk.push(BulkIngestItem::Atom(Box::new(inp)));
    }
    store.ingest_batch(bulk).expect("ingest_batch");

    let orphan_count = 60usize;
    for i in 0..orphan_count {
        let mut orphan = Vec::with_capacity(32 * 1024);
        let mut x = (i as u64 + 99).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for _ in 0..(32 * 1024 / 8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            orphan.extend_from_slice(&x.to_le_bytes());
        }
        let _ = store
            .put_blob(PutBlobRequest {
                space_id: spaces[i % spaces.len()].into(),
                kind: BlobKind::DiagnosticLog,
                hint: format!("orphan {i:03}"),
                data: orphan,
                actor_agent: "g26".into(),
                actor_harness: "test".into(),
                session_id: "orphan".into(),
                now_ms: None,
            })
            .expect("put orphan");
    }

    let before_counts = status_counts(&store);
    let queries = [
        ("prod-alpha", "norma_g26_token_0000"),
        ("prod-beta", "norma_g26_token_0001"),
        ("prod-gamma", "norma_g26_token_0002"),
    ];
    let before_recall: Vec<Vec<String>> = queries
        .iter()
        .map(|(sp, q)| {
            let mut req = RecallRequest::new(*sp, *q);
            req.limit = 10;
            store
                .recall(&req)
                .expect("recall before")
                .hits
                .into_iter()
                .map(|h| h.atom.atom_id)
                .collect()
        })
        .collect();

    let before_total = total_store_bytes(tmp.path());
    let report = store
        .compact(CompactRequest {
            dry_run: false,
            keep_events: false,
            prune_diagnostic_logs: false,
        })
        .expect("compact");
    let after_total = total_store_bytes(tmp.path());

    assert!(report.integrity_ok);
    assert!(report.permissions_ok);
    assert!(report.blobs_swept >= orphan_count as u64);
    assert!(after_total < before_total);
    assert!(live_raw_bytes > after_total);
    assert_eq!(before_counts, status_counts(&store));

    for (idx, (sp, q)) in queries.iter().enumerate() {
        let mut req = RecallRequest::new(*sp, *q);
        req.limit = 10;
        let after_ids: Vec<String> = store
            .recall(&req)
            .expect("recall after")
            .hits
            .into_iter()
            .map(|h| h.atom.atom_id)
            .collect();
        assert_eq!(before_recall[idx], after_ids);
    }

    for (sp, bid, raw) in live_blobs.iter().take(10) {
        let deref = store
            .deref(deref_slice(sp, bid.clone(), 0, raw.len() + 64))
            .expect("deref live blob");
        assert_eq!(deref.blobs.len(), 1);
        assert_eq!(deref.blobs[0].data, *raw);
    }

    assert!(store.verify_event_chain().expect("chain").valid);
    assert!(
        store
            .rebuild_projection_and_verify()
            .expect("parity")
            .parity_ok
    );
    assert!(store.doctor().expect("doctor").healthy);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db_mode = fs::metadata(&seg_path)
            .expect("seg meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(db_mode, 0o600);
    }
}

#[test]
fn g26_5_dry_run_and_keep_events_leave_chain_intact() {
    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");
    store
        .assert_atom(AssertRequest::new(
            "g26-dry",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:dry".into(),
                slot: "state".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("nominal".into()),
            },
            WitnessKind::ToolReceipt,
        ))
        .expect("assert");

    let dry = store
        .compact(CompactRequest {
            dry_run: true,
            keep_events: false,
            prune_diagnostic_logs: false,
        })
        .expect("dry compact");
    assert!(dry.dry_run);
    assert!(dry.integrity_ok);

    let keep = store
        .compact(CompactRequest {
            dry_run: false,
            keep_events: true,
            prune_diagnostic_logs: false,
        })
        .expect("keep compact");
    assert_eq!(keep.events_before, keep.events_after);
    assert!(store.verify_event_chain().expect("chain").valid);
    assert!(
        store
            .rebuild_projection_and_verify()
            .expect("parity")
            .parity_ok
    );
}
