use std::sync::Arc;

use norma_core::json::JsonValue;
use norma_core::{AtomKind, GuardPolarity, MAX_COMPILE_BYTES, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, CompileRequest, NormaStore};

use crate::eval_json as json;

use super::g17_concurrent::{BaselineSnapshot, ConcurrentSummary, run_concurrent_phase};
use crate::corpus_loader::EvalCorpus;
use crate::harness::{
    DeterministicRng, GateOutcome, GateResult, execute_gate, verify_norm1_framing,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct BudgetStats {
    pub(super) calls: usize,
    pub(super) budget_overruns: usize,
    pub(super) byte_overruns: usize,
    pub(super) framing_errors: usize,
}

fn seed_pinned_guard(
    store: &NormaStore,
    target: String,
    rule: String,
    ctx: &str,
) -> Result<(), String> {
    store
        .assert_atom(AssertRequest::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::Guard {
                target,
                polarity: GuardPolarity::Require,
                rule,
                redirect: None,
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        ))
        .map(|_| ())
        .map_err(|e| format!("{ctx}: {e}"))
}

fn run_budget_matrix(store: &NormaStore, corpus: &EvalCorpus) -> Result<BudgetStats, String> {
    let queries: Vec<(&str, &str)> = if corpus.bench_queries.len() >= 20 {
        corpus
            .bench_queries
            .iter()
            .take(20)
            .map(|q| (q.space_id.as_str(), q.query.as_str()))
            .collect()
    } else {
        vec![("infra-lab", "Norma内核 127.0.0.1:19420"); 20]
    };
    let mut s = BudgetStats::default();
    for &(sp, q) in &queries {
        for &b in &[256u32, 512, 1_024, 1_500, 4_096] {
            s.calls += 1;
            let mut creq = CompileRequest::new(sp);
            creq.query = q.to_string();
            creq.budget_tokens = b;
            let cresp = store
                .compile(creq)
                .map_err(|e| format!("G17 budget compile b={b}: {e}"))?;
            s.budget_overruns +=
                usize::from(cresp.tokens_used > cresp.tokens_budget || cresp.tokens_used > b);
            s.byte_overruns += usize::from(cresp.full_text.len() > MAX_COMPILE_BYTES);
            s.framing_errors += usize::from(verify_norm1_framing(&cresp.full_text).is_err());
        }
    }
    Ok(s)
}

pub(super) fn evaluate_g17_outcome(
    b: BudgetStats,
    c: ConcurrentSummary,
    baseline_epoch: u32,
    post_rebase_epoch: u32,
    rebase_ok: bool,
    ce02_wire_ratchet: JsonValue,
) -> GateOutcome {
    let total_overruns = b.budget_overruns + c.session_budget_overruns;
    let sc_rate = if c.sc_attempted > 0 {
        c.sc_hits as f64 / c.sc_attempted as f64
    } else {
        0.0
    };
    let passed = total_overruns == 0
        && b.byte_overruns == 0
        && b.framing_errors == 0
        && c.drift_count == 0
        && c.spurious_epoch_bumps == 0
        && c.sc_attempted > 0
        && c.sc_hits == c.sc_attempted
        && c.session_errors == 0
        && c.bg_writer_errors == 0
        && c.bg_writes > 0
        && rebase_ok;
    let metrics = json!({
        "budget_matrix_calls": b.calls,
        "budget_overrun_count": total_overruns,
        "byte_overrun_count": b.byte_overruns,
        "framing_errors": b.framing_errors,
        "concurrent_sessions": c.num_sessions,
        "turns_per_session": c.turns_per_session,
        "total_turns": c.num_sessions * c.turns_per_session,
        "background_non_prefix_writes": c.bg_writes,
        "background_writer_errors": c.bg_writer_errors,
        "session_errors": c.session_errors,
        "baseline_epoch": baseline_epoch,
        "post_rebase_epoch": post_rebase_epoch,
        "prefix_byte_drift_within_epoch": c.drift_count,
        "spurious_epoch_bumps": c.spurious_epoch_bumps,
        "short_circuit_attempted": c.sc_attempted,
        "short_circuit_hits": c.sc_hits,
        "short_circuit_hit_rate": sc_rate,
        "legitimate_epoch_rebase_ok": rebase_ok,
        "ce02_wire_kv_prefix_ratchet": ce02_wire_ratchet,
    });
    if passed {
        GateOutcome::pass(
            metrics,
            format!(
                "{} budget checks (0 overruns), {}x{} concurrent turns under {} bg writes: 0 prefix byte drift, 100.0% short-circuit ({}/{}), epoch rebase {baseline_epoch}->{post_rebase_epoch} ok",
                b.calls,
                c.num_sessions,
                c.turns_per_session,
                c.bg_writes,
                c.sc_hits,
                c.sc_attempted
            ),
        )
    } else {
        GateOutcome::fail(
            metrics,
            format!(
                "G17 failed: overruns={total_overruns}, drift={}, bumps={}, sc={}/{}, rebase={rebase_ok}, bg_w={}",
                c.drift_count, c.spurious_epoch_bumps, c.sc_hits, c.sc_attempted, c.bg_writes
            ),
        )
    }
}

#[must_use]
pub fn run_g17(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G17",
        "Strict Token Budget Matrix & Concurrent Multi-Turn KV Prefix Stability (100%)",
        || {
            let store = corpus.store()?;
            let mut rng = DeterministicRng::new(corpus.config.seed ^ 0x1717_0000_0001);
            let pin_salt = rng.hex(6);
            for p in 0..3usize {
                seed_pinned_guard(
                    &store,
                    format!("inv:g17_pin_{p}_{pin_salt}"),
                    format!("g17_pinned_kv_invariant_{p}_{pin_salt}"),
                    &format!("G17 seed pinned guard #{p}"),
                )?;
            }
            let budget = run_budget_matrix(&store, corpus)?;
            let mut base_req = CompileRequest::new("infra-lab");
            base_req.query = "g17 baseline probe".to_string();
            base_req.budget_tokens = 1_500;
            let baseline = store
                .compile(base_req)
                .map_err(|e| format!("G17 baseline compile: {e}"))?;
            if baseline.prefix_block.is_empty() {
                return Ok(GateOutcome::fail(
                    json!({ "prefix_block_len": 0 }),
                    "G17 baseline prefix_block unexpectedly empty",
                ));
            }
            let baseline_frame_id = baseline.frame_id;
            let snapshot = BaselineSnapshot {
                epoch: baseline.epoch_num,
                prefix_hash: Arc::new(baseline.prefix_hash),
                prefix_block: Arc::new(baseline.prefix_block),
            };
            let concurrent = run_concurrent_phase(&store, &snapshot, rng.hex(6), 10, 20);
            let rebase_rule = format!("legitimate_stratum0_rebase_{pin_salt}");
            seed_pinned_guard(
                &store,
                format!("inv:g17_rebase_{pin_salt}"),
                rebase_rule.clone(),
                "G17 assert rebase guard",
            )?;
            let mut post_req = CompileRequest::new("infra-lab");
            post_req.query = "g17 post rebase probe".to_string();
            post_req.budget_tokens = 1_500;
            post_req.prev_frame_id = Some(baseline_frame_id);
            let post = store
                .compile(post_req)
                .map_err(|e| format!("G17 post rebase compile: {e}"))?;
            let rebase_ok = post.epoch_num == snapshot.epoch + 1
                && post.prefix_hash != *snapshot.prefix_hash
                && post.prefix_block.contains(&rebase_rule);
            let ce02 = super::ratchets::verify_ce02_wire_kv_prefix_ratchet(&store, "infra-lab")?;
            Ok(evaluate_g17_outcome(
                budget,
                concurrent,
                snapshot.epoch,
                post.epoch_num,
                rebase_ok,
                ce02,
            ))
        },
    )
}
