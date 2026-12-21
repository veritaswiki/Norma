use super::*;
use crate::types::{
    Atom, AtomKind, AtomValue, Cardinality, CoreError, CreditStats, EpistemicTier, LifecycleState,
    OutcomeVerdict, ScopeKey, WitnessKind,
};

fn sample_atom(atom_id: &str, tier: EpistemicTier, origin_seq: u64, body_hash: &str) -> Atom {
    Atom {
        atom_id: atom_id.to_string(),
        space_id: "norma".to_string(),
        revision: 1,
        scope: ScopeKey::global(),
        kind: AtomKind::State {
            subject: "svc:norma".to_string(),
            slot: "port".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(19420),
        },
        slot_key: Some("slot_abc".to_string()),
        subjects: vec!["svc:norma".to_string()],
        body_hash: body_hash.to_string(),
        tier,
        status: LifecycleState::Active,
        origin_seq,
        verified_seq: Some(origin_seq),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::new(4_000, 1_000),
        token_len: 16,
        deref_blobs: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn ingest_policy_priors_match_spec() {
    let (t0, s0, c0) = ingest_policy(WitnessKind::ModelAssertion);
    assert_eq!(t0, EpistemicTier::E0Hypothesis);
    assert_eq!(s0, LifecycleState::Quarantine);
    assert_eq!((c0.alpha_milli, c0.beta_milli), (1_000, 2_000));

    let (t1, s1, c1) = ingest_policy(WitnessKind::Corroboration);
    assert_eq!(t1, EpistemicTier::E1Corroborated);
    assert_eq!(s1, LifecycleState::Active);
    assert_eq!((c1.alpha_milli, c1.beta_milli), (2_000, 1_000));

    for wk in [
        WitnessKind::ToolReceipt,
        WitnessKind::TestPass,
        WitnessKind::CommandExit,
        WitnessKind::FileHash,
    ] {
        let (t2, s2, c2) = ingest_policy(wk);
        assert_eq!(t2, EpistemicTier::E2Verified);
        assert_eq!(s2, LifecycleState::Active);
        assert_eq!((c2.alpha_milli, c2.beta_milli), (4_000, 1_000));
    }

    let (t3, s3, c3) = ingest_policy(WitnessKind::PrincipalDirective);
    assert_eq!(t3, EpistemicTier::E3Axiom);
    assert_eq!(s3, LifecycleState::Active);
    assert_eq!((c3.alpha_milli, c3.beta_milli), (8_000, 500));
}

#[test]
fn no_self_promotion_corroboration_theorem() {
    assert!(matches!(
        validate_corroboration(&[CorroborationSource {
            session_id: "s1".to_string(),
            e0_ancestors: vec![],
        }]),
        Err(CoreError::SelfPromotionBlocked { .. })
    ));

    assert!(matches!(
        validate_corroboration(&[
            CorroborationSource {
                session_id: "s1".to_string(),
                e0_ancestors: vec![1],
            },
            CorroborationSource {
                session_id: "s1".to_string(),
                e0_ancestors: vec![2],
            },
        ]),
        Err(CoreError::SelfPromotionBlocked { .. })
    ));

    assert!(matches!(
        validate_corroboration(&[
            CorroborationSource {
                session_id: "s1".to_string(),
                e0_ancestors: vec![10, 42],
            },
            CorroborationSource {
                session_id: "s2".to_string(),
                e0_ancestors: vec![99, 42],
            },
        ]),
        Err(CoreError::SelfPromotionBlocked { .. })
    ));

    assert!(
        validate_corroboration(&[
            CorroborationSource {
                session_id: "s1".to_string(),
                e0_ancestors: vec![10, 11],
            },
            CorroborationSource {
                session_id: "s2".to_string(),
                e0_ancestors: vec![20, 21],
            },
            CorroborationSource {
                session_id: "s3".to_string(),
                e0_ancestors: vec![],
            },
        ])
        .is_ok()
    );
}

#[test]
fn absorbing_lifecycle_transitions_enforced() {
    assert!(
        validate_lifecycle_transition(LifecycleState::Superseded, LifecycleState::Tombstone)
            .is_ok()
    );
    assert!(
        validate_lifecycle_transition(LifecycleState::Superseded, LifecycleState::Superseded)
            .is_ok()
    );

    for forbidden_target in [
        LifecycleState::Active,
        LifecycleState::Quarantine,
        LifecycleState::Drifted,
        LifecycleState::Contested,
    ] {
        assert!(matches!(
            validate_lifecycle_transition(LifecycleState::Superseded, forbidden_target),
            Err(CoreError::InvalidTransition { .. })
        ));
        assert!(matches!(
            validate_lifecycle_transition(LifecycleState::Tombstone, forbidden_target),
            Err(CoreError::InvalidTransition { .. })
        ));
    }

    assert!(matches!(
        validate_lifecycle_transition(LifecycleState::Tombstone, LifecycleState::Superseded),
        Err(CoreError::InvalidTransition { .. })
    ));
}

#[test]
fn slot_collision_resolution_covers_all_cases() {
    let existing_e2 = sample_atom("atom_a", EpistemicTier::E2Verified, 100, "hash_v1");

    assert_eq!(
        resolve_slot_collision(
            &existing_e2,
            EpistemicTier::E2Verified,
            "hash_v1",
            100,
            false,
            "atom_b"
        ),
        SlotCollisionResolution::IdempotentMerge
    );

    assert_eq!(
        resolve_slot_collision(
            &existing_e2,
            EpistemicTier::E3Axiom,
            "hash_v2",
            50,
            false,
            "atom_b"
        ),
        SlotCollisionResolution::SupersedeExisting
    );

    assert_eq!(
        resolve_slot_collision(
            &existing_e2,
            EpistemicTier::E0Hypothesis,
            "hash_v2",
            150,
            false,
            "atom_b"
        ),
        SlotCollisionResolution::QuarantineIncoming { conflict: false }
    );

    let existing_e3 = sample_atom("axiom_1", EpistemicTier::E3Axiom, 10, "hash_ax");
    assert_eq!(
        resolve_slot_collision(
            &existing_e3,
            EpistemicTier::E2Verified,
            "hash_tool",
            50,
            false,
            "atom_b"
        ),
        SlotCollisionResolution::QuarantineIncoming { conflict: true }
    );

    assert_eq!(
        resolve_slot_collision(
            &existing_e2,
            EpistemicTier::E1Corroborated,
            "hash_v2",
            150,
            false,
            "atom_b"
        ),
        SlotCollisionResolution::RejectSlotOccupied
    );

    assert_eq!(
        resolve_slot_collision(
            &existing_e2,
            EpistemicTier::E2Verified,
            "hash_v2",
            100,
            false,
            "atom_b"
        ),
        SlotCollisionResolution::SupersedeExisting
    );

    let fork_ab = resolve_slot_collision(
        &existing_e2,
        EpistemicTier::E2Verified,
        "hash_v2",
        99,
        false,
        "atom_b",
    );
    let existing_b = sample_atom("atom_b", EpistemicTier::E2Verified, 100, "hash_v2");
    let fork_ba = resolve_slot_collision(
        &existing_b,
        EpistemicTier::E2Verified,
        "hash_v1",
        99,
        false,
        "atom_a",
    );
    assert_eq!(fork_ab, fork_ba);
    assert!(matches!(
        fork_ab,
        SlotCollisionResolution::ContestedFork { .. }
    ));
}

#[test]
fn fixed_point_beta_lcb_and_feedback_circuit_breaker() {
    let neutral = CreditStats::new(1_000, 1_000);
    assert_eq!(beta_mean_milli(&neutral), 500);
    assert_eq!(beta_std_milli(&neutral), 288);

    let (_, _, mut e2_credit) = ingest_policy(WitnessKind::ToolReceipt);
    assert_eq!(beta_mean_milli(&e2_credit), 800);
    assert_eq!(beta_std_milli(&e2_credit), 163);
    assert_eq!(utility_milli(&e2_credit, EpistemicTier::E2Verified), 1_274);

    let initial_u = utility_milli(&e2_credit, EpistemicTier::E2Verified);
    for _ in 0..10 {
        apply_attention_rent(&mut e2_credit, false);
    }
    assert_eq!(e2_credit.ghost_exposures, 10);
    assert_eq!(e2_credit.beta_milli, 1_200);
    assert!(utility_milli(&e2_credit, EpistemicTier::E2Verified) < initial_u);

    let (_, _, mut e3_credit) = ingest_policy(WitnessKind::PrincipalDirective);
    apply_attention_rent(&mut e3_credit, true);
    assert_eq!(e3_credit.ghost_exposures, 0);
    assert_eq!(e3_credit.beta_milli, 500);

    let (_, _, mut e1_credit) = ingest_policy(WitnessKind::Corroboration);
    assert!(!apply_cited_feedback(
        &mut e1_credit,
        EpistemicTier::E1Corroborated,
        OutcomeVerdict::Contradicted,
        10
    ));
    assert!(apply_cited_feedback(
        &mut e1_credit,
        EpistemicTier::E1Corroborated,
        OutcomeVerdict::Contradicted,
        11
    ));

    for seq in 20..30 {
        assert!(!apply_cited_feedback(
            &mut e3_credit,
            EpistemicTier::E3Axiom,
            OutcomeVerdict::Contradicted,
            seq
        ));
    }
}

#[test]
fn credit_feedback_delta_and_authority_monotonicity() {
    let (_, _, e0) = ingest_policy(WitnessKind::ModelAssertion);
    let (_, _, e1) = ingest_policy(WitnessKind::Corroboration);
    let (_, _, e2) = ingest_policy(WitnessKind::ToolReceipt);
    let (_, _, e3) = ingest_policy(WitnessKind::PrincipalDirective);

    assert_eq!(
        credit_feedback_delta_rank(&e0, EpistemicTier::E0Hypothesis),
        0
    );
    assert_eq!(
        credit_feedback_delta_rank(&e1, EpistemicTier::E1Corroborated),
        0
    );
    assert_eq!(
        credit_feedback_delta_rank(&e2, EpistemicTier::E2Verified),
        0
    );
    assert_eq!(credit_feedback_delta_rank(&e3, EpistemicTier::E3Axiom), 0);
    assert_eq!(
        credit_quality_mult_milli(&e2, EpistemicTier::E2Verified),
        1_000
    );

    let auth0 = recall_authority_milli(&e0, EpistemicTier::E0Hypothesis);
    let auth1 = recall_authority_milli(&e1, EpistemicTier::E1Corroborated);
    let auth2 = recall_authority_milli(&e2, EpistemicTier::E2Verified);
    let auth3 = recall_authority_milli(&e3, EpistemicTier::E3Axiom);
    assert!(auth3 > auth2 && auth2 > auth1 && auth1 > auth0);

    let mut cited_ok = e2;
    apply_cited_feedback(
        &mut cited_ok,
        EpistemicTier::E2Verified,
        OutcomeVerdict::VerifiedSuccess,
        1,
    );
    let auth_ok1 = recall_authority_milli(&cited_ok, EpistemicTier::E2Verified);
    let qual_ok1 = credit_quality_mult_milli(&cited_ok, EpistemicTier::E2Verified);
    assert!(credit_feedback_delta_rank(&cited_ok, EpistemicTier::E2Verified) > 0);
    assert!(auth_ok1 > auth2);
    assert!(qual_ok1 > 1_000);

    apply_cited_feedback(
        &mut cited_ok,
        EpistemicTier::E2Verified,
        OutcomeVerdict::VerifiedSuccess,
        2,
    );
    let auth_ok2 = recall_authority_milli(&cited_ok, EpistemicTier::E2Verified);
    assert!(auth_ok2 > auth_ok1);

    let mut rented = e2;
    for _ in 0..6 {
        apply_attention_rent(&mut rented, false);
    }
    let auth_rent = recall_authority_milli(&rented, EpistemicTier::E2Verified);
    assert!(auth_rent < auth2);

    let mut failed = e2;
    apply_cited_feedback(
        &mut failed,
        EpistemicTier::E2Verified,
        OutcomeVerdict::VerifiedFailure,
        3,
    );
    let auth_fail = recall_authority_milli(&failed, EpistemicTier::E2Verified);
    let qual_fail = credit_quality_mult_milli(&failed, EpistemicTier::E2Verified);
    assert!(auth_fail < auth_rent);
    assert!(qual_fail < 1_000);
}
