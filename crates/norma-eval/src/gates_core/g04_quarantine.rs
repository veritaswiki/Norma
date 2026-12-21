use norma_store::NormaStore;

use crate::eval_json as json;

use crate::harness::{GateOutcome, GateResult, TempWorkDir, execute_gate};

use super::g04_feedback::{verify_attention_rent, verify_poison_circuit_breaker};
use super::g04_isolation::{verify_anti_laundering, verify_quarantine_isolation};

pub(super) enum PhaseResult<T> {
    Pass(T),
    Fail(GateOutcome),
}

#[must_use]
pub fn run_g04() -> GateResult {
    execute_gate(
        "G04",
        "Quarantine Isolation, Anti-Laundering (Anc_E0), Poison Circuit-Breaker & Attention-Rent",
        || {
            let dir = TempWorkDir::new("g04")?;
            let store = NormaStore::open_dir(dir.path()).map_err(|e| format!("open store: {e}"))?;

            let iso = match verify_quarantine_isolation(&store)? {
                PhaseResult::Pass(m) => m,
                PhaseResult::Fail(outcome) => return Ok(outcome),
            };
            let launder = match verify_anti_laundering(&store)? {
                PhaseResult::Pass(m) => m,
                PhaseResult::Fail(outcome) => return Ok(outcome),
            };
            let cb = match verify_poison_circuit_breaker(&store)? {
                PhaseResult::Pass(m) => m,
                PhaseResult::Fail(outcome) => return Ok(outcome),
            };
            let rent = match verify_attention_rent(&store)? {
                PhaseResult::Pass(m) => m,
                PhaseResult::Fail(outcome) => return Ok(outcome),
            };

            let metrics = json!({
                "quarantined_injected": iso.quarantined_injected,
                "quarantined_leaked_in_compile": iso.quarantined_leaked_in_compile,
                "status_quarantined_count": iso.status_quarantined_count,
                "same_session_laundering_blocked": launder.same_session_laundering_blocked,
                "shared_anc_e0_laundering_blocked": launder.shared_anc_e0_laundering_blocked,
                "disjoint_corroboration_tier": launder.disjoint_corroboration_tier,
                "circuit_breaker_tripped_round": cb.circuit_breaker_tripped_round,
                "e2_demoted_mu_milli": cb.e2_demoted_mu_milli,
                "e3_immune_after_10_contradictions": cb.e3_immune_after_10_contradictions,
                "attention_rent_beta_delta": rent.attention_rent_beta_delta,
                "attention_rent_ghost_exposures": rent.attention_rent_ghost_exposures,
                "hard_pin_e3_rent_exempt": rent.hard_pin_e3_rent_exempt,
            });

            Ok(GateOutcome::pass(
                metrics,
                "200 quarantined E0 isolated, same-session & shared-Anc_E0 laundering blocked, disjoint corroboration succeeded, E2 poison circuit-breaker & attention-rent verified",
            ))
        },
    )
}
