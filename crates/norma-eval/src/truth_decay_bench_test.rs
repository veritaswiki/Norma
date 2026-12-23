use super::*;
use crate::harness::{FIXED_SEED, OptionalLexiconImpact};
use norma_core::json::ToJson;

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

    assert!(report.correctness.all_passed);
    assert_eq!(report.correctness.checks.len(), 5);
    assert!(report.correctness.checks.iter().all(|c| {
        c.passed
            && !c.timing_sensitive
            && !c.requires_optional_lexicon_pack
            && c.optional_lexicon_pack_impact == OptionalLexiconImpact::None
    }));
    assert!(
        report
            .correctness
            .optional_lexicon_pack_required_checks
            .is_empty()
    );
    assert!(
        report
            .correctness
            .optional_lexicon_pack_affected_checks
            .is_empty()
    );
    assert!(report.correctness.reproducibility.byte_exact_reproducible);
    assert_eq!(
        report.correctness.reproducibility.run1_canonical_blake3,
        report.reproducibility_latency.run1_canonical_blake3
    );

    assert!(report.timing.hardware_dependent);
    assert_eq!(report.timing.probe_iterations, 400);
    assert_eq!(report.timing.recall_latency_us.count, 400);
    assert_eq!(report.timing.compile_latency_us.count, 400);

    assert_eq!(report.environment.norma_version, env!("CARGO_PKG_VERSION"));
    assert!(!report.environment.rustc.is_empty());
    assert!(!report.environment.target.is_empty());
    assert_eq!(report.environment.os, std::env::consts::OS);
    assert_eq!(report.environment.arch, std::env::consts::ARCH);
    assert!(report.environment.logical_cpus >= 1);

    let json_val = report.to_json();
    let root = json_val.as_object().expect("truth decay json object");
    for key in [
        "benchmark",
        "seed",
        "all_passed",
        "correctness",
        "timing",
        "environment",
        "slot_supersession",
        "contested_fork",
        "echo_chamber",
        "file_digest_drift",
        "reproducibility_latency",
    ] {
        assert!(root.contains_key(key), "missing top-level key '{key}'");
    }

    let corr = root
        .get("correctness")
        .and_then(|v| v.as_object())
        .expect("correctness object");
    assert!(corr.contains_key("checks"));
    assert!(corr.contains_key("optional_lexicon_pack_required_checks"));
    let repro = corr
        .get("reproducibility")
        .and_then(|v| v.as_object())
        .expect("correctness.reproducibility object");
    assert!(!repro.contains_key("recall_latency_us"));
    assert!(!repro.contains_key("compile_latency_us"));

    let timing = root
        .get("timing")
        .and_then(|v| v.as_object())
        .expect("timing object");
    assert!(timing.contains_key("recall_latency_us"));
    assert!(timing.contains_key("compile_latency_us"));
    assert!(timing.contains_key("total_duration_ms"));

    let env_obj = root
        .get("environment")
        .and_then(|v| v.as_object())
        .expect("environment object");
    for key in [
        "rustc",
        "target",
        "os",
        "arch",
        "logical_cpus",
        "optional_lexicon_pack_loaded",
    ] {
        assert!(env_obj.contains_key(key), "missing environment key '{key}'");
    }

    let md = render_truth_decay_markdown(&report);
    assert!(md.contains("500-Update Slot Supersession"));
    assert!(md.contains("ContestedFork"));
    assert!(md.contains("Echo-Chamber"));
    assert!(md.contains("BLAKE3 FileDigest Drift"));
    assert!(md.contains("0-Token Latency"));
    assert!(md.contains("Environment"));
}
