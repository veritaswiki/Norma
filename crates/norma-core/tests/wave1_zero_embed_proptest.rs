#![forbid(unsafe_code)]

use norma_core::canonical::{
    ConceptFacet, concept_facet_mask, detect_concept_facets, facet_expansion_terms,
    normalize_entity_alias,
};
use norma_core::compiler::{
    PinnedPartition, atom_signal_boost_with_rule_milli, civil_from_days, classify_pinned_partition,
    days_between_iso, days_from_civil, extract_or_resolve_iso_date, format_iso_date,
    parse_iso_date, resolve_relative_date_expr,
};
use norma_core::embedder::{
    Embedder, NoopEmbedder, ZERO_EMBEDDING_RUNTIME_ENFORCED, assert_zero_neural_embedder,
};
use norma_core::epistemic::{EpistemicPosture, compute_epistemic_projection_signal};
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, CreditStats, EpistemicTier, GuardPolarity,
    LifecycleState, ScopeKey,
};

fn make_atom(kind: AtomKind, tier: EpistemicTier) -> Atom {
    let subjects = Atom::extract_subjects(&kind);
    Atom {
        atom_id: "atm_wave1".to_string(),
        space_id: "wave1".to_string(),
        revision: 1,
        scope: ScopeKey::global(),
        kind,
        slot_key: None,
        subjects,
        body_hash: "h".to_string(),
        tier,
        status: LifecycleState::Active,
        origin_seq: 1,
        verified_seq: Some(1),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::default(),
        token_len: 12,
        deref_blobs: Vec::new(),
        created_at_ms: 1_765_000_000_000,
        updated_at_ms: 1_765_000_000_000,
    }
}

#[test]
fn wave1_typed_partitions_and_zero_overlap_signal_boost() {
    let pref = make_atom(
        AtomKind::State {
            subject: "user:alex".to_string(),
            slot: "diet_preference".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("strictly vegetarian and gluten-free".to_string()),
        },
        EpistemicTier::E2Verified,
    );
    let rule = make_atom(
        AtomKind::Guard {
            target: "ttl:classifier".to_string(),
            polarity: GuardPolarity::Require,
            rule: "if input label starts with X9 then output schema CODE_BLUE".to_string(),
            redirect: None,
            hard_pin: true,
        },
        EpistemicTier::E3Axiom,
    );
    let gen_atom = make_atom(
        AtomKind::State {
            subject: "server:web01".to_string(),
            slot: "ip".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("10.0.0.42".to_string()),
        },
        EpistemicTier::E2Verified,
    );

    assert_eq!(
        classify_pinned_partition(&pref),
        PinnedPartition::UserProfilePreference
    );
    assert_eq!(
        classify_pinned_partition(&rule),
        PinnedPartition::PinnedRuleSchema
    );
    assert_eq!(
        classify_pinned_partition(&gen_atom),
        PinnedPartition::General
    );

    let pref_boost = atom_signal_boost_with_rule_milli(&pref, true, false, false, false);
    let rule_boost = atom_signal_boost_with_rule_milli(&rule, false, false, true, false);
    assert!(pref_boost > 0);
    assert!(rule_boost > 0);
}

#[test]
fn wave1_alias_normalization_and_concept_facets() {
    assert_eq!(
        normalize_entity_alias("Dr. Elena Vance, PhD"),
        "elena vance"
    );
    assert_eq!(
        normalize_entity_alias("Prof. Marcus O'Neil Jr.'s"),
        "marcus o'neil"
    );
    assert_eq!(
        normalize_entity_alias("  Ms.   Ada_Lovelace "),
        "ada lovelace"
    );

    let q_food = "recommend a dinner restaurant for gluten-free vegan food";
    assert_ne!(concept_facet_mask(q_food), 0);
    let facets = detect_concept_facets(q_food);
    assert!(facets.contains(&ConceptFacet::DietFood));
    assert!(!facet_expansion_terms(ConceptFacet::DietFood).is_empty());

    let q_rule = "apply the classification schema rule to this few-shot example";
    assert!(detect_concept_facets(q_rule).contains(&ConceptFacet::RulePolicy));
}

#[test]
fn wave1_temporal_relative_resolution_and_offsets() {
    assert_eq!(parse_iso_date("2026-02-28"), Some((2026, 2, 28)));
    assert_eq!(parse_iso_date("2026-02-29"), None);
    assert_eq!(parse_iso_date("2024-02-29"), Some((2024, 2, 29)));
    assert_eq!(days_between_iso("2026-01-01", "2026-01-15"), Some(14));
    assert_eq!(
        resolve_relative_date_expr("yesterday", "2026-03-01"),
        Some("2026-02-28".to_string())
    );
    assert_eq!(
        resolve_relative_date_expr("3 days ago", "2026-03-01"),
        Some("2026-02-26".to_string())
    );
    assert_eq!(
        resolve_relative_date_expr("2 weeks later", "2026-03-01"),
        Some("2026-03-15".to_string())
    );
    assert_eq!(
        extract_or_resolve_iso_date("met 5 days ago at the cafe", Some("2026-03-10")),
        Some("2026-03-05".to_string())
    );
}

#[test]
fn wave1_epistemic_postures_and_zero_embedding_guard() {
    const { assert!(ZERO_EMBEDDING_RUNTIME_ENFORCED) };
    assert!(assert_zero_neural_embedder(NoopEmbedder.model_id()));
    assert!(!assert_zero_neural_embedder("fastembed-bge-small"));
    assert!(!assert_zero_neural_embedder("onnx-e5-large"));

    let fact = make_atom(
        AtomKind::State {
            subject: "user:sam".to_string(),
            slot: "city".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Boston".to_string()),
        },
        EpistemicTier::E2Verified,
    );
    let pref = make_atom(
        AtomKind::State {
            subject: "user:sam".to_string(),
            slot: "diet_preference".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("vegan".to_string()),
        },
        EpistemicTier::E2Verified,
    );
    let rule = make_atom(
        AtomKind::Guard {
            target: "ttl:rule".to_string(),
            polarity: GuardPolarity::Require,
            rule: "map X -> Y".to_string(),
            redirect: None,
            hard_pin: true,
        },
        EpistemicTier::E3Axiom,
    );

    let s_active = compute_epistemic_projection_signal(&[&fact], false, false);
    assert_eq!(s_active.posture, EpistemicPosture::StrictActive);
    assert!(!s_active.abstention_recommended);

    let s_empty = compute_epistemic_projection_signal(&[], false, false);
    assert_eq!(s_empty.posture, EpistemicPosture::StrictActive);
    assert!(s_empty.abstention_recommended);

    let s_pref = compute_epistemic_projection_signal(&[&pref], true, false);
    assert_eq!(s_pref.posture, EpistemicPosture::ProfileGrounded);
    assert!(!s_pref.abstention_recommended);

    let s_rule = compute_epistemic_projection_signal(&[&rule], false, true);
    assert_eq!(s_rule.posture, EpistemicPosture::RuleGrounded);
    assert!(!s_rule.abstention_recommended);
}

#[test]
fn wave1_property_civil_date_roundtrip_and_alias_idempotence() {
    for days in (0i64..50_000i64).step_by(37) {
        let (y, m, d) = civil_from_days(days);
        assert_eq!(days_from_civil(y, m, d), days);
        let iso = format_iso_date(y, m, d);
        assert_eq!(parse_iso_date(&iso), Some((y, m, d)));
    }

    let samples = [
        "Dr. Elena Vance, PhD",
        "Prof. Jean-Luc Picard, Jr.'s",
        "Ms. Ada_Lovelace",
        "Mr. O'Connor III",
        "CEO_Alice_Smith",
        "   ",
        "用户:张伟",
    ];
    for raw in samples {
        let once = normalize_entity_alias(raw);
        let twice = normalize_entity_alias(&once);
        assert_eq!(once, twice);
    }
}
