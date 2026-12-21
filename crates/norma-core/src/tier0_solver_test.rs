use super::*;

#[test]
fn active_state_graph_resolves_4_hops_and_respects_supersession() {
    let facts = vec![
        SvoFact {
            subject: "app".into(),
            relation: "uses".into(),
            object: "old_db".into(),
            timestamp_ms: 100,
            active: true,
        },
        SvoFact {
            subject: "app".into(),
            relation: "uses".into(),
            object: "new_db".into(),
            timestamp_ms: 200,
            active: true,
        },
        SvoFact {
            subject: "new_db".into(),
            relation: "hosted_on".into(),
            object: "cluster_a".into(),
            timestamp_ms: 210,
            active: true,
        },
        SvoFact {
            subject: "cluster_a".into(),
            relation: "located_in".into(),
            object: "region_sg".into(),
            timestamp_ms: 220,
            active: true,
        },
        SvoFact {
            subject: "region_sg".into(),
            relation: "fails_over_to".into(),
            object: "region_jp".into(),
            timestamp_ms: 230,
            active: true,
        },
        SvoFact {
            subject: "old_db".into(),
            relation: "hosted_on".into(),
            object: "retired".into(),
            timestamp_ms: 300,
            active: false,
        },
    ];
    let g = ActiveStateGraph::from_facts(&facts);
    let res = g.resolve_hops(
        "app",
        &["uses", "hosted_on", "located_in", "fails_over_to"],
        4,
    );
    assert_eq!(res.answer.as_deref(), Some("region_jp"));
    assert_eq!(res.hops.len(), 4);

    let retracted = g.resolve_hops("old_db", &["hosted_on"], 2);
    assert!(retracted.answer.is_none());
}

#[test]
fn symbolic_classifier_routes_tier0_and_tier1() {
    let samples = vec![
        SymbolicSample {
            id: "1".into(),
            text: "postgres wal lock contention failover".into(),
            label: "db".into(),
        },
        SymbolicSample {
            id: "2".into(),
            text: "sqlite primary replica checkpoint".into(),
            label: "db".into(),
        },
        SymbolicSample {
            id: "3".into(),
            text: "tls x509 certificate rotation audit".into(),
            label: "sec".into(),
        },
        SymbolicSample {
            id: "4".into(),
            text: "oauth jwt signature revocation".into(),
            label: "sec".into(),
        },
    ];
    let clf = SymbolicEnsembleClassifier::train(&samples);
    let direct = clf.classify("postgres replica wal failover", 50);
    assert_eq!(direct.predicted_label, "db");
    assert_eq!(direct.decision, Tier0Decision::DirectAnswer);

    let tie = clf.classify("postgres tls", 999);
    assert_eq!(tie.decision, Tier0Decision::Tier1TieBreak);
    assert!(tie.top_candidates.len() <= 4);
}

#[test]
fn exact_date_diff_and_deduplicated_count() {
    let ev = vec![
        DatedEvidence {
            id: "a".into(),
            text: "redis outage started on 2026-03-04 in singapore".into(),
            anchor_iso: Some("2026-03-04".into()),
        },
        DatedEvidence {
            id: "b".into(),
            text: "redis verification finished on 2026-03-19 in singapore".into(),
            anchor_iso: Some("2026-03-19".into()),
        },
    ];
    let ans = compute_idf_filtered_date_diff("redis singapore outage verification", &ev);
    assert!(ans.is_some());
    if let Some(a) = ans {
        assert_eq!(a.abs_days, 15);
    }

    let dedup = compute_deduplicated_count(&["Redis Node!", "redis nodes", "Kafka Broker"]);
    assert_eq!(dedup.count, 2);
}
