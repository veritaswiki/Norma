#![forbid(unsafe_code)]

use norma_core::{
    ABSTENTION_MIN_SCORE_CAP, ArithmeticHeaderSnapshot, Atom, AtomKind, AtomValue,
    BootstrapEvidenceKind, Cardinality, ChannelRoutingWeights, ClaimAssertion, CreditStats,
    EpistemicTier, EvolutionReceipt, FORBIDDEN_NEURAL_CRATES, LifecycleState,
    MAX_WEIGHT_STEP_MILLI, QueryOutcomeKind, SET_CARDINALITY_MAX_CAP, SET_CARDINALITY_MIN_CAP,
    ScopeKey, ShadowBootstrapConfig, ShadowStatus, SymbolicPartition, VerifierIssueKind,
    apply_outcome_telemetry, audit_anti_cheat_source, audit_symbolic_write,
    audit_zero_embedding_manifest, classify_symbolic_partition, compute_pmi_milli,
    discover_shadow_candidates, is_isolated_evolution_space, recommended_cardinality,
    replay_evolution_ledger, serialize_evolution_ledger, validate_shadow_weights,
    verify_claims_against_evidence,
};

struct DeterministicRng(u64);

impl DeterministicRng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_u16(&mut self) -> u16 {
        (self.next_u64() & 0xFFFF) as u16
    }

    fn next_u8(&mut self) -> u8 {
        (self.next_u64() & 0xFF) as u8
    }

    fn next_outcome(&mut self) -> QueryOutcomeKind {
        match self.next_u64() % 5 {
            0 => QueryOutcomeKind::Hit,
            1 => QueryOutcomeKind::Miss,
            2 => QueryOutcomeKind::LateDerefRescue,
            3 => QueryOutcomeKind::FalseAbstention,
            _ => QueryOutcomeKind::StaleConflict,
        }
    }
}

fn make_test_atom(
    atom_id: &str,
    space_id: &str,
    subject: &str,
    slot: &str,
    literal: &str,
    cardinality: Cardinality,
    status: LifecycleState,
) -> Atom {
    Atom {
        atom_id: atom_id.to_string(),
        space_id: space_id.to_string(),
        revision: 1,
        scope: ScopeKey::default(),
        kind: AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality,
            value: AtomValue::Literal(literal.to_string()),
        },
        slot_key: None,
        subjects: vec![subject.to_string()],
        body_hash: String::new(),
        tier: EpistemicTier::E2Verified,
        status,
        origin_seq: 1,
        verified_seq: Some(1),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::new(4_000, 1_000),
        token_len: 8,
        deref_blobs: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn poisoned_telemetry_never_breaks_weight_bounds() {
    let mut rng = DeterministicRng(0x9E37_79B9_7F4A_7C15);
    for _case in 0..512 {
        let mut weights = ChannelRoutingWeights {
            canonical_key_milli: rng.next_u16(),
            bm25_milli: rng.next_u16(),
            concept_facet_milli: rng.next_u16(),
            multihop_csr_milli: rng.next_u16(),
            blob_index_milli: rng.next_u16(),
            pinned_partition_milli: rng.next_u16(),
            set_cardinality_cap: rng.next_u8(),
            abstention_min_score_milli: rng.next_u16(),
            revision: 0,
        };
        let mut prev_rev = 0u64;
        let event_count = 1 + (rng.next_u64() % 64) as usize;
        for _ in 0..event_count {
            let outcome = rng.next_outcome();
            let active_channels = rng.next_u8();
            let next = apply_outcome_telemetry(&weights, outcome, active_channels);
            assert!(validate_shadow_weights(&next));
            assert_eq!(next.revision, prev_rev.saturating_add(1));
            assert!(next.set_cardinality_cap >= SET_CARDINALITY_MIN_CAP);
            assert!(next.set_cardinality_cap <= SET_CARDINALITY_MAX_CAP);
            assert!(next.abstention_min_score_milli <= ABSTENTION_MIN_SCORE_CAP);
            if validate_shadow_weights(&weights) {
                assert!(
                    next.canonical_key_milli
                        .abs_diff(weights.canonical_key_milli)
                        <= MAX_WEIGHT_STEP_MILLI
                );
                assert!(next.bm25_milli.abs_diff(weights.bm25_milli) <= MAX_WEIGHT_STEP_MILLI);
                assert!(
                    next.concept_facet_milli
                        .abs_diff(weights.concept_facet_milli)
                        <= MAX_WEIGHT_STEP_MILLI
                );
                assert!(
                    next.multihop_csr_milli.abs_diff(weights.multihop_csr_milli)
                        <= MAX_WEIGHT_STEP_MILLI
                );
                assert!(
                    next.blob_index_milli.abs_diff(weights.blob_index_milli)
                        <= MAX_WEIGHT_STEP_MILLI
                );
                assert!(
                    next.pinned_partition_milli
                        .abs_diff(weights.pinned_partition_milli)
                        <= MAX_WEIGHT_STEP_MILLI
                );
            }
            prev_rev = next.revision;
            weights = next;
        }
    }
}

#[test]
fn pmi_is_bounded_and_symmetric() {
    let mut rng = DeterministicRng(0xD1B5_4A32_D192_ED03);
    for _ in 0..2048 {
        let co = (rng.next_u64() % 500) as u32;
        let a = (rng.next_u64() % 500) as u32;
        let b = (rng.next_u64() % 500) as u32;
        let total = (rng.next_u64() % 2000) as u32;
        let ab = compute_pmi_milli(co, a, b, total);
        let ba = compute_pmi_milli(co, b, a, total);
        assert_eq!(ab, ba);
        assert!((-5_000..=5_000).contains(&ab));
        if co == 0 || a == 0 || b == 0 || total == 0 {
            assert_eq!(ab, 0);
        }
    }
}

#[test]
fn outcome_kind_roundtrip() {
    let all = [
        QueryOutcomeKind::Hit,
        QueryOutcomeKind::Miss,
        QueryOutcomeKind::LateDerefRescue,
        QueryOutcomeKind::FalseAbstention,
        QueryOutcomeKind::StaleConflict,
    ];
    for kind in all {
        assert_eq!(QueryOutcomeKind::from_str_opt(kind.as_str()), Some(kind));
    }
    assert_eq!(QueryOutcomeKind::from_str_opt("unknown_outcome"), None);
}

#[test]
fn symbolic_write_contract_alignment() {
    let single_atom = make_test_atom(
        "atom_00000001",
        "space_a",
        "service_alpha",
        "owner",
        "team_core",
        Cardinality::Single,
        LifecycleState::Active,
    );
    let audit = audit_symbolic_write(&single_atom);
    assert_eq!(audit.partition, SymbolicPartition::FactSingle);
    assert_eq!(audit.recommended_cardinality, Cardinality::Single);
    assert!(audit.cardinality_aligned);

    let set_atom = make_test_atom(
        "atom_00000002",
        "space_a",
        "service_alpha",
        "incident_log",
        "latency spike observed",
        Cardinality::Set,
        LifecycleState::Active,
    );
    assert_eq!(
        classify_symbolic_partition(&set_atom),
        SymbolicPartition::EpisodeSet
    );
    assert_eq!(
        recommended_cardinality(SymbolicPartition::EpisodeSet),
        Cardinality::Set
    );
    assert!(audit_symbolic_write(&set_atom).cardinality_aligned);

    let pref_atom = make_test_atom(
        "atom_00000003",
        "space_a",
        "user:profile",
        "diet_preference",
        "vegetarian meals only",
        Cardinality::Single,
        LifecycleState::Active,
    );
    assert_eq!(
        classify_symbolic_partition(&pref_atom),
        SymbolicPartition::UserProfile
    );

    let rule_atom = make_test_atom(
        "atom_00000004",
        "space_a",
        "rule:output",
        "schema",
        "always respond in json schema",
        Cardinality::Single,
        LifecycleState::Active,
    );
    assert_eq!(
        classify_symbolic_partition(&rule_atom),
        SymbolicPartition::RuleSchema
    );
}

#[test]
fn shadow_bootstrap_is_space_isolated_and_active_only() {
    let atoms = vec![
        make_test_atom(
            "atom_a1",
            "space_alpha",
            "module_x",
            "note",
            "module_x formerly legacy_mod",
            Cardinality::Single,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_a2",
            "space_alpha",
            "module_x",
            "tag",
            "storage_engine",
            Cardinality::Set,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_a3",
            "space_alpha",
            "module_x",
            "tag",
            "storage_engine",
            Cardinality::Set,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_a4",
            "space_alpha",
            "other_sub",
            "tag",
            "unrelated_val",
            Cardinality::Single,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_a5",
            "space_alpha",
            "other_sub2",
            "tag",
            "unrelated_val2",
            Cardinality::Single,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_b1",
            "space_beta",
            "secret_sub",
            "note",
            "secret_sub aka hidden_alias",
            Cardinality::Single,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_stale",
            "space_alpha",
            "old_sub",
            "note",
            "old_sub aka superseded_alias",
            Cardinality::Single,
            LifecycleState::Superseded,
        ),
    ];

    let cfg = ShadowBootstrapConfig::default();
    let cands = discover_shadow_candidates("space_alpha", &atoms, &cfg, 42);
    assert!(!cands.is_empty());
    for cand in &cands {
        assert_eq!(cand.space_id, "space_alpha");
        assert_eq!(cand.status, ShadowStatus::Staged);
        assert_eq!(cand.created_seq, 42);
        assert_eq!(cand.promoted_seq, None);
        assert!(!cand.provenance_atom_ids.is_empty());
        assert_ne!(cand.trigger, "secret_sub");
        assert_ne!(cand.target, "hidden_alias");
        assert_ne!(cand.target, "superseded_alias");
    }
    assert!(cands.iter().any(|c| {
        c.evidence_kind == BootstrapEvidenceKind::ExplicitRename
            && c.trigger == "module x"
            && c.target == "legacy mod"
    }));
}

#[test]
fn verifier_rejects_superseded_and_arithmetic_mismatches() {
    let exposed = vec![
        make_test_atom(
            "atom_active_12345678",
            "space_a",
            "svc",
            "port",
            "8080",
            Cardinality::Single,
            LifecycleState::Active,
        ),
        make_test_atom(
            "atom_superseded_87654321",
            "space_a",
            "svc",
            "port",
            "7070",
            Cardinality::Single,
            LifecycleState::Superseded,
        ),
    ];
    let header = ArithmeticHeaderSnapshot {
        active_set_count: Some(3),
        timeline_event_count: Some(2),
        timeline_span_days: Some(14),
        timeline_dates_iso: vec!["2026-01-01".to_string(), "2026-01-15".to_string()],
    };
    let claims = vec![
        ClaimAssertion {
            claim_id: "c_ok".to_string(),
            cited_atom_ids: vec!["@atom:atom_active_12345678".to_string()],
            claimed_count: Some(3),
            claimed_date_iso: Some("2026-01-15".to_string()),
            claimed_span_days: Some(14),
        },
        ClaimAssertion {
            claim_id: "c_superseded".to_string(),
            cited_atom_ids: vec!["atom_superseded_87654321".to_string()],
            claimed_count: None,
            claimed_date_iso: None,
            claimed_span_days: None,
        },
        ClaimAssertion {
            claim_id: "c_arith_bad".to_string(),
            cited_atom_ids: vec!["atom_active_".to_string()],
            claimed_count: Some(99),
            claimed_date_iso: Some("2025-12-31".to_string()),
            claimed_span_days: Some(999),
        },
    ];
    let report = verify_claims_against_evidence(&claims, &exposed, Some(&header));
    assert!(!report.passed);
    assert!(!report.abstention_triggered);
    assert_eq!(report.verified_claims, 1);
    assert_eq!(report.rejected_claims, 2);
    assert!(
        report.issues.iter().any(
            |i| i.claim_id == "c_superseded" && i.kind == VerifierIssueKind::SupersededCitation
        )
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.claim_id == "c_arith_bad" && i.kind == VerifierIssueKind::CountMismatch)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.claim_id == "c_arith_bad" && i.kind == VerifierIssueKind::DateMismatch)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.claim_id == "c_arith_bad" && i.kind == VerifierIssueKind::SpanDaysMismatch)
    );
}

#[test]
fn verifier_triggers_abstention_on_empty_active_evidence() {
    let claim = ClaimAssertion {
        claim_id: "c_ungrounded".to_string(),
        cited_atom_ids: vec!["atom_missing".to_string()],
        claimed_count: None,
        claimed_date_iso: None,
        claimed_span_days: None,
    };
    let report_fail = verify_claims_against_evidence(&[claim], &[], None);
    assert!(!report_fail.passed);
    assert!(report_fail.abstention_triggered);
    assert!(
        report_fail
            .issues
            .iter()
            .any(|i| i.kind == VerifierIssueKind::AbstentionRequired)
    );

    let report_abstain = verify_claims_against_evidence(&[], &[], None);
    assert!(report_abstain.passed);
    assert!(report_abstain.abstention_triggered);
}

#[test]
fn evolution_ledger_isolation_and_supersede_replay() {
    assert!(is_isolated_evolution_space("_evolution:wave3"));
    assert!(!is_isolated_evolution_space("_evolution:"));
    assert!(!is_isolated_evolution_space("prod_space"));

    let bad_receipt = EvolutionReceipt {
        receipt_id: "r0".to_string(),
        evolution_space_id: "prod_space".to_string(),
        target_space_id: "prod_space".to_string(),
        failure_category: "miss".to_string(),
        root_cause: "alias gap".to_string(),
        lesson_rule: "stage alias".to_string(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::Miss,
        created_seq: 1,
        active: true,
    };
    assert!(serialize_evolution_ledger(&[bad_receipt]).is_err());

    let r1 = EvolutionReceipt {
        receipt_id: "r1".to_string(),
        evolution_space_id: "_evolution:dogfood".to_string(),
        target_space_id: "space_a".to_string(),
        failure_category: "miss".to_string(),
        root_cause: "initial".to_string(),
        lesson_rule: "rule_v1".to_string(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::Miss,
        created_seq: 10,
        active: true,
    };
    let r2 = EvolutionReceipt {
        receipt_id: "r2".to_string(),
        evolution_space_id: "_evolution:dogfood".to_string(),
        target_space_id: "space_a".to_string(),
        failure_category: "miss".to_string(),
        root_cause: "refined".to_string(),
        lesson_rule: "rule_v2".to_string(),
        supersedes_receipt_id: Some("r1".to_string()),
        outcome_kind: QueryOutcomeKind::LateDerefRescue,
        created_seq: 20,
        active: true,
    };
    let jsonl = match serialize_evolution_ledger(&[r2, r1]) {
        Ok(s) => s,
        Err(e) => panic!("expected valid ledger serialization: {e:?}"),
    };
    let replayed = match replay_evolution_ledger(&jsonl) {
        Ok(v) => v,
        Err(e) => panic!("expected valid ledger replay: {e:?}"),
    };
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed[0].receipt_id, "r1");
    assert!(!replayed[0].active);
    assert_eq!(replayed[1].receipt_id, "r2");
    assert!(replayed[1].active);
}

#[test]
fn static_sentinels_catch_neural_crates_and_markers() {
    let clean_manifest =
        "[dependencies]\nserde = \"1\"\nblake3 = \"1\"\nsorted = \"0.1\"\n# fastembed = \"4\"\n";
    assert!(audit_zero_embedding_manifest(clean_manifest).is_empty());

    let poisoned_manifest =
        "[dependencies]\nfastembed = \"4\"\ncandle-core = \"0.8\"\nort = \"2\"\n";
    let violations = audit_zero_embedding_manifest(poisoned_manifest);
    assert!(violations.contains(&"fastembed".to_string()));
    assert!(violations.contains(&"candle".to_string()));
    assert!(violations.contains(&"ort".to_string()));
    assert!(!FORBIDDEN_NEURAL_CRATES.is_empty());

    let source = "pub fn demo() { let _ = \"synthetic_marker_alpha\"; }";
    let leaked = audit_anti_cheat_source(source, &["synthetic_marker_alpha", "clean_term"]);
    assert_eq!(leaked, vec!["synthetic_marker_alpha".to_string()]);
}
