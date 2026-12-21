use norma_core::{
    AtomKind, AtomValue, Cardinality, CompactStep, GuardPolarity, OutcomeVerdict, ScopeKey,
    WitnessKind,
};
use norma_store::{AssertRequest, CompileRequest, FeedbackRequest, NormaStore};

use crate::eval_json as json;

use crate::harness::{DeterministicRng, GateOutcome, GateResult, TempWorkDir, execute_gate};

#[must_use]
pub fn run_g02() -> GateResult {
    execute_gate(
        "G02",
        "KV-Cache Prefix Stability & Sound Epoch Rebase",
        || {
            let dir = TempWorkDir::new("g02")?;
            let store = NormaStore::open_dir(dir.path()).map_err(|e| format!("open store: {e}"))?;
            let mut rng = DeterministicRng::for_gate(2);
            let space = "g02-prefix";

            let mut pinned_ids = Vec::with_capacity(15);
            for i in 0..15usize {
                let (witness, pol, redirect) = if i < 8 {
                    (
                        WitnessKind::PrincipalDirective,
                        GuardPolarity::Forbid,
                        Some(format!("use_safe_mode_{i}")),
                    )
                } else {
                    (WitnessKind::ToolReceipt, GuardPolarity::Require, None)
                };
                let scope = if i < 10 {
                    ScopeKey::global()
                } else {
                    ScopeKey {
                        workspace: Some("main".to_string()),
                        repo: None,
                        task: None,
                        session: None,
                    }
                };
                let resp = store
                    .assert_atom(AssertRequest::new(
                        space,
                        scope,
                        AtomKind::Guard {
                            target: format!("inv:rule_{i:02}"),
                            polarity: pol,
                            rule: format!("invariant_check_{i:02}"),
                            redirect,
                            hard_pin: true,
                        },
                        witness,
                    ))
                    .map_err(|e| format!("seed pinned invariant {i}: {e}"))?;
                pinned_ids.push(resp.atom.atom_id);
            }

            for i in 0..300usize {
                let scope = ScopeKey {
                    workspace: Some("main".to_string()),
                    repo: Some(format!("repo-{}", i % 10)),
                    task: if i % 3 == 0 {
                        Some(format!("task-{}", i % 12))
                    } else {
                        None
                    },
                    session: None,
                };
                let kind = if i % 5 == 0 {
                    AtomKind::Operator {
                        domain: format!("op:svc_{}", i % 15),
                        match_terms: vec![format!("term_{}", i % 20), "diag".to_string()],
                        steps: vec![CompactStep {
                            cmd: format!("check_svc_{i}"),
                            expect: Some("ok".to_string()),
                        }],
                        postcondition: format!("svc_{i}_healthy"),
                    }
                } else {
                    AtomKind::State {
                        subject: format!("svc:dyn_{i:03}"),
                        slot: format!("cfg_{}", i % 7),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!("val_{i}_{}", rng.hex(8))),
                    }
                };
                store
                    .assert_atom(AssertRequest::new(
                        space,
                        scope,
                        kind,
                        WitnessKind::ToolReceipt,
                    ))
                    .map_err(|e| format!("seed dynamic atom {i}: {e}"))?;
            }

            let mut prev_frame_id: Option<String> = None;
            let mut baseline_hash = String::new();
            let mut baseline_block = String::new();
            let mut baseline_epoch = 0u32;
            let mut baseline_pinned_count = 0usize;
            let mut interleaved_writes = 0usize;
            let mut interleaved_feedbacks = 0usize;
            let mut short_circuit_checks = 0usize;

            for turn in 1..=50usize {
                let target_scope = ScopeKey {
                    workspace: Some("main".to_string()),
                    repo: Some(format!("repo-{}", turn % 10)),
                    task: Some(format!("task-{}", turn % 12)),
                    session: None,
                };

                let mut req = CompileRequest::new(space);
                req.session_id = "g02-session".to_string();
                req.target_scope = target_scope.clone();
                req.query = format!("term_{} cfg_{} diag", turn % 20, turn % 7);
                req.active_symbols = vec![format!("svc:dyn_{:03}", (turn * 5) % 300)];
                req.budget_tokens = 2_400;
                req.prefix_ratio_milli = 450;
                req.prev_frame_id.clone_from(&prev_frame_id);

                let resp = store
                    .compile(req)
                    .map_err(|e| format!("turn {turn} compile failed: {e}"))?;

                if turn == 1 {
                    baseline_hash = resp.prefix_hash.clone();
                    baseline_block = resp.prefix_block.clone();
                    baseline_epoch = resp.epoch_num;
                    baseline_pinned_count = resp.pinned_prefix.len();
                    if baseline_pinned_count != 15 {
                        return Ok(GateOutcome::fail(
                            json!({ "pinned_count": baseline_pinned_count }),
                            format!(
                                "expected all 15 hard_pin invariants in Stratum 0, got {baseline_pinned_count}"
                            ),
                        ));
                    }
                } else {
                    if resp.prefix_hash != baseline_hash {
                        return Ok(GateOutcome::fail(
                            json!({
                                "turn": turn,
                                "expected_hash": baseline_hash,
                                "actual_hash": resp.prefix_hash,
                            }),
                            format!("prefix_hash drifted on turn {turn}"),
                        ));
                    }
                    if resp.prefix_block.as_bytes() != baseline_block.as_bytes() {
                        return Ok(GateOutcome::fail(
                            json!({ "turn": turn }),
                            format!("prefix_block bytes changed on turn {turn}"),
                        ));
                    }
                    if resp.epoch_num != baseline_epoch {
                        return Ok(GateOutcome::fail(
                            json!({
                                "turn": turn,
                                "expected_epoch": baseline_epoch,
                                "actual_epoch": resp.epoch_num,
                            }),
                            format!("epoch_num changed prematurely on turn {turn}"),
                        ));
                    }
                }

                if matches!(turn, 10 | 25 | 50) {
                    let mut sc_req = CompileRequest::new(space);
                    sc_req.session_id = "g02-session".to_string();
                    sc_req.target_scope = target_scope.clone();
                    sc_req.query = format!("short_circuit_turn_{turn}");
                    sc_req.budget_tokens = 2_400;
                    sc_req.prefix_ratio_milli = 450;
                    sc_req.prev_frame_id = Some(resp.frame_id.clone());
                    sc_req.known_prefix_hash = Some(baseline_hash.clone());

                    let sc_resp = store
                        .compile(sc_req)
                        .map_err(|e| format!("short-circuit compile turn {turn}: {e}"))?;
                    if !sc_resp.prefix_unchanged
                        || !sc_resp.prefix_block.is_empty()
                        || sc_resp.full_text.contains("[FROZEN_PREFIX]")
                        || sc_resp.prefix_hash != baseline_hash
                        || sc_resp.epoch_num != baseline_epoch
                    {
                        return Ok(GateOutcome::fail(
                            json!({
                                "turn": turn,
                                "prefix_unchanged": sc_resp.prefix_unchanged,
                                "prefix_block_len": sc_resp.prefix_block.len(),
                                "prefix_hash": sc_resp.prefix_hash,
                                "epoch_num": sc_resp.epoch_num,
                            }),
                            format!("known_prefix_hash short-circuit failed on turn {turn}"),
                        ));
                    }
                    short_circuit_checks += 1;
                }

                if turn % 2 == 0 {
                    store
                        .assert_atom(AssertRequest::new(
                            space,
                            target_scope.clone(),
                            AtomKind::State {
                                subject: format!("svc:live_turn_{turn:02}"),
                                slot: "state".to_string(),
                                cardinality: Cardinality::Single,
                                value: AtomValue::Literal(format!("live_val_{turn}")),
                            },
                            WitnessKind::ToolReceipt,
                        ))
                        .map_err(|e| format!("interleaved write turn {turn}: {e}"))?;
                    interleaved_writes += 1;
                }

                if turn % 3 == 0
                    && let Some((delta_id, _)) = resp.delta_exposed.first()
                {
                    store
                        .apply_feedback(FeedbackRequest {
                            frame_id: resp.frame_id.clone(),
                            cited_atoms: vec![delta_id.clone()],
                            verdict: OutcomeVerdict::VerifiedSuccess,
                            evidence_ref: format!("g02:turn:{turn}"),
                            actor_harness: "eval".to_string(),
                            actor_agent: "g02".to_string(),
                            session_id: "g02-session".to_string(),
                            now_ms: None,
                        })
                        .map_err(|e| format!("interleaved feedback turn {turn}: {e}"))?;
                    interleaved_feedbacks += 1;
                }

                prev_frame_id = Some(resp.frame_id);
            }

            let mut mutate_req = AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::Guard {
                    target: "inv:rule_00".to_string(),
                    polarity: GuardPolarity::Forbid,
                    rule: "invariant_check_00_MUTATED_V2".to_string(),
                    redirect: Some("use_safe_mode_0_v2".to_string()),
                    hard_pin: true,
                },
                WitnessKind::PrincipalDirective,
            );
            mutate_req.supersedes_id = Some(pinned_ids[0].clone());
            store
                .assert_atom(mutate_req)
                .map_err(|e| format!("supersede pinned invariant: {e}"))?;

            let mut after_mutate_req = CompileRequest::new(space);
            after_mutate_req.session_id = "g02-session".to_string();
            after_mutate_req.target_scope = ScopeKey {
                workspace: Some("main".to_string()),
                repo: Some("repo-0".to_string()),
                task: None,
                session: None,
            };
            after_mutate_req.budget_tokens = 2_400;
            after_mutate_req.prefix_ratio_milli = 450;
            after_mutate_req.prev_frame_id.clone_from(&prev_frame_id);

            let rebased1 = store
                .compile(after_mutate_req)
                .map_err(|e| format!("compile after pinned mutation: {e}"))?;

            let mut det_req = CompileRequest::new(space);
            det_req.target_scope = ScopeKey {
                workspace: Some("main".to_string()),
                repo: Some("repo-0".to_string()),
                task: None,
                session: None,
            };
            det_req.budget_tokens = 2_400;
            det_req.prefix_ratio_milli = 450;
            let det_resp = store
                .compile(det_req)
                .map_err(|e| format!("determinism compile: {e}"))?;

            if rebased1.epoch_num != baseline_epoch + 1
                || rebased1.prefix_hash == baseline_hash
                || rebased1.prefix_hash != det_resp.prefix_hash
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "baseline_epoch": baseline_epoch,
                        "rebased1_epoch": rebased1.epoch_num,
                        "baseline_hash": baseline_hash,
                        "rebased1_hash": rebased1.prefix_hash,
                        "det_hash": det_resp.prefix_hash,
                    }),
                    "pinned invariant mutation did not trigger deterministic epoch rebase",
                ));
            }

            store
                .assert_atom(AssertRequest::new(
                    space,
                    ScopeKey::global(),
                    AtomKind::Guard {
                        target: "inv:new_e3_emergency".to_string(),
                        polarity: GuardPolarity::Forbid,
                        rule: "never_disable_redaction_firewall".to_string(),
                        redirect: Some("keep_dual_redaction_on".to_string()),
                        hard_pin: true,
                    },
                    WitnessKind::PrincipalDirective,
                ))
                .map_err(|e| format!("assert new E3 hard_pin guard: {e}"))?;

            let mut after_new_e3_req = CompileRequest::new(space);
            after_new_e3_req.session_id = "g02-session".to_string();
            after_new_e3_req.target_scope = ScopeKey {
                workspace: Some("main".to_string()),
                repo: Some("repo-0".to_string()),
                task: None,
                session: None,
            };
            after_new_e3_req.budget_tokens = 2_400;
            after_new_e3_req.prefix_ratio_milli = 450;
            after_new_e3_req.prev_frame_id = Some(rebased1.frame_id.clone());

            let rebased2 = store
                .compile(after_new_e3_req)
                .map_err(|e| format!("compile after new E3 hard_pin: {e}"))?;

            if rebased2.epoch_num != rebased1.epoch_num + 1
                || rebased2.prefix_hash == rebased1.prefix_hash
                || !rebased2
                    .prefix_block
                    .contains("never_disable_redaction_firewall")
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "rebased1_epoch": rebased1.epoch_num,
                        "rebased2_epoch": rebased2.epoch_num,
                        "rebased1_hash": rebased1.prefix_hash,
                        "rebased2_hash": rebased2.prefix_hash,
                    }),
                    "adding new E3 hard_pin guard did not increment epoch and update prefix_hash",
                ));
            }

            let metrics = json!({
                "pinned_invariants": baseline_pinned_count,
                "dynamic_atoms_seeded": 300,
                "stable_turns": 50,
                "interleaved_writes": interleaved_writes,
                "interleaved_feedbacks": interleaved_feedbacks,
                "short_circuit_checks": short_circuit_checks,
                "baseline_epoch": baseline_epoch,
                "epoch_after_mutation": rebased1.epoch_num,
                "epoch_after_new_e3_hard_pin": rebased2.epoch_num,
                "baseline_prefix_hash": baseline_hash,
                "mutated_prefix_hash": rebased1.prefix_hash,
                "new_e3_prefix_hash": rebased2.prefix_hash,
            });

            Ok(GateOutcome::pass(
                metrics,
                "50 turns byte-identical prefix + short-circuit verified; pinned mutation & new E3 hard_pin triggered deterministic epoch rebases (1 -> 2 -> 3)",
            ))
        },
    )
}
