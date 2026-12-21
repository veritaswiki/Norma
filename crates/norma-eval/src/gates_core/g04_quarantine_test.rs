use norma_store::NormaStore;

use crate::harness::TempWorkDir;

use super::g04_feedback::{verify_attention_rent, verify_poison_circuit_breaker};
use super::g04_isolation::{verify_anti_laundering, verify_quarantine_isolation};
use super::g04_quarantine::{PhaseResult, run_g04};

#[test]
fn run_g04_passes_with_complete_metric_schema() {
    let res = run_g04();
    assert!(res.passed, "G04 failed: {res:?}");
    assert_eq!(res.id, "G04");
    for key in [
        "quarantined_injected",
        "quarantined_leaked_in_compile",
        "status_quarantined_count",
        "same_session_laundering_blocked",
        "shared_anc_e0_laundering_blocked",
        "disjoint_corroboration_tier",
        "circuit_breaker_tripped_round",
        "e2_demoted_mu_milli",
        "e3_immune_after_10_contradictions",
        "attention_rent_beta_delta",
        "attention_rent_ghost_exposures",
        "hard_pin_e3_rent_exempt",
    ] {
        assert!(res.metrics.get(key).is_some(), "missing G04 metric {key}");
    }
    assert_eq!(res.metrics["quarantined_injected"].as_u64(), Some(200));
    assert_eq!(
        res.metrics["quarantined_leaked_in_compile"].as_u64(),
        Some(0)
    );
    assert_eq!(res.metrics["attention_rent_beta_delta"].as_u64(), Some(20));
    assert_eq!(
        res.metrics["attention_rent_ghost_exposures"].as_u64(),
        Some(1)
    );
    assert_eq!(res.metrics["hard_pin_e3_rent_exempt"].as_bool(), Some(true));
}

#[test]
fn g04_subphases_pass_independently_on_isolated_stores() -> Result<(), Box<dyn std::error::Error>> {
    let d1 = TempWorkDir::new("g04-t1")?;
    let s1 = NormaStore::open_dir(d1.path())?;
    assert!(matches!(
        verify_quarantine_isolation(&s1)?,
        PhaseResult::Pass(m) if m.quarantined_injected == 200 && m.quarantined_leaked_in_compile == 0
    ));

    let d2 = TempWorkDir::new("g04-t2")?;
    let s2 = NormaStore::open_dir(d2.path())?;
    assert!(matches!(
        verify_anti_laundering(&s2)?,
        PhaseResult::Pass(m) if m.same_session_laundering_blocked && m.shared_anc_e0_laundering_blocked
    ));

    let d3 = TempWorkDir::new("g04-t3")?;
    let s3 = NormaStore::open_dir(d3.path())?;
    assert!(matches!(
        verify_poison_circuit_breaker(&s3)?,
        PhaseResult::Pass(m) if m.circuit_breaker_tripped_round.is_some() && m.e3_immune_after_10_contradictions
    ));

    let d4 = TempWorkDir::new("g04-t4")?;
    let s4 = NormaStore::open_dir(d4.path())?;
    assert!(matches!(
        verify_attention_rent(&s4)?,
        PhaseResult::Pass(m) if m.attention_rent_beta_delta == 20 && m.hard_pin_e3_rent_exempt
    ));
    Ok(())
}
