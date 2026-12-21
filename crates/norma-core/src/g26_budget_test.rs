use super::*;

fn mk_cand(id: &str, session: &str, text: &str, rel: u64) -> EvidenceCandidate {
    EvidenceCandidate {
        id: id.to_owned(),
        session_id: session.to_owned(),
        timestamp_iso: Some("2026-01-15".to_owned()),
        text: text.to_owned(),
        relevance_milli: rel,
        pinned: false,
    }
}

#[test]
fn enforces_equal_budget_1200_tokens_and_truncates_oversized_candidate() {
    let mut candidates = Vec::new();
    let long_chunk = "telemetry calibration latency throughput snapshot ".repeat(120);
    for i in 0..20 {
        candidates.push(mk_cand(
            &format!("ev_{i:02}"),
            &format!("sess_{i:02}"),
            &format!("session {i} details: {long_chunk}"),
            1_000 + i as u64 * 10,
        ));
    }

    let cfg = EqualBudgetConfig::default_for("grp_budget", G26QueryMode::MultiSession);
    let pinned = vec!["user prefers metric units".to_owned()];
    let pack = distill_equal_budget_pack(
        "summarize across sessions telemetry latency",
        &candidates,
        &pinned,
        &cfg,
        None,
    );

    assert!(pack.telemetry.total_tokens <= G26_EQUAL_BUDGET_TOKENS);
    assert_eq!(
        pack.telemetry.total_tokens,
        estimate_tokens(&pack.full_prompt)
    );
    assert!(!pack.selected.is_empty());
    assert!(!pack.telemetry.prefix_unchanged);
}

#[test]
fn enforces_max_per_session_one_for_aggregation_breadth() {
    let candidates = vec![
        mk_cand("a1", "s1", "bought espresso grinder in march", 2_500),
        mk_cand("a2", "s1", "bought espresso tamper in march", 2_400),
        mk_cand("a3", "s1", "bought espresso scale in march", 2_300),
        mk_cand("b1", "s2", "bought kettle in april", 1_100),
        mk_cand("c1", "s3", "bought pour over dripper in may", 1_050),
    ];

    let mode = infer_g26_query_mode("list all coffee gear bought");
    assert_eq!(mode, G26QueryMode::Aggregation);

    let cfg = EqualBudgetConfig::default_for("grp_agg", mode);
    assert_eq!(cfg.max_per_session, 1);

    let pack =
        distill_equal_budget_pack("list all coffee gear bought", &candidates, &[], &cfg, None);
    assert_eq!(pack.selected.len(), 3);
    assert_eq!(pack.telemetry.distinct_sessions, 3);

    let s1_count = pack
        .selected
        .iter()
        .filter(|s| s.session_id == "s1")
        .count();
    assert_eq!(s1_count, 1);
}

#[test]
fn prioritizes_rare_idf_tokens_for_disjunctive_facet_coverage() {
    let candidates = vec![
        mk_cand(
            "common_1",
            "s1",
            "project deployment status report alpha",
            1_000,
        ),
        mk_cand(
            "common_2",
            "s2",
            "project deployment status report beta",
            1_000,
        ),
        mk_cand(
            "common_3",
            "s3",
            "project deployment status report gamma",
            1_000,
        ),
        mk_cand(
            "common_4",
            "s4",
            "project deployment status report delta",
            1_000,
        ),
        mk_cand(
            "rare_1",
            "s5",
            "project kerberos failover certificate",
            1_000,
        ),
        mk_cand(
            "common_5",
            "s6",
            "project deployment status report epsilon",
            1_000,
        ),
    ];

    let mut cfg = EqualBudgetConfig::default_for("grp_idf", G26QueryMode::SingleFact);
    cfg.max_tokens = 120;

    let pack =
        distill_equal_budget_pack("project kerberos deployment", &candidates, &[], &cfg, None);

    assert!(!pack.selected.is_empty());
    assert_eq!(pack.selected[0].id, "rare_1");
    assert!(pack.telemetry.covered_query_facets >= 2);
    assert!(pack.telemetry.snr_per_1k_tokens_milli > 0);
}

#[test]
fn keeps_frozen_prefix_byte_identical_across_repeated_same_group_queries() {
    let pinned_a = vec![
        "timezone=America/Los_Angeles".to_owned(),
        "role=principal_engineer".to_owned(),
        "timezone=America/Los_Angeles".to_owned(),
    ];
    let pinned_b = vec![
        "role=principal_engineer".to_owned(),
        "  timezone=America/Los_Angeles  ".to_owned(),
    ];
    let candidates = vec![mk_cand("e1", "s1", "deployed rust service v2", 1_200)];
    let cfg = EqualBudgetConfig::default_for("grp_prefix", G26QueryMode::SingleFact);

    let pack1 = distill_equal_budget_pack(
        "what version was deployed",
        &candidates,
        &pinned_a,
        &cfg,
        None,
    );
    let pack2 = distill_equal_budget_pack(
        "which service was deployed",
        &candidates,
        &pinned_b,
        &cfg,
        Some(&pack1.telemetry.prefix_hash_hex),
    );

    assert_eq!(pack1.frozen_prefix, pack2.frozen_prefix);
    assert_eq!(
        pack1.telemetry.prefix_hash_hex,
        pack2.telemetry.prefix_hash_hex
    );
    assert!(!pack1.telemetry.prefix_unchanged);
    assert!(pack2.telemetry.prefix_unchanged);
}

#[test]
fn infers_all_query_modes_accurately() {
    assert_eq!(
        infer_g26_query_mode("how many days between launches"),
        G26QueryMode::Temporal
    );
    assert_eq!(
        infer_g26_query_mode("compare rust vs go"),
        G26QueryMode::Comparison
    );
    assert_eq!(
        infer_g26_query_mode("总计花了多少"),
        G26QueryMode::Aggregation
    );
    assert_eq!(
        infer_g26_query_mode("跨会话历史记录"),
        G26QueryMode::MultiSession
    );
    assert_eq!(
        infer_g26_query_mode("what is my dog called"),
        G26QueryMode::SingleFact
    );
}
