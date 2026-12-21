use crate::budget::{MAX_BUDGET_TOKENS, MAX_COMPILE_BYTES, estimate_tokens};
use crate::types::{
    Atom, AtomKind, AtomValue, Cardinality, CoreError, EpistemicTier, LifecycleState, ScopeKey,
};

use super::*;
use crate::canonical::{compute_body_hash, compute_slot_key};
use crate::types::{CreditStats, GuardPolarity};

pub(super) fn build_atom(
    id: &str,
    scope: ScopeKey,
    tier: EpistemicTier,
    status: LifecycleState,
    seq: u64,
    kind: AtomKind,
) -> Atom {
    let body_hash = compute_body_hash(&kind);
    let slot_key = compute_slot_key("infra-lab", &scope, &kind);
    let subjects = Atom::extract_subjects(&kind);
    Atom {
        atom_id: id.to_string(),
        space_id: "infra-lab".to_string(),
        revision: 1,
        scope,
        kind,
        slot_key,
        subjects,
        body_hash,
        tier,
        status,
        origin_seq: seq,
        verified_seq: Some(seq),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::new(4_000, 1_000),
        token_len: 18,
        deref_blobs: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn budget_bounds_and_zero_overshoot_across_all_budgets() {
    let base_input = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "sess-1".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 100,
        budget_tokens: 32,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: Vec::new(),
        candidates: Vec::new(),
        referenced_blobs: Vec::new(),
    };
    assert!(matches!(
        compile_context(&base_input),
        Err(CoreError::BudgetTooSmall { .. })
    ));

    let mut too_big = base_input.clone();
    too_big.budget_tokens = MAX_BUDGET_TOKENS + 1;
    assert!(matches!(
        compile_context(&too_big),
        Err(CoreError::BudgetTooLarge { .. })
    ));

    let mut rich = base_input;
    rich.prefix_eligible.push(build_atom(
        "g01a8c3f",
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        1,
        AtomKind::Guard {
            target: "plugin:demo-addon-*".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "mutate|reinstall".to_string(),
            redirect: Some("read_only".to_string()),
            hard_pin: true,
        },
    ));
    for i in 0..30 {
        let atom = build_atom(
            &format!("a{i:07x}"),
            ScopeKey::global(),
            EpistemicTier::E2Verified,
            LifecycleState::Active,
            10 + i,
            AtomKind::State {
                subject: format!("svc:worker_{i}"),
                slot: "port".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Int(19_000 + i64::try_from(i).unwrap_or(0)),
            },
        );
        rich.candidates.push(CandidateAtom {
            atom,
            struct_score_milli: (i * 33) % 1_000,
            trig_score_milli: 0,
            lex_score_milli: (i * 77) % 1_000,
            sem_score_milli: 0,
        });
    }

    for budget in [64_u32, 65, 80, 128, 256, 512, 1024, 4096, 8192] {
        rich.budget_tokens = budget;
        let compiled = compile_context(&rich).expect("compile within valid budget");
        let actual_est = estimate_tokens(&compiled.full_text);
        assert_eq!(compiled.tokens_used, actual_est);
        assert!(
            actual_est <= budget,
            "budget overshoot at B={budget}: {actual_est} > {budget}"
        );
        assert!(compiled.full_text.len() <= MAX_COMPILE_BYTES);

        // Pre-redacted fast path must produce 100% byte-identical output on clean inputs.
        let pre_red = compile_context_pre_redacted(&rich).expect("pre_redacted compile");
        assert_eq!(compiled, pre_red);
    }
}

#[test]
fn epoch_reuse_rebase_and_known_prefix_short_circuit() {
    let g1 = build_atom(
        "g01a8c3f",
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        1,
        AtomKind::Guard {
            target: "plugin:iris".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "mutate".to_string(),
            redirect: Some("inspect".to_string()),
            hard_pin: true,
        },
    );
    let c1 = build_atom(
        "a1111111",
        ScopeKey::global(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        2,
        AtomKind::State {
            subject: "svc:norma".to_string(),
            slot: "port".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(19420),
        },
    );

    let input1 = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 10,
        budget_tokens: 512,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: vec![g1.clone()],
        candidates: vec![CandidateAtom {
            atom: c1,
            struct_score_milli: 900,
            trig_score_milli: 0,
            lex_score_milli: 500,
            sem_score_milli: 0,
        }],
        referenced_blobs: Vec::new(),
    };

    let out1 = compile_context(&input1).expect("turn 1 compile");
    assert_eq!(out1.epoch_num, 1);
    assert!(!out1.prefix_unchanged);
    assert!(out1.prefix_hash.starts_with("b3:"));
    assert!(out1.full_text.contains("[FROZEN_PREFIX]"));

    // Turn 2: new E2 candidate arrives, plus a new non-axiom E2 proven atom in prefix_eligible.
    // Epoch Reuse MUST preserve exact turn-1 `prefix_hash` and `epoch_num == 1`.
    let mut proven_e2 = build_atom(
        "e2proven",
        ScopeKey::global(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        15,
        AtomKind::State {
            subject: "svc:norma".to_string(),
            slot: "host".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("127.0.0.1".to_string()),
        },
    );
    proven_e2.credit.citations = 5;

    let frame1 = out1.to_frame(
        "f1".to_string(),
        "s1".to_string(),
        ScopeKey::global(),
        1_000,
        9_000,
    );

    let mut input2 = input1.clone();
    input2.head_seq = 20;
    input2.prev_frame = Some(frame1);
    input2.prefix_eligible = vec![g1, proven_e2];
    let out2 = compile_context(&input2).expect("turn 2 reuse");
    assert_eq!(out2.epoch_num, 1);
    assert_eq!(out2.prefix_hash, out1.prefix_hash);
    assert_eq!(out2.prefix_block, out1.prefix_block);

    // Turn 2b: `known_prefix_hash` short-circuit omits `prefix_block` from wire while keeping `pinned_prefix`.
    let mut input_sc = input2.clone();
    input_sc.known_prefix_hash = Some(out1.prefix_hash.clone());
    let out_sc = compile_context(&input_sc).expect("short-circuit compile");
    assert!(out_sc.prefix_unchanged);
    assert!(out_sc.prefix_block.is_empty());
    assert!(!out_sc.full_text.contains("[FROZEN_PREFIX]"));
    assert_eq!(out_sc.prefix_hash, out1.prefix_hash);
    assert_eq!(out_sc.pinned_prefix, out1.pinned_prefix);
    assert!(out_sc.tokens_used < out2.tokens_used);

    // Turn 3: New E3 `hard_pin` guard with `origin_seq > epoch_base_seq` MUST trigger Sound Rebase (`epoch_num == 2`).
    let g2_new_axiom = build_atom(
        "g99newax",
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        25,
        AtomKind::Guard {
            target: "port:14242".to_string(),
            polarity: GuardPolarity::Require,
            rule: "preserve".to_string(),
            redirect: None,
            hard_pin: true,
        },
    );
    let mut input3 = input2;
    input3.head_seq = 30;
    input3.prefix_eligible.push(g2_new_axiom);
    let out3 = compile_context(&input3).expect("turn 3 rebase");
    assert_eq!(out3.epoch_num, 2);
    assert_ne!(out3.prefix_hash, out1.prefix_hash);
    assert_eq!(out3.pinned_prefix.len(), 3);

    // During Turn 2 Epoch Reuse, `proven_e2` was NOT churned into `pinned_prefix` (len == 1),
    // and instead routed cleanly into `SCOPED_DELTA`.
    assert_eq!(out2.pinned_prefix.len(), 1);
    assert!(out2.delta_block.contains("e2proven"));

    // Turn 4: Mutating revision of a pinned atom triggers Sound Rebase (`epoch_num == 3`).
    let frame3 = out3.to_frame(
        "f3".to_string(),
        "s1".to_string(),
        ScopeKey::global(),
        2_000,
        9_000,
    );
    let mut input4 = input3;
    input4.head_seq = 40;
    input4.prev_frame = Some(frame3);
    input4.prefix_eligible[0].revision = 2;
    let out4 = compile_context(&input4).expect("turn 4 rev change rebase");
    assert_eq!(out4.epoch_num, 3);
}

#[test]
fn overflow_atom_handles_and_quarantine_opt_in_behavior() {
    let sess_scope = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: Some("norma".to_string()),
        task: None,
        session: Some("sess-42".to_string()),
    };

    let mut cands = Vec::new();
    for i in 0..12 {
        let atom = build_atom(
            &format!("ovf{i:05}"),
            ScopeKey::global(),
            EpistemicTier::E2Verified,
            LifecycleState::Active,
            100 + i,
            AtomKind::State {
                subject: format!("svc:component_{i}"),
                slot: "endpoint_url".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("http://127.0.0.1:194{i:02}/v1/health")),
            },
        );
        cands.push(CandidateAtom {
            atom,
            struct_score_milli: 800,
            trig_score_milli: 0,
            lex_score_milli: 200,
            sem_score_milli: 0,
        });
    }

    let q_atom = build_atom(
        "qhyp0001",
        sess_scope.clone(),
        EpistemicTier::E0Hypothesis,
        LifecycleState::Quarantine,
        200,
        AtomKind::State {
            subject: "svc:diag".to_string(),
            slot: "note".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("session_local_hypothesis".to_string()),
        },
    );
    cands.push(CandidateAtom {
        atom: q_atom.clone(),
        struct_score_milli: 1_000,
        trig_score_milli: 1_000,
        lex_score_milli: 1_000,
        sem_score_milli: 0,
    });

    let tight_input = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "sess-42".to_string(),
        target_scope: sess_scope,
        head_seq: 250,
        budget_tokens: 220,
        prefix_ratio_milli: 300,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: vec![q_atom], // Must NEVER enter FROZEN_PREFIX even if passed here
        candidates: cands,
        referenced_blobs: Vec::new(),
    };
    let out_tight = compile_context(&tight_input).expect("tight compile");
    assert!(out_tight.tokens_used <= 220);
    assert!(out_tight.pinned_prefix.is_empty());
    assert!(!out_tight.overflow_handles.is_empty());
    assert!(out_tight.handles_block.contains("@atom:ovf"));
    assert!(!out_tight.full_text.contains("qhyp0001"));

    // Opting into `include_quarantine: true` exposes session-matching Quarantine in SCOPED_DELTA,
    // still barred from FROZEN_PREFIX.
    let mut opt_in = tight_input;
    opt_in.budget_tokens = 1024;
    opt_in.include_quarantine = true;
    let out_opt = compile_context(&opt_in).expect("opt-in quarantine compile");
    assert!(out_opt.pinned_prefix.is_empty());
    assert!(out_opt.delta_block.contains("qhyp0001"));
}

#[test]
fn scope_shadowing_conjunctive_guards_conflicts_and_ascending_tail_order() {
    let ws_scope = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: None,
        task: None,
        session: None,
    };
    let repo_scope = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: Some("norma".to_string()),
        task: None,
        session: None,
    };

    // Broader state (port=3000) shadowed by narrower repo state (port=19420)
    let broad_state = build_atom(
        "broad001",
        ws_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        1,
        AtomKind::State {
            subject: "svc:app".to_string(),
            slot: "port".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(3000),
        },
    );
    let narrow_state = build_atom(
        "narro002",
        repo_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        2,
        AtomKind::State {
            subject: "svc:app".to_string(),
            slot: "port".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(19420),
        },
    );

    // Guards on same target at ws_scope and repo_scope MUST BOTH survive (conjunctive, never shadow)
    let guard_ws = build_atom(
        "guardws1",
        ws_scope,
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        3,
        AtomKind::Guard {
            target: "net:bind".to_string(),
            polarity: GuardPolarity::Require,
            rule: "loopback_only".to_string(),
            redirect: None,
            hard_pin: false,
        },
    );
    let guard_repo = build_atom(
        "guardrp2",
        repo_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        4,
        AtomKind::Guard {
            target: "net:bind".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "0.0.0.0".to_string(),
            redirect: Some("127.0.0.1".to_string()),
            hard_pin: false,
        },
    );

    // Contested pair must emit `!CONFLICT ... => PROBE_REQUIRED`
    let mut fork_a = build_atom(
        "forkaaaa",
        repo_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Contested,
        50,
        AtomKind::State {
            subject: "svc:pool".to_string(),
            slot: "readers".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(4),
        },
    );
    fork_a.conflict_group = Some("cg_readers_01".to_string());
    let mut fork_b = build_atom(
        "forkbbbb",
        repo_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Contested,
        51,
        AtomKind::State {
            subject: "svc:pool".to_string(),
            slot: "readers".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(8),
        },
    );
    fork_b.conflict_group = Some("cg_readers_01".to_string());

    // Quarantined & Superseded atoms must NEVER leak when include_quarantine == false
    let quarantined = build_atom(
        "quar9999",
        repo_scope.clone(),
        EpistemicTier::E0Hypothesis,
        LifecycleState::Quarantine,
        60,
        AtomKind::State {
            subject: "svc:app".to_string(),
            slot: "rumor".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("unverified_guess".to_string()),
        },
    );
    let superseded = build_atom(
        "dead8888",
        repo_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Superseded,
        5,
        AtomKind::State {
            subject: "svc:app".to_string(),
            slot: "old_port".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(8080),
        },
    );

    let input = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: repo_scope,
        head_seq: 100,
        budget_tokens: 1024,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: Vec::new(),
        candidates: vec![
            CandidateAtom {
                atom: broad_state,
                struct_score_milli: 900,
                trig_score_milli: 0,
                lex_score_milli: 900,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: narrow_state,
                struct_score_milli: 100,
                trig_score_milli: 0,
                lex_score_milli: 100,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: guard_ws,
                struct_score_milli: 200,
                trig_score_milli: 0,
                lex_score_milli: 100,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: guard_repo,
                struct_score_milli: 800,
                trig_score_milli: 0,
                lex_score_milli: 500,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: fork_a,
                struct_score_milli: 500,
                trig_score_milli: 0,
                lex_score_milli: 0,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: fork_b,
                struct_score_milli: 500,
                trig_score_milli: 0,
                lex_score_milli: 0,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: quarantined,
                struct_score_milli: 1_000,
                trig_score_milli: 1_000,
                lex_score_milli: 1_000,
                sem_score_milli: 0,
            },
            CandidateAtom {
                atom: superseded,
                struct_score_milli: 1_000,
                trig_score_milli: 1_000,
                lex_score_milli: 1_000,
                sem_score_milli: 0,
            },
        ],
        referenced_blobs: Vec::new(),
    };

    let out = compile_context(&input).expect("compile succeeds");
    assert!(!out.full_text.contains("broad001"));
    assert!(!out.full_text.contains("3000"));
    assert!(out.full_text.contains("narro002"));
    assert!(out.full_text.contains("19420"));

    // Both guards preserved
    assert!(out.full_text.contains("guardws1"));
    assert!(out.full_text.contains("guardrp2"));

    // Quarantine & Superseded completely absent (zero pink-elephant leakage)
    assert!(!out.full_text.contains("quar9999"));
    assert!(!out.full_text.contains("unverified_guess"));
    assert!(!out.full_text.contains("dead8888"));
    assert!(!out.full_text.contains("8080"));

    // Conflict clause present AND sits at the highest-rho tail frontier right before `[/SCOPED_DELTA]`
    assert!(out.delta_block.contains(
        "[!CONFLICT slot=svc:pool.readers] forkaaaa=4@seq50 | forkbbbb=8@seq51 => PROBE_REQUIRED"
    ));
    let delta_lines: Vec<&str> = out.delta_block.lines().collect();
    let last_clause = delta_lines
        .get(delta_lines.len().saturating_sub(2))
        .copied()
        .unwrap_or("");
    assert!(
        last_clause.starts_with("[!CONFLICT"),
        "highest-rho mandatory conflict directive should sit at decoding frontier, got: {last_clause}"
    );
}

#[test]
fn hard_pin_guard_beats_older_non_hard_pin_e3_atoms_under_tight_budget_and_rebase() {
    let old_e3_a = build_atom(
        "0000old_e3_a",
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        1,
        AtomKind::Guard {
            target: "ops:legacy_a".to_string(),
            polarity: GuardPolarity::Require,
            rule: "keep_standard_audit_trail_for_legacy_pipeline_alpha_001_002_003_004".to_string(),
            redirect: None,
            hard_pin: false,
        },
    );
    let old_e3_b = build_atom(
        "0000old_e3_b",
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        2,
        AtomKind::Guard {
            target: "ops:legacy_b".to_string(),
            polarity: GuardPolarity::Require,
            rule: "keep_standard_audit_trail_for_legacy_pipeline_beta_001_002_003_004".to_string(),
            redirect: None,
            hard_pin: false,
        },
    );
    let new_hard_pin_e3 = build_atom(
        "9999new_hpin",
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        10,
        AtomKind::Guard {
            target: "ops:norma_eval".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "debug_mode_norma_eval_never_run_without_release_flag".to_string(),
            redirect: Some("use_cargo_test_release_p_norma_eval_instead".to_string()),
            hard_pin: true,
        },
    );

    // Tight budget (~160 tokens -> prefix_budget ~72 tokens): fits the hard_pin guard
    // plus at most one other atom, NEVER all three.
    let input = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 10,
        budget_tokens: 180,
        prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: vec![old_e3_a.clone(), old_e3_b.clone(), new_hard_pin_e3.clone()],
        candidates: Vec::new(),
        referenced_blobs: Vec::new(),
    };
    let out = compile_context(&input).expect("tight compile with hard_pin");
    assert!(
        out.pinned_prefix
            .first()
            .is_some_and(|(id, _)| id == "9999new_hpin"),
        "newer hard_pin E3 guard must anchor at the head of FROZEN_PREFIX ahead of older non-hard_pin E3 guards; pinned={:?}",
        out.pinned_prefix
    );
    assert!(
        out.prefix_block.contains("ops:norma_eval") && !out.delta_block.contains("ops:norma_eval"),
        "hard_pin guard must reside in FROZEN_PREFIX, not SCOPED_DELTA"
    );

    // Turn 1 with only the two older non-hard_pin E3 guards, then Turn 2 adds a newer E2 hard_pin
    // guard (and promoted E3 hard_pin with older origin_seq but newer verified_seq): must rebase!
    let turn1 = compile_context(&CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 2,
        budget_tokens: 512,
        prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: vec![old_e3_a.clone(), old_e3_b.clone()],
        candidates: Vec::new(),
        referenced_blobs: Vec::new(),
    })
    .expect("turn 1 compile");
    let prev_frame = turn1.to_frame(
        "f1".to_string(),
        "infra-lab".to_string(),
        ScopeKey::global(),
        2,
        1_700_000_060_000,
    );
    let mut promoted_hard_pin = build_atom(
        "8888prom_pin",
        ScopeKey::global(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        1, // origin_seq <= prev_frame.epoch_base_seq (2)
        AtomKind::Guard {
            target: "ops:promoted".to_string(),
            polarity: GuardPolarity::Require,
            rule: "promoted_e2_hard_pin_must_trigger_epoch_rebase".to_string(),
            redirect: None,
            hard_pin: true,
        },
    );
    promoted_hard_pin.verified_seq = Some(5);

    let turn2 = compile_context(&CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 5,
        budget_tokens: 512,
        prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
        prev_frame: Some(prev_frame),
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: vec![old_e3_a, old_e3_b, promoted_hard_pin],
        candidates: Vec::new(),
        referenced_blobs: Vec::new(),
    })
    .expect("turn 2 rebase compile");
    assert_eq!(
        turn2.epoch_num, 2,
        "promoted E2 hard_pin must trigger epoch rebase"
    );
    assert!(
        turn2
            .pinned_prefix
            .first()
            .is_some_and(|(id, _)| id == "8888prom_pin"),
        "promoted E2 hard_pin must anchor at head of FROZEN_PREFIX; pinned={:?}",
        turn2.pinned_prefix
    );
}
