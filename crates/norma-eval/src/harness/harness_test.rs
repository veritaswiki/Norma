use std::fs;
use std::process::Command;

use norma_core::json::from_json_str;

use crate::eval_json;

use super::{
    ChildGuard, DeterministicRng, EvalScorecard, EvalTraceRecord, EvalTrack, FIXED_SEED,
    GateOutcome, TempWorkDir, compute_latency_summary, contains_subslice, execute_gate,
    export_traces_jsonl, gate_eval_track, verify_norm1_framing,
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
fn export_traces_jsonl_redacts_dynamic_secret_canary() {
    let mut rng = DeterministicRng::new(FIXED_SEED ^ 0x55AA);
    let canary = format!("ghp_{}", rng.alnum(36));
    let dir = TempWorkDir::new("trace-test").expect("tempdir");
    let out_path = dir.path().join("nested").join("traces.jsonl");

    let g_fail = execute_gate("G06", "sec", || {
        Err(format!("leaked credential {canary} in trace"))
    });
    let card = EvalScorecard {
        seed: format!("0x{FIXED_SEED:016X}"),
        norma_binary: "norma".to_string(),
        all_passed: false,
        passed_count: 0,
        total_count: 1,
        total_duration_ms: 1,
        gates: vec![g_fail],
    };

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
