use super::*;
use crate::types::{BlobKind, CreditStats, EpistemicTier, GuardPolarity, LifecycleState};

fn make_atom(id: &str, tier: EpistemicTier, seq: u64, kind: AtomKind) -> Atom {
    let body_hash = compute_body_hash(&kind);
    let scope = ScopeKey::global();
    let slot_key = compute_slot_key("norma", &scope, &kind);
    Atom {
        atom_id: id.to_string(),
        space_id: "norma".to_string(),
        revision: 1,
        scope,
        subjects: Atom::extract_subjects(&kind),
        kind,
        slot_key,
        body_hash,
        tier,
        status: LifecycleState::Active,
        origin_seq: seq,
        verified_seq: Some(seq),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::default(),
        token_len: 20,
        deref_blobs: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn slot_key_body_hash_and_conflict_group_determinism() {
    let scope = ScopeKey::global();
    let single_a = AtomKind::State {
        subject: "svc:norma".to_string(),
        slot: "port".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Int(3000),
    };
    let single_b = AtomKind::State {
        subject: "svc:norma".to_string(),
        slot: "port".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Int(4000),
    };
    let set_state = AtomKind::State {
        subject: "svc:norma".to_string(),
        slot: "tag".to_string(),
        cardinality: Cardinality::Set,
        value: AtomValue::Sym("loopback".to_string()),
    };

    assert_eq!(
        compute_slot_key("norma", &scope, &single_a),
        compute_slot_key("norma", &scope, &single_b)
    );
    assert_ne!(compute_body_hash(&single_a), compute_body_hash(&single_b));
    assert_eq!(compute_slot_key("norma", &scope, &set_state), None);

    let cg1 = compute_conflict_group("slot_1", "atom_alpha", "atom_beta");
    let cg2 = compute_conflict_group("slot_1", "atom_beta", "atom_alpha");
    assert_eq!(cg1, cg2);
    assert_eq!(cg1.len(), 16);

    let h1 = compute_event_hash(&[0u8; 32], 1, "norma", "a1", "assert", "{\"x\":1}");
    let h2 = compute_event_hash(&[0u8; 32], 1, "norma", "a1", "assert", "{\"x\":1}");
    let h3 = compute_event_hash(&[0u8; 32], 2, "norma", "a1", "assert", "{\"x\":1}");
    assert_eq!(h1, h2);
    assert_ne!(h1, h3);
}

#[test]
fn norm1_wire_clauses_match_architecture_spec() {
    let state_atom = make_atom(
        "a31b77e09999",
        EpistemicTier::E2Verified,
        10,
        AtomKind::State {
            subject: "svc:norma".to_string(),
            slot: "bind_addr".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("127.0.0.1:19420".to_string()),
        },
    );
    assert_eq!(
        format_atom_clause(&state_atom),
        "[a31b77e0 E2] svc:norma.bind_addr = \"127.0.0.1:19420\""
    );

    let guard_atom = make_atom(
        "g01a8c3f1111",
        EpistemicTier::E3Axiom,
        11,
        AtomKind::Guard {
            target: "plugin:demo-addon-*".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "mutate|reinstall".to_string(),
            redirect: Some("read_only_inspect".to_string()),
            hard_pin: true,
        },
    );
    assert_eq!(
        format_atom_clause(&guard_atom),
        "[g01a8c3f E3 !FORBID] plugin:demo-addon-* :: mutate|reinstall => USE \"read_only_inspect\""
    );

    let op_atom = make_atom(
        "p92f61b02222",
        EpistemicTier::E2Verified,
        12,
        AtomKind::Operator {
            domain: "db:sqlite".to_string(),
            match_terms: vec!["SQLITE_BUSY".to_string()],
            steps: vec![
                CompactStep {
                    cmd: "PRAGMA journal_mode=WAL".to_string(),
                    expect: None,
                },
                CompactStep {
                    cmd: "BEGIN IMMEDIATE".to_string(),
                    expect: None,
                },
            ],
            postcondition: "ok".to_string(),
        },
    );
    assert_eq!(
        format_atom_clause(&op_atom),
        "[p92f61b0 E2] WHEN db:sqlite(\"SQLITE_BUSY\") -> DO [\"PRAGMA journal_mode=WAL\", \"BEGIN IMMEDIATE\"] => EXPECT \"ok\""
    );

    let c1 = make_atom(
        "a81c0012",
        EpistemicTier::E2Verified,
        1041,
        AtomKind::State {
            subject: "svc:worker".to_string(),
            slot: "concurrency".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(4),
        },
    );
    let c2 = make_atom(
        "a99d4410",
        EpistemicTier::E2Verified,
        1044,
        AtomKind::State {
            subject: "svc:worker".to_string(),
            slot: "concurrency".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(8),
        },
    );
    assert_eq!(
        format_conflict_clause("svc:worker.concurrency", &[&c2, &c1]),
        "[!CONFLICT slot=svc:worker.concurrency] a81c0012=4@seq1041 | a99d4410=8@seq1044 => PROBE_REQUIRED"
    );

    let blob = BlobMeta {
        blob_id: "b3:9e1c4a08ff12deadbeef00112233".to_string(),
        kind: BlobKind::UnifiedDiff,
        byte_len: 14_200,
        est_tokens: 3_610,
        ref_count: 1,
        created_seq: 9,
        hint: "sqlite_wal_schema".to_string(),
        created_at_ms: 1_000,
    };
    assert_eq!(
        format_blob_handle(&blob),
        "@blob:b3:9e1c4a08ff12 kind=diff bytes=14200 tok=3610 hint=\"sqlite_wal_schema\""
    );
    assert_eq!(
        format_atom_handle(&state_atom),
        "@atom:a31b77e0 kind=state slot=svc:norma.bind_addr tok=20"
    );

    let pre = format_pre_redacted_atom(&state_atom, Redactor::global());
    assert_eq!(pre.clause, format_atom_clause(&state_atom));
    assert_eq!(pre.handle, format_atom_handle(&state_atom));
    assert_eq!(pre.clause_counter.tokens(), estimate_tokens(&pre.clause));
    assert_eq!(u32::from(pre.clause_tokens), estimate_tokens(&pre.clause));

    let bare_forbid = make_atom(
        "g9999999",
        EpistemicTier::E3Axiom,
        13,
        AtomKind::Guard {
            target: "svc:prod".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "drop_table".to_string(),
            redirect: None,
            hard_pin: true,
        },
    );
    assert!(format_atom_clause(&bare_forbid).contains("=> USE "));
}

#[test]
fn redact_atom_kind_sanitizes_and_strict_rejects_secrets() {
    let fake_aws = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    let kind = AtomKind::State {
        subject: "svc:aws".to_string(),
        slot: "cred".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(format!("token={fake_aws}")),
    };

    let redactor = Redactor::global();
    let strict = redact_atom_kind(&kind, redactor, RedactMode::StrictReject);
    assert!(strict.is_err());

    let (cleaned, hits) =
        redact_atom_kind(&kind, redactor, RedactMode::Redact).expect("redact mode succeeds");
    assert!(!hits.is_empty());
    if let AtomKind::State {
        value: AtomValue::Literal(s),
        ..
    } = cleaned
    {
        assert!(!s.contains(&fake_aws));
        assert!(s.contains("[REDACTED:"));
    } else {
        panic!("expected State Literal");
    }
}
