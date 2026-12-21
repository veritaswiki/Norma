use norma_core::{AtomKind, AtomValue, Cardinality, CompactStep, EpistemicTier, GuardPolarity};

use super::super::types::{MAX_HINT_BYTES, TARGET_ATOM_TOKENS};
use super::*;

#[test]
fn literal_entropy_ip_path_url_and_sentinel_boundaries() {
    assert_eq!(literal_entropy_score("10.1.2.3:8080"), 90);
    assert_eq!(literal_entropy_score("999.1.2.3"), 75);
    assert_eq!(literal_entropy_score("https://example.com/a/b"), 0);
    assert_eq!(literal_entropy_score("http://127.0.0.1:8080"), 0);
    assert_eq!(literal_entropy_score("/srv/app/bin"), 85);
    assert_eq!(literal_entropy_score("~/work/norma"), 85);
    assert_eq!(literal_entropy_score("ab"), 0);
    assert!(extract_technical_literals("bind 10.1.2.3:8080 /srv/app/bin", 0).is_empty());

    let lits = extract_technical_literals("[REDACTED:SECRET] REDACTED:TOKEN 10.2.3.4", 5);
    assert_eq!(lits, vec!["10.2.3.4"]);
}

#[test]
fn select_top_literals_preserves_head_and_ranks_tail() {
    let pool = vec![
        (60, 0, "first_tok".to_string()),
        (60, 1, "second_tok".to_string()),
        (70, 2, "mid_old".to_string()),
        (90, 3, "high_tok".to_string()),
        (90, 4, "high_newer".to_string()),
    ];
    let top = select_top_literals(pool, 4);
    assert_eq!(
        top,
        vec!["first_tok", "second_tok", "high_newer", "high_tok"]
    );
    assert!(select_top_literals(Vec::new(), 4).is_empty());
}

#[test]
fn score_kernel_line_and_policy_redirect_splitting() {
    assert_eq!(score_kernel_line("too short", true), 0);
    assert_eq!(score_kernel_line(&"a".repeat(241), true), 0);
    let user_sc = score_kernel_line("NEVER use legacy_v1 => use canonical_v2", false);
    let asst_sc = score_kernel_line("NEVER use legacy_v1 => use canonical_v2", true);
    assert_eq!(asst_sc, user_sc + 15);
    assert!(is_prohibition_line("严禁直接使用旧接口"));
    assert!(is_requirement_line("必须通过校验器"));

    let (lhs, rhs) = split_prohibition_and_redirect("DO NOT call old_api => USE new_api_v2");
    assert_eq!(lhs, "DO NOT call old_api");
    assert_eq!(rhs, "=> USE new_api_v2");

    let (cjk_l, cjk_r) = split_prohibition_and_redirect("禁止使用旧协议，改用新协议v2");
    assert_eq!(cjk_l, "禁止使用旧协议");
    assert_eq!(cjk_r, "改用新协议v2");

    let (_, fb) = split_prohibition_and_redirect("NEVER touch live DB");
    assert_eq!(fb, "follow active verified canonical policy");
}

#[test]
fn extract_alias_pairs_filters_env_ops_self_redacted_and_caps() {
    let text = "\
别名：k8s = kubernetes，pg -> postgres，same = same，MY_ENV_VAR = foo
alias: a && b = c, [REDACTED:1] = target, ok_alias => canonical_target
`short_key` = `long_value`
";
    let pairs = extract_alias_pairs(text, 3);
    assert_eq!(
        pairs,
        vec![
            ("k8s".to_string(), "kubernetes".to_string()),
            ("pg".to_string(), "postgres".to_string()),
            ("ok_alias".to_string(), "canonical_target".to_string()),
        ]
    );
    assert!(extract_alias_pairs(text, 0).is_empty());
}

#[test]
fn fit_atom_kind_to_budget_handles_non_literal_state_guard_and_zero_step_operator() {
    let non_lit = AtomKind::State {
        subject: "s".repeat(320),
        slot: "k".repeat(200),
        cardinality: Cardinality::Single,
        value: AtomValue::Int(42),
    };
    let fitted_non_lit = fit_atom_kind_to_budget(non_lit, EpistemicTier::E2Verified);
    if let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = fitted_non_lit
    {
        assert!(subject.len() <= 48);
        assert!(slot.len() <= 32);
        assert_eq!(value, AtomValue::Int(42));
    } else {
        panic!("expected State");
    }

    let big_guard = AtomKind::Guard {
        target: "target".repeat(20),
        polarity: GuardPolarity::Forbid,
        rule: "严禁执行未经验证的危险操作".repeat(40),
        redirect: None,
        hard_pin: true,
    };
    let fitted_guard = fit_atom_kind_to_budget(big_guard, EpistemicTier::E3Axiom);
    assert!(measure_kind_tokens(&fitted_guard, EpistemicTier::E3Axiom) <= TARGET_ATOM_TOKENS);
    if let AtomKind::Guard { redirect, .. } = fitted_guard {
        assert!(redirect.as_deref().is_some_and(|r| !r.is_empty()));
    } else {
        panic!("expected Guard");
    }

    let big_op = AtomKind::Operator {
        domain: "deploy".repeat(20),
        match_terms: vec!["term".repeat(20); 6],
        steps: vec![
            CompactStep {
                cmd: "cmd_one ".repeat(30),
                expect: Some("ok".repeat(30)),
            },
            CompactStep {
                cmd: "cmd_two ".repeat(30),
                expect: None,
            },
        ],
        postcondition: "验证完成".repeat(40),
    };
    let fitted_op = fit_atom_kind_to_budget(big_op, EpistemicTier::E2Verified);
    assert!(measure_kind_tokens(&fitted_op, EpistemicTier::E2Verified) <= TARGET_ATOM_TOKENS);

    let zero_step_op = AtomKind::Operator {
        domain: "dom".repeat(20),
        match_terms: vec!["mt".repeat(20); 5],
        steps: Vec::new(),
        postcondition: "post".repeat(60),
    };
    let fitted_zero = fit_atom_kind_to_budget(zero_step_op, EpistemicTier::E2Verified);
    assert!(measure_kind_tokens(&fitted_zero, EpistemicTier::E2Verified) <= TARGET_ATOM_TOKENS);
}

#[test]
fn build_blob_hint_respects_max_bytes_and_filters_sentinels() {
    let long_title = "标题内容".repeat(60);
    let lits = vec![
        "[REDACTED:SECRET]".to_string(),
        "REDACTED:KEY".to_string(),
        "10.1.2.3:8080".to_string(),
        "/srv/app/bin".to_string(),
    ];
    let hint = build_blob_hint("cli", "doc", "main", Some("ws-1"), &long_title, &lits);
    assert!(hint.len() <= MAX_HINT_BYTES);
    assert!(!hint.contains("REDACTED:KEY"));
    assert!(hint.contains("src=cli"));
}
