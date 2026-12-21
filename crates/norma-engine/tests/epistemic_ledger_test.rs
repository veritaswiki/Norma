use std::io::Cursor;

use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, CompactStep, EpistemicTier, GuardPolarity,
    LifecycleState, OutcomeVerdict, ScopeKey, WitnessKind, beta_mean_milli, compute_conflict_group,
    compute_slot_key,
};
use norma_engine::epistemic::{
    AssertRequest, EpistemicError, EpistemicState, FeedbackRequest, TransitionAction,
    TransitionRequest,
};
use norma_engine::frame_store::{EpochReuseDecision, EpochRotateReason, FrameRecord, FrameStore};
use norma_engine::jsonl_io::{
    export_jsonl, export_jsonl_to_writer, import_jsonl, import_jsonl_from_reader,
    verify_projection_parity,
};
use norma_engine::ledger::{EventLedger, LedgerOp, LedgerPayload, NewEventInput};

fn state_atom(subject: &str, slot: &str, value: &str) -> AtomKind {
    AtomKind::State {
        subject: subject.into(),
        slot: slot.into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(value.into()),
    }
}

fn set_atom(subject: &str, slot: &str, value: &str) -> AtomKind {
    AtomKind::State {
        subject: subject.into(),
        slot: slot.into(),
        cardinality: Cardinality::Set,
        value: AtomValue::Sym(value.into()),
    }
}

fn req_in(
    space: &str,
    kind: AtomKind,
    witness: WitnessKind,
    session: &str,
    ts: i64,
) -> AssertRequest {
    let mut req = AssertRequest::new(space, ScopeKey::global(), kind, witness);
    req.session_id = session.into();
    req.now_ms = Some(ts);
    req
}

#[test]
fn e0_forced_quarantine_and_anti_laundering_blocks_self_corroboration() {
    let mut state = EpistemicState::new();

    let e0_a = state
        .assert_atom(req_in(
            "ws",
            state_atom("svc", "port", "8080"),
            WitnessKind::ModelAssertion,
            "sess-a",
            1_000,
        ))
        .expect("e0 assert");
    assert_eq!(e0_a.atom.tier, EpistemicTier::E0Hypothesis);
    assert_eq!(e0_a.atom.status, LifecycleState::Quarantine);
    let slot = e0_a.atom.slot_key.as_deref().expect("single slot key");
    assert!(state.active_in_slot("ws", slot).is_none());

    let self_promo = state.transition_atom(TransitionRequest {
        space_id: "ws".into(),
        atom_id: e0_a.atom.atom_id.clone(),
        expected_rev: Some(e0_a.atom.revision),
        action: TransitionAction::Promote {
            target_tier: EpistemicTier::E1Corroborated,
        },
        witness_kind: WitnessKind::ModelAssertion,
        evidence_ref: String::new(),
        reason: None,
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "sess-a".into(),
        read_cut_seq: e0_a.event_seq,
        causal_parents: vec![],
        now_ms: Some(1_010),
    });
    assert!(matches!(
        self_promo,
        Err(EpistemicError::SelfPromotionBlocked { .. })
    ));

    let e0_same_sess = state
        .assert_atom(req_in(
            "ws",
            set_atom("svc", "hint", "port-8080-dup"),
            WitnessKind::ModelAssertion,
            "sess-a",
            1_020,
        ))
        .expect("same-session e0");
    let dup_sess_err = state.transition_atom(TransitionRequest {
        space_id: "ws".into(),
        atom_id: e0_a.atom.atom_id.clone(),
        expected_rev: None,
        action: TransitionAction::Corroborate {
            source_event_seqs: vec![e0_a.event_seq, e0_same_sess.event_seq],
        },
        witness_kind: WitnessKind::Corroboration,
        evidence_ref: String::new(),
        reason: None,
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "sess-a".into(),
        read_cut_seq: 0,
        causal_parents: vec![],
        now_ms: Some(1_030),
    });
    assert!(matches!(
        dup_sess_err,
        Err(EpistemicError::SelfPromotionBlocked { .. })
    ));

    let mut laundered_req = req_in(
        "ws",
        set_atom("svc", "hint", "laundered-via-parent"),
        WitnessKind::ModelAssertion,
        "sess-b",
        1_040,
    );
    laundered_req.causal_parents = vec![e0_a.event_seq];
    let e0_laundered = state.assert_atom(laundered_req).expect("laundered e0");
    let laundered_err = state.transition_atom(TransitionRequest {
        space_id: "ws".into(),
        atom_id: e0_a.atom.atom_id.clone(),
        expected_rev: None,
        action: TransitionAction::Corroborate {
            source_event_seqs: vec![e0_a.event_seq, e0_laundered.event_seq],
        },
        witness_kind: WitnessKind::Corroboration,
        evidence_ref: String::new(),
        reason: None,
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "sess-b".into(),
        read_cut_seq: 0,
        causal_parents: vec![],
        now_ms: Some(1_050),
    });
    assert!(matches!(
        laundered_err,
        Err(EpistemicError::SelfPromotionBlocked { .. })
    ));

    state
        .register_frame(FrameRecord {
            frame_id: "frame-launder".into(),
            space_id: "ws".into(),
            session_id: "sess-frame".into(),
            epoch_num: 1,
            epoch_base_seq: 0,
            read_seq: e0_a.event_seq,
            prefix_hash: "ph1".into(),
            pinned_atoms: vec![],
            delta_exposed: vec![e0_a.atom.atom_id.clone()],
            used_tokens: 32,
            budget_tokens: 1_024,
            created_at_ms: 1_055,
            expires_at_ms: 9_999,
        })
        .expect("register frame");
    let mut frame_launder_req = req_in(
        "ws",
        set_atom("svc", "hint", "laundered-via-frame"),
        WitnessKind::ModelAssertion,
        "sess-frame",
        1_060,
    );
    frame_launder_req.frame_id = Some("frame-launder".into());
    let e0_via_frame = state.assert_atom(frame_launder_req).expect("frame e0");

    let mut direct_corrob_fail = req_in(
        "ws",
        state_atom("svc", "port", "8080"),
        WitnessKind::Corroboration,
        "sess-frame",
        1_070,
    );
    direct_corrob_fail.corroboration_sources = vec![e0_a.event_seq, e0_via_frame.event_seq];
    assert!(matches!(
        state.assert_atom(direct_corrob_fail),
        Err(EpistemicError::SelfPromotionBlocked { .. })
    ));

    let e0_indep = state
        .assert_atom(req_in(
            "ws",
            set_atom("svc", "hint", "independent-obs"),
            WitnessKind::ModelAssertion,
            "sess-c",
            1_080,
        ))
        .expect("independent e0");
    let promoted = state
        .transition_atom(TransitionRequest {
            space_id: "ws".into(),
            atom_id: e0_a.atom.atom_id.clone(),
            expected_rev: Some(e0_a.atom.revision),
            action: TransitionAction::Corroborate {
                source_event_seqs: vec![e0_a.event_seq, e0_indep.event_seq],
            },
            witness_kind: WitnessKind::Corroboration,
            evidence_ref: "two-independent-sessions".into(),
            reason: None,
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "sess-c".into(),
            read_cut_seq: e0_indep.event_seq,
            causal_parents: vec![],
            now_ms: Some(1_090),
        })
        .expect("disjoint corroboration succeeds");
    assert_eq!(promoted.atom.tier, EpistemicTier::E1Corroborated);
    assert_eq!(promoted.atom.status, LifecycleState::Active);
    assert_eq!(promoted.atom.credit.alpha_milli, 2_000);
    assert_eq!(promoted.atom.credit.beta_milli, 1_000);
    assert_eq!(
        state.active_in_slot("ws", slot).map(|a| a.atom_id.as_str()),
        Some(e0_a.atom.atom_id.as_str())
    );
}

#[test]
fn non_resurrection_absorbing_superseded_and_tombstone() {
    let mut state = EpistemicState::new();
    let v1 = state
        .assert_atom(req_in(
            "ws",
            state_atom("db", "engine", "sqlite"),
            WitnessKind::ToolReceipt,
            "s1",
            2_000,
        ))
        .expect("v1");
    let mut v2_req = req_in(
        "ws",
        state_atom("db", "engine", "nmg1"),
        WitnessKind::ToolReceipt,
        "s1",
        2_010,
    );
    v2_req.read_cut_seq = v1.event_seq;
    let v2 = state.assert_atom(v2_req).expect("v2 supersedes v1");
    assert_eq!(v2.superseded_ids, vec![v1.atom.atom_id.clone()]);
    assert_eq!(
        state.get_atom(&v1.atom.atom_id).expect("v1").status,
        LifecycleState::Superseded
    );

    let blocked = state.assert_atom(req_in(
        "ws",
        state_atom("db", "engine", "sqlite"),
        WitnessKind::ToolReceipt,
        "s2",
        2_020,
    ));
    assert!(matches!(
        blocked,
        Err(EpistemicError::StaleResurrectionBlocked { ref tombstone_id, .. })
            if tombstone_id == &v1.atom.atom_id
    ));

    let mut blocked_e0_ovr = req_in(
        "ws",
        state_atom("db", "engine", "sqlite"),
        WitnessKind::ModelAssertion,
        "s2",
        2_025,
    );
    blocked_e0_ovr.override_supersession = true;
    assert!(matches!(
        state.assert_atom(blocked_e0_ovr),
        Err(EpistemicError::StaleResurrectionBlocked { .. })
    ));

    let mut allowed_ovr = req_in(
        "ws",
        state_atom("db", "engine", "sqlite"),
        WitnessKind::ToolReceipt,
        "s2",
        2_030,
    );
    allowed_ovr.override_supersession = true;
    allowed_ovr.read_cut_seq = v2.event_seq;
    let resurrected = state
        .assert_atom(allowed_ovr)
        .expect("override_supersession with >= E2 succeeds");
    assert_eq!(resurrected.atom.status, LifecycleState::Active);

    let tomb = state
        .transition_atom(TransitionRequest {
            space_id: "ws".into(),
            atom_id: resurrected.atom.atom_id.clone(),
            expected_rev: Some(resurrected.atom.revision),
            action: TransitionAction::Tombstone,
            witness_kind: WitnessKind::PrincipalDirective,
            evidence_ref: "retract".into(),
            reason: Some("obsolete".into()),
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "s2".into(),
            read_cut_seq: resurrected.event_seq,
            causal_parents: vec![],
            now_ms: Some(2_040),
        })
        .expect("tombstone");
    assert_eq!(tomb.atom.status, LifecycleState::Tombstone);
    assert_eq!(tomb.tombstoned_atoms, 1);

    let reactivate = state.transition_atom(TransitionRequest {
        space_id: "ws".into(),
        atom_id: tomb.atom.atom_id.clone(),
        expected_rev: None,
        action: TransitionAction::Promote {
            target_tier: EpistemicTier::E3Axiom,
        },
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: String::new(),
        reason: None,
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "s2".into(),
        read_cut_seq: tomb.event_seq,
        causal_parents: vec![],
        now_ms: Some(2_050),
    });
    assert!(reactivate.is_err());
}

#[test]
fn supersession_dag_rejects_self_and_transitive_cycles() {
    let mut state = EpistemicState::new();
    let a1 = state
        .assert_atom(req_in(
            "ws",
            set_atom("k", "tag", "v1"),
            WitnessKind::ToolReceipt,
            "s1",
            3_000,
        ))
        .expect("a1");
    let a2 = state
        .assert_atom(req_in(
            "ws",
            set_atom("k", "tag", "v2"),
            WitnessKind::ToolReceipt,
            "s1",
            3_010,
        ))
        .expect("a2");
    let a3 = state
        .assert_atom(req_in(
            "ws",
            set_atom("k", "tag", "v3"),
            WitnessKind::ToolReceipt,
            "s1",
            3_020,
        ))
        .expect("a3");

    state
        .transition_atom(TransitionRequest {
            space_id: "ws".into(),
            atom_id: a1.atom.atom_id.clone(),
            expected_rev: Some(1),
            action: TransitionAction::Supersede {
                new_atom_id: a2.atom.atom_id.clone(),
            },
            witness_kind: WitnessKind::ToolReceipt,
            evidence_ref: String::new(),
            reason: None,
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "s1".into(),
            read_cut_seq: a2.event_seq,
            causal_parents: vec![],
            now_ms: Some(3_030),
        })
        .expect("a1 -> a2");
    state
        .transition_atom(TransitionRequest {
            space_id: "ws".into(),
            atom_id: a2.atom.atom_id.clone(),
            expected_rev: Some(1),
            action: TransitionAction::Supersede {
                new_atom_id: a3.atom.atom_id.clone(),
            },
            witness_kind: WitnessKind::ToolReceipt,
            evidence_ref: String::new(),
            reason: None,
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "s1".into(),
            read_cut_seq: a3.event_seq,
            causal_parents: vec![],
            now_ms: Some(3_040),
        })
        .expect("a2 -> a3");

    let self_cycle = state.transition_atom(TransitionRequest {
        space_id: "ws".into(),
        atom_id: a3.atom.atom_id.clone(),
        expected_rev: None,
        action: TransitionAction::Supersede {
            new_atom_id: a3.atom.atom_id.clone(),
        },
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: String::new(),
        reason: None,
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "s1".into(),
        read_cut_seq: a3.event_seq,
        causal_parents: vec![],
        now_ms: Some(3_050),
    });
    assert!(matches!(
        self_cycle,
        Err(EpistemicError::SupersessionCycle { .. })
    ));

    assert!(state.would_create_supersession_cycle(&a3.atom.atom_id, &a1.atom.atom_id));
    let trans_cycle = state.transition_atom(TransitionRequest {
        space_id: "ws".into(),
        atom_id: a3.atom.atom_id.clone(),
        expected_rev: None,
        action: TransitionAction::Supersede {
            new_atom_id: a1.atom.atom_id.clone(),
        },
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: String::new(),
        reason: None,
        actor_harness: "cli".into(),
        actor_agent: "agent".into(),
        session_id: "s1".into(),
        read_cut_seq: a3.event_seq,
        causal_parents: vec![],
        now_ms: Some(3_060),
    });
    assert!(matches!(
        trans_cycle,
        Err(EpistemicError::SupersessionCycle { .. })
    ));
}

#[test]
fn slot_collision_idempotent_merge_e3_immunity_and_contested_fork_resolution() {
    let mut state = EpistemicState::new();

    let first = state
        .assert_atom(req_in(
            "ws",
            state_atom("api", "mode", "strict"),
            WitnessKind::TestPass,
            "s1",
            4_000,
        ))
        .expect("first e2");
    assert_eq!(first.atom.credit.alpha_milli, 4_000);

    let merged = state
        .assert_atom(req_in(
            "ws",
            state_atom("api", "mode", "strict"),
            WitnessKind::ToolReceipt,
            "s2",
            4_010,
        ))
        .expect("idempotent same-body merge");
    assert!(merged.merged_existing);
    assert_eq!(merged.atom.atom_id, first.atom.atom_id);
    assert_eq!(merged.atom.revision, 2);
    assert_eq!(merged.atom.credit.alpha_milli, 4_500);

    let fork_b = state
        .assert_atom(req_in(
            "ws",
            state_atom("api", "mode", "relaxed"),
            WitnessKind::ToolReceipt,
            "s3",
            4_020,
        ))
        .expect("concurrent fork produces contested");
    let slot = first.atom.slot_key.as_deref().expect("slot");
    let expected_cg = compute_conflict_group(slot, &first.atom.atom_id, &fork_b.atom.atom_id);
    assert_eq!(fork_b.atom.status, LifecycleState::Contested);
    assert_eq!(
        fork_b.contested_conflict_group.as_deref(),
        Some(expected_cg.as_str())
    );
    assert_eq!(
        state.get_atom(&first.atom.atom_id).expect("first").status,
        LifecycleState::Contested
    );
    assert!(state.active_in_slot("ws", slot).is_none());
    assert_eq!(state.contested_in_slot("ws", slot).len(), 2);

    let mut resolve_req = req_in(
        "ws",
        state_atom("api", "mode", "canonical"),
        WitnessKind::ToolReceipt,
        "s4",
        4_030,
    );
    resolve_req.read_cut_seq = fork_b.event_seq;
    let resolved = state.assert_atom(resolve_req).expect("causal resolution");
    assert_eq!(resolved.atom.status, LifecycleState::Active);
    assert_eq!(resolved.superseded_ids.len(), 2);
    assert!(state.contested_in_slot("ws", slot).is_empty());

    let e3_axiom = state
        .assert_atom(req_in(
            "ws",
            state_atom("api", "mode", "immutable_policy"),
            WitnessKind::PrincipalDirective,
            "owner",
            4_040,
        ))
        .expect("e3 dominates e2");
    assert_eq!(e3_axiom.atom.tier, EpistemicTier::E3Axiom);
    assert_eq!(e3_axiom.atom.status, LifecycleState::Active);

    let mut e2_override_attempt = req_in(
        "ws",
        state_atom("api", "mode", "silent_e2_override"),
        WitnessKind::ToolReceipt,
        "s5",
        4_050,
    );
    e2_override_attempt.read_cut_seq = e3_axiom.event_seq;
    let quarantined = state
        .assert_atom(e2_override_attempt)
        .expect("e2 quarantined against e3");
    assert_eq!(quarantined.atom.status, LifecycleState::Quarantine);
    assert!(quarantined.contested_conflict_group.is_some());
    assert_eq!(
        state.active_in_slot("ws", slot).map(|a| a.atom_id.as_str()),
        Some(e3_axiom.atom.atom_id.as_str())
    );
}

#[test]
fn idempotency_key_and_batch_assert_preserve_atomicity() {
    let mut state = EpistemicState::new();
    let mut r1 = req_in(
        "ws",
        state_atom("cfg", "timeout", "30s"),
        WitnessKind::ToolReceipt,
        "s1",
        5_000,
    );
    r1.idempotency_key = Some("idem-1".into());
    let first = state.assert_atom(r1.clone()).expect("first");
    let second = state.assert_atom(r1).expect("cached idempotent replay");
    assert_eq!(first, second);
    assert_eq!(state.ledger().len(), 1);

    let batch = state.assert_atoms_batch(vec![
        req_in(
            "ws",
            state_atom("cfg", "retries", "3"),
            WitnessKind::ToolReceipt,
            "s1",
            5_010,
        ),
        req_in(
            "ws",
            state_atom("cfg", "bad", "gc"),
            WitnessKind::SystemGc,
            "s1",
            5_020,
        ),
        req_in(
            "ws",
            state_atom("cfg", "region", "us-east"),
            WitnessKind::TestPass,
            "s1",
            5_030,
        ),
    ]);
    assert_eq!(batch.len(), 3);
    assert!(batch[0].is_ok());
    assert!(batch[1].is_err());
    assert!(batch[2].is_ok());
    assert_eq!(state.ledger().len(), 3);
    assert!(state.ledger().verify_chain().valid);
}

#[test]
fn credit_feedback_attention_rent_and_poison_circuit_breaker() {
    let mut state = EpistemicState::new();

    let cited_e2 = state
        .assert_atom(req_in(
            "ws",
            state_atom("svc", "cache", "lfu"),
            WitnessKind::ToolReceipt,
            "s1",
            6_000,
        ))
        .expect("cited");
    let uncited_e2 = state
        .assert_atom(req_in(
            "ws",
            state_atom("svc", "pool", "64"),
            WitnessKind::ToolReceipt,
            "s1",
            6_010,
        ))
        .expect("uncited");
    let hard_pin_e3 = state
        .assert_atom(req_in(
            "ws",
            AtomKind::Guard {
                target: "deploy".into(),
                polarity: GuardPolarity::Forbid,
                rule: "skip_tests".into(),
                redirect: Some("cargo test".into()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
            "owner",
            6_020,
        ))
        .expect("hard pin e3");
    let e0_a = state
        .assert_atom(req_in(
            "ws",
            state_atom("svc", "noisy_rule", "guess"),
            WitnessKind::ModelAssertion,
            "sa",
            6_030,
        ))
        .expect("e0a");
    let e0_b = state
        .assert_atom(req_in(
            "ws",
            set_atom("svc", "obs", "indep"),
            WitnessKind::ModelAssertion,
            "sb",
            6_040,
        ))
        .expect("e0b");
    let poison_e1 = state
        .transition_atom(TransitionRequest {
            space_id: "ws".into(),
            atom_id: e0_a.atom.atom_id.clone(),
            expected_rev: Some(1),
            action: TransitionAction::Corroborate {
                source_event_seqs: vec![e0_a.event_seq, e0_b.event_seq],
            },
            witness_kind: WitnessKind::Corroboration,
            evidence_ref: String::new(),
            reason: None,
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "sb".into(),
            read_cut_seq: e0_b.event_seq,
            causal_parents: vec![],
            now_ms: Some(6_050),
        })
        .expect("e1 active");
    let poison_slot = poison_e1.atom.slot_key.clone().expect("slot");

    state
        .register_frame(FrameRecord {
            frame_id: "f-credit".into(),
            space_id: "ws".into(),
            session_id: "s1".into(),
            epoch_num: 1,
            epoch_base_seq: 0,
            read_seq: poison_e1.event_seq,
            prefix_hash: "ph-credit".into(),
            pinned_atoms: vec![(hard_pin_e3.atom.atom_id.clone(), 1)],
            delta_exposed: vec![
                cited_e2.atom.atom_id.clone(),
                uncited_e2.atom.atom_id.clone(),
                poison_e1.atom.atom_id.clone(),
                hard_pin_e3.atom.atom_id.clone(),
            ],
            used_tokens: 120,
            budget_tokens: 1_024,
            created_at_ms: 6_060,
            expires_at_ms: 99_999,
        })
        .expect("register frame");

    let fb1 = state
        .apply_feedback(FeedbackRequest {
            frame_id: "f-credit".into(),
            cited_atoms: vec![format!("@atom:{}", cited_e2.atom.atom_id)],
            verdict: OutcomeVerdict::VerifiedSuccess,
            evidence_ref: "pass-1".into(),
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "s1".into(),
            now_ms: Some(6_070),
        })
        .expect("feedback 1");
    assert_eq!(fb1.cited_updated, vec![cited_e2.atom.atom_id.clone()]);
    assert!(fb1.rent_charged.contains(&uncited_e2.atom.atom_id));
    assert!(!fb1.rent_charged.contains(&hard_pin_e3.atom.atom_id));
    assert_eq!(
        state
            .get_atom(&cited_e2.atom.atom_id)
            .expect("cited")
            .credit
            .alpha_milli,
        5_000
    );
    let unc = state.get_atom(&uncited_e2.atom.atom_id).expect("uncited");
    assert_eq!(unc.credit.ghost_exposures, 1);
    assert_eq!(unc.credit.beta_milli, 1_020);
    let pin = state.get_atom(&hard_pin_e3.atom.atom_id).expect("pin");
    assert_eq!(pin.credit.ghost_exposures, 0);
    assert_eq!(pin.credit.beta_milli, 500);

    for step in 0..2 {
        let fb = state
            .apply_feedback(FeedbackRequest {
                frame_id: "f-credit".into(),
                cited_atoms: vec![
                    poison_e1.atom.atom_id.clone(),
                    hard_pin_e3.atom.atom_id.clone(),
                ],
                verdict: OutcomeVerdict::Contradicted,
                evidence_ref: format!("contradict-{step}"),
                actor_harness: "cli".into(),
                actor_agent: "agent".into(),
                session_id: "s1".into(),
                now_ms: Some(6_080 + step),
            })
            .expect("contradiction");
        if step == 1 {
            assert!(fb.auto_quarantined.contains(&poison_e1.atom.atom_id));
            assert!(!fb.auto_quarantined.contains(&hard_pin_e3.atom.atom_id));
        }
    }
    let poisoned = state.get_atom(&poison_e1.atom.atom_id).expect("poisoned");
    assert!(beta_mean_milli(&poisoned.credit) < 250);
    assert_eq!(poisoned.status, LifecycleState::Quarantine);
    assert!(state.active_in_slot("ws", &poison_slot).is_none());
    assert_eq!(
        state
            .get_atom(&hard_pin_e3.atom.atom_id)
            .expect("e3")
            .status,
        LifecycleState::Active
    );
}

#[test]
fn ledger_chain_tamper_detection_compaction_phi_and_binary_roundtrip() {
    let mut state = EpistemicState::new();
    let a1 = state
        .assert_atom(req_in(
            "sp1",
            state_atom("x", "k", "v1"),
            WitnessKind::ToolReceipt,
            "s1",
            7_000,
        ))
        .expect("a1");
    for step in 0..4 {
        state
            .assert_atom(req_in(
                "sp1",
                state_atom("x", "k", "v1"),
                WitnessKind::ToolReceipt,
                "s1",
                7_010 + step,
            ))
            .expect("idempotent merge");
    }
    let mut a2_req = req_in(
        "sp1",
        state_atom("x", "k", "v2"),
        WitnessKind::ToolReceipt,
        "s1",
        7_020,
    );
    a2_req.read_cut_seq = state.ledger().head_seq();
    let _a2 = state.assert_atom(a2_req).expect("a2 supersedes a1");
    state
        .assert_atom(req_in(
            "sp2",
            state_atom("y", "m", "z"),
            WitnessKind::TestPass,
            "s2",
            7_030,
        ))
        .expect("sp2");

    for rec in state.ledger().records() {
        for op in &rec.payload.ops {
            assert!(
                !matches!(op, LedgerOp::UpsertAtom { .. }),
                "live ledger must store compact UpsertAtomRef without full atom bodies"
            );
        }
    }
    assert_eq!(state.ledger().events_after(Some("sp1"), 2, 2).len(), 2);
    assert_eq!(state.ledger().events_after(Some("sp2"), 0, 10).len(), 1);
    assert_eq!(state.ledger().events_after(None, 0, 100).len(), 7);

    let report = state.ledger().verify_chain();
    assert!(report.valid);
    assert_eq!(report.event_count, 7);

    let compacted = state.ledger().compact().expect("compact ledger");
    assert!(compacted.len() < state.ledger().len());
    assert!(compacted.verify_chain().valid);
    assert_eq!(
        state.ledger().merkle_root(),
        compacted.merkle_root(),
        "Phi(Log) must equal Phi(Compact(Log))"
    );

    let mut log_plus = state.ledger().clone();
    let mut compact_plus = compacted.clone();
    let extra_op = LedgerOp::UpsertAtomRef {
        atom_id: "extra-atom".into(),
        space_id: "sp1".into(),
        body_hash: "b3:deadbeef".into(),
        revision: 1,
        status: LifecycleState::Active,
        blob_ids: vec![],
    };
    for target in [&mut log_plus, &mut compact_plus] {
        target
            .append(NewEventInput {
                space_id: "sp1",
                atom_id: "extra-atom",
                event_kind: norma_core::EventType::Assert,
                actor_harness: "cli",
                actor_agent: "agent",
                session_id: "s9",
                read_cut_seq: 0,
                expected_rev: None,
                resulting_rev: 1,
                witness_kind: WitnessKind::ToolReceipt,
                evidence_ref: "",
                causal_parents: &[],
                payload: LedgerPayload {
                    ops: vec![extra_op.clone()],
                    frame_id: None,
                    note: None,
                },
                created_at_ms: 8_000,
            })
            .expect("append extra");
    }
    assert_eq!(log_plus.merkle_root(), compact_plus.merkle_root());

    let encoded = state.ledger().encode().expect("encode ledger");
    let decoded = EventLedger::decode(&encoded).expect("decode ledger");
    assert_eq!(&decoded, state.ledger());

    let mut tampered = state.ledger().clone();
    tampered.records_mut()[2].atom_id = format!("{}-tampered", a1.atom.atom_id);
    let bad = tampered.verify_chain();
    assert!(!bad.valid);
    assert_eq!(bad.broken_at_seq, Some(3));

    let mut bad_bytes = encoded.clone();
    if let Some(last) = bad_bytes.last_mut() {
        *last ^= 0xFF;
    }
    assert!(EventLedger::decode(&bad_bytes).is_err());
}

#[test]
fn frame_store_sound_epoch_reuse_and_lru_eviction() {
    let mut store = FrameStore::new(2, 3);
    let mk = |fid: &str, sess: &str, epoch: u32, read_seq: u64, ph: &str, exp: i64| FrameRecord {
        frame_id: fid.into(),
        space_id: "ws".into(),
        session_id: sess.into(),
        epoch_num: epoch,
        epoch_base_seq: 0,
        read_seq,
        prefix_hash: ph.into(),
        pinned_atoms: vec![("a1".into(), 1), ("a2".into(), 2)],
        delta_exposed: vec!["d1".into()],
        used_tokens: 200,
        budget_tokens: 1_000,
        created_at_ms: 1_000,
        expires_at_ms: exp,
    };

    assert_eq!(
        store.check_epoch_reuse("ws", "s1", 5, "ph1", &[("a1".into(), 1)], 1_500),
        EpochReuseDecision::Rotate {
            next_epoch_num: 1,
            reason: EpochRotateReason::NoPreviousFrame,
        }
    );

    store
        .insert(mk("f1", "s1", 1, 10, "ph1", 5_000))
        .expect("f1");
    store
        .insert(mk("f2", "s1", 1, 12, "ph1", 5_000))
        .expect("f2");
    assert!(store.get("f1").is_some());
    store
        .insert(mk("f3", "s1", 1, 14, "ph1", 5_000))
        .expect("f3");
    assert!(store.peek("f1").is_some());
    assert!(store.peek("f2").is_none());
    assert!(store.peek("f3").is_some());

    store
        .insert(mk("f4", "s2", 1, 15, "ph2", 5_000))
        .expect("f4");
    store
        .insert(mk("f5", "s2", 1, 16, "ph2", 5_000))
        .expect("f5");
    assert_eq!(store.len(), 3);
    assert!(store.peek("f1").is_none());

    let pinned = vec![("a2".into(), 2), ("a1".into(), 1)];
    assert_eq!(
        store.check_epoch_reuse("ws", "s1", 20, "ph1", &pinned, 2_000),
        EpochReuseDecision::Reuse {
            frame_id: "f3".into(),
            epoch_num: 1,
            epoch_base_seq: 0,
            prefix_hash: "ph1".into(),
        }
    );
    assert_eq!(
        store.check_epoch_reuse("ws", "s1", 20, "ph1", &pinned, 5_000),
        EpochReuseDecision::Rotate {
            next_epoch_num: 2,
            reason: EpochRotateReason::LeaseExpired,
        }
    );
    assert_eq!(
        store.check_epoch_reuse("ws", "s1", 20, "ph-changed", &pinned, 2_000),
        EpochReuseDecision::Rotate {
            next_epoch_num: 2,
            reason: EpochRotateReason::PrefixHashChanged,
        }
    );
    assert_eq!(
        store.check_epoch_reuse(
            "ws",
            "s1",
            20,
            "ph1",
            &[("a1".into(), 2), ("a2".into(), 2)],
            2_000
        ),
        EpochReuseDecision::Rotate {
            next_epoch_num: 2,
            reason: EpochRotateReason::PinnedAtomMutated,
        }
    );
    assert_eq!(
        store.check_epoch_reuse("ws", "s1", 5, "ph1", &pinned, 2_000),
        EpochReuseDecision::Rotate {
            next_epoch_num: 2,
            reason: EpochRotateReason::MonotonicSeqRegression,
        }
    );

    let encoded = store.encode().expect("encode frame store");
    let decoded = FrameStore::decode(&encoded).expect("decode frame store");
    assert_eq!(decoded.len(), store.len());
    assert_eq!(decoded.peek("f3"), store.peek("f3"));
}

#[test]
fn binary_space_snapshot_and_jsonl_lossless_parity_and_tamper_checks() {
    let mut state = EpistemicState::new();
    let mut r1 = AssertRequest::new(
        "prod",
        ScopeKey {
            workspace: Some("core".into()),
            repo: Some("norma".into()),
            task: None,
            session: Some("sess-1".into()),
        },
        AtomKind::State {
            subject: "engine".into(),
            slot: "spec".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Tuple(vec![
                AtomValue::Int(-42),
                AtomValue::Bool(true),
                AtomValue::Sym("nmg1".into()),
                AtomValue::Literal("line1\n\"quoted\"\\中文\t\u{0007}".into()),
                AtomValue::BlobRef("b3:0123456789abcdef".into()),
            ]),
        },
        WitnessKind::ToolReceipt,
    );
    r1.anchors = vec![
        Anchor::FileDigest {
            path: "src/lib.rs".into(),
            blake3_hex: "abcd".into(),
        },
        Anchor::VcsRevision {
            repo: "norma".into(),
            oid: "deadbeef".into(),
        },
        Anchor::ProbeHash {
            probe_key: "p1".into(),
            expected_blake3_hex: "1234".into(),
        },
        Anchor::SchemaRev {
            target: "nmg1".into(),
            rev: 7,
        },
        Anchor::LeaseUntilMs { unix_ms: 99_999 },
    ];
    r1.deref_blobs = vec!["b3:0123456789abcdef".into()];
    r1.idempotency_key = Some("snap-idem".into());
    r1.now_ms = Some(10_000);
    let a1 = state.assert_atom(r1.clone()).expect("a1");

    let op_atom = state
        .assert_atom(req_in(
            "prod",
            AtomKind::try_operator(
                "build".into(),
                vec!["cargo".into(), "release".into()],
                vec![CompactStep {
                    cmd: "cargo test --release".into(),
                    expect: Some("exit=0".into()),
                }],
                "all tests pass".into(),
            )
            .expect("valid operator"),
            WitnessKind::TestPass,
            "sess-1",
            10_010,
        ))
        .expect("operator");

    let mut drift_res = state
        .transition_atom(TransitionRequest {
            space_id: "prod".into(),
            atom_id: op_atom.atom.atom_id.clone(),
            expected_rev: Some(1),
            action: TransitionAction::Drift,
            witness_kind: WitnessKind::FileHash,
            evidence_ref: "hash-changed".into(),
            reason: Some("file modified".into()),
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "sess-1".into(),
            read_cut_seq: op_atom.event_seq,
            causal_parents: vec![],
            now_ms: Some(10_020),
        })
        .expect("drift");
    assert_eq!(drift_res.atom.status, LifecycleState::Drifted);

    drift_res = state
        .transition_atom(TransitionRequest {
            space_id: "prod".into(),
            atom_id: op_atom.atom.atom_id.clone(),
            expected_rev: Some(2),
            action: TransitionAction::Reverify {
                refreshed_anchors: vec![Anchor::SchemaRev {
                    target: "build".into(),
                    rev: 2,
                }],
            },
            witness_kind: WitnessKind::TestPass,
            evidence_ref: "re-tested".into(),
            reason: None,
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "sess-1".into(),
            read_cut_seq: drift_res.event_seq,
            causal_parents: vec![],
            now_ms: Some(10_030),
        })
        .expect("reverify");
    assert_eq!(drift_res.atom.status, LifecycleState::Active);

    state
        .register_frame(FrameRecord {
            frame_id: "f-snap".into(),
            space_id: "prod".into(),
            session_id: "sess-1".into(),
            epoch_num: 1,
            epoch_base_seq: 0,
            read_seq: state.ledger().head_seq(),
            prefix_hash: "ph-snap".into(),
            pinned_atoms: vec![(a1.atom.atom_id.clone(), a1.atom.revision)],
            delta_exposed: vec![op_atom.atom.atom_id.clone()],
            used_tokens: 64,
            budget_tokens: 2_048,
            created_at_ms: 10_040,
            expires_at_ms: 99_999,
        })
        .expect("frame");

    let snap_bytes = state.encode_space("prod").expect("encode_space");
    let decoded_snap = EpistemicState::decode_space(&snap_bytes).expect("decode_space");
    let mut restored =
        EpistemicState::from_space_snapshot(decoded_snap).expect("from_space_snapshot");
    assert_eq!(restored.active_merkle_root(), state.active_merkle_root());
    assert_eq!(restored.state_merkle_root(), state.state_merkle_root());
    assert_eq!(
        restored.ledger().merkle_root(),
        state.ledger().merkle_root()
    );
    let cached = restored
        .assert_atom(r1)
        .expect("idempotency survives snapshot");
    assert_eq!(cached, a1);

    let mut corrupt_snap = snap_bytes.clone();
    if let Some(b) = corrupt_snap.get_mut(10) {
        *b ^= 0x5A;
    }
    assert!(EpistemicState::decode_space(&corrupt_snap).is_err());

    let live_parity = verify_projection_parity(&state).expect("live parity");
    assert!(live_parity.parity_ok, "{:?}", live_parity.first_mismatch);
    assert_eq!(
        live_parity.live_active_merkle_root,
        live_parity.replayed_active_merkle_root
    );

    let tmp_dir = norma_engine::TempDirGuard::new("norma-engine-test").expect("tempdir");
    let jsonl_path = tmp_dir.path().join("export.jsonl");
    let exp_rep = export_jsonl(&state, &jsonl_path, None).expect("export_jsonl");
    assert_eq!(exp_rep.event_count, state.ledger().len() as u64);
    assert_eq!(exp_rep.frame_count, 1);

    let (imported, imp_rep) = import_jsonl(&jsonl_path).expect("import_jsonl");
    assert!(imp_rep.integrity_ok);
    assert_eq!(imp_rep.events_imported, exp_rep.event_count);
    assert_eq!(imp_rep.frames_imported, 1);
    assert_eq!(imported.active_merkle_root(), state.active_merkle_root());
    assert_eq!(imported.state_merkle_root(), state.state_merkle_root());
    assert_eq!(
        imported.ledger().merkle_root(),
        state.ledger().merkle_root()
    );
    assert_eq!(
        imported.get_atom(&a1.atom.atom_id),
        state.get_atom(&a1.atom.atom_id)
    );
    let imp_parity = verify_projection_parity(&imported).expect("imported parity");
    assert!(imp_parity.parity_ok, "{:?}", imp_parity.first_mismatch);

    let mut buf = Vec::new();
    export_jsonl_to_writer(&state, &mut buf, Some("prod")).expect("export filtered");
    let mut tampered_jsonl = String::from_utf8(buf).expect("utf8 jsonl");
    tampered_jsonl = tampered_jsonl.replacen("all tests pass", "all tests FAIL", 1);
    assert!(matches!(
        import_jsonl_from_reader(Cursor::new(tampered_jsonl.as_bytes())),
        Err(EpistemicError::CorruptLedger { .. })
    ));

    let mut drifted_state = state.clone();
    if let Some(atom) = drifted_state.atoms_mut().get_mut(&op_atom.atom.atom_id) {
        atom.status = LifecycleState::Quarantine;
    }
    let bad_parity = verify_projection_parity(&drifted_state).expect("parity check runs");
    assert!(!bad_parity.parity_ok);
    assert!(bad_parity.first_mismatch.is_some());

    let sk = compute_slot_key("prod", &a1.atom.scope, &a1.atom.kind).expect("slot key");
    assert_eq!(
        imported
            .active_in_slot("prod", &sk)
            .map(|a| a.atom_id.as_str()),
        Some(a1.atom.atom_id.as_str())
    );
}
