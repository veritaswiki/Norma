use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, GuardPolarity, OutcomeVerdict, ScopeKey, WitnessKind,
};
use norma_engine::TempDirGuard;
use norma_engine::epistemic::{
    AssertRequest, EpistemicState, FeedbackRequest, TransitionAction, TransitionRequest,
};
use norma_engine::frame_store::FrameRecord;
use norma_engine::native_db::{NativeDb, NativeDbConfig};

#[test]
fn space_meta_prefix_epoch_advances_deterministically_across_supersede_wal_and_checkpoint() {
    let dir = TempDirGuard::new("prefix_epoch_det").expect("tempdir");
    let space = "ep_det";

    let db = NativeDb::open(dir.path(), NativeDbConfig::default()).expect("open");

    // 1. E0 state atom (non-prefix-affecting) does NOT bump SpaceMeta.prefix_epoch above 1
    let mut e0_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "chat:turn1".into(),
            slot: "note".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("transient hypothesis".into()),
        },
        WitnessKind::ModelAssertion,
    );
    e0_req.now_ms = Some(1_000);
    db.assert_atom(e0_req).expect("assert e0");
    let ep_after_e0 = db
        .with_space_epistemic(space, |ep| ep.spaces().get(space).map(|m| m.prefix_epoch))
        .expect("with_space_epistemic")
        .expect("space meta");
    assert_eq!(
        ep_after_e0, 1,
        "E0 non-prefix state must not bump prefix_epoch"
    );

    // 2. Hard-pinned Guard (prefix-affecting) DOES bump SpaceMeta.prefix_epoch
    let mut g1_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::Guard {
            target: "deploy".into(),
            polarity: GuardPolarity::Forbid,
            rule: "no direct push v1".into(),
            redirect: Some("use PR".into()),
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
    );
    g1_req.now_ms = Some(2_000);
    let g1 = db.assert_atom(g1_req).expect("assert g1");
    let ep_after_g1 = db
        .with_space_epistemic(space, |ep| ep.spaces().get(space).map(|m| m.prefix_epoch))
        .expect("with_space_epistemic")
        .expect("space meta");
    assert!(
        ep_after_g1 > ep_after_e0,
        "guard assert must advance SpaceMeta.prefix_epoch: {ep_after_e0} -> {ep_after_g1}"
    );

    // 3. Superseding the guard advances SpaceMeta.prefix_epoch further
    let mut g2_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::Guard {
            target: "deploy".into(),
            polarity: GuardPolarity::Forbid,
            rule: "require signed commits v2".into(),
            redirect: Some("sign commits".into()),
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
    );
    g2_req.supersedes_id = Some(g1.atom.atom_id);
    g2_req.now_ms = Some(3_000);
    db.assert_atom(g2_req).expect("assert g2");
    let ep_after_g2 = db
        .with_space_epistemic(space, |ep| ep.spaces().get(space).map(|m| m.prefix_epoch))
        .expect("with_space_epistemic")
        .expect("space meta");
    assert!(
        ep_after_g2 > ep_after_g1,
        "guard supersede must advance SpaceMeta.prefix_epoch: {ep_after_g1} -> {ep_after_g2}"
    );

    // 4. WAL replay in a fresh read-only NativeDb reproduces the exact same SpaceMeta.prefix_epoch
    {
        let ro_wal = NativeDb::open(
            dir.path(),
            NativeDbConfig {
                read_only: true,
                ..NativeDbConfig::default()
            },
        )
        .expect("open readonly wal");
        let ep_wal = ro_wal
            .with_space_epistemic(space, |ep| ep.spaces().get(space).map(|m| m.prefix_epoch))
            .expect("with_space_epistemic wal")
            .expect("space meta wal");
        assert_eq!(
            ep_wal, ep_after_g2,
            "WAL replay must reproduce identical SpaceMeta.prefix_epoch"
        );
    }

    // 5. Checkpoint + reopen preserves the exact same SpaceMeta.prefix_epoch
    db.checkpoint_compact().expect("checkpoint");
    drop(db);
    let reopened = NativeDb::open(
        dir.path(),
        NativeDbConfig {
            read_only: true,
            ..NativeDbConfig::default()
        },
    )
    .expect("reopen after checkpoint");
    let ep_ckpt = reopened
        .with_space_epistemic(space, |ep| ep.spaces().get(space).map(|m| m.prefix_epoch))
        .expect("with_space_epistemic ckpt")
        .expect("space meta ckpt");
    assert_eq!(
        ep_ckpt, ep_after_g2,
        "checkpoint/restore must preserve exact SpaceMeta.prefix_epoch"
    );
    let doc = reopened.doctor_check().expect("doctor");
    assert!(doc.healthy, "doctor must be healthy: {doc:?}");
}

#[test]
fn epistemic_snapshot_roundtrip_preserves_prefix_epoch() {
    let space = "snap_ep";
    let mut state = EpistemicState::new();

    // Active Guard
    let mut g_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::Guard {
            target: "push".into(),
            polarity: GuardPolarity::Forbid,
            rule: "no force push".into(),
            redirect: Some("use pull request".into()),
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
    );
    g_req.now_ms = Some(1_000);
    state.assert_atom(g_req).expect("guard");

    // Active Operator
    let mut op_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::Operator {
            domain: "ci".into(),
            match_terms: vec!["verify".into()],
            steps: Vec::new(),
            postcondition: "tests pass".into(),
        },
        WitnessKind::TestPass,
    );
    op_req.now_ms = Some(2_000);
    state.assert_atom(op_req).expect("operator");

    // Active E2 State + Contested E2 State fork on same slot (stale read_cut_seq=0)
    let mut s1_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:db".into(),
            slot: "port".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("5432".into()),
        },
        WitnessKind::ToolReceipt,
    );
    s1_req.now_ms = Some(3_000);
    state.assert_atom(s1_req).expect("s1");

    let mut s2_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:db".into(),
            slot: "port".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("6432".into()),
        },
        WitnessKind::ToolReceipt,
    );
    s2_req.read_cut_seq = 0;
    s2_req.now_ms = Some(4_000);
    state.assert_atom(s2_req).expect("s2 contested");

    let expected_epoch = state.spaces()[space].prefix_epoch;
    let encoded = state.encode_space(space).expect("encode_space");
    let snap = EpistemicState::decode_space(&encoded).expect("decode_space");
    let restored = EpistemicState::from_space_snapshot(snap).expect("from_space_snapshot");
    assert_eq!(
        restored.spaces()[space].prefix_epoch,
        expected_epoch,
        "from_space_snapshot must preserve exact SpaceMeta.prefix_epoch without double-bumping"
    );

    // Calling load_space_snapshot a second time on an already-populated state must also preserve prefix_epoch.
    let snap2 = EpistemicState::decode_space(&encoded).expect("decode_space 2");
    let mut reloaded = restored;
    reloaded
        .load_space_snapshot(snap2)
        .expect("load_space_snapshot reload");
    assert_eq!(
        reloaded.spaces()[space].prefix_epoch,
        expected_epoch,
        "load_space_snapshot reload must preserve exact SpaceMeta.prefix_epoch"
    );
}

#[test]
fn prefix_epoch_advances_on_e2_citation_threshold_and_anchor_refresh() {
    let space = "ep_m2";
    let mut state = EpistemicState::new();

    // E2Verified state atom with a lease anchor (initially citations == 0).
    let mut req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:cache".into(),
            slot: "ttl".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("300s".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req.anchors = vec![Anchor::LeaseUntilMs { unix_ms: 10_000 }];
    req.now_ms = Some(1_000);
    let resp = state.assert_atom(req).expect("assert e2");
    let aid = resp.atom.atom_id.clone();

    let ep_initial = state.spaces()[space].prefix_epoch;

    // Citations 1 and 2 remain below the prefix promotion threshold (< 3) and must NOT bump prefix_epoch.
    for i in 1..=2u64 {
        let fid = format!("frame-{i}");
        state
            .register_frame(FrameRecord {
                frame_id: fid.clone(),
                space_id: space.into(),
                session_id: "s1".into(),
                epoch_num: 1,
                epoch_base_seq: 0,
                read_seq: i,
                prefix_hash: "ph".into(),
                pinned_atoms: Vec::new(),
                delta_exposed: vec![aid.clone()],
                used_tokens: 10,
                budget_tokens: 100,
                created_at_ms: 2_000 + i as i64,
                expires_at_ms: 99_999,
            })
            .expect("register frame");
        state
            .apply_feedback(FeedbackRequest {
                frame_id: fid,
                cited_atoms: vec![aid.clone()],
                verdict: OutcomeVerdict::VerifiedSuccess,
                evidence_ref: format!("ev:{i}"),
                actor_harness: "test".into(),
                actor_agent: "agent".into(),
                session_id: "s1".into(),
                now_ms: Some(2_000 + i as i64),
            })
            .expect("record feedback");
    }
    assert_eq!(
        state.spaces()[space].prefix_epoch,
        ep_initial,
        "citations 1 and 2 (<3) must not bump prefix_epoch"
    );

    // Citation 3 crosses the >= 3 prefix-eligibility threshold and MUST bump prefix_epoch.
    state
        .register_frame(FrameRecord {
            frame_id: "frame-3".into(),
            space_id: space.into(),
            session_id: "s1".into(),
            epoch_num: 1,
            epoch_base_seq: 0,
            read_seq: 3,
            prefix_hash: "ph".into(),
            pinned_atoms: Vec::new(),
            delta_exposed: vec![aid.clone()],
            used_tokens: 10,
            budget_tokens: 100,
            created_at_ms: 3_000,
            expires_at_ms: 99_999,
        })
        .expect("register frame 3");
    state
        .apply_feedback(FeedbackRequest {
            frame_id: "frame-3".into(),
            cited_atoms: vec![aid.clone()],
            verdict: OutcomeVerdict::VerifiedSuccess,
            evidence_ref: "ev:3".into(),
            actor_harness: "test".into(),
            actor_agent: "agent".into(),
            session_id: "s1".into(),
            now_ms: Some(3_000),
        })
        .expect("record feedback 3");
    let ep_after_cite3 = state.spaces()[space].prefix_epoch;
    assert!(
        ep_after_cite3 > ep_initial,
        "3rd citation crossing >= 3 threshold must bump prefix_epoch: {ep_initial} -> {ep_after_cite3}"
    );

    // Anchor refresh via Reverify (updating lease deadline) MUST bump prefix_epoch.
    state
        .transition_atom(TransitionRequest {
            space_id: space.into(),
            atom_id: aid,
            expected_rev: None,
            action: TransitionAction::Reverify {
                refreshed_anchors: vec![Anchor::LeaseUntilMs { unix_ms: 50_000 }],
            },
            witness_kind: WitnessKind::ToolReceipt,
            evidence_ref: "reverify:lease".into(),
            reason: Some("extend lease".into()),
            actor_harness: "test".into(),
            actor_agent: "agent".into(),
            session_id: "s1".into(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: Some(4_000),
        })
        .expect("reverify anchor refresh");
    let ep_after_reverify = state.spaces()[space].prefix_epoch;
    assert!(
        ep_after_reverify > ep_after_cite3,
        "anchor refresh on prefix-relevant atom must bump prefix_epoch: {ep_after_cite3} -> {ep_after_reverify}"
    );
}
