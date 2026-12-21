use crate::canonical::{
    canonicalize_json_payload_bytes, compute_event_hash_v2, compute_payload_digest_v2_bin,
    expand_query_with_concepts_with_pack,
};
use crate::causal_state::{
    CausalSlotLedger, DeclarativeTriple, RelationPolarity, Tier0DirectAnswer,
    extract_declarative_triples_with_pack, parse_compositional_query_with_pack,
    solve_causal_chain_query_with_pack,
};
use crate::compiler::{
    CompileInput, CompiledContext, expand_query_temporal_terms, parse_reference_date_iso,
    resolve_query_temporal_anchors, solve_temporal_tier0_answer,
};
use crate::distill_contract::{
    ArbitrationSource, DistillCandidateInput, DistillSignalKind, DistilledAtomDraft,
    NoiseGateDecision, SlotArbitrationOutcome,
};
use crate::epistemic::{
    ChannelRoutingWeights, EpistemicPosture, EpistemicProjectionSignal, QueryOutcomeKind,
    SlotCollisionResolution,
};
use crate::evolution::{
    ArithmeticHeaderSnapshot, BootstrapEvidenceKind, ClaimAssertion, EvolutionReceipt,
    ShadowAliasCandidate, ShadowStatus, VerificationReport, VerifierIssue, VerifierIssueKind,
};
use crate::exemplar_knn::{
    LabeledExemplar, MultiScaleSymbolicClassifier, SymbolicEnsembleDecision,
};
use crate::folding::{
    DocumentSynopsis, FoldSectionRange, StructuralFoldIndex, render_fold_map_summary,
    render_fold_skeleton_line,
};
use crate::g26_budget::{
    EqualBudgetConfig, EvidenceCandidate, G26QueryMode, pack_planned_evidence,
};
use crate::geo_hierarchy::{
    GeoHop, GeoResolveResult, HierarchyLevel, ascend_to_level_with_pack, static_parent_with_pack,
};
use crate::json::{FromJson, ToJson, from_json_str, parse_json, to_json_string, to_json_vec};
use crate::knowledge_pack::{DEFAULT_KNOWLEDGE_PACK, EMPTY_KNOWLEDGE_PACK};
use crate::tier0_solver::{
    DatedEvidence, SymbolicClassification, SymbolicEnsembleClassifier, SymbolicSample,
    Tier0Decision,
};
use crate::types::{
    Anchor, Atom, AtomKind, AtomValue, Blob, BlobKind, BlobMeta, Cardinality, CompactStep,
    CreditStats, EpistemicTier, EventRecord, EventType, Frame, GuardPolarity, LifecycleState,
    ScopeKey, WitnessKind,
};

fn assert_json_roundtrip<T>(val: &T)
where
    T: ToJson + FromJson + PartialEq + std::fmt::Debug,
{
    let bytes = to_json_vec(val);
    let text = String::from_utf8(bytes).expect("utf8 json");
    let decoded: T = from_json_str(&text).expect("FromJson decode");
    assert_eq!(&decoded, val);

    let canonical = to_json_string(&val.to_json());
    let parsed = parse_json(&canonical).expect("parse canonical");
    let roundtrip = T::from_json(&parsed).expect("FromJson from parsed value");
    assert_eq!(&roundtrip, val);
}

#[test]
fn all_core_dtos_roundtrip_compatibly_with_native_json() {
    let scope = ScopeKey {
        workspace: Some("ws".into()),
        repo: Some("norma".into()),
        task: None,
        session: Some("s1".into()),
    };
    let atom = Atom {
        atom_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        space_id: "default".into(),
        revision: 2,
        scope: scope.clone(),
        kind: AtomKind::Guard {
            target: "ops:deploy".into(),
            polarity: GuardPolarity::Forbid,
            rule: "no force push".into(),
            redirect: Some("use pr".into()),
            hard_pin: true,
        },
        slot_key: Some("slot_1".into()),
        subjects: vec!["ops:deploy".into()],
        body_hash: "b3:deadbeef".into(),
        tier: EpistemicTier::E2Verified,
        status: LifecycleState::Active,
        origin_seq: 7,
        verified_seq: Some(8),
        superseded_by: None,
        conflict_group: None,
        anchors: vec![Anchor::SchemaRev {
            target: "v2".into(),
            rev: 2,
        }],
        credit: CreditStats::default(),
        token_len: 16,
        deref_blobs: vec!["blob_1".into()],
        created_at_ms: 1000,
        updated_at_ms: 2000,
    };
    assert_json_roundtrip(&atom);

    let state_atom_kind = AtomKind::State {
        subject: "app".into(),
        slot: "mode".into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Tuple(vec![
            AtomValue::Int(-5),
            AtomValue::Bool(true),
            AtomValue::Sym("fast".into()),
        ]),
    };
    assert_json_roundtrip(&state_atom_kind);
    assert_json_roundtrip(&AtomKind::Operator {
        domain: "git".into(),
        match_terms: vec!["status".into()],
        steps: vec![CompactStep {
            cmd: "git status".into(),
            expect: Some("clean".into()),
        }],
        postcondition: "ok".into(),
    });

    let blob = Blob {
        meta: BlobMeta {
            blob_id: "b1".into(),
            kind: BlobKind::TextUtf8,
            byte_len: 3,
            est_tokens: 3,
            ref_count: 1,
            created_seq: 1,
            hint: "note".into(),
            created_at_ms: 1234,
        },
        data: vec![1, 2, 3],
    };
    assert_json_roundtrip(&blob);

    let frame = Frame {
        frame_id: "f1".into(),
        space_id: "default".into(),
        session_id: "s1".into(),
        target_scope: scope.clone(),
        epoch_num: 1,
        epoch_base_seq: 0,
        read_seq: 10,
        prefix_hash: "abc".into(),
        pinned_prefix: vec![("a1".into(), 1)],
        delta_exposed: vec![("a2".into(), 2)],
        budget_tokens: 1024,
        used_tokens: 128,
        created_at_ms: 100,
        expires_at_ms: 200,
    };
    assert_json_roundtrip(&frame);

    let ev = EventRecord {
        seq: 1,
        event_id: "e1".into(),
        space_id: "default".into(),
        atom_id: "a1".into(),
        event_type: EventType::Assert,
        actor_harness: "norma".into(),
        actor_session: "s1".into(),
        read_cut_seq: 0,
        causal_parents: vec![],
        witness_kind: WitnessKind::TestPass,
        witness_ref: "ok".into(),
        expected_rev: None,
        resulting_rev: 1,
        payload_json: "{}".into(),
        prev_hash: [0u8; 32],
        event_hash: [7u8; 32],
        hash_version: 2,
        payload_digest: [9u8; 32],
        created_at_ms: 500,
    };
    assert_json_roundtrip(&ev);

    let legacy_json = r#"{"seq":1,"event_id":"e1","space_id":"default","atom_id":"a1","event_type":"assert","actor_harness":"norma","actor_session":"s1","read_cut_seq":0,"causal_parents":[],"witness_kind":"test_pass","witness_ref":"ok","expected_rev":null,"resulting_rev":1,"payload_json":"{}","prev_hash":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"event_hash":[7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7],"created_at_ms":500}"#;
    let legacy_ev: EventRecord = from_json_str(legacy_json).expect("legacy EventRecord decode");
    assert_eq!(legacy_ev.hash_version, 1);
    assert_eq!(legacy_ev.payload_digest, [0u8; 32]);

    let compiled = CompiledContext {
        space_id: "default".into(),
        epoch_num: 1,
        epoch_base_seq: 0,
        prefix_hash: "h".into(),
        tokens_budget: 512,
        pinned_prefix: vec![],
        prefix_block: String::new(),
        prefix_unchanged: false,
        snapshot_seq: 1,
        tokens_used: 10,
        handles_block: String::new(),
        delta_block: "delta".into(),
        delta_exposed: vec![],
        emitted_blobs: vec![],
        overflow_handles: vec![],
        full_text: "delta".into(),
        tier0_direct_answer: Some("42".into()),
    };
    assert_json_roundtrip(&compiled);

    let compile_in = CompileInput {
        space_id: "default".into(),
        session_id: "s1".into(),
        target_scope: scope,
        head_seq: 1,
        budget_tokens: 512,
        prefix_ratio_milli: 450,
        prev_frame: Some(frame),
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: vec![atom],
        candidates: vec![],
        referenced_blobs: vec![],
    };
    assert_json_roundtrip(&compile_in);

    assert_json_roundtrip(&VerificationReport {
        passed: false,
        abstention_triggered: false,
        verified_claims: 1,
        rejected_claims: 1,
        active_evidence_count: 2,
        issues: vec![VerifierIssue {
            claim_id: "c1".into(),
            kind: VerifierIssueKind::DateMismatch,
            detail: "bad".into(),
        }],
    });
    assert_json_roundtrip(&ArithmeticHeaderSnapshot {
        active_set_count: Some(3),
        timeline_event_count: Some(2),
        timeline_span_days: Some(10),
        timeline_dates_iso: vec!["2026-01-01".into()],
    });
    assert_json_roundtrip(&ClaimAssertion {
        claim_id: "c1".into(),
        cited_atom_ids: vec!["a1".into()],
        claimed_count: Some(3),
        claimed_date_iso: None,
        claimed_span_days: None,
    });
    assert_json_roundtrip(&GeoResolveResult {
        answer: "USA".into(),
        hops: vec![GeoHop {
            from: "austin".into(),
            relation: "in_region".into(),
            to: "texas".into(),
        }],
    });
    assert_json_roundtrip(&SymbolicSample {
        id: "s1".into(),
        text: "hello".into(),
        label: "ok".into(),
    });
    assert_json_roundtrip(&SymbolicClassification {
        predicted_label: "ok".into(),
        decision: Tier0Decision::DirectAnswer,
        confidence_milli: 900,
        margin_milli: 400,
        top_candidates: vec![("ok".into(), 900_000)],
    });
    assert_json_roundtrip(&EvolutionReceipt {
        receipt_id: "r1".into(),
        evolution_space_id: "_evolution:main".into(),
        target_space_id: "default".into(),
        failure_category: "cat".into(),
        root_cause: "rc".into(),
        lesson_rule: "rule".into(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::LateDerefRescue,
        created_seq: 5,
        active: true,
    });
    assert_json_roundtrip(&ShadowAliasCandidate {
        candidate_id: "c1".into(),
        space_id: "default".into(),
        trigger: "db".into(),
        target: "database".into(),
        evidence_kind: BootstrapEvidenceKind::ExplicitRename,
        support_count: 3,
        pmi_milli: 400,
        weight_milli: 800,
        provenance_atom_ids: vec!["a1".into()],
        status: ShadowStatus::Promoted,
        created_seq: 1,
        promoted_seq: Some(2),
    });
    assert_json_roundtrip(&EpistemicProjectionSignal {
        posture: EpistemicPosture::RuleGrounded,
        active_evidence_count: 2,
        profile_partition_count: 1,
        rule_partition_count: 1,
        contested_count: 0,
        abstention_recommended: false,
    });
    assert_json_roundtrip(&SlotCollisionResolution::ContestedFork {
        conflict_group: "cg1".into(),
    });
    assert_json_roundtrip(&ChannelRoutingWeights::default());
    assert_json_roundtrip(&DistillCandidateInput {
        event_seq: 1,
        space_id: "default".into(),
        scope: ScopeKey::global(),
        blob_id: None,
        blob_kind: Some(BlobKind::TextUtf8),
        source_atom_id: None,
        actor_harness: "cli".into(),
        session_id: "s1".into(),
        anchor_iso_date: "2026-01-01".into(),
        text: "prefer rust".into(),
    });
    assert_json_roundtrip(&DistilledAtomDraft {
        subject: "user".into(),
        slot: "lang".into(),
        cardinality: Cardinality::Single,
        value: "rust".into(),
        confidence_milli: 900,
        source_event_seq: Some(1),
        source_blob_id: None,
    });
    assert_json_roundtrip(&SlotArbitrationOutcome {
        resolved_cardinality: Cardinality::Single,
        supersede_existing: true,
        score_milli: Some(800),
        source: ArbitrationSource::DeterministicFallback {
            reason: "ok".into(),
        },
    });
    for ng in [
        NoiseGateDecision::Compile {
            priority: 40,
            signals: vec![DistillSignalKind::UserCorrection],
        },
        NoiseGateDecision::Skip {
            reason: "empty_text",
        },
    ] {
        let native_s = to_json_string(&ng.to_json());
        let back2: NoiseGateDecision = from_json_str(&native_s).expect("FromJson native");
        assert_eq!(back2, ng);
    }
    assert_json_roundtrip(&DeclarativeTriple {
        subject: "Alice".into(),
        relation: "location".into(),
        object: "Austin".into(),
        polarity: RelationPolarity::Replace {
            old_value: "Boston".into(),
        },
        temporal_marker: Some("2026-01-01".into()),
        source_id: "a1".into(),
        tx_seq: 1,
    });
    assert_json_roundtrip(&DocumentSynopsis {
        doc_id: "d1".into(),
        total_bytes: 100,
        token_count: 25,
        chapters: vec![],
        salient_entities: vec![],
        rendered: "syn".into(),
    });
}

#[test]
fn knowledge_pack_separates_default_and_empty_behavior() {
    assert!(static_parent_with_pack("austin", &DEFAULT_KNOWLEDGE_PACK).is_some());
    assert!(static_parent_with_pack("austin", &EMPTY_KNOWLEDGE_PACK).is_none());
    assert!(
        ascend_to_level_with_pack("austin", HierarchyLevel::Country, 4, &EMPTY_KNOWLEDGE_PACK)
            .is_none()
    );
    assert!(
        expand_query_with_concepts_with_pack("my favorite food", 8, &DEFAULT_KNOWLEDGE_PACK).len()
            >= 2
    );
    assert!(
        expand_query_with_concepts_with_pack("my favorite food", 8, &EMPTY_KNOWLEDGE_PACK)
            .is_empty()
    );

    let verb_triples_default = extract_declarative_triples_with_pack(
        "Alice lives in Austin.",
        "a1",
        1,
        None,
        &DEFAULT_KNOWLEDGE_PACK,
    );
    assert_eq!(verb_triples_default.len(), 1);
    let verb_triples_empty = extract_declarative_triples_with_pack(
        "Alice lives in Austin.",
        "a1",
        1,
        None,
        &EMPTY_KNOWLEDGE_PACK,
    );
    assert!(verb_triples_empty.is_empty());

    let structural_empty = extract_declarative_triples_with_pack(
        "Alice's hometown is Austin.",
        "a2",
        2,
        None,
        &EMPTY_KNOWLEDGE_PACK,
    );
    assert_eq!(structural_empty.len(), 1);
    assert_eq!(structural_empty[0].object, "Austin");

    assert!(
        parse_compositional_query_with_pack("What is Alice's hometown?", &EMPTY_KNOWLEDGE_PACK)
            .is_some()
    );
    let chain = solve_causal_chain_query_with_pack(
        &structural_empty,
        "What is Alice's hometown?",
        &EMPTY_KNOWLEDGE_PACK,
    );
    assert_eq!(
        chain,
        Some(Tier0DirectAnswer {
            answer: "Austin".into(),
            confidence_milli: 960,
            supporting_atom_ids: vec!["a2".into()],
            audit_trail: vec!["hop(Alice:location -> Austin, atom=a2, tx_seq=2)".into()],
        })
    );
    let _ledger = CausalSlotLedger::default();
}

#[test]
fn ncd_fusion_and_classification_task_blocks_work_deterministically() {
    let exemplars = vec![
        LabeledExemplar {
            id: "ex1".into(),
            text: "postgres database connection pool timeout primary replica failover".into(),
            label: "db".into(),
        },
        LabeledExemplar {
            id: "ex2".into(),
            text: "sqlite wal checkpoint mutex contention database recovery".into(),
            label: "db".into(),
        },
        LabeledExemplar {
            id: "ex3".into(),
            text: "oauth jwt access token signature verification expired login".into(),
            label: "auth".into(),
        },
        LabeledExemplar {
            id: "ex4".into(),
            text: "saml oidc bearer token revocation authentication error".into(),
            label: "auth".into(),
        },
    ];
    let clf = MultiScaleSymbolicClassifier::build(&exemplars);
    let direct = clf
        .classify("postgres primary replica connection pool timeout", 4, 50)
        .expect("direct classification");
    assert_eq!(direct.predicted_label, "db");
    if let SymbolicEnsembleDecision::DirectAnswer(ans) = direct.decision {
        assert!(ans.audit_trail.iter().any(|l| l.contains("ncd=")));
    }

    let tie = clf
        .classify("postgres oauth token timeout", 4, 950)
        .expect("tiebreak classification");
    if let SymbolicEnsembleDecision::TieBreak { formatted_hint, .. } = tie.decision {
        assert!(formatted_hint.starts_with("[CLASSIFICATION_TASK]\n"));
        assert!(formatted_hint.ends_with("\n[/CLASSIFICATION_TASK]"));
    } else {
        panic!("expected TieBreak");
    }

    let t0_clf = SymbolicEnsembleClassifier::train(&[
        SymbolicSample {
            id: "1".into(),
            text: "postgres wal".into(),
            label: "db".into(),
        },
        SymbolicSample {
            id: "2".into(),
            text: "oauth jwt".into(),
            label: "auth".into(),
        },
    ]);
    let block = t0_clf
        .classify("postgres", 500)
        .format_classification_task_block();
    assert!(block.starts_with("[CLASSIFICATION_TASK]\n"));
    assert!(block.ends_with("\n[/CLASSIFICATION_TASK]"));
}

#[test]
fn zero_ellipsis_truncation_and_hardened_temporal_and_v2_event_hash() {
    let section = FoldSectionRange {
        section_index: 0,
        title: "Long Title For Budget Test".into(),
        byte_start: 0,
        byte_end: 4096,
        entities: (0..25).map(|i| format!("EntityNameNumber{i:02}")).collect(),
        transitions: vec!["moved from Austin to Seattle".into()],
        sequence_markers: vec!["2026-01-01".into()],
    };
    let skel = render_fold_skeleton_line(&section, "blob_001");
    assert!(!skel.contains("..."), "got ellipsis in: {skel}");

    let idx = StructuralFoldIndex {
        doc_id: "doc_001".into(),
        total_bytes: 10_000,
        section_count: 1,
        sections: vec![section],
        global_entities: (0..24)
            .map(|i| format!("GlobalEntityIdentifier{i:02}"))
            .collect(),
    };
    let map_line = render_fold_map_summary(&idx, "blob_001");
    assert!(!map_line.contains("..."), "got ellipsis in: {map_line}");

    let cands = vec![EvidenceCandidate {
        id: "e1".into(),
        session_id: "s1".into(),
        timestamp_iso: Some("2026-01-01".into()),
        text: "Alpha telemetry calibration latency snapshot. ".repeat(80),
        relevance_milli: 1_200,
        pinned: false,
    }];
    let pack = pack_planned_evidence("telemetry latency", &cands, &[], 180, "grp1", None);
    assert!(
        !pack.full_prompt.contains("..."),
        "got ellipsis in: {}",
        pack.full_prompt
    );
    assert_eq!(
        EqualBudgetConfig::default_for("g", G26QueryMode::SingleFact).max_per_session,
        2
    );

    assert_eq!(
        parse_reference_date_iso(Some("2026-04-12T18:30:00Z"), None).as_deref(),
        Some("2026-04-12")
    );
    let anchors = resolve_query_temporal_anchors("What happened on 2026-04-12?", None, None);
    assert_eq!(anchors, vec!["2026-04-12".to_string()]);
    let expanded = expand_query_temporal_terms("What happened on 2026-04-12?", None, None);
    assert_eq!(
        expanded,
        vec![
            "2026-04-12".to_string(),
            "2026-04".to_string(),
            "April 2026".to_string()
        ]
    );
    let fuzzy_q = solve_temporal_tier0_answer(
        "Approximately when did the concert happen?",
        &[DatedEvidence {
            id: "d1".into(),
            text: "Concert happened on 2026-04-12.".into(),
            anchor_iso: Some("2026-04-12".into()),
        }],
    );
    assert!(fuzzy_q.is_none());

    let prev = [1u8; 32];
    let raw_digest = compute_payload_digest_v2_bin(b"binary-payload");
    let h_raw = compute_event_hash_v2(
        &prev,
        42,
        "default",
        "a1",
        EventType::Supersede.as_u8(),
        &raw_digest,
    );
    let ev_raw = EventRecord {
        seq: 42,
        event_id: "e42".into(),
        space_id: "default".into(),
        atom_id: "a1".into(),
        event_type: EventType::Supersede,
        actor_harness: "norma".into(),
        actor_session: "s1".into(),
        read_cut_seq: 41,
        causal_parents: vec![41],
        witness_kind: WitnessKind::TestPass,
        witness_ref: "ok".into(),
        expected_rev: Some(1),
        resulting_rev: 2,
        payload_json: String::new(),
        prev_hash: prev,
        event_hash: h_raw,
        hash_version: 2,
        payload_digest: raw_digest,
        created_at_ms: 999,
    };
    assert!(!ev_raw.verify_hash());
    assert!(ev_raw.verify_hash_v2(&raw_digest));
    assert!(ev_raw.verify_hash_v2_with_payload(b"binary-payload"));
    assert!(!ev_raw.verify_hash_v2_with_payload(b"tampered-payload"));
    assert!(!ev_raw.verify_hash_v2(&[0u8; 32]));

    let payload_json = r#"{"ops":[],"note":"binary-payload"}"#.to_owned();
    let canonical = canonicalize_json_payload_bytes(&payload_json).expect("canonical json");
    let digest = compute_payload_digest_v2_bin(&canonical);
    let h_v2 = compute_event_hash_v2(
        &prev,
        43,
        "default",
        "a1",
        EventType::Supersede.as_u8(),
        &digest,
    );
    let mut ev_json = EventRecord {
        seq: 43,
        event_id: "e43".into(),
        space_id: "default".into(),
        atom_id: "a1".into(),
        event_type: EventType::Supersede,
        actor_harness: "norma".into(),
        actor_session: "s1".into(),
        read_cut_seq: 42,
        causal_parents: vec![42],
        witness_kind: WitnessKind::TestPass,
        witness_ref: "ok".into(),
        expected_rev: Some(1),
        resulting_rev: 2,
        payload_json,
        prev_hash: prev,
        event_hash: h_v2,
        hash_version: 2,
        payload_digest: digest,
        created_at_ms: 1_000,
    };
    assert!(ev_json.verify_hash());
    assert!(ev_json.verify_hash_v2_with_payload(&canonical));
    ev_json.payload_json = r#"{"ops":[],"note":"tampered"}"#.into();
    assert!(!ev_json.verify_hash());
}
