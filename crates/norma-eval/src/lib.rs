#![forbid(unsafe_code)]

pub mod corpus_loader;
pub mod gates_bench;
pub mod gates_chaos;
pub mod gates_concurrency;
pub mod gates_core;
pub mod gates_crash;
pub mod gates_e2e_mcp;
pub mod gates_effectiveness;
pub mod gates_fs_backup;
pub mod gates_golden;
pub mod gates_math_beauty;
pub mod gates_perf_1000x;
pub mod gates_security;
pub mod harness;
pub mod public_bench;
pub mod public_bench_datasets;
pub mod truth_decay_bench;

use std::collections::BTreeMap;
use std::time::Instant;

pub use corpus_loader::{
    BaselineMetrics, CorpusMode, EvalCorpus, LatencyUsSummary, UltraStrictConfig,
    compute_latency_us_from_ns,
};
pub use gates_bench::run_g08;
pub use gates_chaos::run_g22;
pub use gates_concurrency::run_g05;
pub use gates_core::{run_g01, run_g02, run_g03, run_g04};
pub use gates_crash::run_g07;
pub use gates_e2e_mcp::run_g09;
pub use gates_effectiveness::{run_g11, run_g12, run_g13, run_g14, run_g15, run_g16, run_g17};
pub use gates_fs_backup::run_g10;
pub use gates_golden::run_g23;
pub use gates_math_beauty::run_g25;
pub use gates_perf_1000x::{EffectivenessPrerequisite, run_g18, run_g19, run_g20, run_g21};
pub use gates_security::run_g06;
pub use harness::{
    ChildGuard, DeterministicRng, EvalScorecard, EvalTraceRecord, EvalTrack, FIXED_SEED,
    GateOutcome, GateResult, LatencySummary, TempWorkDir, compute_latency_summary,
    export_traces_jsonl, gate_eval_track, locate_norma_binary, read_vm_rss_kib,
};
pub use public_bench::{
    CategoryBenchMetrics, Decision2CalibrationStats, PublicBenchArmReport,
    PublicBenchComparisonRow, PublicBenchConfig, PublicBenchReport, render_public_bench_markdown,
    run_public_bench, run_public_bench_in_dir,
};
pub use public_bench_datasets::{
    PublicBenchGoldEvidence, PublicBenchItem, PublicBenchSession, PublicBenchSplit,
    PublicBenchTurn, load_public_bench_split, resolve_public_bench_dir,
};
pub use truth_decay_bench::{
    TruthDecayReport, render_truth_decay_markdown, run_truth_decay_benchmark,
};

pub const ALL_GATE_IDS: [&str; 10] = [
    "G01", "G02", "G03", "G04", "G05", "G06", "G07", "G08", "G09", "G10",
];

pub const ULTRA_STRICT_GATE_IDS: [&str; 14] = [
    "G11", "G12", "G13", "G14", "G15", "G16", "G17", "G18", "G19", "G20", "G21", "G22", "G23",
    "G25",
];

pub const ALL_20_GATE_IDS: [&str; 24] = [
    "G01", "G02", "G03", "G04", "G05", "G06", "G07", "G08", "G09", "G10", "G11", "G12", "G13",
    "G14", "G15", "G16", "G17", "G18", "G19", "G20", "G21", "G22", "G23", "G25",
];

const EFFECTIVENESS_GATE_IDS: [&str; 7] = ["G11", "G12", "G13", "G14", "G15", "G16", "G17"];

pub fn run_gate_by_id(id: &str) -> Result<GateResult, String> {
    let norm = id.trim().to_ascii_uppercase();
    match norm.as_str() {
        "G01" => Ok(run_g01()),
        "G02" => Ok(run_g02()),
        "G03" => Ok(run_g03()),
        "G04" => Ok(run_g04()),
        "G05" => Ok(run_g05()),
        "G06" => Ok(run_g06()),
        "G07" => Ok(run_g07()),
        "G08" => Ok(run_g08()),
        "G09" => Ok(run_g09()),
        "G10" => Ok(run_g10()),
        "G22" => Ok(run_g22()),
        "G23" => Ok(run_g23()),
        "G25" => Ok(run_g25()),
        "G11" | "G12" | "G13" | "G14" | "G15" | "G16" | "G17" | "G18" | "G19" | "G20" | "G21" => {
            let card = run_gates_with_config(&[norm], &UltraStrictConfig::default())?;
            card.gates
                .into_iter()
                .next()
                .ok_or_else(|| "internal error: empty scorecard for single gate".to_string())
        }
        other => Err(format!(
            "unknown gate '{other}' (expected one of G01..=G25)"
        )),
    }
}

pub fn run_gates(gate_ids: &[String]) -> Result<EvalScorecard, String> {
    run_gates_with_config(gate_ids, &UltraStrictConfig::default())
}

pub fn run_gates_with_config(
    gate_ids: &[String],
    config: &UltraStrictConfig,
) -> Result<EvalScorecard, String> {
    if std::env::var_os(gates_perf_1000x::ENV_ISOLATED_MODE).is_some() {
        if let Some(out_os) = std::env::var_os(gates_bench::ENV_G08_OUT) {
            let t0 = Instant::now();
            let res = gates_bench::run_g08_to_isolated_out(std::path::Path::new(&out_os))?;
            let passed = res.passed;
            let total_duration_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
            return Ok(EvalScorecard {
                seed: format!("0x{:016X}", config.seed),
                norma_binary: String::new(),
                all_passed: passed,
                passed_count: usize::from(passed),
                total_count: 1,
                total_duration_ms,
                gates: vec![res],
            });
        }
        if let Some(spec_os) = std::env::var_os(gates_perf_1000x::ENV_G18_SPEC) {
            let out_os = std::env::var_os(gates_perf_1000x::ENV_G18_OUT);
            let t0 = Instant::now();
            let res = gates_perf_1000x::run_g18_from_isolated_spec(
                std::path::Path::new(&spec_os),
                out_os.as_deref().map(std::path::Path::new),
            )?;
            let passed = res.passed;
            let total_duration_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
            return Ok(EvalScorecard {
                seed: format!("0x{:016X}", config.seed),
                norma_binary: String::new(),
                all_passed: passed,
                passed_count: usize::from(passed),
                total_count: 1,
                total_duration_ms,
                gates: vec![res],
            });
        }
        if let Some(spec_os) = std::env::var_os(gates_perf_1000x::ENV_G20_SPEC) {
            let out_os = std::env::var_os(gates_perf_1000x::ENV_G20_OUT);
            let t0 = Instant::now();
            let res = gates_perf_1000x::run_g20_from_isolated_spec(
                std::path::Path::new(&spec_os),
                out_os.as_deref().map(std::path::Path::new),
            )?;
            let passed = res.passed;
            let total_duration_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
            return Ok(EvalScorecard {
                seed: format!("0x{:016X}", config.seed),
                norma_binary: String::new(),
                all_passed: passed,
                passed_count: usize::from(passed),
                total_count: 1,
                total_duration_ms,
                gates: vec![res],
            });
        }
        if let Some(spec_os) = std::env::var_os(gates_perf_1000x::ENV_G21_SPEC) {
            let out_os = std::env::var_os(gates_perf_1000x::ENV_G21_OUT);
            let t0 = Instant::now();
            let res = gates_perf_1000x::run_g21_from_isolated_spec(
                std::path::Path::new(&spec_os),
                out_os.as_deref().map(std::path::Path::new),
            )?;
            let passed = res.passed;
            let total_duration_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
            return Ok(EvalScorecard {
                seed: format!("0x{:016X}", config.seed),
                norma_binary: String::new(),
                all_passed: passed,
                passed_count: usize::from(passed),
                total_count: 1,
                total_duration_ms,
                gates: vec![res],
            });
        }
    }

    let norma_binary = locate_norma_binary()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));

    let normalized: Vec<String> = gate_ids
        .iter()
        .map(|id| id.trim().to_ascii_uppercase())
        .collect();

    for id in &normalized {
        if !ALL_20_GATE_IDS.contains(&id.as_str()) {
            return Err(format!("unknown gate '{id}' (expected one of G01..=G25)"));
        }
    }

    let needs_ultra = normalized.iter().any(|id| {
        matches!(
            id.as_str(),
            "G11" | "G12" | "G13" | "G14" | "G15" | "G16" | "G17" | "G18" | "G19" | "G20" | "G21"
        )
    });
    let needs_perf = normalized
        .iter()
        .any(|id| matches!(id.as_str(), "G18" | "G19" | "G20" | "G21"));

    let t0 = Instant::now();
    let mut gates: Vec<GateResult> = Vec::with_capacity(normalized.len());

    let mut ultra_corpus: Option<EvalCorpus> = None;
    let mut eff_results: BTreeMap<String, GateResult> = BTreeMap::new();
    let mut cached_prereq: Option<EffectivenessPrerequisite> = None;

    for (idx, id) in normalized.iter().enumerate() {
        match id.as_str() {
            "G01" => gates.push(run_g01()),
            "G02" => gates.push(run_g02()),
            "G03" => gates.push(run_g03()),
            "G04" => gates.push(run_g04()),
            "G05" => gates.push(run_g05()),
            "G06" => gates.push(run_g06()),
            "G07" => gates.push(run_g07()),
            "G08" => {
                if normalized.len() > 1
                    && std::env::var_os(gates_perf_1000x::ENV_ISOLATED_MODE).is_none()
                {
                    gates.push(gates_bench::run_g08_isolated());
                } else {
                    gates.push(run_g08());
                }
            }
            "G09" => gates.push(run_g09()),
            "G10" => gates.push(run_g10()),
            "G22" => gates.push(run_g22()),
            "G23" => gates.push(run_g23()),
            "G25" => gates.push(run_g25()),
            "G11" | "G12" | "G13" | "G14" | "G15" | "G16" | "G17" => {
                if ultra_corpus.is_none() && needs_ultra {
                    ultra_corpus = Some(EvalCorpus::prepare(config.clone())?);
                }
                let Some(ref corpus) = ultra_corpus else {
                    return Err("internal error: ultra_corpus not initialized".to_string());
                };
                let res = if let Some(prev) = eff_results.get(id) {
                    prev.clone()
                } else {
                    let r = run_effectiveness_gate(id, corpus)?;
                    eff_results.insert(id.clone(), r.clone());
                    r
                };
                gates.push(res);
            }
            "G18" | "G19" | "G20" | "G21" => {
                if ultra_corpus.is_none() && needs_ultra {
                    ultra_corpus = Some(EvalCorpus::prepare(config.clone())?);
                }
                if cached_prereq.is_none() && needs_perf {
                    let Some(ref corpus) = ultra_corpus else {
                        return Err("internal error: ultra_corpus not initialized".to_string());
                    };
                    for eff_id in EFFECTIVENESS_GATE_IDS {
                        if !eff_results.contains_key(eff_id) {
                            let r = run_effectiveness_gate(eff_id, corpus)?;
                            eff_results.insert(eff_id.to_string(), r);
                        }
                    }
                    let all_eff: Vec<GateResult> = EFFECTIVENESS_GATE_IDS
                        .iter()
                        .filter_map(|k| eff_results.get(*k).cloned())
                        .collect();
                    cached_prereq = Some(EffectivenessPrerequisite::from_results(&all_eff));
                }
                let prereq = cached_prereq.as_ref().ok_or_else(|| {
                    "internal error: effectiveness prerequisite missing".to_string()
                })?;
                let res = match id.as_str() {
                    "G18" => {
                        let Some(ref corpus) = ultra_corpus else {
                            return Err("internal error: ultra_corpus not initialized".to_string());
                        };
                        run_g18(corpus, prereq)
                    }
                    "G19" => {
                        let Some(ref corpus) = ultra_corpus else {
                            return Err("internal error: ultra_corpus not initialized".to_string());
                        };
                        run_g19(corpus, prereq)
                    }
                    "G20" => {
                        let (g20_seed, g20_v010) = {
                            let Some(ref corpus) = ultra_corpus else {
                                return Err(
                                    "internal error: ultra_corpus not initialized".to_string()
                                );
                            };
                            (corpus.config.seed, corpus.baselines.v010_seed_atoms_per_sec)
                        };
                        let more_corpus_gates = normalized[idx + 1..].iter().any(|next_id| {
                            matches!(
                                next_id.as_str(),
                                "G11"
                                    | "G12"
                                    | "G13"
                                    | "G14"
                                    | "G15"
                                    | "G16"
                                    | "G17"
                                    | "G18"
                                    | "G19"
                            )
                        });
                        if !more_corpus_gates {
                            ultra_corpus = None;
                        }
                        gates_perf_1000x::run_g20_with_params(g20_seed, g20_v010, prereq)
                    }
                    "G21" => {
                        let g21_seed = ultra_corpus.as_ref().map_or(config.seed, |c| c.config.seed);
                        if normalized.len() > 1
                            && std::env::var_os(gates_perf_1000x::ENV_ISOLATED_MODE).is_none()
                        {
                            gates_perf_1000x::run_g21_isolated(g21_seed, prereq)
                        } else {
                            gates_perf_1000x::run_g21_with_seed(g21_seed, prereq)
                        }
                    }
                    _ => return Err(format!("unexpected perf gate '{id}'")),
                };
                gates.push(res);
            }
            other => {
                return Err(format!(
                    "unknown gate '{other}' (expected one of G01..=G25)"
                ));
            }
        }
    }

    let total_duration_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
    let passed_count = gates.iter().filter(|g| g.passed).count();
    let total_count = gates.len();
    let all_passed = passed_count == total_count && total_count > 0;

    Ok(EvalScorecard {
        seed: format!("0x{:016X}", config.seed),
        norma_binary,
        all_passed,
        passed_count,
        total_count,
        total_duration_ms,
        gates,
    })
}

fn run_effectiveness_gate(id: &str, corpus: &EvalCorpus) -> Result<GateResult, String> {
    match id {
        "G11" => Ok(run_g11(corpus)),
        "G12" => Ok(run_g12(corpus)),
        "G13" => Ok(run_g13(corpus)),
        "G14" => Ok(run_g14(corpus)),
        "G15" => Ok(run_g15(corpus)),
        "G16" => Ok(run_g16(corpus)),
        "G17" => Ok(run_g17(corpus)),
        other => Err(format!("not an effectiveness gate: '{other}'")),
    }
}

pub fn run_all_gates() -> Result<EvalScorecard, String> {
    let ids: Vec<String> = ALL_GATE_IDS.iter().map(|s| (*s).to_string()).collect();
    run_gates(&ids)
}

pub fn run_ultra_strict(config: &UltraStrictConfig) -> Result<EvalScorecard, String> {
    let ids: Vec<String> = ULTRA_STRICT_GATE_IDS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    run_gates_with_config(&ids, config)
}

pub fn run_all_20(config: &UltraStrictConfig) -> Result<EvalScorecard, String> {
    let ids: Vec<String> = ALL_20_GATE_IDS.iter().map(|s| (*s).to_string()).collect();
    run_gates_with_config(&ids, config)
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::RwLock;

    use super::*;
    use norma_core::json::ToJson;

    static GATE_BENCH_LOCK: RwLock<()> = RwLock::new(());

    fn assert_gate_passes(res: GateResult) {
        let json_str = norma_core::json::to_json_pretty(&res.to_json());
        assert!(
            res.passed,
            "Gate {} ({}) FAILED: {}\nMetrics:\n{}",
            res.id, res.name, res.detail, json_str
        );
    }

    #[test]
    fn g01_hard_token_budget_enforcement() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g01());
    }

    #[test]
    fn g02_kv_cache_prefix_stability_and_sound_epoch_rebase() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g02());
    }

    #[test]
    fn g03_stale_state_non_resurrection_and_dag_acyclicity() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g03());
    }

    #[test]
    fn g04_quarantine_anti_laundering_circuit_breaker_and_attention_rent() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g04());
    }

    #[test]
    fn g05_concurrent_multi_agent_write_safety_contested_and_cas() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g05());
    }

    #[test]
    fn g06_secret_and_pii_zero_leakage_and_zero_benign_false_positives() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g06());
    }

    #[test]
    fn g07_crash_sigkill_rollback_and_projection_parity() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g07());
    }

    #[test]
    fn g08_latency_and_memory_gate_10k_records() {
        if std::env::var_os(gates_perf_1000x::ENV_ISOLATED_MODE).is_some()
            && let Some(out_os) = std::env::var_os(gates_bench::ENV_G08_OUT)
        {
            let _ = gates_bench::run_g08_to_isolated_out(std::path::Path::new(&out_os))
                .expect("run isolated G08 worker");
            return;
        }
        if std::env::var_os("NORMA_G08_ISOLATED").is_some() {
            assert_gate_passes(run_g08());
            return;
        }

        let _exclusive = GATE_BENCH_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let exe = std::env::current_exe().expect("locate current test executable");
        let output = Command::new(exe)
            .arg("--exact")
            .arg("tests::g08_latency_and_memory_gate_10k_records")
            .arg("--nocapture")
            .env("NORMA_G08_ISOLATED", "1")
            .output()
            .expect("spawn isolated G08 test subprocess");

        assert!(
            output.status.success(),
            "Isolated G08 test failed (status={}):\nSTDOUT:\n{}\nSTDERR:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn g09_live_spawned_mcp_e2e_stdio_http_and_security_probes() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g09());
    }

    #[test]
    fn g10_fs_permissions_and_atomic_backup_restore_roundtrip() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g10());
    }

    #[test]
    fn g22_chaos_fuzz_crash_linearizability() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g22());
    }

    #[test]
    fn g23_golden_vectors_and_ssot() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_gate_passes(run_g23());
    }

    #[test]
    fn g25_math_physics_beauty_gate() {
        const ENV_ISO: &str = "NORMA_G25_ISOLATED";
        const EXACT: &str = "tests::g25_math_physics_beauty_gate";
        const RECEIPT: &str = "g25-isolated-executed";
        if std::env::var_os(ENV_ISO).is_some() {
            assert!(gates_math_beauty::compute_rss_delta_kib(None, Some(1)).is_err());
            assert!(gates_math_beauty::compute_rss_delta_kib(Some(1), None).is_err());
            assert_eq!(
                gates_math_beauty::compute_rss_delta_kib(Some(100), Some(112)),
                Ok(12)
            );
            assert_gate_passes(run_g25());
            eprintln!("{RECEIPT}");
            return;
        }
        let _exclusive = GATE_BENCH_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let exe = std::env::current_exe().expect("locate test exe");
        let out = Command::new(&exe)
            .args(["--exact", EXACT, "--test-threads=1", "--nocapture"])
            .env(ENV_ISO, "1")
            .env_remove(gates_perf_1000x::ENV_ISOLATED_MODE)
            .env_remove("NORMA_G08_ISOLATED")
            .env_remove("NORMA_G11_G20_ISOLATED")
            .output()
            .expect("spawn isolated G25 subprocess");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stderr.lines().any(|line| line == RECEIPT),
            "Isolated G25 failed (status={}):\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}",
            out.status
        );
    }

    #[test]
    fn g11_to_g17_ultra_strict_effectiveness_and_hygiene_gates() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = EFFECTIVENESS_GATE_IDS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let card = run_gates_with_config(&ids, &UltraStrictConfig::default()).expect("run G11-G17");
        for g in card.gates {
            assert_gate_passes(g);
        }
    }

    #[test]
    fn g11_to_g20_ultra_strict_full_suite_isolated() {
        if std::env::var_os(gates_perf_1000x::ENV_ISOLATED_MODE).is_some() {
            if let Some(spec_os) = std::env::var_os(gates_perf_1000x::ENV_G18_SPEC) {
                let out_os = std::env::var_os(gates_perf_1000x::ENV_G18_OUT);
                let _ = gates_perf_1000x::run_g18_from_isolated_spec(
                    std::path::Path::new(&spec_os),
                    out_os.as_deref().map(std::path::Path::new),
                )
                .expect("run isolated G18 worker");
                return;
            }
            if let Some(spec_os) = std::env::var_os(gates_perf_1000x::ENV_G20_SPEC) {
                let out_os = std::env::var_os(gates_perf_1000x::ENV_G20_OUT);
                let _ = gates_perf_1000x::run_g20_from_isolated_spec(
                    std::path::Path::new(&spec_os),
                    out_os.as_deref().map(std::path::Path::new),
                )
                .expect("run isolated G20 worker");
                return;
            }
            if let Some(spec_os) = std::env::var_os(gates_perf_1000x::ENV_G21_SPEC) {
                let out_os = std::env::var_os(gates_perf_1000x::ENV_G21_OUT);
                let _ = gates_perf_1000x::run_g21_from_isolated_spec(
                    std::path::Path::new(&spec_os),
                    out_os.as_deref().map(std::path::Path::new),
                )
                .expect("run isolated G21 worker");
                return;
            }
        }

        if std::env::var_os("NORMA_G11_G20_ISOLATED").is_some() {
            let card = run_ultra_strict(&UltraStrictConfig::default())
                .expect("run ultra-strict G11-G20 suite");
            for g in card.gates {
                assert_gate_passes(g);
            }
            return;
        }

        let _exclusive = GATE_BENCH_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let exe = std::env::current_exe().expect("locate current test executable");
        let output = Command::new(exe)
            .arg("--exact")
            .arg("tests::g11_to_g20_ultra_strict_full_suite_isolated")
            .arg("--nocapture")
            .env("NORMA_G11_G20_ISOLATED", "1")
            .output()
            .expect("spawn isolated G11-G20 test subprocess");

        assert!(
            output.status.success(),
            "Isolated G11-G20 suite failed (status={}):\nSTDOUT:\n{}\nSTDERR:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn anti_gaming_effectiveness_prerequisite_coupling_and_baseline_loader() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());

        let fake_results = vec![
            GateResult {
                track: EvalTrack::Capability,
                id: "G11".to_string(),
                name: "exact".to_string(),
                passed: true,
                duration_ms: 1,
                metrics: eval_json!({}),
                detail: "ok".to_string(),
            },
            GateResult {
                track: EvalTrack::Capability,
                id: "G14".to_string(),
                name: "supersession".to_string(),
                passed: false,
                duration_ms: 1,
                metrics: eval_json!({}),
                detail: "simulated fail".to_string(),
            },
        ];
        let prereq = EffectivenessPrerequisite::from_results(&fake_results);
        assert!(!prereq.all_passed);
        assert_eq!(prereq.failed_gates, vec!["G14".to_string()]);

        let b = BaselineMetrics::load(&[]).expect("load default baselines");
        assert!((b.nmem_default_p50_ms - 1496.89).abs() < 0.01);
        assert!((b.ov_find_p50_ms - 113.93).abs() < 0.01);
        assert!((b.ov_recall_p50_ms - 205.85).abs() < 0.01);
        assert!((b.ov_search_p50_ms - 608.60).abs() < 0.01);
        assert!((b.v010_t1_compile_p50_us - 681.0).abs() < 0.01);
        assert!((b.v010_t32_compile_p50_us - 5390.0).abs() < 0.01);
    }

    #[test]
    fn real_db_mode_clones_readonly_and_never_mutates_source_db() {
        let _guard = GATE_BENCH_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let src_dir = TempWorkDir::new("src-ro-check").expect("create source tempdir");
        {
            let store = norma_store::NormaStore::open_dir(src_dir.path()).expect("open source db");
            store
                .assert_atom(norma_store::AssertRequest::new(
                    "infra-lab",
                    norma_core::ScopeKey::global(),
                    norma_core::AtomKind::State {
                        subject: "svc:norma_ro".to_string(),
                        slot: "listen".to_string(),
                        cardinality: norma_core::Cardinality::Single,
                        value: norma_core::AtomValue::Literal(
                            "海镜台节点监听 127.0.0.1:19420 路径 /srv/fixture/Workspaces/norma/Cargo.toml".to_string(),
                        ),
                    },
                    norma_core::WitnessKind::ToolReceipt,
                ))
                .expect("seed source atom");
        }

        let db_file = src_dir.path().join(norma_store::config::NMG1_SEGMENT_FILE);
        let before_bytes = std::fs::read(&db_file).expect("read source db before");
        let before_hash = blake3::hash(&before_bytes);

        let cfg = UltraStrictConfig {
            db_path: Some(src_dir.path().to_path_buf()),
            baseline_json: Vec::new(),
            seed: FIXED_SEED ^ 0x55AA,
        };
        let ids: Vec<String> = ["G11", "G12", "G13", "G14", "G15", "G17"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let card = run_gates_with_config(&ids, &cfg).expect("run gates on --db clone");
        assert!(
            card.all_passed,
            "expected G11-G15+G17 to pass on --db clone: {:?}",
            card.gates
                .iter()
                .filter(|g| !g.passed)
                .map(|g| (&g.id, &g.detail))
                .collect::<Vec<_>>()
        );

        let after_bytes = std::fs::read(&db_file).expect("read source db after");
        let after_hash = blake3::hash(&after_bytes);
        assert_eq!(
            before_hash, after_hash,
            "source --db file was mutated by norma-eval!"
        );
    }

    #[test]
    fn eval_track_and_export_traces_jsonl_redact_and_classify() {
        assert_eq!(gate_eval_track("G01"), EvalTrack::Regression);
        assert_eq!(gate_eval_track("G11"), EvalTrack::Capability);
        assert_eq!(gate_eval_track("G18"), EvalTrack::Regression);

        let card = EvalScorecard {
            seed: "0x1".to_string(),
            norma_binary: "norma".to_string(),
            all_passed: false,
            passed_count: 1,
            total_count: 2,
            total_duration_ms: 15,
            gates: vec![
                GateResult {
                    track: gate_eval_track("G01"),
                    id: "G01".to_string(),
                    name: "budget".to_string(),
                    passed: true,
                    duration_ms: 5,
                    metrics: eval_json!({}),
                    detail: "ok".to_string(),
                },
                GateResult {
                    track: gate_eval_track("G14"),
                    id: "G14".to_string(),
                    name: "supersession".to_string(),
                    passed: false,
                    duration_ms: 10,
                    metrics: eval_json!({ "error": format!("failed with {}{}", "sk_live_", "FAKEKEY9999999999999999") }),
                    detail: format!("failed with {}{}", "sk_live_", "FAKEKEY9999999999999999")
                        .to_string(),
                },
            ],
        };

        let tmp = norma_store::TempDirGuard::new("eval-trace-test").expect("tempdir");
        let trace_path = tmp.path().join("traces.jsonl");
        let count = export_traces_jsonl(&card, &trace_path).expect("export jsonl");
        assert_eq!(count, 2);

        let raw = std::fs::read_to_string(&trace_path).expect("read jsonl");
        assert!(!raw.contains(concat!("sk_live_", "FAKEKEY9999999999999999")));
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 2);

        let first: EvalTraceRecord =
            norma_core::json::from_json_str(lines[0]).expect("parse first trace");
        assert_eq!(first.gate_id, "G01");
        assert_eq!(first.track, EvalTrack::Regression);
        assert!(first.pass);
        assert!(first.failure_mode.is_none());

        let second: EvalTraceRecord =
            norma_core::json::from_json_str(lines[1]).expect("parse second trace");
        assert_eq!(second.gate_id, "G14");
        assert_eq!(second.track, EvalTrack::Capability);
        assert!(!second.pass);
        assert!(second.failure_mode.is_some());
    }
}
