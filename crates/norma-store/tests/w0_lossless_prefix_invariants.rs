#![forbid(unsafe_code)]

use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, G26_EQUAL_BUDGET_TOKENS, GuardPolarity,
    MAX_ATOM_TOKENS, MICRO_ATOM_MAX_TOKENS, MICRO_ATOM_MIN_TOKENS, ScopeKey, WitnessKind,
    estimate_tokens, slice_text_micro_atoms_default,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompileRequest, LosslessMicroAtomRequest, NormaStore, PutBlobRequest,
    StoreConfig,
};

fn open_temp_store(tag: &str) -> (NormaStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "norma_w0_inv_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = NormaStore::open(StoreConfig::new(&dir)).expect("open temp store");
    (store, dir)
}

#[test]
fn w0_pillar1_lossless_micro_atoms_dedup_window_and_zero_orphans() {
    let (store, dir) = open_temp_store("p1");

    let unit = "Session checkpoint on cluster-east-04: throughput stabilized at 24500 req/s, p99 latency 3.8ms, checksum verified cleanly. ";
    let content = unit.repeat(95);
    assert!(content.len() > 10_000);

    let core_slices = slice_text_micro_atoms_default(&content);
    assert!(core_slices.len() >= 3);
    let rebuilt: String = core_slices.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(rebuilt, content);
    for (i, s) in core_slices.iter().enumerate() {
        assert!(s.token_len <= u32::from(MICRO_ATOM_MAX_TOKENS));
        if i + 1 < core_slices.len() {
            assert!(s.token_len >= u32::from(MICRO_ATOM_MIN_TOKENS));
        }
    }

    let r1 = store
        .assert_lossless_micro_atoms(LosslessMicroAtomRequest {
            space_id: "w0_p1".into(),
            subject: "cluster_log".into(),
            slot_prefix: "chunk".into(),
            scope: ScopeKey::global(),
            content: content.clone(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "test".into(),
            actor_agent: "w0".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_000),
        })
        .expect("assert lossless micro atoms");

    assert!(r1.slice_count >= 3);
    assert_eq!(r1.total_bytes, content.len());
    assert_eq!(
        store.blob_ref_count(&r1.blob_id).expect("ref count"),
        Some(i64::try_from(r1.slice_count).unwrap_or(0))
    );

    let mut reassembled = String::new();
    for aid in &r1.atom_ids {
        let atom = store.get_atom(aid).expect("get atom").expect("atom exists");
        assert!(atom.token_len <= MAX_ATOM_TOKENS);
        assert!(atom.deref_blobs.contains(&r1.blob_id));
        if let AtomKind::State {
            value: AtomValue::Literal(seg),
            ..
        } = atom.kind
        {
            reassembled.push_str(&seg);
        }
    }
    assert_eq!(reassembled, content);

    let r2 = store
        .assert_lossless_micro_atoms(LosslessMicroAtomRequest {
            space_id: "w0_p1".into(),
            subject: "cluster_log_dup".into(),
            slot_prefix: "chunk".into(),
            scope: ScopeKey::global(),
            content: content.clone(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "test".into(),
            actor_agent: "w0".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_001_000),
        })
        .expect("second deduplicated assert");
    assert_eq!(r1.blob_id, r2.blob_id);

    let mid = content.len() / 2;
    let win = store
        .read_blob_window(&r1.blob_id, mid, 512)
        .expect("read sliding window");
    assert_eq!(win.blob_id, r1.blob_id);
    assert!(!win.text.is_empty());
    assert!(win.byte_start <= mid);
    assert!(win.byte_end > win.byte_start);
    assert!(content.contains(&win.text));

    let orphan_meta = store
        .put_blob(PutBlobRequest {
            space_id: "w0_p1".into(),
            kind: norma_core::BlobKind::TextUtf8,
            hint: "orphan-test".into(),
            data: b"orphan payload never referenced by any atom".to_vec(),
            actor_harness: "test".into(),
            actor_agent: "w0".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_002_000),
        })
        .expect("put orphan blob");
    assert_eq!(
        store
            .blob_ref_count(&orphan_meta.blob_id)
            .expect("orphan ref"),
        Some(0)
    );
    assert!(
        store
            .sweep_unreferenced_blob(&orphan_meta.blob_id)
            .expect("sweep orphan")
    );
    assert_eq!(
        store.blob_ref_count(&orphan_meta.blob_id).expect("swept"),
        None
    );
    assert!(
        !store
            .sweep_unreferenced_blob(&r1.blob_id)
            .expect("must not sweep referenced blob")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w0_pillar2_ncz1_event_compression_preserves_hash_chain_and_replay() {
    let (store, dir) = open_temp_store("p2");

    let payload = "alpha beta gamma delta epsilon zeta eta theta ".repeat(14);
    let mut req = AssertRequest::new(
        "w0_p2",
        ScopeKey::global(),
        AtomKind::State {
            subject: "ledger_comp".into(),
            slot: "detail".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(payload.clone()),
        },
        WitnessKind::ToolReceipt,
    );
    req.evidence_ref = "receipt://w0-p2/single-event-compression-check-0001".into();
    req.now_ms = Some(1_700_000_010_000);
    let resp = store.assert_atom(req).expect("assert single atom");
    assert!(resp.atom.token_len <= MAX_ATOM_TOKENS);

    let mut bulk_items = Vec::new();
    for i in 0..8 {
        let mut inp = BulkAtomInput::new(
            "w0_p2",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("bulk_item_{i:02}"),
                slot: "summary".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(payload.clone()),
            },
            WitnessKind::ToolReceipt,
        );
        inp.evidence_ref = format!("receipt://w0-p2/bulk-{i:02}");
        bulk_items.push(BulkIngestItem::Atom(Box::new(inp)));
    }
    let bulk_report = store.ingest_batch(bulk_items).expect("bulk ingest");
    assert_eq!(bulk_report.atoms_inserted, 8);
    store
        .put_blob(PutBlobRequest {
            space_id: "w0_p2".into(),
            kind: norma_core::BlobKind::TextUtf8,
            hint: "alpha beta gamma delta epsilon zeta eta theta ".repeat(12),
            data: b"w0-p2-binary-ncz1-check".to_vec(),
            actor_harness: "test".into(),
            actor_agent: "w0".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_011_000),
        })
        .expect("put blob for binary NCZ1 ledger check");

    let events = store
        .inspect_events(Some("w0_p2"), None, 50)
        .expect("inspect events");
    assert!(!events.is_empty());
    for ev in &events {
        assert!(ev.verify_hash(), "event hash mismatch at seq {}", ev.seq);
    }

    let chain = store.verify_event_chain().expect("verify chain");
    assert!(chain.valid);
    let parity = store
        .rebuild_projection_and_verify()
        .expect("verify parity");
    assert!(parity.parity_ok);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w0_pillar3_relative_time_anchors_to_historical_session_date() {
    let (store, dir) = open_temp_store("p3");

    let ingest_ms_2026: i64 = 1_796_900_000_000;

    let mut req_a = AssertRequest::new(
        "w0_p3",
        ScopeKey::global(),
        AtomKind::State {
            subject: "alice".into(),
            slot: "marathon_note".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "Alice finished the mountain marathon yesterday in crisp weather".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    req_a.anchors = vec![Anchor::ProbeHash {
        probe_key: "conv_2023-05-10".into(),
        expected_blake3_hex: "0".repeat(64),
    }];
    req_a.now_ms = Some(ingest_ms_2026);
    store.assert_atom(req_a).expect("assert marathon atom");

    let mut req_b = AssertRequest::new(
        "w0_p3",
        ScopeKey::global(),
        AtomKind::State {
            subject: "alice".into(),
            slot: "concert_note".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-05-20] Alice attended the jazz concert yesterday downtown".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    req_b.now_ms = Some(ingest_ms_2026);
    store.assert_atom(req_b).expect("assert concert atom");

    let mut compile_req = CompileRequest::new("w0_p3");
    compile_req.session_id = "s_query".into();
    compile_req.query = "How many days between Alice marathon and jazz concert?".into();
    compile_req.budget_tokens = 1_200;
    let resp = store.compile(compile_req).expect("compile temporal");
    let direct = resp
        .tier0_direct_answer
        .expect("expected tier0 day-diff answer");
    assert!(
        direct.contains("10 days")
            && direct.contains("2023-05-09")
            && direct.contains("2023-05-19"),
        "unexpected direct answer: {direct}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w0_pillar4_g26_deterministic_hard_pin_frozen_prefix_100pct() {
    let (store, dir) = open_temp_store("p4");

    let mut pin_a = AssertRequest::new(
        "w0_p4",
        ScopeKey::global(),
        AtomKind::Guard {
            target: "deploy".into(),
            polarity: GuardPolarity::Forbid,
            rule: "never push directly to remote main".into(),
            redirect: Some("land locally after verification".into()),
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
    );
    pin_a.now_ms = Some(1_700_000_000_000);
    store.assert_atom(pin_a).expect("assert hard_pin guard");

    let mut pin_b = AssertRequest::new(
        "w0_p4",
        ScopeKey::global(),
        AtomKind::Guard {
            target: "safety".into(),
            polarity: GuardPolarity::Require,
            rule: "forbid unsafe_code across all crates".into(),
            redirect: None,
            hard_pin: true,
        },
        WitnessKind::TestPass,
    );
    pin_b.now_ms = Some(1_700_000_001_000);
    store.assert_atom(pin_b).expect("assert e2 hard_pin guard");

    let mut unpinned = AssertRequest::new(
        "w0_p4",
        ScopeKey::global(),
        AtomKind::Guard {
            target: "style".into(),
            polarity: GuardPolarity::Require,
            rule: "draft note not pinned".into(),
            redirect: None,
            hard_pin: false,
        },
        WitnessKind::ModelAssertion,
    );
    unpinned.now_ms = Some(1_700_000_002_000);
    store.assert_atom(unpinned).expect("assert non-pinned");

    for (idx, topic) in ["espresso", "kubernetes", "compiler", "latency"]
        .iter()
        .enumerate()
    {
        let mut sc = ScopeKey::global();
        sc.session = Some(format!("sess_2025-04-{:02}", 10 + idx));
        let mut r = AssertRequest::new(
            "w0_p4",
            sc,
            AtomKind::State {
                subject: (*topic).into(),
                slot: "status".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{topic} subsystem verified green")),
            },
            WitnessKind::ToolReceipt,
        );
        r.now_ms = Some(1_700_000_010_000 + i64::try_from(idx).unwrap_or(0) * 1_000);
        store.assert_atom(r).expect("assert dynamic fact");
    }

    let queries = [
        "espresso subsystem status",
        "kubernetes verification status",
        "compiler subsystem check",
        "latency status across sessions",
    ];
    let mut prev_hash: Option<String> = None;
    let mut prev_prefix: Option<String> = None;
    let mut unchanged_hits = 0usize;

    for (idx, q) in queries.iter().enumerate() {
        let mut req = CompileRequest::new("w0_p4");
        req.session_id = format!("q_{idx}");
        req.query = (*q).into();
        req.budget_tokens = G26_EQUAL_BUDGET_TOKENS;
        req.known_prefix_hash = prev_hash.clone();
        let pack = store
            .compile_g26_equal_budget(&req)
            .expect("compile g26 equal budget");

        assert!(pack.telemetry.total_tokens <= G26_EQUAL_BUDGET_TOKENS);
        assert_eq!(
            pack.telemetry.total_tokens,
            estimate_tokens(&pack.full_prompt)
        );
        assert!(
            pack.frozen_prefix
                .contains("never push directly to remote main")
        );
        assert!(
            pack.frozen_prefix
                .contains("forbid unsafe_code across all crates")
        );
        assert!(!pack.frozen_prefix.contains("draft note not pinned"));

        if let Some(ref expected) = prev_prefix {
            assert_eq!(&pack.frozen_prefix, expected);
            assert!(pack.telemetry.prefix_unchanged);
            unchanged_hits += 1;
        }
        prev_hash = Some(pack.telemetry.prefix_hash_hex);
        prev_prefix = Some(pack.frozen_prefix);
    }

    assert_eq!(unchanged_hits, queries.len() - 1);

    let _ = std::fs::remove_dir_all(&dir);
}
