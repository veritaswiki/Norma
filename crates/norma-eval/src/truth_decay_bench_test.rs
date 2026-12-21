use super::*;
use crate::harness::FIXED_SEED;

#[test]
fn truth_decay_benchmark_all_five_metrics_pass_and_cleanup() {
    let report = run_truth_decay_benchmark(FIXED_SEED).expect("run truth decay benchmark");
    assert!(report.all_passed, "report failed: {report:?}");
    assert!(report.slot_supersession.passed);
    assert_eq!(report.slot_supersession.total_updates, 500);
    assert!((report.slot_supersession.accuracy - 1.0).abs() < f64::EPSILON);
    assert!(report.contested_fork.passed);
    assert!((report.contested_fork.capture_rate - 1.0).abs() < f64::EPSILON);
    assert!(report.echo_chamber.passed);
    assert!((report.echo_chamber.rejection_rate - 1.0).abs() < f64::EPSILON);
    assert!(report.file_digest_drift.passed);
    assert!((report.file_digest_drift.accuracy - 1.0).abs() < f64::EPSILON);
    assert!(report.reproducibility_latency.passed);
    assert_eq!(report.reproducibility_latency.llm_tokens_used, 0);
    assert!(report.reproducibility_latency.byte_exact_reproducible);

    let md = render_truth_decay_markdown(&report);
    assert!(md.contains("500-Update Slot Supersession"));
    assert!(md.contains("ContestedFork"));
    assert!(md.contains("Echo-Chamber"));
    assert!(md.contains("BLAKE3 FileDigest Drift"));
    assert!(md.contains("0-Token Latency"));
}
