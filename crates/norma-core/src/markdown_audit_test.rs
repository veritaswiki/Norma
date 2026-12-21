use super::*;
use crate::types::{AtomKind, AtomValue, Cardinality, CreditStats, ScopeKey};

#[allow(clippy::too_many_arguments)]
fn make_test_atom(
    atom_id: &str,
    origin_seq: u64,
    revision: u64,
    status: LifecycleState,
    tier: EpistemicTier,
    superseded_by: Option<&str>,
    deref_blobs: Vec<&str>,
    value_text: &str,
) -> Atom {
    Atom {
        atom_id: atom_id.to_string(),
        space_id: "space:audit".to_string(),
        revision,
        scope: ScopeKey::global(),
        kind: AtomKind::State {
            subject: "svc:norma".to_string(),
            slot: "state".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value_text.to_string()),
        },
        slot_key: Some("svc:norma::state".to_string()),
        subjects: vec!["svc:norma".to_string()],
        body_hash: "0000000000000000".to_string(),
        tier,
        status,
        origin_seq,
        verified_seq: None,
        superseded_by: superseded_by.map(str::to_string),
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::default(),
        token_len: 16,
        deref_blobs: deref_blobs.into_iter().map(str::to_string).collect(),
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    }
}

fn assert_invalid(markdown: &str, expected_substr: &str) {
    let err = parse_markdown_audit_view(markdown).expect_err("expected InvalidInput");
    match err {
        CoreError::InvalidInput(msg) => assert!(
            msg.contains(expected_substr),
            "expected error containing '{expected_substr}', got: '{msg}'"
        ),
        other => panic!("expected InvalidInput, got: {other:?}"),
    }
}

#[test]
fn render_and_parse_round_trip_preserves_order_and_all_fields() {
    let atoms = vec![
        make_test_atom(
            "atom_c",
            30,
            2,
            LifecycleState::Contested,
            EpistemicTier::E2Verified,
            None,
            vec!["blob_z", "blob_a", "blob_a"],
            "conflicting claim | with pipe",
        ),
        make_test_atom(
            "atom_b",
            10,
            1,
            LifecycleState::Superseded,
            EpistemicTier::E2Verified,
            Some("atom_d"),
            vec![],
            "old value",
        ),
        make_test_atom(
            "atom_a",
            10,
            3,
            LifecycleState::Active,
            EpistemicTier::E2Verified,
            None,
            vec!["blob_evidence_1"],
            "current value",
        ),
    ];

    let rendered = render_markdown_audit_view("space:audit", 42, &atoms);
    let parsed = parse_markdown_audit_view(&rendered).expect("round-trip parse");

    assert_eq!(parsed.space_id, "space:audit");
    assert_eq!(parsed.head_seq, 42);
    assert_eq!(parsed.entries.len(), 3);

    assert_eq!(parsed.entries[0].atom_id, "atom_a");
    assert_eq!(parsed.entries[0].status, LifecycleState::Active);
    assert_eq!(parsed.entries[0].origin_seq, 10);
    assert_eq!(parsed.entries[0].revision, 3);
    assert_eq!(parsed.entries[0].superseded_by, None);
    assert_eq!(
        parsed.entries[0].evidence_blobs,
        vec!["blob_evidence_1".to_string()]
    );

    assert_eq!(parsed.entries[1].atom_id, "atom_b");
    assert_eq!(parsed.entries[1].status, LifecycleState::Superseded);
    assert_eq!(parsed.entries[1].superseded_by, Some("atom_d".to_string()));
    assert!(parsed.entries[1].evidence_blobs.is_empty());

    assert_eq!(parsed.entries[2].atom_id, "atom_c");
    assert_eq!(parsed.entries[2].status, LifecycleState::Contested);
    assert_eq!(
        parsed.entries[2].evidence_blobs,
        vec!["blob_a".to_string(), "blob_z".to_string()]
    );
    assert!(
        parsed.entries[2]
            .clause
            .contains("conflicting claim | with pipe")
    );
}

#[test]
fn parse_rejects_malformed_markdown() {
    assert!(parse_markdown_audit_view("").is_err());
    assert!(parse_markdown_audit_view("# Wrong Header").is_err());
    assert!(
        parse_markdown_audit_view("# Norma Audit View | space=s | head_seq=1 | count=1\n- bad")
            .is_err()
    );
}

#[test]
fn render_and_parse_empty_atoms_and_multiline_clause() {
    let empty = render_markdown_audit_view("sp:empty", 0, &[]);
    assert_eq!(
        empty,
        "# Norma Audit View | space=sp:empty | head_seq=0 | count=0"
    );
    let parsed_empty = parse_markdown_audit_view(&empty).expect("empty view parses");
    assert_eq!(parsed_empty.space_id, "sp:empty");
    assert_eq!(parsed_empty.head_seq, 0);
    assert!(parsed_empty.entries.is_empty());

    let multiline = vec![make_test_atom(
        "atom_ml",
        5,
        1,
        LifecycleState::Active,
        EpistemicTier::E2Verified,
        None,
        vec![],
        "line1\r\nline2\nline3",
    )];
    let rendered = render_markdown_audit_view("sp:ml", 5, &multiline);
    assert_eq!(rendered.lines().count(), 2);
    let parsed = parse_markdown_audit_view(&rendered).expect("multiline escaped parses");
    assert!(!parsed.entries[0].clause.contains('\n'));
    assert!(!parsed.entries[0].clause.contains('\r'));
}

#[test]
fn parse_handles_crlf_and_blank_lines() {
    let tier = EpistemicTier::E2Verified.as_str();
    let md = format!(
        "\r\n  \r\n# Norma Audit View | space=s1 | head_seq=9 | count=1\r\n\r\n- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=2 scope=global superseded_by=none blobs=none | a | b\r\n\r\n"
    );
    let parsed = parse_markdown_audit_view(&md).expect("crlf parses");
    assert_eq!(parsed.space_id, "s1");
    assert_eq!(parsed.head_seq, 9);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].clause, "a | b");
}

#[test]
fn parse_rejects_huge_count_without_oom_and_mismatches() {
    assert_invalid(
        "# Norma Audit View | space=dos | head_seq=1 | count=18446744073709551615",
        "count mismatch",
    );
    assert_invalid(
        "# Norma Audit View | space=dos | head_seq=1 | count=999999999999999999",
        "count mismatch",
    );
    let tier = EpistemicTier::E2Verified.as_str();
    let extra_entry = format!(
        "# Norma Audit View | space=s | head_seq=1 | count=0\n- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs=none | x"
    );
    assert_invalid(&extra_entry, "count mismatch");
}

#[test]
fn parse_rejects_duplicate_and_missing_header_fields() {
    assert_invalid(
        "# Norma Audit View | space=a | space=b | head_seq=1 | count=0",
        "duplicate audit header field: space",
    );
    assert_invalid(
        "# Norma Audit View | space=a | head_seq=1 | head_seq=2 | count=0",
        "duplicate audit header field: head_seq",
    );
    assert_invalid(
        "# Norma Audit View | space=a | head_seq=1 | count=0 | count=0",
        "duplicate audit header field: count",
    );
    assert_invalid(
        "# Norma Audit View | space= | head_seq=1 | count=0",
        "space cannot be empty",
    );
    assert_invalid(
        "# Norma Audit View | head_seq=1 | count=0",
        "missing audit header field: space",
    );
    assert_invalid(
        "# Norma Audit View | space=a | count=0",
        "missing audit header field: head_seq",
    );
    assert_invalid(
        "# Norma Audit View | space=a | head_seq=1",
        "missing audit header field: count",
    );
    assert_invalid(
        "# Norma Audit View | space=a | head_seq=1 | count=0 | extra=1",
        "unknown audit header field: extra",
    );
}

#[test]
fn parse_rejects_duplicate_empty_and_invalid_entry_fields() {
    let tier = EpistemicTier::E2Verified.as_str();
    let hdr = "# Norma Audit View | space=s | head_seq=1 | count=1";
    let bad_lines = [
        (
            format!("- [atom:] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs=none | x"),
            "empty atom id",
        ),
        (
            format!("- [atom:a1] status=ACTIVE status=CONTESTED tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs=none | x"),
            "duplicate audit metadata key 'status'",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope= superseded_by=none blobs=none | x"),
            "empty scope",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by= blobs=none | x"),
            "empty superseded_by",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs= | x"),
            "empty blobs",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs=b1,,b2 | x"),
            "empty blob ref",
        ),
        (
            format!("- [atom:a1] status=BOGUS tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs=none | x"),
            "invalid lifecycle status",
        ),
        (
            "- [atom:a1] status=ACTIVE tier=BOGUS rev=1 seq=1 scope=global superseded_by=none blobs=none | x".to_string(),
            "invalid epistemic tier",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=abc seq=1 scope=global superseded_by=none blobs=none | x"),
            "invalid revision",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=abc scope=global superseded_by=none blobs=none | x"),
            "invalid origin_seq",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by=none blobs=none foo=bar | x"),
            "unknown audit metadata key 'foo'",
        ),
        (
            format!("- [atom:a1] status=ACTIVE tier={tier} rev=1 seq=1 scope=global superseded_by=none | x"),
            "missing blobs",
        ),
    ];

    for (line, expected) in bad_lines {
        assert_invalid(&format!("{hdr}\n{line}"), expected);
    }
}
