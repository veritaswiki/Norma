use std::fs;
use std::process::Command;

use norma_core::json::{FromJson, ToJson, from_json_str, to_json_string};

use crate::eval_json;

use super::{
    ChildGuard, DeterministicRng, EvalEnvironment, EvalScorecard, EvalTraceRecord, EvalTrack,
    FIXED_SEED, GateOutcome, OptionalLexiconImpact, TempWorkDir, compute_latency_summary,
    contains_subslice, execute_gate, export_traces_jsonl, gate_eval_track, gate_metadata,
    verify_norm1_framing,
};

#[test]
fn gate_eval_track_and_execute_gate_boundaries() {
    assert_eq!(gate_eval_track(" g11 "), EvalTrack::Capability);
    assert_eq!(gate_eval_track("G17"), EvalTrack::Capability);
    assert_eq!(gate_eval_track("G01"), EvalTrack::Regression);
    assert_eq!(gate_eval_track("G18"), EvalTrack::Regression);

    let pass_res = execute_gate("G12", "cap", || {
        Ok(GateOutcome::pass(eval_json!({"ok": 1}), "good"))
    });
    assert!(pass_res.passed);
    assert_eq!(pass_res.track, EvalTrack::Capability);

    let err_res = execute_gate("G04", "reg", || Err("boom".to_string()));
    assert!(!err_res.passed);
    assert_eq!(err_res.track, EvalTrack::Regression);
    assert_eq!(
        err_res.metrics.get("error").and_then(|v| v.as_str()),
        Some("boom")
    );
}

#[test]
fn debug_summary_omits_evaluation_paths() {
    use crate::corpus_loader::{BaselineMetrics, UltraStrictConfig};
    let config = UltraStrictConfig {
        db_path: Some("private-db".into()),
        baseline_json: vec!["private-baseline".into()],
        ..Default::default()
    };
    let baselines = BaselineMetrics {
        loaded_files: vec!["private-metrics".into()],
        ..Default::default()
    };
    assert!(!format!("{config:#?} {baselines:?}").contains("private-"));
    assert!(to_json_string(&baselines.to_json()).contains("private-metrics"));
}

#[test]
fn export_traces_jsonl_redacts_dynamic_secret_canary() {
    let mut rng = DeterministicRng::new(FIXED_SEED ^ 0x55AA);
    let canary = format!("ghp_{}", rng.alnum(36));
    let dir = TempWorkDir::new("trace-test").expect("tempdir");
    let out_path = dir.path().join("nested").join("traces.jsonl");

    let g_fail = execute_gate("G06", "sec", || {
        Err(format!("leaked credential {canary} in trace"))
    });
    let card = EvalScorecard::from_gates(format!("0x{FIXED_SEED:016X}"), "norma", 1, vec![g_fail]);
    assert!(!format!("{card:?}").contains(&canary));

    let written = export_traces_jsonl(&card, &out_path).expect("export traces");
    assert_eq!(written, 1);
    let raw = fs::read_to_string(&out_path).expect("read traces");
    assert!(!raw.contains(&canary));
    let parsed: EvalTraceRecord = from_json_str(raw.trim()).expect("parse trace jsonl");
    assert_eq!(parsed.gate_id, "G06");
    assert!(!parsed.pass);
    assert!(parsed.failure_mode.is_some());
}

#[test]
fn deterministic_rng_zero_seed_and_boundary_inputs() {
    let mut r1 = DeterministicRng::new(0);
    let mut r2 = DeterministicRng::new(0);
    assert_eq!(r1.next_u64(), r2.next_u64());
    assert_eq!(r1.next_usize(0), 0);
    assert_eq!(r1.next_usize(1), 0);
    assert_eq!(r1.next_range(5, 5), 5);
    assert_eq!(r1.next_range(9, 3), 9);
    assert!(r1.chars_from(&[], 12).is_empty());
    assert_eq!(r1.hex(8).len(), 8);
    assert_eq!(*r1.pick(&[42usize]), 42usize);
}

#[test]
fn latency_summary_subslice_and_norm1_framing_boundaries() {
    let empty = compute_latency_summary(&mut []);
    assert_eq!(empty.count, 0);
    assert_eq!(empty.max_ms, 0.0);

    let mut samples = [10_000u64, 1_000, 5_000, 2_000];
    let summary = compute_latency_summary(&mut samples);
    assert_eq!(summary.count, 4);
    assert_eq!(summary.max_ms, 10.0);
    assert!(summary.p50_ms <= summary.p95_ms && summary.p95_ms <= summary.p99_ms);

    assert!(contains_subslice(b"abc", b""));
    assert!(!contains_subslice(b"ab", b"abc"));
    assert!(contains_subslice(b"hello world", b"world"));

    assert!(verify_norm1_framing("").is_err());
    assert!(verify_norm1_framing("=== BAD ===").is_err());
    let valid = "=== NORM/1 prefix_hash=b3:abc epoch=1 cut_seq=2 tok=3 ===\n[FROZEN_PREFIX]\n[/FROZEN_PREFIX]\n[SCOPED_DELTA]\n[/SCOPED_DELTA]\n[LAZY_HANDLES]\n[/LAZY_HANDLES]\n";
    assert!(verify_norm1_framing(valid).is_ok());

    let unbalanced = "=== NORM/1 prefix_hash=b3:abc epoch=1 cut_seq=2 tok=3 ===\n[FROZEN_PREFIX]\n[SCOPED_DELTA]\n[/SCOPED_DELTA]\n";
    assert!(verify_norm1_framing(unbalanced).is_err());
}

#[test]
fn temp_work_dir_and_child_guard_double_consume() {
    let dir = TempWorkDir::new("perm-test").expect("tempdir");
    assert!(dir.path().is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.path()).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    let child = Command::new("true").spawn().expect("spawn true");
    let mut guard = ChildGuard::new(child);
    assert!(guard.child_mut().is_some());
    assert!(guard.sigkill_and_wait().is_ok());
    assert!(guard.sigkill_and_wait().is_err());
}

#[test]
fn scorecard_decouples_correctness_timing_environment_and_lexicon_annotations() {
    assert!(!gate_metadata("G01").timing_sensitive);
    assert!(gate_metadata("G08").timing_sensitive);
    assert!(gate_metadata("G18").timing_sensitive);
    assert_eq!(
        gate_metadata("G12").optional_lexicon_pack_impact,
        OptionalLexiconImpact::OptionalExpansion
    );
    assert!(!gate_metadata("G12").requires_optional_lexicon_pack);
    assert_eq!(
        gate_metadata("G01").optional_lexicon_pack_impact,
        OptionalLexiconImpact::None
    );

    let g01 = execute_gate("G01", "budget", || {
        Ok(GateOutcome::pass(eval_json!({}), "ok"))
    });
    let g12 = execute_gate("G12", "bilingual", || {
        Ok(GateOutcome::pass(eval_json!({}), "ok"))
    });
    let g08 = execute_gate("G08", "latency", || {
        Ok(GateOutcome::fail(eval_json!({"p99_ms": 15.0}), "slow host"))
    });

    let card = EvalScorecard::from_gates(
        format!("0x{FIXED_SEED:016X}"),
        "norma",
        42,
        vec![g01, g12, g08],
    );

    assert!(!card.all_passed);
    assert_eq!(card.passed_count, 2);
    assert_eq!(card.total_count, 3);
    assert!(card.correctness.all_passed);
    assert_eq!(card.correctness.passed_count, 2);
    assert_eq!(card.correctness.total_count, 2);
    assert_eq!(card.correctness.gate_ids, vec!["G01", "G12"]);
    assert!(card.correctness.failed_gate_ids.is_empty());
    assert!(
        card.correctness
            .optional_lexicon_pack_required_gates
            .is_empty()
    );
    assert_eq!(
        card.correctness.optional_lexicon_pack_affected_gates,
        vec!["G12"]
    );

    assert!(card.timing.has_timing_sensitive_gates);
    assert!(!card.timing.all_passed);
    assert_eq!(card.timing.passed_count, 0);
    assert_eq!(card.timing.total_count, 1);
    assert_eq!(card.timing.timing_sensitive_gate_ids, vec!["G08"]);
    assert_eq!(card.timing.failed_gate_ids, vec!["G08"]);
    assert_eq!(card.timing.total_duration_ms, 42);
    assert_eq!(card.timing.per_gate_duration_ms.len(), 3);

    assert!(!card.environment.rustc.is_empty());
    assert!(!card.environment.target.is_empty());
    assert_eq!(card.environment.os, std::env::consts::OS);
    assert_eq!(card.environment.arch, std::env::consts::ARCH);
    assert!(card.environment.logical_cpus >= 1);

    let json_val = card.to_json();
    let json_obj = json_val.as_object().expect("scorecard json object");
    for key in [
        "seed",
        "norma_binary",
        "all_passed",
        "passed_count",
        "total_count",
        "total_duration_ms",
        "correctness",
        "timing",
        "environment",
        "gates",
    ] {
        assert!(json_obj.contains_key(key), "missing top-level key '{key}'");
    }

    let roundtrip = EvalScorecard::from_json(&json_val).expect("roundtrip EvalScorecard");
    assert_eq!(roundtrip.correctness, card.correctness);
    assert_eq!(roundtrip.timing, card.timing);
    assert_eq!(roundtrip.environment, card.environment);

    let legacy_gate = eval_json!({
        "track": "regression",
        "id": "G01",
        "name": "budget",
        "passed": true,
        "duration_ms": 7u64,
        "metrics": {},
        "detail": "ok"
    });
    let legacy_json = eval_json!({
        "seed": "0x1",
        "norma_binary": "norma",
        "all_passed": true,
        "passed_count": 1usize,
        "total_count": 1usize,
        "total_duration_ms": 7u64,
        "gates": [legacy_gate]
    });
    let parsed_legacy: EvalScorecard =
        from_json_str(&to_json_string(&legacy_json)).expect("parse legacy scorecard JSON");
    assert!(parsed_legacy.correctness.all_passed);
    assert_eq!(parsed_legacy.correctness.gate_ids, vec!["G01"]);
    assert!(!parsed_legacy.timing.has_timing_sensitive_gates);
    assert_eq!(parsed_legacy.environment, EvalEnvironment::current());
}
