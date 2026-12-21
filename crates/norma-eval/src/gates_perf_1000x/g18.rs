use std::fs;
use std::path::Path;
use std::time::Instant;

use norma_core::fxhash::FxHashMap;
use norma_core::json::{ToJson, from_json_str, to_json_string};
use norma_store::{
    CompileRequest, DurabilityMode, NormaStore, RecallRequest, StoreConfig, ensure_file_0600,
};

use super::*;
use crate::corpus_loader::{EvalCorpus, compute_latency_us_from_ns};
use crate::eval_json as json;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, execute_gate, read_vm_rss_kib};

#[must_use]
pub fn run_g18(corpus: &EvalCorpus, prereq: &EffectivenessPrerequisite) -> GateResult {
    let queries: Vec<IsolatedBenchQuery> = effective_bench_queries(corpus)
        .iter()
        .map(IsolatedBenchQuery::from)
        .collect();
    let spec = IsolatedG18Spec {
        work_dir: corpus.work_dir.path().to_path_buf(),
        corpus_mode_label: corpus.mode.label().to_string(),
        queries,
        baselines: corpus.baselines.clone(),
        seed: corpus.config.seed,
        prereq: prereq.clone(),
    };

    corpus.close_store();

    if std::env::var_os(ENV_ISOLATED_MODE).is_some() {
        return run_g18_single_store_direct(&spec);
    }

    match spawn_isolated_worker("G18", "g18-ipc", ENV_G18_SPEC, ENV_G18_OUT, &spec) {
        Ok(res) => res,
        Err(err) => GateResult {
            track: crate::harness::EvalTrack::Regression,
            id: "G18".to_string(),
            name: "Cold & Warm Latency (us), RSS & historical thresholds".to_string(),
            passed: false,
            duration_ms: 0,
            metrics: json!({ "error": err }),
            detail: format!("G18 isolated subprocess error: {err}"),
        },
    }
}

pub(crate) fn run_g18_from_isolated_spec(
    spec_path: &Path,
    out_path: Option<&Path>,
) -> Result<GateResult, String> {
    let raw = fs::read_to_string(spec_path)
        .map_err(|e| format!("read isolated G18 spec '{}': {e}", spec_path.display()))?;
    let spec: IsolatedG18Spec = from_json_str(&raw)
        .map_err(|e| format!("parse isolated G18 spec '{}': {e}", spec_path.display()))?;
    let res = run_g18_single_store_direct(&spec);
    if let Some(out) = out_path {
        let encoded = to_json_string(&res.to_json());
        fs::write(out, encoded)
            .map_err(|e| format!("write isolated G18 result '{}': {e}", out.display()))?;
        let _ = ensure_file_0600(out);
    }
    Ok(res)
}

fn run_g18_single_store_direct(spec: &IsolatedG18Spec) -> GateResult {
    execute_gate(
        "G18",
        "Cold & Warm Latency (us), RSS & historical thresholds",
        || {
            let queries = &spec.queries;
            let prereq = &spec.prereq;
            if queries.is_empty() {
                return Ok(GateOutcome::fail(
                    json!({ "bench_queries": 0 }),
                    "G18 requires non-empty held-out bench_queries",
                ));
            }

            let cold_t0 = Instant::now();
            let store = NormaStore::open(
                StoreConfig::new(&spec.work_dir)
                    .with_durability(DurabilityMode::Normal)
                    .with_read_pool_size(2),
            )
            .map_err(|e| format!("G18 cold NormaStore::open: {e}"))?;
            let cold_open_us = cold_t0.elapsed().as_nanos() as f64 / 1_000.0;

            let first_q = &queries[0];
            let cold_r0 = Instant::now();
            let mut r_first = RecallRequest::new(&first_q.space_id, &first_q.query);
            r_first.target_scope = first_q.scope.clone();
            r_first.limit = 20;
            let _ = store
                .recall(&r_first)
                .map_err(|e| format!("G18 cold first recall: {e}"))?;
            let cold_first_recall_us = cold_r0.elapsed().as_nanos() as f64 / 1_000.0;

            let cold_c0 = Instant::now();
            let mut c_first = CompileRequest::new(&first_q.space_id);
            c_first.target_scope = first_q.scope.clone();
            c_first.query = first_q.query.clone();
            c_first.budget_tokens = 1_500;
            let _ = store
                .compile(c_first)
                .map_err(|e| format!("G18 cold first compile: {e}"))?;
            let cold_first_compile_us = cold_c0.elapsed().as_nanos() as f64 / 1_000.0;
            let cold_total_ms = (cold_open_us + cold_first_recall_us) / 1_000.0;

            let snap_stats = store
                .snapshot_stats()
                .map_err(|e| format!("G18 snapshot_stats: {e}"))?;
            let cold_limit_ms: f64 = if snap_stats.total_active_atoms <= 15_000 {
                250.0
            } else {
                (250.0 + (snap_stats.total_active_atoms as f64 / 1_000.0) * 12.0).min(1_000.0)
            };

            for i in 0..100usize {
                let q = &queries[i % queries.len()];
                let mut req = RecallRequest::new(&q.space_id, &q.query);
                req.target_scope = q.scope.clone();
                req.limit = 10;
                let _ = store
                    .recall(&req)
                    .map_err(|e| format!("G18 recall warmup #{i}: {e}"))?;
            }
            let n_samples: usize = 5_000;
            let mut recall_ns = Vec::with_capacity(n_samples);
            let mut recall_by_cat: FxHashMap<&str, Vec<u64>> = FxHashMap::default();
            for i in 0..n_samples {
                let q = &queries[i % queries.len()];
                let mut req = RecallRequest::new(&q.space_id, &q.query);
                req.target_scope = q.scope.clone();
                req.limit = 10;
                let t0 = Instant::now();
                let resp = store
                    .recall(&req)
                    .map_err(|e| format!("G18 warm recall #{i}: {e}"))?;
                let elapsed = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
                std::hint::black_box(&resp.hits);
                recall_ns.push(elapsed);
                recall_by_cat
                    .entry(q.category.as_str())
                    .or_default()
                    .push(elapsed);
            }
            let recall_summary = compute_latency_us_from_ns(&mut recall_ns);
            drop(recall_ns);
            let mut by_category_recall_p50_us: FxHashMap<String, f64> = FxHashMap::default();
            for (cat, mut samples) in recall_by_cat {
                let s = compute_latency_us_from_ns(&mut samples);
                by_category_recall_p50_us.insert(cat.to_string(), s.p50_us);
            }

            let rss_before_kib = read_vm_rss_kib().unwrap_or(0);
            for i in 0..100_000usize {
                let q = &queries[i % queries.len()];
                let mut req = RecallRequest::new(&q.space_id, &q.query);
                req.target_scope = q.scope.clone();
                req.limit = 10;
                let resp = store
                    .recall(&req)
                    .map_err(|e| format!("G18 rss leak loop #{i}: {e}"))?;
                std::hint::black_box(resp.hits.len());
            }
            let rss_after_100k_kib = read_vm_rss_kib().unwrap_or(0);
            let rss_before_mib = rss_before_kib as f64 / 1024.0;
            let rss_after_100k_mib = rss_after_100k_kib as f64 / 1024.0;
            let rss_growth_pct = if rss_before_kib > 0 && rss_after_100k_kib > rss_before_kib {
                ((rss_after_100k_kib - rss_before_kib) as f64 / rss_before_kib as f64) * 100.0
            } else {
                0.0
            };

            let mut scope_prefix_hashes: FxHashMap<(String, String), String> = FxHashMap::default();
            for q in queries {
                let key = (q.space_id.clone(), q.scope.canonical_str());
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    scope_prefix_hashes.entry(key)
                {
                    let mut creq = CompileRequest::new(&q.space_id);
                    creq.target_scope = q.scope.clone();
                    creq.query = q.query.clone();
                    creq.budget_tokens = 1_500;
                    let resp = store
                        .compile(creq)
                        .map_err(|e| format!("G18 resolve prefix_hash: {e}"))?;
                    entry.insert(resp.prefix_hash);
                }
            }

            for i in 0..100usize {
                let q = &queries[i % queries.len()];
                let mut req = CompileRequest::new(&q.space_id);
                req.target_scope = q.scope.clone();
                req.query = q.query.clone();
                req.budget_tokens = 1_500;
                let _ = store
                    .compile(req)
                    .map_err(|e| format!("G18 compile warmup #{i}: {e}"))?;
            }
            let mut compile_ns = Vec::with_capacity(n_samples);
            for i in 0..n_samples {
                let q = &queries[i % queries.len()];
                let mut req = CompileRequest::new(&q.space_id);
                req.target_scope = q.scope.clone();
                req.query = q.query.clone();
                req.budget_tokens = 1_500;
                let t0 = Instant::now();
                let resp = store
                    .compile(req)
                    .map_err(|e| format!("G18 warm compile #{i}: {e}"))?;
                let elapsed = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
                std::hint::black_box(&resp.full_text);
                compile_ns.push(elapsed);
            }
            let compile_summary = compute_latency_us_from_ns(&mut compile_ns);
            drop(compile_ns);

            let sc_hashes: Vec<Option<String>> = queries
                .iter()
                .map(|q| {
                    scope_prefix_hashes
                        .get(&(q.space_id.clone(), q.scope.canonical_str()))
                        .cloned()
                })
                .collect();

            for i in 0..100usize {
                let idx = i % queries.len();
                let q = &queries[idx];
                let mut req = CompileRequest::new(&q.space_id);
                req.target_scope = q.scope.clone();
                req.query = q.query.clone();
                req.budget_tokens = 1_500;
                req.known_prefix_hash = sc_hashes[idx].clone();
                let _ = store
                    .compile(req)
                    .map_err(|e| format!("G18 sc warmup #{i}: {e}"))?;
            }
            let mut sc_ns = Vec::with_capacity(n_samples);
            let mut sc_unchanged_hits: usize = 0;
            for i in 0..n_samples {
                let idx = i % queries.len();
                let q = &queries[idx];
                let mut req = CompileRequest::new(&q.space_id);
                req.target_scope = q.scope.clone();
                req.query = q.query.clone();
                req.budget_tokens = 1_500;
                req.known_prefix_hash = sc_hashes[idx].clone();
                let t0 = Instant::now();
                let resp = store
                    .compile(req)
                    .map_err(|e| format!("G18 sc compile #{i}: {e}"))?;
                let elapsed = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
                if resp.prefix_unchanged {
                    sc_unchanged_hits += 1;
                }
                std::hint::black_box(&resp.full_text);
                sc_ns.push(elapsed);
            }
            let sc_summary = compute_latency_us_from_ns(&mut sc_ns);
            drop(sc_ns);

            let mut rng = DeterministicRng::new(spec.seed ^ 0x1818_0000_0001);
            let pert_n = 200usize;
            let mut base_pert_ns = Vec::with_capacity(pert_n);
            let mut nonce_pert_ns = Vec::with_capacity(pert_n);
            let mut pert_accuracy_hits: usize = 0;

            for i in 0..pert_n {
                let q = &queries[i % queries.len()];
                let mut r_base = RecallRequest::new(&q.space_id, &q.query);
                r_base.target_scope = q.scope.clone();
                r_base.limit = 20;
                let t0 = Instant::now();
                let resp_base = store
                    .recall(&r_base)
                    .map_err(|e| format!("G18 base pert #{i}: {e}"))?;
                base_pert_ns.push(u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX));

                let nonce_q = format!("{} [{}]", q.query, rng.hex(8));
                let mut r_nonce = RecallRequest::new(&q.space_id, &nonce_q);
                r_nonce.target_scope = q.scope.clone();
                r_nonce.limit = 20;
                let t1 = Instant::now();
                let resp_nonce = store
                    .recall(&r_nonce)
                    .map_err(|e| format!("G18 nonce pert #{i}: {e}"))?;
                nonce_pert_ns.push(u64::try_from(t1.elapsed().as_nanos()).unwrap_or(u64::MAX));

                let exp_low = q.expected_substring.to_lowercase();
                let base_ok = !exp_low.is_empty()
                    && resp_base
                        .hits
                        .iter()
                        .any(|h| h.clause.to_lowercase().contains(&exp_low));
                let nonce_ok = !exp_low.is_empty()
                    && resp_nonce
                        .hits
                        .iter()
                        .any(|h| h.clause.to_lowercase().contains(&exp_low));
                if base_ok && nonce_ok {
                    pert_accuracy_hits += 1;
                }
            }
            let base_pert_sum = compute_latency_us_from_ns(&mut base_pert_ns);
            let nonce_pert_sum = compute_latency_us_from_ns(&mut nonce_pert_ns);
            let pert_latency_ratio = if base_pert_sum.p50_us > 0.0 {
                nonce_pert_sum.p50_us / base_pert_sum.p50_us
            } else {
                1.0
            };

            let rss_end_kib = read_vm_rss_kib().unwrap_or(0);
            let peak_rss_kib = rss_after_100k_kib.max(rss_end_kib);
            let rss_end_mib = rss_end_kib as f64 / 1024.0;
            let rss_peak_mib = peak_rss_kib as f64 / 1024.0;

            let b = &spec.baselines;
            let recall_p50 = recall_summary.p50_us.max(0.001);
            let compile_p50 = compile_summary.p50_us.max(0.001);
            let sc_p50 = sc_summary.p50_us.max(0.001);

            let nmem_p50_us = b.nmem_default_p50_ms * 1_000.0;
            let ov_find_p50_us = b.ov_find_p50_ms * 1_000.0;
            let ov_recall_p50_us = b.ov_recall_p50_ms * 1_000.0;
            let ov_search_p50_us = b.ov_search_p50_ms * 1_000.0;

            let speedup_recall_vs_nmem = nmem_p50_us / recall_p50;
            let speedup_compile_vs_nmem = nmem_p50_us / compile_p50;
            let speedup_sc_vs_nmem = nmem_p50_us / sc_p50;
            let speedup_recall_vs_ov_find = ov_find_p50_us / recall_p50;
            let speedup_recall_vs_ov_recall = ov_recall_p50_us / recall_p50;
            let speedup_recall_vs_ov_search = ov_search_p50_us / recall_p50;
            let speedup_compile_vs_ov_find = ov_find_p50_us / compile_p50;
            let speedup_compile_vs_ov_recall = ov_recall_p50_us / compile_p50;
            let speedup_compile_vs_ov_search = ov_search_p50_us / compile_p50;
            let speedup_recall_vs_v010_t1 = b.v010_t1_compile_p50_us / recall_p50;
            let speedup_compile_vs_v010_t1 = b.v010_t1_compile_p50_us / compile_p50;
            let speedup_compile_vs_v010_t32 = b.v010_t32_compile_p50_us / compile_p50;
            let speedup_compile_vs_v010_g08 = b.v010_g08_compile_p50_us / compile_p50;

            let perf_ok = recall_summary.p50_us <= G18_RECALL_P50_LIMIT_US
                && recall_summary.p99_us <= G18_RECALL_P99_LIMIT_US
                && compile_summary.p50_us <= G18_COMPILE_P50_LIMIT_US
                && compile_summary.p99_us <= G18_COMPILE_P99_LIMIT_US
                && sc_summary.p50_us <= G18_SHORT_CIRCUIT_P50_LIMIT_US
                && sc_summary.p99_us <= G18_SHORT_CIRCUIT_P99_LIMIT_US
                && sc_unchanged_hits == n_samples
                && cold_total_ms <= cold_limit_ms
                && speedup_recall_vs_ov_find >= G18_SPEEDUP_LEGACY_MIN
                && speedup_compile_vs_ov_find >= G18_SPEEDUP_LEGACY_MIN
                && speedup_compile_vs_nmem >= G18_SPEEDUP_LEGACY_MIN
                && rss_peak_mib <= G18_RSS_LIMIT_MIB
                && rss_growth_pct < G18_RSS_LEAK_GROWTH_MAX_PCT
                && pert_accuracy_hits == pert_n;

            let passed = prereq.all_passed && perf_ok;

            let metrics = json!({
                "effectiveness_prerequisite_passed": prereq.all_passed,
                "failed_effectiveness_gates": prereq.failed_gates,
                "corpus_mode": spec.corpus_mode_label,
                "active_atoms_indexed": snap_stats.total_active_atoms,
                "blobs_indexed": snap_stats.total_blobs_indexed,
                "cold_open_us": cold_open_us,
                "cold_first_recall_us": cold_first_recall_us,
                "cold_first_compile_us": cold_first_compile_us,
                "cold_open_plus_first_query_ms": cold_total_ms,
                "cold_limit_ms": cold_limit_ms,
                "warm_mem_recall_us": recall_summary,
                "warm_mem_recall_by_category_p50_us": by_category_recall_p50_us,
                "warm_mem_compile_full_us": compile_summary,
                "warm_mem_compile_short_circuit_us": sc_summary,
                "short_circuit_unchanged_hits": sc_unchanged_hits,
                "perturbation_checked": pert_n,
                "perturbation_accuracy_hits": pert_accuracy_hits,
                "perturbation_base_p50_us": base_pert_sum.p50_us,
                "perturbation_nonce_p50_us": nonce_pert_sum.p50_us,
                "perturbation_latency_ratio": pert_latency_ratio,
                "vm_rss_before_100k_mib": rss_before_mib,
                "vm_rss_after_100k_mib": rss_after_100k_mib,
                "vm_rss_after_100k_kib": rss_after_100k_kib,
                "vm_rss_after_all_g18_mib": rss_end_mib,
                "vm_rss_peak_mib": rss_peak_mib,
                "rss_growth_100k_pct": rss_growth_pct,
                "baselines_loaded": b.loaded_files,
                "baseline_source": (if b.loaded_files.is_empty() {
                    "embedded_historical_constants"
                } else {
                    "external_json_with_embedded_defaults"
                }),
                "speedup_vs_legacy": {
                    "recall_vs_nowledge_mem_p50": speedup_recall_vs_nmem,
                    "compile_vs_nowledge_mem_p50": speedup_compile_vs_nmem,
                    "short_circuit_vs_nowledge_mem_p50": speedup_sc_vs_nmem,
                    "recall_vs_legacy_find_p50": speedup_recall_vs_ov_find,
                    "recall_vs_legacy_recall_p50": speedup_recall_vs_ov_recall,
                    "recall_vs_legacy_search_p50": speedup_recall_vs_ov_search,
                    "compile_vs_legacy_find_p50": speedup_compile_vs_ov_find,
                    "compile_vs_legacy_recall_p50": speedup_compile_vs_ov_recall,
                    "compile_vs_legacy_search_p50": speedup_compile_vs_ov_search,
                },
                "speedup_vs_v010": {
                    "recall_vs_v010_t1_p50": speedup_recall_vs_v010_t1,
                    "compile_vs_v010_t1_p50": speedup_compile_vs_v010_t1,
                    "compile_vs_v010_t32_p50": speedup_compile_vs_v010_t32,
                    "compile_vs_v010_g08_p50": speedup_compile_vs_v010_g08,
                },
            });

            if !prereq.all_passed {
                return Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "ANTI-GAMING FAIL: G11-G17 prerequisite failed ({:?}) — G18 speed metrics invalidated",
                        prereq.failed_gates
                    ),
                ));
            }

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "cold={cold_total_ms:.1}ms; recall p50={:.1}us/p99={:.1}us; compile p50={:.1}us/p99={:.1}us; sc p50={:.1}us; VmRSS={rss_peak_mib:.2}MiB (growth={rss_growth_pct:.2}%); ratios use offline reference values",
                        recall_summary.p50_us,
                        recall_summary.p99_us,
                        compile_summary.p50_us,
                        compile_summary.p99_us,
                        sc_summary.p50_us
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G18 threshold breach: cold={cold_total_ms:.1}ms (lim {cold_limit_ms:.1}ms), recall p50={:.1}us/p99={:.1}us, compile p50={:.1}us/p99={:.1}us, sc p50={:.1}us/p99={:.1}us, VmRSS={rss_peak_mib:.2}MiB (growth={rss_growth_pct:.2}%), pert={pert_accuracy_hits}/{pert_n}",
                        recall_summary.p50_us,
                        recall_summary.p99_us,
                        compile_summary.p50_us,
                        compile_summary.p99_us,
                        sc_summary.p50_us,
                        sc_summary.p99_us
                    ),
                ))
            }
        },
    )
}
