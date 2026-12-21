use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use norma_core::fxhash::FxHashMap;
use norma_core::json::{JsonValue, ToJson};
use norma_core::{AtomKind, AtomValue, Cardinality, LifecycleState, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, CompileRequest, NormaStore, RecallRequest};

use super::*;
use crate::corpus_loader::{BenchQuery, EvalCorpus, LatencyUsSummary, compute_latency_us_from_ns};
use crate::eval_json as json;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, execute_gate};

#[derive(Clone, Debug)]
struct TierMetrics {
    threads: usize,
    ops: u64,
    elapsed_ms: f64,
    qps: f64,
    scaling_vs_t1: f64,
    efficiency: f64,
    latency_us: LatencyUsSummary,
    writer_ops: usize,
    writer_wps: f64,
    reader_errors: usize,
    writer_errors: usize,
    torn_reads: usize,
}

impl ToJson for TierMetrics {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("threads".into(), self.threads.to_json());
        m.insert("ops".into(), self.ops.to_json());
        m.insert("elapsed_ms".into(), self.elapsed_ms.to_json());
        m.insert("qps".into(), self.qps.to_json());
        m.insert("scaling_vs_t1".into(), self.scaling_vs_t1.to_json());
        m.insert("efficiency".into(), self.efficiency.to_json());
        m.insert("latency_us".into(), self.latency_us.to_json());
        m.insert("writer_ops".into(), self.writer_ops.to_json());
        m.insert("writer_wps".into(), self.writer_wps.to_json());
        m.insert("reader_errors".into(), self.reader_errors.to_json());
        m.insert("writer_errors".into(), self.writer_errors.to_json());
        m.insert("torn_reads".into(), self.torn_reads.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Copy)]
enum ConcurrentOpKind {
    Recall,
    Compile,
}

fn run_concurrent_tier(
    store: &Arc<NormaStore>,
    queries: &Arc<Vec<BenchQuery>>,
    threads: usize,
    op_kind: ConcurrentOpKind,
    t1_qps: Option<f64>,
    seed: u64,
) -> TierMetrics {
    let min_ops: u64 = 10_000;
    let min_window = Duration::from_millis(350);

    let barrier = Arc::new(Barrier::new(threads + 2));
    let stop = Arc::new(AtomicBool::new(false));
    let total_ops = Arc::new(AtomicU64::new(0));
    let reader_errors = Arc::new(AtomicUsize::new(0));
    let torn_reads = Arc::new(AtomicUsize::new(0));
    let writer_ops = Arc::new(AtomicUsize::new(0));
    let writer_errors = Arc::new(AtomicUsize::new(0));

    let writer_handle = {
        let st = Arc::clone(store);
        let bar = Arc::clone(&barrier);
        let stop = Arc::clone(&stop);
        let w_ops = Arc::clone(&writer_ops);
        let w_errs = Arc::clone(&writer_errors);
        thread::spawn(move || {
            bar.wait();
            let mut idx = 0usize;
            while !stop.load(Ordering::Acquire) {
                let req = AssertRequest::new(
                    "infra-lab",
                    ScopeKey {
                        workspace: Some("ws-g19-live".to_string()),
                        repo: None,
                        task: Some(format!("t{}", idx % 16)),
                        session: None,
                    },
                    AtomKind::State {
                        subject: format!("g19:live_{}", idx % 64),
                        slot: "counter".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Int(i64::try_from(idx).unwrap_or(0)),
                    },
                    WitnessKind::ToolReceipt,
                );
                match st.assert_atom(req) {
                    Ok(_) => {
                        w_ops.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        w_errs.fetch_add(1, Ordering::Relaxed);
                    }
                }
                idx += 1;
                if stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(8));
            }
        })
    };

    let sample_stride: u64 = match threads {
        1 => 1,
        4 => 2,
        8 => 4,
        16 => 8,
        _ => 12,
    };

    let mut handles = Vec::with_capacity(threads);
    for tid in 0..threads {
        let st = Arc::clone(store);
        let qs = Arc::clone(queries);
        let bar = Arc::clone(&barrier);
        let stop = Arc::clone(&stop);
        let ops_ctr = Arc::clone(&total_ops);
        let r_errs = Arc::clone(&reader_errors);
        let torn = Arc::clone(&torn_reads);

        handles.push(thread::spawn(move || {
            let mut local_samples: Vec<u64> = Vec::with_capacity(4_096);
            let mut last_seq_by_space: FxHashMap<String, u64> = FxHashMap::default();
            let mut rng = DeterministicRng::new(seed ^ ((tid as u64 + 1) * 0x9E37_79B9_7F4A_7C15));
            let qlen = qs.len();

            for w in 0..16usize {
                let q = &qs[(tid + w) % qlen];
                match op_kind {
                    ConcurrentOpKind::Recall => {
                        let mut r = RecallRequest::new(&q.space_id, &q.query);
                        r.target_scope = q.scope.clone();
                        r.limit = 10;
                        let _ = st.recall(&r);
                    }
                    ConcurrentOpKind::Compile => {
                        let mut c = CompileRequest::new(&q.space_id);
                        c.target_scope = q.scope.clone();
                        c.query = q.query.clone();
                        c.budget_tokens = 1_500;
                        let _ = st.compile(c);
                    }
                }
            }

            bar.wait();
            let mut local_ops: u64 = 0;
            let mut idx = rng.next_usize(qlen);

            while !stop.load(Ordering::Acquire) {
                let q = &qs[idx];
                idx += 1;
                if idx >= qlen {
                    idx = 0;
                }

                let take_sample =
                    local_ops.is_multiple_of(sample_stride) && local_samples.len() < 8_192;
                let t0 = if take_sample {
                    Some(Instant::now())
                } else {
                    None
                };

                match op_kind {
                    ConcurrentOpKind::Recall => {
                        let mut r = RecallRequest::new(&q.space_id, &q.query);
                        r.target_scope = q.scope.clone();
                        r.limit = 10;
                        match st.recall(&r) {
                            Ok(resp) => {
                                let last_seq =
                                    last_seq_by_space.entry(q.space_id.clone()).or_insert(0);
                                if resp.snapshot_seq < *last_seq {
                                    torn.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    *last_seq = resp.snapshot_seq;
                                }
                                for h in &resp.hits {
                                    if h.atom.space_id != q.space_id
                                        || !matches!(
                                            h.atom.status,
                                            LifecycleState::Active | LifecycleState::Contested
                                        )
                                    {
                                        torn.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                            Err(_) => {
                                r_errs.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    ConcurrentOpKind::Compile => {
                        let mut c = CompileRequest::new(&q.space_id);
                        c.target_scope = q.scope.clone();
                        c.query = q.query.clone();
                        c.budget_tokens = 1_500;
                        match st.compile(c) {
                            Ok(resp) => {
                                let last_seq =
                                    last_seq_by_space.entry(q.space_id.clone()).or_insert(0);
                                if resp.snapshot_seq < *last_seq
                                    || resp.tokens_used > resp.tokens_budget
                                    || !resp.prefix_hash.starts_with("b3:")
                                {
                                    torn.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    *last_seq = resp.snapshot_seq;
                                }
                            }
                            Err(_) => {
                                r_errs.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }

                if let Some(start) = t0 {
                    local_samples
                        .push(u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX));
                }

                local_ops += 1;
                if (local_ops & 63) == 0 {
                    ops_ctr.fetch_add(64, Ordering::Relaxed);
                }
            }
            let rem = local_ops & 63;
            if rem > 0 {
                ops_ctr.fetch_add(rem, Ordering::Relaxed);
            }
            local_samples
        }));
    }

    barrier.wait();
    let window_start = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(20));
        let done_ops = total_ops.load(Ordering::Relaxed);
        if window_start.elapsed() >= min_window && done_ops >= min_ops {
            break;
        }

        if window_start.elapsed() >= Duration::from_secs(15) {
            break;
        }
    }
    stop.store(true, Ordering::Release);

    let mut all_samples = Vec::new();
    for h in handles {
        match h.join() {
            Ok(mut s) => all_samples.append(&mut s),
            Err(_) => {
                reader_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    join_writer_or_record_error(writer_handle, &writer_errors);
    let wall = window_start.elapsed();

    let ops = total_ops.load(Ordering::Acquire);
    let elapsed_secs = wall.as_secs_f64().max(0.000_001);
    let qps = ops as f64 / elapsed_secs;
    let base_qps = t1_qps.unwrap_or(qps).max(1.0);
    let scaling_vs_t1 = qps / base_qps;
    let efficiency = scaling_vs_t1 / (threads as f64);
    let w_ops = writer_ops.load(Ordering::Acquire);
    let w_wps = w_ops as f64 / elapsed_secs;

    TierMetrics {
        threads,
        ops,
        elapsed_ms: elapsed_secs * 1_000.0,
        qps,
        scaling_vs_t1,
        efficiency,
        latency_us: compute_latency_us_from_ns(&mut all_samples),
        writer_ops: w_ops,
        writer_wps: w_wps,
        reader_errors: reader_errors.load(Ordering::Relaxed),
        writer_errors: writer_errors.load(Ordering::Relaxed),
        torn_reads: torn_reads.load(Ordering::Relaxed),
    }
}

#[must_use]
pub fn run_g19(corpus: &EvalCorpus, prereq: &EffectivenessPrerequisite) -> GateResult {
    execute_gate(
        "G19",
        "Concurrent QPS Scaling (1/4/8/16/32T + >=50w/s Live Writer, 0 Torn Reads)",
        || {
            let queries = Arc::new(effective_bench_queries(corpus));
            let store = corpus.store()?;
            let available_cpus = thread::available_parallelism()
                .ok()
                .map(std::num::NonZeroUsize::get);
            let cpus_label =
                available_cpus.map_or_else(|| "unknown".to_string(), |n| n.to_string());
            let tiers = [1usize, 4, 8, 16, 32];

            let mut recall_tiers: Vec<TierMetrics> = Vec::with_capacity(tiers.len());
            let mut recall_t1_qps: Option<f64> = None;
            for &t in &tiers {
                let m = run_concurrent_tier(
                    &store,
                    &queries,
                    t,
                    ConcurrentOpKind::Recall,
                    recall_t1_qps,
                    corpus.config.seed ^ 0x1901_0000 ^ (t as u64),
                );
                if t == 1 {
                    recall_t1_qps = Some(m.qps);
                }
                recall_tiers.push(m);
            }

            let mut compile_tiers: Vec<TierMetrics> = Vec::with_capacity(tiers.len());
            let mut compile_t1_qps: Option<f64> = None;
            for &t in &tiers {
                let m = run_concurrent_tier(
                    &store,
                    &queries,
                    t,
                    ConcurrentOpKind::Compile,
                    compile_t1_qps,
                    corpus.config.seed ^ 0x1902_0000 ^ (t as u64),
                );
                if t == 1 {
                    compile_t1_qps = Some(m.qps);
                }
                compile_tiers.push(m);
            }

            let total_reader_errors: usize = recall_tiers
                .iter()
                .chain(compile_tiers.iter())
                .map(|m| m.reader_errors)
                .sum();
            let total_writer_errors: usize = recall_tiers
                .iter()
                .chain(compile_tiers.iter())
                .map(|m| m.writer_errors)
                .sum();
            let total_torn_reads: usize = recall_tiers
                .iter()
                .chain(compile_tiers.iter())
                .map(|m| m.torn_reads)
                .sum();

            let peak_recall_qps = recall_tiers
                .iter()
                .filter(|m| m.threads >= 16)
                .map(|m| m.qps)
                .fold(0.0f64, f64::max);
            let peak_compile_qps = compile_tiers
                .iter()
                .filter(|m| m.threads >= 16)
                .map(|m| m.qps)
                .fold(0.0f64, f64::max);

            let recall_scale_16 = recall_tiers
                .iter()
                .find(|m| m.threads == 16)
                .map(|m| m.scaling_vs_t1)
                .unwrap_or(0.0);
            let compile_scale_16 = compile_tiers
                .iter()
                .find(|m| m.threads == 16)
                .map(|m| m.scaling_vs_t1)
                .unwrap_or(0.0);

            let recall_p99_t32 = recall_tiers
                .iter()
                .find(|m| m.threads == 32)
                .map(|m| m.latency_us.p99_us)
                .unwrap_or(f64::MAX);
            let compile_p99_t32 = compile_tiers
                .iter()
                .find(|m| m.threads == 32)
                .map(|m| m.latency_us.p99_us)
                .unwrap_or(f64::MAX);

            let min_writer_wps = recall_tiers
                .iter()
                .chain(compile_tiers.iter())
                .map(|m| m.writer_wps)
                .fold(f64::MAX, f64::min);

            let b = &corpus.baselines;
            let baseline_source = baseline_source_label(&b.loaded_files);
            let compile_qps_speedup_vs_v010_t32 =
                peak_compile_qps / b.v010_t32_compile_qps.max(1.0);
            let recall_qps_speedup_vs_ov_find = peak_recall_qps / b.ov_find_qps.max(0.001);
            let recall_qps_speedup_vs_nmem = peak_recall_qps / b.nmem_default_qps.max(0.001);

            let perf_ok = total_reader_errors == 0
                && total_writer_errors == 0
                && total_torn_reads == 0
                && peak_recall_qps >= G19_RECALL_PEAK_QPS_MIN
                && peak_compile_qps >= G19_COMPILE_PEAK_QPS_MIN
                && recall_scale_16 >= G19_SCALING_16_MIN
                && compile_scale_16 >= G19_SCALING_16_MIN
                && recall_p99_t32 <= G19_T32_P99_LIMIT_US
                && compile_p99_t32 <= G19_T32_P99_LIMIT_US
                && min_writer_wps >= G19_WRITER_MIN_WPS;

            let passed = prereq.all_passed && perf_ok;

            let metrics = json!({
                "effectiveness_prerequisite_passed": prereq.all_passed,
                "failed_effectiveness_gates": prereq.failed_gates,
                "available_cpus": available_cpus,
                "tiers": tiers,
                "recall_tiers": recall_tiers,
                "compile_tiers": compile_tiers,
                "peak_recall_qps": peak_recall_qps,
                "peak_compile_qps": peak_compile_qps,
                "recall_scaling_16_over_1": recall_scale_16,
                "compile_scaling_16_over_1": compile_scale_16,
                "recall_p99_t32_us": recall_p99_t32,
                "compile_p99_t32_us": compile_p99_t32,
                "min_writer_wps": min_writer_wps,
                "reader_errors": total_reader_errors,
                "writer_errors": total_writer_errors,
                "torn_reads": total_torn_reads,
                "baseline_source": baseline_source,
                "baselines_loaded": b.loaded_files,
                "speedup_vs_v010_t32_compile_qps": compile_qps_speedup_vs_v010_t32,
                "speedup_vs_ov_find_qps": recall_qps_speedup_vs_ov_find,
                "speedup_vs_nmem_qps": recall_qps_speedup_vs_nmem,
            });

            if !prereq.all_passed {
                return Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "ANTI-GAMING FAIL: G11-G17 prerequisite failed ({:?}) — G19 QPS results invalidated",
                        prereq.failed_gates
                    ),
                ));
            }

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "cpus={cpus_label} tiers=1/4/8/16/32; peak recall={peak_recall_qps:.0} QPS ({recall_scale_16:.2}x @16T, p99@32T={recall_p99_t32:.0}us); peak compile={peak_compile_qps:.0} QPS ({compile_scale_16:.2}x @16T, p99@32T={compile_p99_t32:.0}us); writer>={min_writer_wps:.0} w/s; 0 torn reads"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G19 threshold breach (cpus={cpus_label}, tiers=1/4/8/16/32): peak_recall={peak_recall_qps:.0} QPS (scale16={recall_scale_16:.2}x, p99@32={recall_p99_t32:.0}us), peak_compile={peak_compile_qps:.0} QPS (scale16={compile_scale_16:.2}x, p99@32={compile_p99_t32:.0}us), writer={min_writer_wps:.1} w/s, errs={total_reader_errors}/{total_writer_errors}, torn={total_torn_reads}"
                    ),
                ))
            }
        },
    )
}

fn baseline_source_label(loaded_files: &[String]) -> &'static str {
    if loaded_files.is_empty() {
        "embedded_historical_constants"
    } else {
        "external_json_with_embedded_defaults"
    }
}

fn join_writer_or_record_error(handle: thread::JoinHandle<()>, writer_errors: &AtomicUsize) {
    if handle.join().is_err() {
        writer_errors.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::TempWorkDir;

    #[test]
    fn g19_baseline_source_label_matches_loaded_files() {
        assert_eq!(baseline_source_label(&[]), "embedded_historical_constants");
        assert_eq!(
            baseline_source_label(&["kernel_profile.json".to_string()]),
            "external_json_with_embedded_defaults"
        );
    }

    #[test]
    fn g19_writer_panic_fails_closed() {
        let errs = AtomicUsize::new(0);
        let handle = thread::spawn(|| panic!("synthetic writer failure"));
        join_writer_or_record_error(handle, &errs);
        assert_eq!(errs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn g19_aligned_window_bounds_writer_and_reader_counts() {
        let dir = TempWorkDir::new("g19-window").expect("create g19 test tempdir");
        let store = Arc::new(NormaStore::open_dir(dir.path()).expect("open g19 store"));
        store
            .assert_atom(AssertRequest::new(
                "g19-bench",
                ScopeKey::global(),
                AtomKind::State {
                    subject: "svc:g19".to_string(),
                    slot: "port".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal("8080".to_string()),
                },
                WitnessKind::ToolReceipt,
            ))
            .expect("seed g19 atom");
        let queries = Arc::new(vec![BenchQuery {
            space_id: "g19-bench".to_string(),
            scope: ScopeKey::global(),
            query: "svc:g19 8080".to_string(),
            expected_substring: "8080".to_string(),
            category: "exact",
        }]);
        let m = run_concurrent_tier(&store, &queries, 1, ConcurrentOpKind::Recall, None, 0x19);
        assert_eq!(m.reader_errors, 0);
        assert_eq!(m.writer_errors, 0);
        assert_eq!(m.torn_reads, 0);
        assert!(m.elapsed_ms >= 350.0);
        assert!(m.ops >= 10_000);
        assert!(m.writer_ops > 0);
        let max_physical_writes = ((m.elapsed_ms / 8.0).ceil() as usize).saturating_add(2);
        assert!(
            m.writer_ops <= max_physical_writes,
            "writer_ops={} exceeded aligned window physical cap={} (elapsed_ms={})",
            m.writer_ops,
            max_physical_writes,
            m.elapsed_ms
        );
    }
}
