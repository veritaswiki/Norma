use super::*;

#[test]
fn scope_key_lattice_and_canonical_roundtrip() {
    let global = ScopeKey::global();
    assert_eq!(global.specificity(), 0);
    assert_eq!(global.canonical_str(), "global");
    assert_eq!(ScopeKey::from_canonical("global"), global);
    assert_eq!(ScopeKey::from_canonical(""), global);

    let ws = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: None,
        task: None,
        session: None,
    };
    let repo = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: Some("example/norma".to_string()),
        task: None,
        session: None,
    };
    let tricky = ScopeKey {
        workspace: Some("ws=a;b%c".to_string()),
        repo: Some("org/repo;1".to_string()),
        task: Some(String::new()),
        session: Some("sess=42".to_string()),
    };

    assert!(global.subsumes(&ws));
    assert!(global.subsumes(&repo));
    assert!(ws.subsumes(&repo));
    assert!(!repo.subsumes(&ws));
    assert_eq!(repo.specificity(), 2);
    assert_eq!(tricky.specificity(), 4);

    assert_eq!(ScopeKey::from_canonical(&ws.canonical_str()), ws);
    assert_eq!(ScopeKey::from_canonical(&repo.canonical_str()), repo);
    assert_eq!(ScopeKey::from_canonical(&tricky.canonical_str()), tricky);

    let slash = ScopeKey::from_canonical("infra-lab/norma/task-7");
    assert_eq!(slash.workspace.as_deref(), Some("infra-lab"));
    assert_eq!(slash.repo.as_deref(), Some("norma"));
    assert_eq!(slash.task.as_deref(), Some("task-7"));
    assert_eq!(slash.session, None);
}

#[test]
fn epistemic_tier_and_lifecycle_invariants() {
    assert!(EpistemicTier::E0Hypothesis < EpistemicTier::E1Corroborated);
    assert!(EpistemicTier::E1Corroborated < EpistemicTier::E2Verified);
    assert!(EpistemicTier::E2Verified < EpistemicTier::E3Axiom);

    for tier in [
        EpistemicTier::E0Hypothesis,
        EpistemicTier::E1Corroborated,
        EpistemicTier::E2Verified,
        EpistemicTier::E3Axiom,
    ] {
        assert_eq!(EpistemicTier::from_str_opt(tier.as_str()), Some(tier));
        assert_eq!(EpistemicTier::from_str_opt(tier.short_tag()), Some(tier));
    }

    assert!(LifecycleState::Active.is_fts_indexed());
    assert!(LifecycleState::Contested.is_fts_indexed());
    assert!(!LifecycleState::Quarantine.is_fts_indexed());
    assert!(!LifecycleState::Drifted.is_fts_indexed());
    assert!(!LifecycleState::Superseded.is_fts_indexed());
    assert!(!LifecycleState::Tombstone.is_fts_indexed());

    assert!(LifecycleState::Superseded.is_absorbing());
    assert!(LifecycleState::Tombstone.is_absorbing());
    assert!(!LifecycleState::Active.is_absorbing());
}

#[test]
fn operator_step_limit_and_subject_extraction() {
    let steps_5 = vec![
        CompactStep {
            cmd: "s1".to_string(),
            expect: None,
        };
        5
    ];
    let err = AtomKind::try_operator(
        "db:sqlite".to_string(),
        vec!["SQLITE_BUSY".to_string()],
        steps_5,
        "ok".to_string(),
    );
    assert!(matches!(err, Err(CoreError::InvalidInput(_))));

    let state = AtomKind::State {
        subject: "crate:norma-server".to_string(),
        slot: "depends_on".to_string(),
        cardinality: Cardinality::Set,
        value: AtomValue::Tuple(vec![
            AtomValue::Sym("crate:norma-store".to_string()),
            AtomValue::Sym("crate:norma-core".to_string()),
            AtomValue::Sym("crate:norma-store".to_string()),
        ]),
    };
    assert_eq!(
        extract_subjects(&state),
        vec![
            "crate:norma-server".to_string(),
            "crate:norma-store".to_string(),
            "crate:norma-core".to_string(),
        ]
    );
}

#[test]
fn forbid_guard_requires_non_empty_redirect_pink_elephant_gate() {
    let bare_none = AtomKind::Guard {
        target: "plugin:demo-addon-*".to_string(),
        polarity: GuardPolarity::Forbid,
        rule: "mutate".to_string(),
        redirect: None,
        hard_pin: true,
    };
    assert!(matches!(
        bare_none.validate(),
        Err(CoreError::InvalidInput(_))
    ));

    let bare_blank = AtomKind::Guard {
        target: "plugin:demo-addon-*".to_string(),
        polarity: GuardPolarity::Forbid,
        rule: "mutate".to_string(),
        redirect: Some("   ".to_string()),
        hard_pin: true,
    };
    assert!(matches!(
        bare_blank.validate(),
        Err(CoreError::InvalidInput(_))
    ));

    let valid_forbid = AtomKind::Guard {
        target: "plugin:demo-addon-*".to_string(),
        polarity: GuardPolarity::Forbid,
        rule: "mutate".to_string(),
        redirect: Some("read_only_inspect".to_string()),
        hard_pin: true,
    };
    assert!(valid_forbid.validate().is_ok());

    let valid_require = AtomKind::Guard {
        target: "net:bind".to_string(),
        polarity: GuardPolarity::Require,
        rule: "loopback_only".to_string(),
        redirect: None,
        hard_pin: true,
    };
    assert!(valid_require.validate().is_ok());
}

#[test]
fn attribution_write_gate_enforces_verdict_and_three_field_learning_edge() {
    let valid_edge = LearningEdge {
        failure_pattern: "stale_cache_read".to_string(),
        root_cause: "missing_snapshot_swap".to_string(),
        splitter_rule_update: "always_publish_arc_swap_after_commit".to_string(),
    };
    assert!(valid_edge.validate().is_ok());

    let broken_edge = LearningEdge {
        failure_pattern: "stale_cache_read".to_string(),
        root_cause: "   ".to_string(),
        splitter_rule_update: "rule".to_string(),
    };
    assert!(matches!(
        broken_edge.validate(),
        Err(CoreError::InvalidInput(_))
    ));

    assert!(validate_attribution_write_gate(EpistemicTier::E2Verified, None, None).is_ok());
    assert!(validate_attribution_write_gate(EpistemicTier::E3Axiom, None, None).is_ok());

    for tier in [EpistemicTier::E2Verified, EpistemicTier::E3Axiom] {
        for blocked in [AttributionVerdict::Confounded, AttributionVerdict::NoEntry] {
            let err = validate_attribution_write_gate(tier, Some(blocked), None);
            assert!(matches!(err, Err(CoreError::AttributionBlocked { .. })));
            let err_edge = validate_attribution_write_gate(tier, Some(blocked), Some(&valid_edge));
            assert!(matches!(
                err_edge,
                Err(CoreError::AttributionBlocked { .. })
            ));
        }

        let missing_verdict = validate_attribution_write_gate(tier, None, Some(&valid_edge));
        assert!(matches!(
            missing_verdict,
            Err(CoreError::AttributionBlocked { .. })
        ));

        assert!(
            validate_attribution_write_gate(
                tier,
                Some(AttributionVerdict::Attributed),
                Some(&valid_edge)
            )
            .is_ok()
        );
    }

    assert!(
        validate_attribution_write_gate(
            EpistemicTier::E0Hypothesis,
            Some(AttributionVerdict::Confounded),
            Some(&valid_edge)
        )
        .is_ok()
    );
    assert!(matches!(
        validate_attribution_write_gate(
            EpistemicTier::E0Hypothesis,
            Some(AttributionVerdict::Confounded),
            Some(&broken_edge)
        ),
        Err(CoreError::InvalidInput(_))
    ));
}

#[test]
fn event_record_verify_hash_supports_v1_and_v2() {
    let prev = [3u8; 32];
    let payload_json = r#"{"ok":true}"#.to_owned();
    let v1_hash = crate::canonical::compute_event_hash(
        &prev,
        10,
        "default",
        "a1",
        EventType::Assert.as_str(),
        &payload_json,
    );
    let mut v1 = EventRecord {
        seq: 10,
        event_id: "ev-10".into(),
        space_id: "default".into(),
        atom_id: "a1".into(),
        event_type: EventType::Assert,
        actor_harness: "norma".into(),
        actor_session: "s1".into(),
        read_cut_seq: 9,
        causal_parents: vec![9],
        witness_kind: WitnessKind::TestPass,
        witness_ref: "pass".into(),
        expected_rev: None,
        resulting_rev: 1,
        payload_json,
        prev_hash: prev,
        event_hash: v1_hash,
        hash_version: 1,
        payload_digest: [0u8; 32],
        created_at_ms: 1_000,
    };
    assert!(v1.verify_hash());
    v1.payload_json = r#"{"ok":false}"#.into();
    assert!(!v1.verify_hash());

    let v2_payload = r#"{"ops":[],"note":"binary-event-frame"}"#.to_owned();
    let canonical = crate::canonical::canonicalize_json_payload_bytes(&v2_payload)
        .expect("canonical payload bytes");
    let digest = crate::canonical::compute_payload_digest_v2_bin(&canonical);
    let v2_hash = crate::canonical::compute_event_hash_v2(
        &prev,
        11,
        "default",
        "a1",
        EventType::Supersede.as_u8(),
        &digest,
    );
    let mut v2 = EventRecord {
        seq: 11,
        event_id: "ev-11".into(),
        space_id: "default".into(),
        atom_id: "a1".into(),
        event_type: EventType::Supersede,
        actor_harness: "norma".into(),
        actor_session: "s1".into(),
        read_cut_seq: 10,
        causal_parents: vec![10],
        witness_kind: WitnessKind::TestPass,
        witness_ref: "pass".into(),
        expected_rev: Some(1),
        resulting_rev: 2,
        payload_json: v2_payload,
        prev_hash: prev,
        event_hash: v2_hash,
        hash_version: 2,
        payload_digest: digest,
        created_at_ms: 1_001,
    };
    assert!(v2.verify_hash());
    assert!(v2.verify_hash_v2_with_payload(&canonical));
    assert!(!v2.verify_hash_v2_with_payload(br#"{"ops":[]}"#));
    let original_payload = v2.payload_json.clone();
    v2.payload_json = r#"{"ops":[],"note":"tampered"}"#.into();
    assert!(!v2.verify_hash());
    v2.payload_json = "mutated-invalid-json".into();
    assert!(!v2.verify_hash());
    v2.payload_json = original_payload;
    assert!(v2.verify_hash());
    v2.payload_digest[0] ^= 0xff;
    assert!(!v2.verify_hash());
}
