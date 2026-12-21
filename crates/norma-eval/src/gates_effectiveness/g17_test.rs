use crate::eval_json as json;

use super::g17::{BudgetStats, evaluate_g17_outcome};
use super::g17_concurrent::ConcurrentSummary;

fn healthy_parts() -> (BudgetStats, ConcurrentSummary) {
    (
        BudgetStats {
            calls: 100,
            budget_overruns: 0,
            byte_overruns: 0,
            framing_errors: 0,
        },
        ConcurrentSummary {
            num_sessions: 10,
            turns_per_session: 20,
            bg_writes: 15,
            bg_writer_errors: 0,
            drift_count: 0,
            spurious_epoch_bumps: 0,
            sc_attempted: 100,
            sc_hits: 100,
            session_errors: 0,
            session_budget_overruns: 0,
        },
    )
}

#[test]
fn evaluate_g17_outcome_passes_when_all_invariants_hold() {
    let (b, c) = healthy_parts();
    let out = evaluate_g17_outcome(b, c, 1, 2, true, json!({"ok": true}));
    assert!(out.passed);
    assert_eq!(out.metrics["short_circuit_hit_rate"], json!(1.0));
    assert_eq!(out.metrics["total_turns"], json!(200));
    assert!(out.detail.contains("epoch rebase 1->2 ok"));
}

#[test]
fn evaluate_g17_outcome_fails_on_every_adversarial_violation() {
    type Mutator = Box<dyn Fn(&mut BudgetStats, &mut ConcurrentSummary, &mut bool)>;
    let cases: Vec<(&str, Mutator)> = vec![
        ("budget_overrun", Box::new(|b, _, _| b.budget_overruns = 1)),
        (
            "session_overrun",
            Box::new(|_, c, _| c.session_budget_overruns = 1),
        ),
        ("byte_overrun", Box::new(|b, _, _| b.byte_overruns = 1)),
        ("framing_err", Box::new(|b, _, _| b.framing_errors = 1)),
        ("drift", Box::new(|_, c, _| c.drift_count = 1)),
        (
            "spurious_bump",
            Box::new(|_, c, _| c.spurious_epoch_bumps = 1),
        ),
        (
            "zero_sc_attempted",
            Box::new(|_, c, _| {
                c.sc_attempted = 0;
                c.sc_hits = 0;
            }),
        ),
        ("sc_miss", Box::new(|_, c, _| c.sc_hits = 99)),
        ("session_error", Box::new(|_, c, _| c.session_errors = 1)),
        (
            "bg_writer_error",
            Box::new(|_, c, _| c.bg_writer_errors = 1),
        ),
        ("zero_bg_writes", Box::new(|_, c, _| c.bg_writes = 0)),
        ("rebase_failed", Box::new(|_, _, r| *r = false)),
    ];

    for (name, mutate) in cases {
        let (mut b, mut c) = healthy_parts();
        let mut rebase_ok = true;
        mutate(&mut b, &mut c, &mut rebase_ok);
        let out = evaluate_g17_outcome(b, c, 1, 2, rebase_ok, json!({"ok": true}));
        assert!(!out.passed, "expected G17 fail for {name}");
        assert!(out.detail.starts_with("G17 failed:"), "detail for {name}");
    }
}
