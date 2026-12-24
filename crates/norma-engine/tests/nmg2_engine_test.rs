#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use norma_core::json::{from_json_str, to_json_string};
use norma_core::{
    AtomKind, AtomValue, BlobKind, BlobMeta, Cardinality, ChapterSynopsis, DocumentSynopsis,
    EpistemicTier, EventType, LifecycleState, OutcomeVerdict, SalientEntity, ScopeKey,
    SynopsisPhase, WitnessKind, compute_body_hash,
};
use norma_engine::epistemic::parity::ProjectionParityReport;
use norma_engine::epistemic::{
    AssertRequest, EpistemicResult, SpaceMeta, SupersessionEdge, TransitionAction,
    TransitionRequest,
};
use norma_engine::frame_store::FrameRecord;
use norma_engine::graph_recall::RecallConfig;
use norma_engine::jsonl_io::{ExportReport, ImportReport};
use norma_engine::ledger::{
    ChainVerifyReport, EventLedger, EventRecord, LedgerOp, LedgerPayload, compute_record_hash,
    compute_record_hash_v1,
};
use norma_engine::native_db::{
    AuxBlobRecord, BackupReport, BlobRecordMeta, BlobSlice, BlobSweepReport, CheckpointReport,
    DoctorReport, GlobalEventInput, NativeDbConfig, NativeDbStats, RecallMatch, ResolvedChainHop,
    ResolvedRelationChain, SpaceSummary,
};
use norma_engine::{NativeDb, SheafConsistencyReport, SoaBlockHeader};

fn make_state_req(
    space_id: &str,
    session_id: &str,
    subj: &str,
    slot: &str,
    val: &str,
) -> AssertRequest {
    let mut req = AssertRequest::new(
        space_id,
        ScopeKey {
            workspace: Some("ws".into()),
            repo: Some("norma".into()),
            task: None,
            session: Some(session_id.into()),
        },
        AtomKind::State {
            subject: subj.into(),
            slot: slot.into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(val.into()),
        },
        WitnessKind::ToolReceipt,
    );
    req.session_id = session_id.into();
    req.evidence_ref = format!("ev:{space_id}:{subj}:{slot}");
    req
}

#[test]
fn soa_header_alignment_and_unified_bmp_sheaf_parallel() -> EpistemicResult<()> {
    assert_eq!(std::mem::size_of::<SoaBlockHeader>(), 64);
    assert_eq!(std::mem::align_of::<SoaBlockHeader>(), 64);

    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let db = NativeDb::open_default(tmp.path())?;

    let a1 = db.assert_atom(make_state_req(
        "sp-alpha",
        "s1",
        "rust_kernel",
        "backend",
        "silicon_pure_zero_json",
    ))?;
    let a2 = db.assert_atom(make_state_req(
        "sp-alpha",
        "s1",
        "rust_kernel",
        "index",
        "bmp_b64_hypergraph_sheaf",
    ))?;
    let _b1 = db.assert_atom(make_state_req(
        "sp-beta",
        "s1",
        "norma_store",
        "engine_mode",
        "silicon_pure_unification",
    ))?;
    let _c1 = db.assert_atom(make_state_req(
        "sp-gamma",
        "s1",
        "portal_edge",
        "crypto_mode",
        "silicon_pure_blake3",
    ))?;

    db.add_hyperedge(
        "sp-alpha",
        &a1.atom.atom_id,
        "depends_on",
        &a2.atom.atom_id,
        65_535,
    )?;

    let terms = db.intern_space_query_terms("sp-alpha", &["silicon", "bmp"])?;
    assert!(!terms.is_empty());

    let bmp_hits = db.query_space_bmp("sp-alpha", &terms, 10, true)?;
    assert!(!bmp_hits.is_empty());

    let mut zero_clone_scores = Vec::new();
    db.score_space_doc_ids(
        "sp-alpha",
        &terms,
        &["rust_kernel"],
        10,
        &mut zero_clone_scores,
    )?;
    assert!(!zero_clone_scores.is_empty());

    let doc_ids: Vec<u32> = zero_clone_scores.iter().map(|&(d, _)| d).collect();
    let atoms = db.materialize_top_k_atoms("sp-alpha", &doc_ids)?;
    assert!(!atoms.is_empty());

    let (soa_len, active_bits_nonempty, stats) = db.with_space_soa("sp-alpha", |soa, ep| {
        assert_eq!(soa.len(), ep.atoms().len());
        (soa.len(), !soa.active_bitset.is_empty(), soa.header)
    })?;
    assert_eq!(soa_len, 2);
    assert!(active_bits_nonempty);
    assert_eq!(stats.active_count, 2);
    let summary = db.space_soa_stats("sp-alpha")?;
    assert_eq!(summary.active_atom_count, 2);

    let cfg = RecallConfig::default();
    let unified = db.recall_space_unified("sp-alpha", &cfg, &["silicon"], &["rust_kernel"])?;
    assert!(!unified.is_empty());

    let parallel =
        db.multi_space_recall_parallel(&["sp-alpha", "sp-beta", "sp-gamma"], "silicon", &cfg)?;
    assert_eq!(parallel.len(), 3);
    assert!(parallel.iter().all(|(_, hits)| !hits.is_empty()));

    let sheaf_ok = db.check_space_sheaf_consistency("sp-alpha")?;
    assert!(sheaf_ok.consistent);
    assert_eq!(sheaf_ok.total_energy_q16, 0);

    db.transition_atom(TransitionRequest {
        space_id: "sp-alpha".into(),
        atom_id: a2.atom.atom_id.clone(),
        expected_rev: Some(a2.atom.revision),
        action: TransitionAction::Quarantine,
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "test:quarantine".into(),
        reason: None,
        actor_harness: "test".into(),
        actor_agent: "agent".into(),
        session_id: "s1".into(),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: None,
    })?;

    let sheaf_conflict = db.check_space_sheaf_consistency("sp-alpha")?;
    assert!(!sheaf_conflict.consistent);
    assert!(sheaf_conflict.total_energy_q16 > 0);
    assert!(!sheaf_conflict.conflict_hyperedges.is_empty());

    let _ = db.checkpoint_compact()?;
    drop(db);

    let reopened = NativeDb::open_default(tmp.path())?;
    let bmp_after = reopened.query_space_bmp(
        "sp-alpha",
        &reopened.intern_space_query_terms("sp-alpha", &["silicon"])?,
        10,
        true,
    )?;
    assert_eq!(bmp_after.len(), 1);
    assert_eq!(
        reopened.materialize_top_k_atoms("sp-alpha", &[bmp_after[0].0])?[0].atom_id,
        a1.atom.atom_id
    );
    Ok(())
}

#[test]
fn aux_wal_crash_recovery_before_checkpoint_and_v6_persistence() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let db = NativeDb::open(tmp.path(), NativeDbConfig::default())?;

    let bmeta = BlobMeta {
        blob_id: "b3:0123456789abcdef0123456789abcdef".into(),
        kind: BlobKind::TextUtf8,
        byte_len: 128,
        est_tokens: 32,
        ref_count: 1,
        created_seq: 7,
        hint: "crash-proof-blob".into(),
        created_at_ms: 1_700_000_000_000,
    };
    let stored_meta = db.record_blob_meta("aux-sp", bmeta.clone(), true)?;
    assert_eq!(stored_meta.blob_id, bmeta.blob_id);

    let receipt = norma_engine::AuxIdempotencyReceipt {
        status_code: 200,
        atom_id: [7u8; 16],
        rev: 42,
        body_digest: *blake3::hash(br#"{"ok":true,"seq":42}"#).as_bytes(),
    };
    db.record_idempotency("idem-key-1", receipt)?;
    db.update_space_prefix_state("aux-sp", 3, "pref-hash-v6")?;

    let syn = DocumentSynopsis {
        doc_id: "doc-1".into(),
        total_bytes: 512,
        token_count: 128,
        chapters: vec![ChapterSynopsis {
            chapter_index: 0,
            phase: SynopsisPhase::Beginning,
            title: "Intro".into(),
            key_sentence: "Pure silicon kernel.".into(),
            entities: vec!["norma".into()],
            byte_start: 0,
            byte_end: 256,
        }],
        salient_entities: vec![SalientEntity {
            name: "norma".into(),
            mentions: 4,
            section_spread: 1,
            salience_score: 900,
        }],
        rendered: "Intro summary".into(),
    };
    db.upsert_space_synopsis("aux-sp", syn.clone())?;

    let gseq = db.append_global_event(GlobalEventInput {
        space_id: "aux-sp".into(),
        atom_id: "atom-g1".into(),
        event_type: EventType::Assert,
        actor_harness: "test".into(),
        actor_session: "s1".into(),
        read_cut_seq: 0,
        causal_parents: vec![],
        witness_kind: WitnessKind::ToolReceipt,
        witness_ref: "ref:1".into(),
        expected_rev: None,
        resulting_rev: 1,
        payload_json: r#"{"v":1}"#.into(),
        created_at_ms: 1_700_000_000_123,
        engine_seq: 11,
        engine_event_count: 1,
    })?;
    assert_eq!(gseq, 1);
    assert!(db.wal_bytes() > 0);
    drop(db);

    let crash_reopened = NativeDb::open_default(tmp.path())?;
    assert_eq!(crash_reopened.blob_count()?, 1);
    assert_eq!(
        crash_reopened.list_blob_ids()?,
        vec!["b3:0123456789abcdef0123456789abcdef".to_owned()]
    );
    assert_eq!(
        crash_reopened
            .get_blob_meta("0123456789abcdef0123456789abcdef")?
            .map(|m| m.hint),
        Some("crash-proof-blob".into())
    );
    assert_eq!(
        crash_reopened.check_idempotency("idem-key-1")?,
        Some(receipt)
    );
    assert_eq!(
        crash_reopened.space_prefix_state("aux-sp")?,
        Some((3, "pref-hash-v6".into()))
    );
    assert_eq!(crash_reopened.space_synopses("aux-sp")?, vec![syn.clone()]);
    let (head_g, evs) = crash_reopened.global_events_after(0, 10)?;
    assert_eq!(head_g, 1);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].atom_id, "atom-g1");
    assert_eq!(crash_reopened.translate_engine_seq(1)?, 11);
    assert_eq!(crash_reopened.translate_read_cut_seq("aux-sp", 1)?, 11);

    let _ = crash_reopened.checkpoint_compact()?;
    assert_eq!(crash_reopened.wal_bytes(), 0);
    drop(crash_reopened);

    let ckpt_reopened = NativeDb::open_default(tmp.path())?;
    assert_eq!(ckpt_reopened.blob_count()?, 1);
    assert_eq!(
        ckpt_reopened.check_idempotency("idem-key-1")?,
        Some(receipt)
    );
    assert_eq!(
        ckpt_reopened.space_prefix_state("aux-sp")?,
        Some((3, "pref-hash-v6".into()))
    );
    assert_eq!(ckpt_reopened.space_synopses("aux-sp")?, vec![syn]);
    assert_eq!(ckpt_reopened.global_events_after(0, 10)?.0, 1);
    Ok(())
}

#[test]
fn disjoint_spaces_concurrent_reads_and_writes() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let db = NativeDb::open_default(tmp.path())?;
    let spaces = ["d0", "d1", "d2", "d3"];

    std::thread::scope(|s| -> EpistemicResult<()> {
        let mut handles = Vec::new();
        for (idx, sp) in spaces.iter().enumerate() {
            let db_ref = &db;
            handles.push(s.spawn(move || -> EpistemicResult<()> {
                for i in 0..40usize {
                    let req = make_state_req(
                        sp,
                        "sess-par",
                        &format!("entity_{idx}_{i}"),
                        "state",
                        &format!("val_{idx}_{i}"),
                    );
                    let _ = db_ref.assert_atom(req)?;
                }
                let hits = db_ref.recall_space(sp, "entity", &RecallConfig::default())?;
                assert!(!hits.is_empty());
                Ok(())
            }));
        }
        for h in handles {
            h.join().expect("thread join")?;
        }
        Ok(())
    })?;

    for sp in spaces {
        let active = db.list_active_atoms(sp, 100)?;
        assert_eq!(active.len(), 40);
        assert!(db.verify_space_chain(sp)?.valid);
    }
    Ok(())
}

#[test]
fn event_hash_v2_and_v1_backward_compat() -> Result<(), Box<dyn std::error::Error>> {
    let kind = AtomKind::State {
        subject: "alice".into(),
        slot: "city".into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal("tokyo".into()),
    };
    let atom = norma_core::Atom {
        atom_id: "atom-v1".into(),
        space_id: "sp".into(),
        revision: 1,
        scope: ScopeKey::default(),
        kind: kind.clone(),
        slot_key: None,
        subjects: vec!["alice".into()],
        body_hash: compute_body_hash(&kind),
        tier: EpistemicTier::E1Corroborated,
        status: LifecycleState::Active,
        origin_seq: 1,
        verified_seq: None,
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: Default::default(),
        token_len: 4,
        deref_blobs: Vec::new(),
        created_at_ms: 1000,
        updated_at_ms: 1000,
    };

    let mut ev_v1 = EventRecord {
        event_seq: 1,
        event_id: "ev-1".into(),
        space_id: "sp".into(),
        atom_id: "atom-v1".into(),
        event_kind: EventType::Assert,
        actor_harness: "test".into(),
        actor_agent: "agent".into(),
        session_id: "s1".into(),
        read_cut_seq: 0,
        expected_rev: None,
        resulting_rev: 1,
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: "ref".into(),
        causal_parents: vec![],
        payload: LedgerPayload {
            ops: vec![LedgerOp::atom_ref_from_atom(&atom)],
            frame_id: None,
            note: None,
        },
        prev_hash: [0u8; 32],
        event_hash: [0u8; 32],
        created_at_ms: 1000,
    };
    ev_v1.event_hash = compute_record_hash_v1(&ev_v1)?;
    assert_ne!(ev_v1.event_hash, compute_record_hash(&ev_v1)?);

    let mut ledger = EventLedger::new();
    ledger.push_verified(ev_v1.clone())?;

    let mut ev_v2 = ev_v1.clone();
    ev_v2.event_seq = 2;
    ev_v2.event_id = "ev-2".into();
    ev_v2.prev_hash = ev_v1.event_hash;
    ev_v2.event_hash = compute_record_hash(&ev_v2)?;
    ledger.push_verified(ev_v2)?;

    let rep = ledger.verify_chain();
    assert!(rep.valid, "chain failed: {:?}", rep.reason);
    let encoded = ledger.encode()?;
    let decoded = EventLedger::decode(&encoded)?;
    assert_eq!(decoded.len(), 2);
    assert!(decoded.verify_chain().valid);
    Ok(())
}

#[test]
fn engine_public_dtos_json_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
    fn rt<T>(val: &T) -> Result<T, Box<dyn std::error::Error>>
    where
        T: norma_core::json::ToJson + norma_core::json::FromJson,
    {
        let s = to_json_string(&val.to_json());
        let mut streamed = String::new();
        val.write_json(&mut streamed);
        let parsed_streamed: T = from_json_str(&streamed)?;
        let parsed_val: T = from_json_str(&s)?;
        let _ = parsed_streamed;
        Ok(parsed_val)
    }

    let ckpt = CheckpointReport {
        checkpoint_seq: 5,
        spaces_written: 2,
        segment_bytes: 1024,
        blobs_bytes: 256,
        merkle_root: [7u8; 32],
        wal_bytes_reclaimed: 512,
    };
    assert_eq!(rt(&ckpt)?, ckpt);

    let chain = ChainVerifyReport {
        valid: true,
        event_count: 3,
        head_seq: 3,
        head_event_hash: [9u8; 32],
        broken_at_seq: None,
        reason: None,
    };
    assert_eq!(rt(&chain)?, chain);

    let doc = DoctorReport {
        healthy: true,
        permissions_ok: true,
        segment_ok: true,
        wal_ok: true,
        persisted_wal_bytes: 0,
        pending_wal_bytes: 0,
        event_chain: chain.clone(),
        projection_parity_ok: true,
        redactor_self_test_ok: true,
        issues: vec![],
    };
    assert_eq!(rt(&doc)?, doc);

    let bak = BackupReport {
        dest_dir: PathBuf::from("/tmp/norma-bak"),
        segment_bytes: 2048,
        blobs_bytes: 0,
        space_count: 1,
        checkpoint_seq: 5,
        merkle_root: [3u8; 32],
        integrity_ok: true,
    };
    assert_eq!(rt(&bak)?, bak);

    let stats = NativeDbStats {
        total_spaces: 2,
        materialized_spaces: 1,
        wal_bytes: 0,
        wal_threshold_bytes: 262_144,
        last_checkpoint_seq: 5,
        checkpoints_completed: 1,
        wal_recovery_truncated_bytes: 0,
        segment_bytes_read: 512,
        blob_count: 1,
        blob_raw_bytes: 100,
        blob_packed_bytes: 60,
    };
    assert_eq!(rt(&stats)?, stats);

    let summary = SpaceSummary {
        space_id: "sp".into(),
        head_seq: 3,
        atom_count: 2,
        active_atom_count: 2,
        event_count: 3,
        frame_count: 1,
        created_at_ms: 1000,
    };
    assert_eq!(rt(&summary)?, summary);

    let sheaf = SheafConsistencyReport {
        total_energy_q16: 0,
        conflict_hyperedges: vec![],
        consistent: true,
    };
    assert_eq!(rt(&sheaf)?, sheaf);

    let bmeta = BlobRecordMeta {
        blob_id: "b3:abc".into(),
        raw_len: 10,
        created_at_ms: 1,
        last_accessed_ms: 2,
        spaces: BTreeSet::from(["sp".to_owned()]),
    };
    assert_eq!(rt(&bmeta)?, bmeta);

    let aux_blob = AuxBlobRecord {
        meta: BlobMeta {
            blob_id: "b3:abc".into(),
            kind: BlobKind::TextUtf8,
            byte_len: 10,
            est_tokens: 3,
            ref_count: 1,
            created_seq: 1,
            hint: "h".into(),
            created_at_ms: 1,
        },
        spaces: BTreeSet::from(["sp".to_owned()]),
        is_utf8: true,
    };
    assert_eq!(rt(&aux_blob)?, aux_blob);

    let bslice = BlobSlice {
        blob_id: "b3:abc".into(),
        offset: 0,
        total_len: 3,
        data: vec![1, 2, 3],
        truncated: false,
    };
    assert_eq!(rt(&bslice)?, bslice);

    let sweep = BlobSweepReport {
        total_before: 2,
        referenced_count: 1,
        swept_count: 1,
        bytes_reclaimed: 64,
    };
    assert_eq!(rt(&sweep)?, sweep);

    let exp = ExportReport {
        event_count: 1,
        frame_count: 0,
        byte_len: 100,
        head_seq: 1,
        head_event_hash: [1u8; 32],
        active_merkle_root: [2u8; 32],
        stream_blake3: [3u8; 32],
    };
    assert_eq!(rt(&exp)?, exp);

    let imp = ImportReport {
        events_imported: 1,
        frames_imported: 0,
        spaces_count: 1,
        atoms_count: 1,
        active_merkle_root: [2u8; 32],
        stream_blake3: [3u8; 32],
        integrity_ok: true,
    };
    assert_eq!(rt(&imp)?, imp);

    let parity = ProjectionParityReport {
        parity_ok: true,
        events_replayed: 1,
        live_atom_count: 1,
        replayed_atom_count: 1,
        live_active_atom_count: 1,
        replayed_active_atom_count: 1,
        live_active_merkle_root: [0u8; 32],
        replayed_active_merkle_root: [0u8; 32],
        live_ledger_merkle_root: [0u8; 32],
        replayed_ledger_merkle_root: [0u8; 32],
        first_mismatch: None,
    };
    assert_eq!(rt(&parity)?, parity);

    let smeta = SpaceMeta {
        space_id: "sp".into(),
        head_seq: 1,
        prefix_epoch: 0,
        prefix_hash: String::new(),
        created_at_ms: 100,
    };
    assert_eq!(rt(&smeta)?, smeta);

    let edge = SupersessionEdge {
        old_atom_id: "a".into(),
        new_atom_id: "b".into(),
        relation: "supersedes".into(),
        event_seq: 2,
        created_at_ms: 200,
    };
    assert_eq!(rt(&edge)?, edge);

    let frame = FrameRecord {
        frame_id: "f1".into(),
        space_id: "sp".into(),
        session_id: "s1".into(),
        epoch_num: 1,
        epoch_base_seq: 1,
        read_seq: 1,
        prefix_hash: "ph".into(),
        pinned_atoms: vec![("a1".into(), 1)],
        delta_exposed: vec!["a2".into()],
        used_tokens: 10,
        budget_tokens: 100,
        created_at_ms: 100,
        expires_at_ms: 200,
    };
    assert_eq!(rt(&frame)?, frame);

    let req = make_state_req("sp", "s1", "alice", "city", "tokyo");
    let req_rt = rt(&req)?;
    assert_eq!(req_rt.space_id, "sp");

    let hops = ResolvedRelationChain {
        start_subject: "alice".into(),
        final_object: "jp".into(),
        hops: vec![ResolvedChainHop {
            subject: "alice".into(),
            relation: "in".into(),
            object: "jp".into(),
            atom_id: Some("a1".into()),
            atom_idx: 0,
            tx_seq: 1,
        }],
    };
    assert_eq!(rt(&hops)?, hops);

    let gei = GlobalEventInput {
        space_id: "sp".into(),
        atom_id: "a1".into(),
        event_type: EventType::Assert,
        actor_harness: "h".into(),
        actor_session: "s".into(),
        read_cut_seq: 0,
        causal_parents: vec![],
        witness_kind: WitnessKind::ToolReceipt,
        witness_ref: "r".into(),
        expected_rev: None,
        resulting_rev: 1,
        payload_json: "{}".into(),
        created_at_ms: 1,
        engine_seq: 1,
        engine_event_count: 1,
    };
    assert_eq!(rt(&gei)?, gei);

    let treq = TransitionRequest {
        space_id: "sp".into(),
        atom_id: "a1".into(),
        expected_rev: Some(1),
        action: TransitionAction::Promote {
            target_tier: EpistemicTier::E2Verified,
        },
        witness_kind: WitnessKind::TestPass,
        evidence_ref: "ok".into(),
        reason: None,
        actor_harness: "h".into(),
        actor_agent: "a".into(),
        session_id: "s".into(),
        read_cut_seq: 0,
        causal_parents: vec![],
        now_ms: Some(5),
    };
    assert_eq!(rt(&treq)?.atom_id, "a1");

    let freq = norma_engine::epistemic::FeedbackRequest {
        frame_id: "f1".into(),
        cited_atoms: vec!["a1".into()],
        verdict: OutcomeVerdict::VerifiedSuccess,
        evidence_ref: "ok".into(),
        actor_harness: "h".into(),
        actor_agent: "a".into(),
        session_id: "s".into(),
        now_ms: Some(5),
    };
    assert_eq!(rt(&freq)?.frame_id, "f1");

    let _ = RecallMatch {
        atom: norma_core::Atom {
            atom_id: "a1".into(),
            space_id: "sp".into(),
            revision: 1,
            scope: ScopeKey::default(),
            kind: AtomKind::State {
                subject: "s".into(),
                slot: "k".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Bool(true),
            },
            slot_key: None,
            subjects: vec![],
            body_hash: "b3:00".into(),
            tier: EpistemicTier::E1Corroborated,
            status: LifecycleState::Active,
            origin_seq: 1,
            verified_seq: None,
            superseded_by: None,
            conflict_group: None,
            anchors: vec![],
            credit: Default::default(),
            token_len: 1,
            deref_blobs: vec![],
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        score: 100,
        doc_id: 0,
    };
    Ok(())
}

#[test]
fn metadata_only_checkpoint_preserves_aux_after_reopen() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let db = NativeDb::open(tmp.path(), NativeDbConfig::default())?;
    db.assert_atom(make_state_req("meta-sp", "s1", "alice", "role", "kernel"))?;
    let _ = db.checkpoint_compact()?;
    db.update_space_prefix_state("meta-sp", 7, "b3:prefmetaonly")?;
    let _ = db.checkpoint_compact()?;
    drop(db);

    let reopened = NativeDb::open_default(tmp.path())?;
    assert_eq!(
        reopened.space_prefix_state("meta-sp")?,
        Some((7, "b3:prefmetaonly".to_owned()))
    );
    Ok(())
}

#[test]
fn single_segment_copy_roundtrips_guards_and_states_identically() -> EpistemicResult<()> {
    use norma_core::{AtomKind, AtomValue, Cardinality, GuardPolarity, ScopeKey, WitnessKind};
    let src_dir = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let dst_dir = norma_engine::TempDirGuard::new("norma-engine-test")?;
    let db = NativeDb::open(src_dir.path(), NativeDbConfig::default())?;
    let sp = "g10-sim";
    let mut ids = Vec::new();
    for i in 0..5usize {
        let mut r = make_state_req(sp, "s1", "g", "k", "v");
        r.kind = AtomKind::Guard {
            target: format!("inv:fs_guard_{i:02}"),
            polarity: GuardPolarity::Require,
            rule: format!("enforce_0700_0600_rule_{i}"),
            redirect: None,
            hard_pin: true,
        };
        r.witness_kind = WitnessKind::PrincipalDirective;
        ids.push(db.assert_atom(r)?.atom.atom_id);
    }
    for i in 0..52usize {
        let mut r = make_state_req(sp, "s1", &format!("svc:state_{i:02}"), "val", "0");
        r.scope = ScopeKey {
            workspace: Some(format!("ws-{}", i % 3)),
            repo: Some("norma".to_owned()),
            task: None,
            session: None,
        };
        r.kind = AtomKind::State {
            subject: format!("svc:state_{i:02}"),
            slot: "val".to_owned(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int((i * 11) as i64),
        };
        ids.push(db.assert_atom(r)?.atom.atom_id);
    }
    let before_summary = db.space_soa_stats(sp)?;
    let before_atoms: Vec<_> = ids
        .iter()
        .map(|id| db.get_atom(id).ok().flatten())
        .collect();
    let _ = db.checkpoint_compact()?;
    std::fs::copy(
        src_dir.path().join("nmg1.seg"),
        dst_dir.path().join("nmg1.seg"),
    )?;
    let reopened = NativeDb::open_default(dst_dir.path())?;
    assert_eq!(reopened.space_soa_stats(sp)?, before_summary);
    let after_atoms: Vec<_> = ids
        .iter()
        .map(|id| reopened.get_atom(id).ok().flatten())
        .collect();
    assert_eq!(before_atoms, after_atoms);
    Ok(())
}

#[test]
fn record_blob_metas_batch_survives_wal_ring_overflow_without_loss() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-blob-meta-overflow")?;
    let db = NativeDb::open(tmp.path(), NativeDbConfig::default())?;

    let long_hint = "h".repeat(1_024);
    let total = 320usize;
    let items: Vec<(String, BlobMeta, bool)> = (0..total)
        .map(|i| {
            let bid = format!("b3:{:032x}", i + 1);
            (
                "aux-overflow".to_owned(),
                BlobMeta {
                    blob_id: bid,
                    kind: BlobKind::TextUtf8,
                    byte_len: (i as u64 + 1) * 64,
                    est_tokens: 16,
                    ref_count: 1,
                    created_seq: i as u64 + 1,
                    hint: format!("{i:04}:{long_hint}"),
                    created_at_ms: 1_700_000_000_000 + i as i64,
                },
                true,
            )
        })
        .collect();
    let refs: Vec<(&str, BlobMeta, bool)> = items
        .iter()
        .map(|(sp, m, u)| (sp.as_str(), m.clone(), *u))
        .collect();

    let stored = db.record_blob_metas_batch(&refs)?;
    assert_eq!(stored.len(), total);
    assert_eq!(db.blob_count()?, total);
    drop(db);

    let reopened = NativeDb::open_default(tmp.path())?;
    assert_eq!(reopened.blob_count()?, total);
    for (i, (_, m, _)) in items.iter().enumerate() {
        let got = reopened
            .get_blob_meta(&m.blob_id)?
            .unwrap_or_else(|| panic!("missing blob meta #{i} after reopen"));
        assert_eq!(got.hint, m.hint);
        assert_eq!(got.byte_len, m.byte_len);
    }

    let _ = reopened.checkpoint_compact()?;
    drop(reopened);

    let after_ckpt = NativeDb::open_default(tmp.path())?;
    assert_eq!(after_ckpt.blob_count()?, total);
    assert_eq!(
        after_ckpt
            .get_blob_meta(&items[total - 1].1.blob_id)?
            .map(|m| m.created_seq),
        Some(total as u64)
    );
    Ok(())
}

#[test]
fn m2_strict_durable_32_threads_group_commit_throughput() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-m2-strict-32t")?;
    let cfg = NativeDbConfig {
        durability: norma_engine::EngineDurabilityMode::StrictDurable,
        wal_checkpoint_threshold_bytes: 256 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db = std::sync::Arc::new(NativeDb::open(tmp.path(), cfg)?);
    for s_idx in 0..8usize {
        let sp = format!("strict-sp-{s_idx:02}");
        let req = make_state_req(&sp, "warm", &format!("w_{s_idx}"), "state", "init");
        let _ = db.assert_atom(req)?;
    }
    let threads = 32usize;
    let ops_per_thread = 120usize;
    let start = std::time::Instant::now();
    std::thread::scope(|s| {
        for t in 0..threads {
            let db_ref = std::sync::Arc::clone(&db);
            s.spawn(move || {
                let sp = format!("strict-sp-{:02}", t % 8);
                let sid = format!("sess-{t}");
                for i in 0..ops_per_thread {
                    let subj = format!("entity_{t}_{i}");
                    let val = format!("val_{t}_{i}");
                    let req = make_state_req(&sp, &sid, &subj, "state", &val);
                    db_ref
                        .assert_atom(req)
                        .unwrap_or_else(|e| panic!("strict 32t assert_atom failed: {e}"));
                }
            });
        }
    });
    let elapsed = start.elapsed().as_secs_f64().max(1e-9);
    let total_tx = (threads * ops_per_thread) as f64;
    let tx_per_sec = total_tx / elapsed;
    eprintln!(
        "M2_BENCH strict_32t_8sp_tx_s={tx_per_sec:.1} total_tx={total_tx:.0} elapsed_s={elapsed:.3}"
    );

    let tmp1 = norma_engine::TempDirGuard::new("norma-engine-m2-strict-32t-1sp")?;
    let cfg1 = NativeDbConfig {
        durability: norma_engine::EngineDurabilityMode::StrictDurable,
        wal_checkpoint_threshold_bytes: 256 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db1 = std::sync::Arc::new(NativeDb::open(tmp1.path(), cfg1)?);
    let _ = db1.assert_atom(make_state_req("strict-hot", "warm", "w0", "state", "init"))?;
    let start1 = std::time::Instant::now();
    std::thread::scope(|s| {
        for t in 0..threads {
            let db_ref = std::sync::Arc::clone(&db1);
            s.spawn(move || {
                let sid = format!("sess-{t}");
                for i in 0..ops_per_thread {
                    let subj = format!("entity_{t}_{i}");
                    let val = format!("val_{t}_{i}");
                    let req = make_state_req("strict-hot", &sid, &subj, "state", &val);
                    db_ref
                        .assert_atom(req)
                        .unwrap_or_else(|e| panic!("strict 32t 1sp assert_atom failed: {e}"));
                }
            });
        }
    });
    let elapsed1 = start1.elapsed().as_secs_f64().max(1e-9);
    let tx_per_sec1 = total_tx / elapsed1;
    eprintln!(
        "M2_BENCH strict_32t_1sp_tx_s={tx_per_sec1:.1} total_tx={total_tx:.0} elapsed_s={elapsed1:.3}"
    );

    #[cfg(not(debug_assertions))]
    assert!(
        tx_per_sec1 >= 3_000.0,
        "StrictDurable 32T expected >= 3000 tx/s, got {tx_per_sec1:.1} (8sp={tx_per_sec:.1})"
    );
    assert!(tx_per_sec > 0.0 && tx_per_sec1 > 0.0);
    Ok(())
}

#[test]
fn m2_host_durable_single_write_latency_p99() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-m2-host-p99")?;
    let cfg = NativeDbConfig {
        durability: norma_engine::EngineDurabilityMode::HostDurable,
        wal_checkpoint_threshold_bytes: 64 * 1024 * 1024,
        ..NativeDbConfig::default()
    };
    let db = NativeDb::open(tmp.path(), cfg)?;
    for warm in 0..16 {
        let req = make_state_req("host-lat", "warm", &format!("w_{warm}"), "k", "v");
        let _ = db.assert_atom(req)?;
    }
    let samples = 200usize;
    let mut lats_ns = Vec::with_capacity(samples);
    for i in 0..samples {
        let subj = format!("lat_subj_{i}");
        let req = make_state_req("host-lat", "s1", &subj, "slot", "val_host");
        let t0 = std::time::Instant::now();
        let _ = db.assert_atom(req)?;
        lats_ns.push(t0.elapsed().as_nanos() as u64);
    }
    lats_ns.sort_unstable();
    let p50_us = lats_ns[samples / 2] as f64 / 1_000.0;
    let p99_idx = ((samples * 99) / 100).min(samples - 1);
    let p99_us = lats_ns[p99_idx] as f64 / 1_000.0;
    eprintln!("M2_BENCH host_single_p50_us={p50_us:.1} host_single_p99_us={p99_us:.1}");
    #[cfg(not(debug_assertions))]
    assert!(
        p99_us < 250.0,
        "HostDurable single-write P99 expected < 250 us, got {p99_us:.1} us"
    );
    assert!(p99_us > 0.0);
    Ok(())
}

#[test]
fn m2_soa_huge_slab_thp_ratio_and_small_space_packing() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-m2-thp-slab")?;
    let db = NativeDb::open(tmp.path(), NativeDbConfig::default())?;
    let mut small_reqs = Vec::new();
    for i in 0..16 {
        small_reqs.push(make_state_req(
            "small-sp",
            "s1",
            &format!("tiny_{i}"),
            "k",
            "v",
        ));
    }
    let _ = db.assert_atoms_batch(small_reqs)?;
    let _ = db.checkpoint_compact()?;
    drop(db);
    let reopened = NativeDb::open_default(tmp.path())?;
    let small_is_huge = reopened.with_space_soa("small-sp", |soa, _| soa.is_huge_slab())?;
    let small_bytes = reopened.with_space_soa("small-sp", |soa, _| soa.slab_byte_len())?;
    assert!(!small_is_huge);
    assert!(small_bytes < norma_engine::THP_SLAB_THRESHOLD_BYTES);

    let big_tmp = norma_engine::TempDirGuard::new("norma-engine-m2-thp-big")?;
    let big_db = NativeDb::open(big_tmp.path(), NativeDbConfig::default())?;
    let long_clause = "alpha_beta_gamma_delta_".repeat(12);
    let mut big_reqs = Vec::with_capacity(45_000);
    for i in 0..45_000usize {
        big_reqs.push(make_state_req(
            "big-sp",
            "sbig",
            &format!("subj_{i:05}"),
            "k",
            &format!("doc_{i:05}_{long_clause}"),
        ));
    }
    for r in big_db.assert_atoms_batch(big_reqs)? {
        r?;
    }
    let thp_before = norma_sys::slab::AnonHugeSlab::anon_huge_pages_kib();
    let _ = big_db.checkpoint_compact()?;
    drop(big_db);
    let big_reopened = NativeDb::open_default(big_tmp.path())?;
    let (big_is_huge, big_slab_bytes, checksum) =
        big_reopened.with_space_soa("big-sp", |soa, _| {
            let mut sum = 0u64;
            for idx in 0..soa.len() {
                sum = sum.wrapping_add(u64::from(soa.doc_len(idx)));
            }
            if let Some(slab) = soa.sealed_slab() {
                let raw = slab.raw_bytes();
                let mut page_acc = 0u64;
                for i in (0..raw.len()).step_by(4096) {
                    page_acc = page_acc.wrapping_add(u64::from(raw[i]));
                }
                sum = sum.wrapping_add(page_acc);
            }
            (soa.is_huge_slab(), soa.slab_byte_len(), sum)
        })?;
    assert!(checksum > 0);
    assert!(big_slab_bytes >= norma_engine::THP_SLAB_THRESHOLD_BYTES);
    assert!(big_is_huge);
    let thp_after = norma_sys::slab::AnonHugeSlab::anon_huge_pages_kib();
    if let (Some(b), Some(a)) = (thp_before, thp_after) {
        let slab_kib = (big_slab_bytes / 1024) as f64;
        let delta_kib = a.saturating_sub(b) as f64;
        let pct = (delta_kib / slab_kib.max(1.0)) * 100.0;
        eprintln!(
            "M2_BENCH big_slab_bytes={big_slab_bytes} small_slab_bytes={small_bytes} thp_before_kib={b} thp_after_kib={a} thp_delta_kib={delta_kib:.0} thp_pct={pct:.1}"
        );
        assert!(a >= b);
    }
    Ok(())
}

#[test]
fn m2_shm_epoch_page_cross_instance_and_wal_circular_wrap() -> EpistemicResult<()> {
    let tmp = norma_engine::TempDirGuard::new("norma-engine-m2-xproc-wrap")?;
    let cfg = NativeDbConfig {
        wal_ring_file_bytes: 128 * 1024,
        wal_checkpoint_threshold_bytes: 512 * 1024,
        durability: norma_engine::EngineDurabilityMode::HostDurable,
        ..NativeDbConfig::default()
    };
    let db_a = NativeDb::open(tmp.path(), cfg.clone())?;
    let db_b = NativeDb::open(tmp.path(), cfg)?;

    let mut all_ids = Vec::new();
    for round in 0..4usize {
        for j in 0..18usize {
            let req = make_state_req(
                "xproc-sp",
                "s1",
                &format!("wrap_{round}_{j}"),
                "k",
                &format!("payload_{round}_{j}_{}", "x".repeat(200)),
            );
            let res = db_a.assert_atom(req)?;
            all_ids.push(res.atom.atom_id);
        }
        let latest = all_ids.last().expect("latest id").clone();
        let seen = db_b.get_atom(&latest)?;
        assert!(
            seen.is_some(),
            "db_b should see round {round} write immediately via ShmEpochPage"
        );
        if round % 2 == 1 {
            let _ = db_a.checkpoint_compact()?;
        }
    }
    drop(db_a);
    drop(db_b);
    let reopened = NativeDb::open_default(tmp.path())?;
    for id in &all_ids {
        assert!(
            reopened.get_atom(id)?.is_some(),
            "missing atom {id} after circular WAL wrap"
        );
    }
    Ok(())
}
