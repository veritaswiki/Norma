use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::json::{JsonValue, to_json_string};

#[test]
fn catalog_has_at_least_24_unique_facets_and_index_token_roundtrip() {
    assert!(JEV_FACET_CATALOG.len() >= 24);
    let mut bits = BTreeSet::new();
    let mut slugs = BTreeSet::new();
    for (idx, spec) in JEV_FACET_CATALOG.iter().enumerate() {
        assert_eq!(usize::from(spec.bit), idx);
        assert_eq!(spec.facet.bit(), spec.bit);
        assert!(bits.insert(spec.bit), "duplicate bit {}", spec.bit);
        assert!(slugs.insert(spec.slug), "duplicate slug {}", spec.slug);
        assert!(spec.trigger_terms().next().is_some());
        assert!(!spec.probe_instruction.is_empty());
        assert!(!spec.true_criteria.is_empty());
        assert!(!spec.false_criteria.is_empty());

        let tok = facet_index_token(spec.facet);
        assert!(tok.starts_with(JEV_FACET_TOKEN_PREFIX));
        assert_eq!(parse_facet_index_token(&tok), Some(spec.facet));
    }
    let mask = JevSemanticFacetMask::from_facet(JevSemanticFacet::EquipMaintenanceUpgrade)
        .with_facet(JevSemanticFacet::StorageHomeNas);
    let toks = mask.to_index_tokens();
    assert_eq!(
        toks,
        vec![
            "__jf:equip_maintenance_upgrade".to_string(),
            "__jf:storage_home_nas".to_string(),
        ]
    );
    let refs: Vec<&str> = toks.iter().map(String::as_str).collect();
    assert_eq!(JevSemanticFacetMask::from_index_tokens(refs), mask);
}

#[test]
fn detect_bilingual_facets_and_avoid_ascii_substring_false_positives() {
    let zh = "上周给自行车换了链条和飞轮，顺便升级了码表；另外因为猫毛过敏和哮喘送走宠物了";
    let m_zh = detect_jev_semantic_facets(zh);
    assert!(m_zh.contains(JevSemanticFacet::EquipMaintenanceUpgrade));
    assert!(m_zh.contains(JevSemanticFacet::HealthRespiratoryAllergy));
    assert!(!m_zh.contains(JevSemanticFacet::StorageHomeNas));

    let en = "Suppose hypothetically we cancel the Netflix subscription and configure a TrueNAS ZFS RAID pool for remote work.";
    let m_en = detect_jev_semantic_facets(en);
    assert!(m_en.contains(JevSemanticFacet::CounterfactualWorldOverride));
    assert!(m_en.contains(JevSemanticFacet::SubscriptionLifecycle));
    assert!(m_en.contains(JevSemanticFacet::StorageHomeNas));
    assert!(m_en.contains(JevSemanticFacet::SocialRemoteWork));

    let false_pos =
        "This category covers education and instrumentation without mentioning animals or spirits.";
    let m_fp = detect_jev_semantic_facets(false_pos);
    assert!(!m_fp.contains(JevSemanticFacet::PetOwnershipCare));
    assert!(!m_fp.contains(JevSemanticFacet::BeverageCocktailIngredient));
}

#[test]
fn build_and_parse_systemone_batch_protocol_with_variants_and_redaction() {
    let mut score_criteria = BTreeMap::new();
    score_criteria.insert("1".into(), "Irrelevant".into());
    score_criteria.insert("5".into(), "Directly answers query".into());

    let synthetic_canary = format!(
        "{}{}{}",
        "sk-", "proj-9876543210", "ABCDEFGHIJKLMN1234567890"
    );
    let state = format!("User upgraded bike chain; leaked note={synthetic_canary}");
    let questions = vec![
        SystemOneQuestionSpec::noul(
            "q1",
            "Is the query answerable?",
            "Direct evidence exists",
            "Evidence is missing",
        ),
        SystemOneQuestionSpec::choice(
            "q2",
            "Select category",
            vec!["A".into(), "B".into(), "C".into()],
        ),
        SystemOneQuestionSpec::score("q3", "Rate relevance", 1, 5, score_criteria),
    ];

    let payload = build_systemone_batch_payload("typesafe/jev-latest", &state, &questions)
        .expect("build payload");
    let serialized = to_json_string(&payload);
    assert!(!serialized.contains(&synthetic_canary));
    assert_eq!(
        payload.get("model").and_then(JsonValue::as_str),
        Some("typesafe/jev-latest")
    );
    assert!(payload.get("questions").and_then(|q| q.get("q1")).is_some());
    assert!(payload.get("questions").and_then(|q| q.get("q2")).is_some());
    assert!(payload.get("questions").and_then(|q| q.get("q3")).is_some());

    let resp_json = r#"{
        "model": "jev-1.14.0",
        "answers": {
            "q1": {"type": "noul", "noul": 0.95},
            "q2": {"type": "choice", "choice": "B", "confidence": 0.88, "probabilities": {"A": 0.05, "B": 0.88, "C": 0.07}},
            "q3": {"type": "score", "score": 4.2, "confidence": 0.81},
            "q4_alt": {"probability": 0.25},
            "q5_alt": {"winner": "C", "probs": {"A": 0.1, "C": 0.9}},
            "q6_alt": {"type": "score", "expected_score": 1.0, "confidence": 0.9}
        }
    }"#;
    let mut specs_with_q6 = questions;
    specs_with_q6.push(SystemOneQuestionSpec::score(
        "q6_alt",
        "Rate lowest candidate",
        1,
        5,
        BTreeMap::new(),
    ));
    let parsed =
        parse_systemone_batch_response_for_specs(resp_json, &specs_with_q6).expect("parse resp");
    assert_eq!(parsed.model, "jev-1.14.0");
    assert_eq!(
        parsed.answers.get("q1"),
        Some(&SystemOneAnswer::Noul {
            probability_milli: 950
        })
    );
    match parsed.answers.get("q2") {
        Some(SystemOneAnswer::Choice {
            choice,
            confidence_milli,
            probabilities_milli,
        }) => {
            assert_eq!(choice, "B");
            assert_eq!(*confidence_milli, 880);
            assert_eq!(probabilities_milli.get("B"), Some(&880));
            assert_eq!(probabilities_milli.get("A"), Some(&50));
        }
        other => panic!("unexpected q2 answer: {other:?}"),
    }
    assert_eq!(
        parsed.answers.get("q3"),
        Some(&SystemOneAnswer::Score {
            score_milli: 800,
            raw_score_milli: 4_200,
            confidence_milli: 810,
        })
    );
    assert_eq!(
        parsed.answers.get("q4_alt"),
        Some(&SystemOneAnswer::Noul {
            probability_milli: 250
        })
    );
    assert_eq!(
        parsed.answers.get("q5_alt").and_then(|a| match a {
            SystemOneAnswer::Choice {
                choice,
                confidence_milli,
                ..
            } => Some((choice.as_str(), *confidence_milli)),
            _ => None,
        }),
        Some(("C", 900))
    );
    assert_eq!(
        parsed.answers.get("q6_alt"),
        Some(&SystemOneAnswer::Score {
            score_milli: 0,
            raw_score_milli: 1_000,
            confidence_milli: 900,
        })
    );
}

#[test]
fn systemone_batch_enforces_1000_question_limit() {
    let max_questions: Vec<SystemOneQuestionSpec> = (0..SYSTEMONE_MAX_BATCH_QUESTIONS)
        .map(|i| SystemOneQuestionSpec::noul(format!("q{i}"), "check", "yes", "no"))
        .collect();
    assert!(build_systemone_batch_payload("typesafe/jev-latest", "state", &max_questions).is_ok());

    let mut too_many = max_questions;
    too_many.push(SystemOneQuestionSpec::noul("q_over", "check", "yes", "no"));
    assert!(build_systemone_batch_payload("typesafe/jev-latest", "state", &too_many).is_err());
}

#[test]
fn fold_verified_entity_ledger_handles_add_cancel_supersede_override_and_episodic() {
    let events = vec![
        JevEntityEvent {
            event_seq: 1,
            timestamp_iso: "2026-01-10".into(),
            entity_key: "Spotify".into(),
            slot: "subscription".into(),
            value: "Premium Duo".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 920,
        },
        JevEntityEvent {
            event_seq: 2,
            timestamp_iso: "2026-01-12".into(),
            entity_key: "Netflix".into(),
            slot: "subscription".into(),
            value: "4K Plan".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 900,
        },
        JevEntityEvent {
            event_seq: 3,
            timestamp_iso: "2026-02-01".into(),
            entity_key: "Netflix".into(),
            slot: "subscription".into(),
            value: "Canceled".into(),
            op: JevLifecycleOp::RetractCancel,
            confidence_milli: 940,
        },
        JevEntityEvent {
            event_seq: 4,
            timestamp_iso: "2026-02-05".into(),
            entity_key: "residence".into(),
            slot: "city".into(),
            value: "Seattle".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 910,
        },
        JevEntityEvent {
            event_seq: 5,
            timestamp_iso: "2026-03-01".into(),
            entity_key: "residence".into(),
            slot: "city".into(),
            value: "Austin".into(),
            op: JevLifecycleOp::SupersedeSingle,
            confidence_milli: 960,
        },
        JevEntityEvent {
            event_seq: 6,
            timestamp_iso: "2026-03-05".into(),
            entity_key: "concert_visit".into(),
            slot: "event".into(),
            value: "Saw comedy show in Chicago".into(),
            op: JevLifecycleOp::EpisodicHistory,
            confidence_milli: 880,
        },
        JevEntityEvent {
            event_seq: 7,
            timestamp_iso: "2026-03-08".into(),
            entity_key: "tax_rule".into(),
            slot: "policy".into(),
            value: "Assume 0% VAT in counterfactual scenario".into(),
            op: JevLifecycleOp::CounterfactualOverride,
            confidence_milli: 950,
        },
        JevEntityEvent {
            event_seq: 8,
            timestamp_iso: "2026-03-09".into(),
            entity_key: "Hulu".into(),
            slot: "subscription".into(),
            value: "Low-confidence rumor".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 300,
        },
    ];

    let ledger = fold_verified_entity_ledger("user_state", &events, 500);
    assert_eq!(ledger.active_count, 3);
    assert_eq!(ledger.active_entries.len(), 3);
    assert!(
        ledger
            .active_entries
            .iter()
            .any(|e| e.entity_key == "Spotify" && e.value == "Premium Duo")
    );
    assert!(
        ledger
            .active_entries
            .iter()
            .any(|e| e.slot == "city" && e.value == "Austin")
    );
    assert!(
        ledger
            .active_entries
            .iter()
            .any(|e| e.slot == "policy" && e.op == JevLifecycleOp::CounterfactualOverride)
    );
    assert!(
        !ledger
            .active_entries
            .iter()
            .any(|e| e.entity_key == "Netflix")
    );
    assert!(!ledger.active_entries.iter().any(|e| e.entity_key == "Hulu"));
    assert_eq!(ledger.retired_entries.len(), 2);
    assert_eq!(ledger.episodic_entries.len(), 1);
    assert_eq!(ledger.counterfactual_overrides.len(), 1);
    assert!(ledger.anchor_line.starts_with("[!JEV_VERIFIED_LEDGER "));
    assert!(ledger.anchor_line.contains("active_count=3"));
    assert!(ledger.anchor_line.contains("Netflix:retract_cancel"));
    assert!(ledger.anchor_line.contains("residence:supersede_single"));
    assert!(ledger.anchor_line.contains("overrides=[policy="));
}

#[test]
fn facet_probes_generate_valid_systemone_batch() {
    let mask = detect_jev_semantic_facets("Upgraded my bike cassette and joined a comedy club.");
    let probes = build_facet_probe_questions(mask);
    assert_eq!(probes.len(), 2);
    let payload = build_systemone_batch_payload("typesafe/jev-latest", "sample state", &probes)
        .expect("facet probe batch");
    assert!(payload.get("questions").is_some());
}
