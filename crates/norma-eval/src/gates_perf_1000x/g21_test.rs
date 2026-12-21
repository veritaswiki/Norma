use super::kernel::{G21_NEEDLE_TOKEN, KernelAccuracyResult, build_synthetic_long_narrative};
use super::{
    BatchParityResult, ColdStartResult, WalHygieneResult, build_g21_metrics, evaluate_g21_outcome,
    median_f64, verify_storage_and_wal_hygiene,
};
use crate::gates_perf_1000x::EffectivenessPrerequisite;

fn sample_passing_pillars() -> (
    WalHygieneResult,
    ColdStartResult,
    BatchParityResult,
    KernelAccuracyResult,
) {
    (
        WalHygieneResult {
            passed: true,
            wal_bytes: 1024,
            wal_limit_bytes: 4 * 1024 * 1024,
            compression_ratio: 3.5,
            codec_roundtrip_ok: true,
            temp_cleanup_ok: true,
        },
        ColdStartResult {
            passed: true,
            median_ms: 0.75,
            limit_ms: 2.0,
            samples_ms: vec![0.7, 0.75, 0.8],
            field_image_present: true,
            target_found_all: true,
            lazy_isolation_ok: true,
            materialized_spaces: 1,
            total_spaces: 12,
            temp_cleanup_ok: true,
        },
        BatchParityResult {
            passed: true,
            atoms_inserted: 2_000,
            atoms_per_sec: 25_000.0,
            min_atoms_per_sec: 10_000.0,
            elapsed_ms: 80.0,
            delta_probes_matched: 8,
            delta_probes_total: 8,
            temp_cleanup_ok: true,
        },
        KernelAccuracyResult {
            passed: true,
            hop3_forward_ok: true,
            hop3_reverse_ok: true,
            knn_median_ms: 1.2,
            knn_accuracy_pct: 100.0,
            knn_exemplar_count: 8_000,
            folding_doc_bytes: 120_000,
            folding_tile_count: 42,
            folding_lossless_ok: true,
            folding_rank1_ok: true,
            date_single_ok: true,
            date_diff_days: 20,
            date_diff_ok: true,
            qualifier_mismatch_flagged: true,
            qualifier_match_clean: true,
            temp_cleanup_ok: true,
        },
    )
}

#[test]
fn median_f64_handles_empty_odd_even_and_unsorted() {
    assert_eq!(median_f64(&[]), 0.0);
    assert_eq!(median_f64(&[4.2]), 4.2);
    assert_eq!(median_f64(&[9.0, 1.0, 5.0]), 5.0);
    assert_eq!(median_f64(&[10.0, 2.0, 8.0, 4.0]), 6.0);
    assert_eq!(median_f64(&[3.0, 3.0, 3.0]), 3.0);
}

#[test]
fn synthetic_long_narrative_is_deterministic_with_single_needle() {
    let a = build_synthetic_long_narrative();
    let b = build_synthetic_long_narrative();
    assert_eq!(a, b);
    assert!(a.len() > 100_000);
    assert_eq!(a.matches(G21_NEEDLE_TOKEN).count(), 1);
    assert!(a.contains("# Chapter 01: Meridian Station Log"));
    assert!(a.contains("# Chapter 40: Meridian Station Log"));
}

#[test]
fn evaluate_g21_outcome_enforces_anti_gaming_prerequisite() {
    let (wal, cold, batch, kernel) = sample_passing_pillars();
    let failed_prereq = EffectivenessPrerequisite {
        all_passed: false,
        failed_gates: vec!["G14".to_string()],
    };
    let outcome = evaluate_g21_outcome(&failed_prereq, &wal, &cold, &batch, &kernel);
    assert!(!outcome.passed);
    assert!(outcome.detail.contains("ANTI-GAMING FAIL"));
    assert_eq!(
        outcome.metrics["effectiveness_prerequisite_passed"],
        norma_core::json::JsonValue::Bool(false)
    );
}

#[test]
fn evaluate_g21_outcome_fails_when_any_pillar_fails() {
    let (mut wal, cold, batch, kernel) = sample_passing_pillars();
    wal.passed = false;
    let ok_prereq = EffectivenessPrerequisite {
        all_passed: true,
        failed_gates: Vec::new(),
    };
    let outcome = evaluate_g21_outcome(&ok_prereq, &wal, &cold, &batch, &kernel);
    assert!(!outcome.passed);
    assert!(outcome.detail.contains("G21 pillar failure"));

    wal.passed = true;
    let ok_outcome = evaluate_g21_outcome(&ok_prereq, &wal, &cold, &batch, &kernel);
    assert!(ok_outcome.passed);
    let m = build_g21_metrics(&ok_prereq, &wal, &cold, &batch, &kernel);
    assert!(m.get("pillar_a_wal_hygiene").is_some());
    assert!(m.get("pillar_b_lazy_cold_start").is_some());
    assert!(m.get("pillar_c_batch_delta_parity").is_some());
    assert!(m.get("pillar_d_model_kernel").is_some());
}

#[test]
fn verify_storage_and_wal_hygiene_passes_and_cleans_temp_dir() {
    let res = verify_storage_and_wal_hygiene(42).expect("wal hygiene run");
    assert!(res.passed);
    assert!(res.codec_roundtrip_ok);
    assert!(res.temp_cleanup_ok);
    assert!(res.compression_ratio > 1.5);
}
