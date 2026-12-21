#![forbid(unsafe_code)]

use norma_core::{
    AtomKind, AtomValue, Cardinality, EpistemicTier, EventType, LifecycleState, ScopeKey,
    WitnessKind, compute_conflict_group,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    AssertRequest, DerefRequest, NormaStore, StatusRequest, StoreError, TempDirGuard,
};

fn state_kind(subject: &str, slot: &str, val: &str) -> AtomKind {
    AtomKind::State {
        subject: subject.to_string(),
        slot: slot.to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(val.to_string()),
    }
}

#[test]
fn stale_cut_equal_tier_contested_fork_matches_assert_atom() {
    let dir = TempDirGuard::new("bulk_parity_fork").expect("tempdir");
    let store = NormaStore::open_dir(dir.path()).expect("open store");

    let seeded = store
        .assert_atom(AssertRequest::new(
            "ops-parity",
            ScopeKey::global(),
            state_kind("svc:gateway", "port", "19420"),
            WitnessKind::PrincipalDirective,
        ))
        .expect("seed E3 atom");
    let existing_id = seeded.atom.atom_id.clone();
    let slot_key = seeded.atom.slot_key.clone().expect("slot_key");

    let mut incoming = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:gateway", "port", "19421"),
        WitnessKind::PrincipalDirective,
    );
    incoming.custom_atom_id = Some("atm_bulk_fork_incoming".to_string());
    incoming.read_cut_seq = Some(0);

    let report = store
        .ingest_batch(vec![BulkIngestItem::Atom(Box::new(incoming))])
        .expect("ingest stale-cut fork");
    assert_eq!(report.atoms_inserted, 1);
    assert_eq!(report.atoms_superseded, 0);

    let expected_cg = compute_conflict_group(&slot_key, &existing_id, "atm_bulk_fork_incoming");

    let deref = store
        .deref(DerefRequest {
            space_id: Some("ops-parity".to_string()),
            atom_ids: vec![existing_id, "atm_bulk_fork_incoming".to_string()],
            include_quarantined: true,
            include_superseded: true,
            ..DerefRequest::default()
        })
        .expect("deref contested pair");
    assert_eq!(deref.atoms.len(), 2);
    for atom in &deref.atoms {
        assert_eq!(atom.status, LifecycleState::Contested);
        assert_eq!(atom.conflict_group.as_deref(), Some(expected_cg.as_str()));
    }

    let events = store.events_after(0, 64).expect("events_after");
    let fork_ev = events
        .iter()
        .find(|ev| ev.atom_id == "atm_bulk_fork_incoming")
        .expect("mark_contested event present");
    assert_eq!(fork_ev.event_type, EventType::MarkContested);
    assert_eq!(fork_ev.read_cut_seq, 0);

    let doc = store.doctor().expect("doctor");
    assert!(doc.healthy, "doctor unhealthy: {:?}", doc.issues);
    assert!(doc.event_chain.valid);
    let st = store
        .status(StatusRequest {
            space_id: Some("ops-parity".to_string()),
            ..StatusRequest::default()
        })
        .expect("status after contested fork");
    assert_eq!(
        st.counts_by_status.get("contested").copied().unwrap_or(0),
        2
    );

    let parity = store.rebuild_projection_and_verify().expect("parity");
    assert!(
        parity.parity_ok,
        "replay parity failed: {:?}",
        parity.first_mismatch
    );
}

#[test]
fn intra_batch_stale_cut_contested_fork_preserves_replay_parity() {
    let dir = TempDirGuard::new("bulk_parity_intra_fork").expect("tempdir");
    let store = NormaStore::open_dir(dir.path()).expect("open store");

    let mut first = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:intra_fork", "mode", "primary"),
        WitnessKind::ToolReceipt,
    );
    first.custom_atom_id = Some("atm_intra_a".to_string());

    let mut second = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:intra_fork", "mode", "standby"),
        WitnessKind::ToolReceipt,
    );
    second.custom_atom_id = Some("atm_intra_b".to_string());
    second.read_cut_seq = Some(0);

    let report = store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(first)),
            BulkIngestItem::Atom(Box::new(second)),
        ])
        .expect("ingest intra-batch fork");
    assert_eq!(report.atoms_inserted, 2);
    assert_eq!(report.atoms_superseded, 0);

    let deref = store
        .deref(DerefRequest {
            space_id: Some("ops-parity".to_string()),
            atom_ids: vec!["atm_intra_a".to_string(), "atm_intra_b".to_string()],
            include_quarantined: true,
            include_superseded: true,
            ..DerefRequest::default()
        })
        .expect("deref intra-batch contested");
    assert_eq!(deref.atoms.len(), 2);
    let slot_key = deref.atoms[0].slot_key.clone().expect("slot_key");
    let expected_cg = compute_conflict_group(&slot_key, "atm_intra_a", "atm_intra_b");
    for atom in &deref.atoms {
        assert_eq!(atom.status, LifecycleState::Contested);
        assert_eq!(atom.conflict_group.as_deref(), Some(expected_cg.as_str()));
    }

    let doc = store.doctor().expect("doctor");
    assert!(doc.healthy, "doctor unhealthy: {:?}", doc.issues);
    assert!(doc.event_chain.valid);

    let parity = store.rebuild_projection_and_verify().expect("parity");
    assert!(
        parity.parity_ok,
        "replay parity failed: {:?}",
        parity.first_mismatch
    );
}

#[test]
fn lower_tier_e1_onto_e2_and_e3_fails_closed_with_slot_occupied_and_rollback() {
    let dir = TempDirGuard::new("bulk_parity_rollback").expect("tempdir");
    let store = NormaStore::open_dir(dir.path()).expect("open store");

    let e2_seeded = store
        .assert_atom(AssertRequest::new(
            "ops-parity",
            ScopeKey::global(),
            state_kind("svc:db", "host", "10.0.0.1"),
            WitnessKind::ToolReceipt,
        ))
        .expect("seed E2");
    let e3_seeded = store
        .assert_atom(AssertRequest::new(
            "ops-parity",
            ScopeKey::global(),
            state_kind("svc:auth", "issuer", "https://auth.internal"),
            WitnessKind::PrincipalDirective,
        ))
        .expect("seed E3");

    let before_status = store
        .status(StatusRequest {
            space_id: Some("ops-parity".to_string()),
            ..StatusRequest::default()
        })
        .expect("status before");
    assert_eq!(before_status.total_atoms, 2);

    let sibling = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:rollback_probe", "flag", "must_not_commit"),
        WitnessKind::ToolReceipt,
    );
    let colliding_e1_on_e2 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:db", "host", "10.0.0.99"),
        WitnessKind::Corroboration,
    );

    let err_e2 = store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(sibling.clone())),
            BulkIngestItem::Atom(Box::new(colliding_e1_on_e2)),
        ])
        .expect_err("E1 onto E2 must fail closed");
    assert!(
        matches!(
            err_e2,
            StoreError::SlotOccupied {
                ref existing_atom_id,
                existing_revision: 1,
                existing_tier: EpistemicTier::E2Verified,
            } if existing_atom_id == &e2_seeded.atom.atom_id
        ),
        "unexpected error: {err_e2:?}"
    );

    let colliding_e1_on_e3 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:auth", "issuer", "https://rogue.invalid"),
        WitnessKind::Corroboration,
    );
    let err_e3 = store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(sibling)),
            BulkIngestItem::Atom(Box::new(colliding_e1_on_e3)),
        ])
        .expect_err("E1 onto E3 must fail closed");
    assert!(
        matches!(
            err_e3,
            StoreError::SlotOccupied {
                ref existing_atom_id,
                existing_revision: 1,
                existing_tier: EpistemicTier::E3Axiom,
            } if existing_atom_id == &e3_seeded.atom.atom_id
        ),
        "unexpected error: {err_e3:?}"
    );

    let intra_e2 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:intra_reject", "port", "8443"),
        WitnessKind::ToolReceipt,
    );
    let intra_e1 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:intra_reject", "port", "8444"),
        WitnessKind::Corroboration,
    );
    let err_intra = store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(intra_e2)),
            BulkIngestItem::Atom(Box::new(intra_e1)),
        ])
        .expect_err("intra-batch E1 onto E2 must fail closed");
    assert!(
        matches!(
            err_intra,
            StoreError::SlotOccupied {
                existing_tier: EpistemicTier::E2Verified,
                ..
            }
        ),
        "unexpected intra-batch error: {err_intra:?}"
    );

    let after_status = store
        .status(StatusRequest {
            space_id: Some("ops-parity".to_string()),
            ..StatusRequest::default()
        })
        .expect("status after");
    assert_eq!(after_status.total_atoms, before_status.total_atoms);
    assert_eq!(after_status.total_events, before_status.total_events);
}

#[test]
fn e2_onto_e3_quarantines_with_deterministic_conflict_group_parity() {
    let dir_bulk = TempDirGuard::new("bulk_parity_e2e3_b").expect("tempdir bulk");
    let store_bulk = NormaStore::open_dir(dir_bulk.path()).expect("open bulk store");

    let dir_single = TempDirGuard::new("bulk_parity_e2e3_s").expect("tempdir single");
    let store_single = NormaStore::open_dir(dir_single.path()).expect("open single store");

    let mut seed_req = AssertRequest::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:policy", "region", "us-west-2"),
        WitnessKind::PrincipalDirective,
    );
    seed_req.custom_atom_id = Some("atm_e3_axiom".to_string());
    let seeded_bulk = store_bulk
        .assert_atom(seed_req.clone())
        .expect("seed bulk E3");
    let seeded_single = store_single.assert_atom(seed_req).expect("seed single E3");
    let slot_key = seeded_bulk.atom.slot_key.clone().expect("slot_key");
    assert_eq!(seeded_bulk.atom.slot_key, seeded_single.atom.slot_key);

    let mut single_e2 = AssertRequest::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:policy", "region", "eu-central-1"),
        WitnessKind::ToolReceipt,
    );
    single_e2.custom_atom_id = Some("atm_e2_conflict".to_string());
    let single_res = store_single.assert_atom(single_e2).expect("assert E2");
    assert_eq!(single_res.atom.status, LifecycleState::Quarantine);
    let expected_cg = compute_conflict_group(&slot_key, "atm_e3_axiom", "atm_e2_conflict");
    assert_eq!(
        single_res.atom.conflict_group.as_deref(),
        Some(expected_cg.as_str())
    );

    let mut bulk_e2 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:policy", "region", "eu-central-1"),
        WitnessKind::ToolReceipt,
    );
    bulk_e2.custom_atom_id = Some("atm_e2_conflict".to_string());
    let report = store_bulk
        .ingest_batch(vec![BulkIngestItem::Atom(Box::new(bulk_e2))])
        .expect("ingest bulk E2 onto E3");
    assert_eq!(report.atoms_inserted, 1);
    assert_eq!(report.atoms_superseded, 0);

    let deref = store_bulk
        .deref(DerefRequest {
            space_id: Some("ops-parity".to_string()),
            atom_ids: vec!["atm_e2_conflict".to_string()],
            include_quarantined: true,
            ..DerefRequest::default()
        })
        .expect("deref quarantined E2");
    assert_eq!(deref.atoms.len(), 1);
    assert_eq!(deref.atoms[0].status, LifecycleState::Quarantine);
    assert_eq!(
        deref.atoms[0].conflict_group,
        single_res.atom.conflict_group
    );

    let doc = store_bulk.doctor().expect("doctor");
    assert!(doc.healthy, "doctor unhealthy: {:?}", doc.issues);
    assert!(doc.event_chain.valid);

    let parity = store_bulk.rebuild_projection_and_verify().expect("parity");
    assert!(
        parity.parity_ok,
        "replay parity failed: {:?}",
        parity.first_mismatch
    );
}

#[test]
fn intra_batch_supersession_blocks_resurrection_and_preserves_default_supersede() {
    let dir = TempDirGuard::new("bulk_parity_tomb").expect("tempdir");
    let store = NormaStore::open_dir(dir.path()).expect("open store");

    let v1_first = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:cache", "version", "v1"),
        WitnessKind::ToolReceipt,
    );
    let v2 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:cache", "version", "v2"),
        WitnessKind::ToolReceipt,
    );
    let v1_trailing = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:cache", "version", "v1"),
        WitnessKind::ToolReceipt,
    );

    let report = store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(v1_first)),
            BulkIngestItem::Atom(Box::new(v2)),
            BulkIngestItem::Atom(Box::new(v1_trailing)),
        ])
        .expect("ingest [v1, v2, v1]");
    assert_eq!(report.atoms_inserted, 2);
    assert_eq!(report.atoms_superseded, 1);
    assert_eq!(report.atoms_skipped_tombstone, 1);
    assert_eq!(report.atoms_deduped, 0);

    let v3 = BulkAtomInput::new(
        "ops-parity",
        ScopeKey::global(),
        state_kind("svc:cache", "version", "v3"),
        WitnessKind::ToolReceipt,
    );
    let r2 = store
        .ingest_batch(vec![BulkIngestItem::Atom(Box::new(v3))])
        .expect("default read_cut_seq None supersedes cleanly");
    assert_eq!(r2.atoms_inserted, 1);
    assert_eq!(r2.atoms_superseded, 1);

    let doc = store.doctor().expect("doctor");
    assert!(doc.healthy, "doctor unhealthy: {:?}", doc.issues);
    assert!(doc.event_chain.valid);
    let st = store
        .status(StatusRequest {
            space_id: Some("ops-parity".to_string()),
            ..StatusRequest::default()
        })
        .expect("status after supersession");
    assert_eq!(st.counts_by_status.get("active").copied().unwrap_or(0), 1);

    let parity = store.rebuild_projection_and_verify().expect("parity");
    assert!(
        parity.parity_ok,
        "replay parity failed: {:?}",
        parity.first_mismatch
    );
}
