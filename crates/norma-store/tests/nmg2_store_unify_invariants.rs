#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use norma_core::json::{FromJson, ToJson, from_json_str, to_json_vec};
use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkAtomStatus, BulkBlobInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompactRequest, CompileRequest, NormaStore, PutBlobRequest, RecallRequest,
    StatusRequest, StoreConfig, TempDirGuard, TransitionAction, TransitionRequest,
};

#[test]
fn nmg2_no_aux_sidecar_and_tempdir_guard_reexport() {
    let dir = TempDirGuard::new("nmg2_no_aux").expect("tempdir");
    let data_dir = dir.path().to_path_buf();
    {
        let store = NormaStore::open(StoreConfig::new(&data_dir)).expect("open");
        let mut req = AssertRequest::new(
            "sp_nmg2",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:gateway".into(),
                slot: "port".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Int(8443),
            },
            WitnessKind::ToolReceipt,
        );
        req.now_ms = Some(10_000);
        let resp = store
            .assert_atom_idempotent(req, Some("idem-1"))
            .expect("assert");
        let _ = store
            .put_blob(PutBlobRequest {
                space_id: "sp_nmg2".into(),
                kind: BlobKind::TextUtf8,
                hint: "config_doc".into(),
                data: "gateway port is 8443".repeat(120).into_bytes(),
                actor_harness: "test".into(),
                actor_agent: "test".into(),
                session_id: "s1".into(),
                now_ms: Some(10_001),
            })
            .expect("put blob");

        let mut creq = CompileRequest::new("sp_nmg2");
        creq.query = "gateway port".into();
        creq.now_ms = Some(10_002);
        let cresp = store.compile(creq).expect("compile");
        assert!(!cresp.prefix_hash.is_empty());

        let rep = store
            .assert_atom_idempotent(
                AssertRequest::new(
                    "sp_nmg2",
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: "svc:other".into(),
                        slot: "port".into(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Int(9000),
                    },
                    WitnessKind::ToolReceipt,
                ),
                Some("idem-1"),
            )
            .expect("idempotent replay");
        assert_eq!(rep.atom.atom_id, resp.atom.atom_id);
        assert!(!data_dir.join("nmg1.aux").exists());
    }

    let reopened = NormaStore::open(StoreConfig::new(&data_dir)).expect("reopen");
    assert!(!data_dir.join("nmg1.aux").exists());
    let pfx = reopened.get_space_prefix_info("sp_nmg2").expect("prefix");
    assert!(!pfx.prefix_hash.is_empty());
    assert_eq!(reopened.blob_count(), 1);
    let chain = reopened.verify_event_chain().expect("chain");
    assert!(chain.valid);

    let r = reopened
        .recall(&RecallRequest::new("sp_nmg2", "gateway 8443"))
        .expect("recall");
    assert!(!r.hits.is_empty());
}

#[test]
fn nmg2_dto_to_json_from_json_roundtrips() {
    let areq = AssertRequest::new(
        "sp_json",
        ScopeKey::global(),
        AtomKind::State {
            subject: "k".into(),
            slot: "v".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("val".into()),
        },
        WitnessKind::ToolReceipt,
    );
    let bytes = to_json_vec(&areq);
    let parsed: AssertRequest =
        from_json_str(std::str::from_utf8(&bytes).expect("utf8")).expect("from_json AssertRequest");
    assert_eq!(parsed.space_id, "sp_json");

    let rreq = RecallRequest::new("sp_json", "hello");
    let rjson = String::from_utf8(to_json_vec(&rreq)).expect("utf8");
    let rparsed: RecallRequest = from_json_str(&rjson).expect("RecallRequest");
    assert_eq!(rparsed.query, "hello");
    assert_eq!(rparsed.limit, rreq.limit);

    let treq = TransitionRequest {
        space_id: "sp_json".into(),
        atom_id: "a1".into(),
        expected_rev: Some(1),
        action: TransitionAction::Supersede {
            new_atom_id: "a2".into(),
        },
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: "ev".into(),
        reason: Some("updated".into()),
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "s1".into(),
        read_cut_seq: 0,
        causal_parents: vec![1],
        now_ms: Some(42),
    };
    let tjson = String::from_utf8(to_json_vec(&treq)).expect("utf8");
    let tparsed: TransitionRequest = from_json_str(&tjson).expect("TransitionRequest");
    assert_eq!(tparsed.action, treq.action);

    let creq = CompactRequest {
        dry_run: true,
        keep_events: true,
        prune_diagnostic_logs: false,
    };
    let cjson = String::from_utf8(to_json_vec(&creq)).expect("utf8");
    let cparsed: CompactRequest = from_json_str(&cjson).expect("CompactRequest");
    assert_eq!(cparsed, creq);

    let bitem = BulkIngestItem::DocumentWithAtoms {
        blob: BulkBlobInput::text("sp_json", BlobKind::TextUtf8, "h", "hello"),
        atoms: vec![{
            let mut a = BulkAtomInput::new(
                "sp_json",
                ScopeKey::global(),
                AtomKind::State {
                    subject: "s".into(),
                    slot: "p".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Bool(true),
                },
                WitnessKind::ToolReceipt,
            );
            a.target_status = BulkAtomStatus::Superseded {
                superseded_by: Some("a_next".into()),
            };
            a
        }],
    };
    let bjson = String::from_utf8(to_json_vec(&bitem)).expect("utf8");
    let bparsed: BulkIngestItem = from_json_str(&bjson).expect("BulkIngestItem");
    match bparsed {
        BulkIngestItem::DocumentWithAtoms { blob, atoms } => {
            assert_eq!(blob.hint, "h");
            assert_eq!(atoms.len(), 1);
        }
        _ => panic!("wrong variant"),
    }

    let min_req: RecallRequest =
        from_json_str(r#"{"space_id":"s1"}"#).expect("RecallRequest defaults");
    assert_eq!(min_req.space_id, "s1");
    assert_eq!(min_req.limit, 20);
    let _ = (BTreeMap::<String, String>::new(), StatusRequest::default());
    let _ = <AssertRequest as ToJson>::to_json;
    let _ = <AssertRequest as FromJson>::from_json;
}

#[test]
fn nmg2_multi_space_parallel_and_sheaf_consistency() {
    let dir = TempDirGuard::new("nmg2_multi_sheaf").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");
    for (sp, text) in [
        ("sp_a", "alpha service uses quantum encryption protocol"),
        ("sp_b", "beta service uses quantum routing mesh"),
    ] {
        store
            .assert_atom(AssertRequest::new(
                sp,
                ScopeKey::global(),
                AtomKind::State {
                    subject: sp.into(),
                    slot: "desc".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(text.into()),
                },
                WitnessKind::ToolReceipt,
            ))
            .expect("assert");
    }
    let multi = store
        .recall_spaces(&["sp_a", "sp_b"], "quantum", 5)
        .expect("multi_space recall");
    assert_eq!(multi.len(), 2);
    assert!(multi.iter().all(|(_, hits)| !hits.is_empty()));

    let sheaf = store
        .check_space_sheaf_consistency("sp_a")
        .expect("sheaf check");
    assert!(sheaf.consistent);
}
