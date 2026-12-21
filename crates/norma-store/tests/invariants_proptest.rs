#![forbid(unsafe_code)]

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, LifecycleState, ScopeKey, WitnessKind,
};
use norma_store::bulk::{BulkAtomInput, BulkAtomStatus, BulkIngestItem};
use norma_store::{
    AssertRequest, DerefRequest, MAX_DEREF_BYTES, NormaStore, PutBlobRequest, StoreConfig,
    StoreError, TransitionAction, TransitionRequest,
};

fn open_temp_store(name: &str) -> NormaStore {
    let dir = std::env::temp_dir().join(format!(
        "norma_inv_test_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::create_dir_all(&dir);
    let db = dir.join("norma.db");
    let Ok(store) = NormaStore::open(StoreConfig::new(db)) else {
        panic!("failed to open temp store");
    };
    store
}

fn state_kind(subj: &str, slot: &str, val: &str) -> AtomKind {
    AtomKind::State {
        subject: subj.to_string(),
        slot: slot.to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(val.to_string()),
    }
}

#[test]
fn inv07_update_atom_id_blocks_cross_space_hijack() {
    let store = open_temp_store("inv07");
    let Ok(created) = store.assert_atom(AssertRequest {
        space_id: "space_a".to_string(),
        scope: ScopeKey::default(),
        kind: state_kind("svc", "mode", "prod"),
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "test".to_string(),
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(1000),
    }) else {
        panic!("seed assert failed");
    };

    let err = store.assert_atom(AssertRequest {
        space_id: "space_b".to_string(),
        scope: ScopeKey::default(),
        kind: state_kind("svc", "mode", "hijacked"),
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "test".to_string(),
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s2".to_string(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: Some(created.atom.atom_id),
        expected_rev: Some(1),
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(2000),
    });
    assert!(matches!(err, Err(StoreError::InvalidInput(_))));
}

#[test]
fn inv08_transition_enforces_space_and_blocks_absorbing_or_cross_space_supersede() {
    let store = open_temp_store("inv08");
    let mk = |space: &str, val: &str| {
        let Ok(r) = store.assert_atom(AssertRequest {
            space_id: space.to_string(),
            scope: ScopeKey::default(),
            kind: state_kind("svc", val, val),
            witness_kind: WitnessKind::PrincipalDirective,
            evidence_ref: "test".to_string(),
            actor_harness: "t".to_string(),
            actor_agent: "a".to_string(),
            session_id: "s1".to_string(),
            read_cut_seq: 0,
            frame_id: None,
            causal_parents: Vec::new(),
            anchors: Vec::new(),
            deref_blobs: Vec::new(),
            update_atom_id: None,
            expected_rev: None,
            supersedes_id: None,
            override_supersession: false,
            attribution_verdict: None,
            learning_edge: None,
            custom_atom_id: None,
            now_ms: Some(1000),
        }) else {
            panic!("assert failed");
        };
        r.atom.atom_id
    };

    let a1 = mk("space_a", "v1");
    let a2 = mk("space_a", "v2");
    let b1 = mk("space_b", "v3");

    // Cross-space transition request must be rejected.
    let cross_space = store.transition_atom(TransitionRequest {
        space_id: "space_b".to_string(),
        atom_id: a1.clone(),
        expected_rev: Some(1),
        action: TransitionAction::Drift,
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "t".to_string(),
        reason: None,
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: Some(1500),
    });
    assert!(matches!(cross_space, Err(StoreError::InvalidInput(_))));

    // Retract a2 so it becomes Tombstone (absorbing).
    assert!(
        store
            .transition_atom(TransitionRequest {
                space_id: "space_a".to_string(),
                atom_id: a2.clone(),
                expected_rev: Some(1),
                action: TransitionAction::Retract,
                witness_kind: WitnessKind::PrincipalDirective,
                evidence_ref: "t".to_string(),
                reason: None,
                actor_harness: "t".to_string(),
                actor_agent: "a".to_string(),
                session_id: "s1".to_string(),
                read_cut_seq: 0,
                causal_parents: Vec::new(),
                now_ms: Some(1600),
            })
            .is_ok()
    );

    // Superseding a1 onto Tombstone a2 must fail.
    let sup_tomb = store.transition_atom(TransitionRequest {
        space_id: "space_a".to_string(),
        atom_id: a1.clone(),
        expected_rev: Some(1),
        action: TransitionAction::Supersede { new_atom_id: a2 },
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "t".to_string(),
        reason: None,
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: Some(1700),
    });
    assert!(matches!(sup_tomb, Err(StoreError::InvalidInput(_))));

    // Superseding a1 onto cross-space b1 must fail.
    let sup_cross = store.transition_atom(TransitionRequest {
        space_id: "space_a".to_string(),
        atom_id: a1,
        expected_rev: Some(1),
        action: TransitionAction::Supersede { new_atom_id: b1 },
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "t".to_string(),
        reason: None,
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: Some(1800),
    });
    assert!(matches!(sup_cross, Err(StoreError::InvalidInput(_))));
}

#[test]
fn inv09_contested_fork_enforces_expected_rev_cas() {
    let store = open_temp_store("inv09");
    let mk_req = |val: &str, read_cut: u64, expected_rev: Option<u64>| AssertRequest {
        space_id: "sp".to_string(),
        scope: ScopeKey::default(),
        kind: state_kind("cfg", "branch", val),
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: "t".to_string(),
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: read_cut,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(1000),
    };

    assert!(store.assert_atom(mk_req("v1", 0, None)).is_ok());
    // Concurrent stale read_cut=0 forks the slot into Contested.
    let Ok(r2) = store.assert_atom(mk_req("v2", 0, None)) else {
        panic!("fork creation failed");
    };
    assert_eq!(r2.atom.status, LifecycleState::Contested);

    // Resolving or joining with a stale expected_rev=99 must return CasConflict.
    let err = store.assert_atom(mk_req("v3", 999, Some(99)));
    assert!(matches!(err, Err(StoreError::CasConflict { .. })));
}

#[test]
fn inv10_and_inv11_bulk_dag_acyclic_and_e0_non_resurrection() {
    let store = open_temp_store("inv10_11");
    let Ok(a1) = store.assert_atom(AssertRequest {
        space_id: "sp".to_string(),
        scope: ScopeKey::default(),
        kind: state_kind("k", "s1", "v1"),
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "t".to_string(),
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(1000),
    }) else {
        panic!("a1 failed");
    };
    let Ok(a2) = store.assert_atom(AssertRequest {
        space_id: "sp".to_string(),
        scope: ScopeKey::default(),
        kind: state_kind("k", "s2", "v2"),
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "t".to_string(),
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(1000),
    }) else {
        panic!("a2 failed");
    };

    // Bulk cycle a1 -> a2 -> a1 must be rejected with SupersessionCycle.
    let cyc_err = store.ingest_batch(vec![
        BulkIngestItem::SupersessionEdge {
            space_id: "sp".to_string(),
            old_atom_id: a1.atom.atom_id.clone(),
            new_atom_id: a2.atom.atom_id.clone(),
            relation: "supersedes".to_string(),
            actor_harness: "b".to_string(),
            actor_agent: "b".to_string(),
            session_id: "s".to_string(),
            now_ms: Some(2000),
        },
        BulkIngestItem::SupersessionEdge {
            space_id: "sp".to_string(),
            old_atom_id: a2.atom.atom_id.clone(),
            new_atom_id: a1.atom.atom_id.clone(),
            relation: "supersedes".to_string(),
            actor_harness: "b".to_string(),
            actor_agent: "b".to_string(),
            session_id: "s".to_string(),
            now_ms: Some(2001),
        },
    ]);
    assert!(matches!(cyc_err, Err(StoreError::SupersessionCycle { .. })));

    // Retract a1, then attempt to bulk-ingest identical body as E0 Quarantine -> must be skipped.
    assert!(
        store
            .transition_atom(TransitionRequest {
                space_id: "sp".to_string(),
                atom_id: a1.atom.atom_id,
                expected_rev: Some(1),
                action: TransitionAction::Retract,
                witness_kind: WitnessKind::PrincipalDirective,
                evidence_ref: "t".to_string(),
                reason: None,
                actor_harness: "t".to_string(),
                actor_agent: "a".to_string(),
                session_id: "s1".to_string(),
                read_cut_seq: 0,
                causal_parents: Vec::new(),
                now_ms: Some(2100),
            })
            .is_ok()
    );

    let Ok(rep) = store.ingest_batch(vec![BulkIngestItem::Atom(Box::new(BulkAtomInput {
        space_id: "sp".to_string(),
        scope: ScopeKey::default(),
        kind: state_kind("k", "s1", "v1"),
        witness_kind: WitnessKind::ModelAssertion,
        evidence_ref: "bulk".to_string(),
        actor_harness: "b".to_string(),
        actor_agent: "b".to_string(),
        session_id: "s".to_string(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        custom_atom_id: None,
        target_status: BulkAtomStatus::Quarantine,
        read_cut_seq: None,
        note: None,
        now_ms: Some(2200),
    }))]) else {
        panic!("bulk ingest failed");
    };
    assert_eq!(rep.atoms_skipped_tombstone, 1);
    assert_eq!(rep.atoms_inserted, 0);
}

#[test]
fn inv12_deref_blob_redacts_mid_utf8_and_enforces_hard_cap() {
    let store = open_temp_store("inv12");
    // Multi-byte UTF-8 char '中' (3 bytes) followed by an AWS key & repeated secrets.
    let mut payload = String::from("中");
    let aws_canary = ["AKIA", "IOSFODNN7EXAMPLE"].concat();
    for _ in 0..80 {
        payload.push_str(" key=");
        payload.push_str(&aws_canary);
        payload.push(' ');
    }
    let Ok(put) = store.put_blob(PutBlobRequest {
        space_id: "sp".to_string(),
        kind: BlobKind::TextUtf8,
        hint: "utf8-secret".to_string(),
        data: payload.into_bytes(),
        actor_harness: "t".to_string(),
        actor_agent: "a".to_string(),
        session_id: "s1".to_string(),
        now_ms: Some(1000),
    }) else {
        panic!("put_blob failed");
    };

    // Slice starting at byte_offset=1 (mid multi-byte UTF-8 char).
    let Ok(deref) = store.deref(DerefRequest {
        space_id: Some("sp".to_string()),
        atom_ids: Vec::new(),
        blob_ids: vec![put.blob_id],
        byte_offset: 1,
        byte_limit: MAX_DEREF_BYTES,
        include_quarantined: false,
        include_superseded: false,
        include_provenance: false,
        ..DerefRequest::default()
    }) else {
        panic!("deref failed");
    };
    assert_eq!(deref.blobs.len(), 1);
    assert!(deref.total_bytes <= MAX_DEREF_BYTES);
    let txt = String::from_utf8_lossy(&deref.blobs[0].data);
    assert!(!txt.contains(&aws_canary));
}
