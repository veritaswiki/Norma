use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson, parse_json};
use norma_core::{AtomKind, ScopeKey};

use crate::harness::{FIXED_SEED, json_obj, json_req};

#[derive(Clone)]
pub struct UltraStrictConfig {
    pub db_path: Option<PathBuf>,

    pub baseline_json: Vec<PathBuf>,

    pub seed: u64,
}

impl std::fmt::Debug for UltraStrictConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UltraStrictConfig")
            .field("has_db_path", &self.db_path.is_some())
            .field("baseline_count", &self.baseline_json.len())
            .finish_non_exhaustive()
    }
}

impl Default for UltraStrictConfig {
    fn default() -> Self {
        Self {
            db_path: None,
            baseline_json: Vec::new(),
            seed: FIXED_SEED,
        }
    }
}

#[derive(Clone)]
pub struct BaselineMetrics {
    pub loaded_files: Vec<String>,

    pub nmem_default_p50_ms: f64,
    pub nmem_default_p99_ms: f64,
    pub nmem_default_qps: f64,
    pub nmem_fast_p50_ms: f64,
    pub nmem_threads_p50_ms: f64,

    pub ov_find_p50_ms: f64,
    pub ov_find_p99_ms: f64,
    pub ov_find_qps: f64,
    pub ov_recall_p50_ms: f64,
    pub ov_recall_p99_ms: f64,
    pub ov_recall_qps: f64,
    pub ov_search_p50_ms: f64,
    pub ov_search_p99_ms: f64,
    pub ov_search_qps: f64,

    pub v010_t1_compile_p50_us: f64,
    pub v010_t1_compile_p99_us: f64,
    pub v010_t1_compile_qps: f64,
    pub v010_t16_compile_p50_us: f64,
    pub v010_t16_compile_p99_us: f64,
    pub v010_t16_compile_qps: f64,
    pub v010_t32_compile_p50_us: f64,
    pub v010_t32_compile_p99_us: f64,
    pub v010_t32_compile_qps: f64,
    pub v010_g08_compile_p50_us: f64,
    pub v010_g08_compile_p99_us: f64,
    pub v010_seed_atoms_per_sec: f64,
}

impl std::fmt::Debug for BaselineMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BaselineMetrics")
            .field("file_count", &self.loaded_files.len())
            .field("v010_g08_compile_p50_us", &self.v010_g08_compile_p50_us)
            .field("v010_g08_compile_p99_us", &self.v010_g08_compile_p99_us)
            .finish_non_exhaustive()
    }
}

impl ToJson for BaselineMetrics {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("loaded_files".into(), self.loaded_files.to_json());
        m.insert(
            "nmem_default_p50_ms".into(),
            self.nmem_default_p50_ms.to_json(),
        );
        m.insert(
            "nmem_default_p99_ms".into(),
            self.nmem_default_p99_ms.to_json(),
        );
        m.insert("nmem_default_qps".into(), self.nmem_default_qps.to_json());
        m.insert("nmem_fast_p50_ms".into(), self.nmem_fast_p50_ms.to_json());
        m.insert(
            "nmem_threads_p50_ms".into(),
            self.nmem_threads_p50_ms.to_json(),
        );
        m.insert("ov_find_p50_ms".into(), self.ov_find_p50_ms.to_json());
        m.insert("ov_find_p99_ms".into(), self.ov_find_p99_ms.to_json());
        m.insert("ov_find_qps".into(), self.ov_find_qps.to_json());
        m.insert("ov_recall_p50_ms".into(), self.ov_recall_p50_ms.to_json());
        m.insert("ov_recall_p99_ms".into(), self.ov_recall_p99_ms.to_json());
        m.insert("ov_recall_qps".into(), self.ov_recall_qps.to_json());
        m.insert("ov_search_p50_ms".into(), self.ov_search_p50_ms.to_json());
        m.insert("ov_search_p99_ms".into(), self.ov_search_p99_ms.to_json());
        m.insert("ov_search_qps".into(), self.ov_search_qps.to_json());
        m.insert(
            "v010_t1_compile_p50_us".into(),
            self.v010_t1_compile_p50_us.to_json(),
        );
        m.insert(
            "v010_t1_compile_p99_us".into(),
            self.v010_t1_compile_p99_us.to_json(),
        );
        m.insert(
            "v010_t1_compile_qps".into(),
            self.v010_t1_compile_qps.to_json(),
        );
        m.insert(
            "v010_t16_compile_p50_us".into(),
            self.v010_t16_compile_p50_us.to_json(),
        );
        m.insert(
            "v010_t16_compile_p99_us".into(),
            self.v010_t16_compile_p99_us.to_json(),
        );
        m.insert(
            "v010_t16_compile_qps".into(),
            self.v010_t16_compile_qps.to_json(),
        );
        m.insert(
            "v010_t32_compile_p50_us".into(),
            self.v010_t32_compile_p50_us.to_json(),
        );
        m.insert(
            "v010_t32_compile_p99_us".into(),
            self.v010_t32_compile_p99_us.to_json(),
        );
        m.insert(
            "v010_t32_compile_qps".into(),
            self.v010_t32_compile_qps.to_json(),
        );
        m.insert(
            "v010_g08_compile_p50_us".into(),
            self.v010_g08_compile_p50_us.to_json(),
        );
        m.insert(
            "v010_g08_compile_p99_us".into(),
            self.v010_g08_compile_p99_us.to_json(),
        );
        m.insert(
            "v010_seed_atoms_per_sec".into(),
            self.v010_seed_atoms_per_sec.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for BaselineMetrics {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "BaselineMetrics")?;
        Ok(Self {
            loaded_files: json_req(m, "loaded_files", "BaselineMetrics")?,
            nmem_default_p50_ms: json_req(m, "nmem_default_p50_ms", "BaselineMetrics")?,
            nmem_default_p99_ms: json_req(m, "nmem_default_p99_ms", "BaselineMetrics")?,
            nmem_default_qps: json_req(m, "nmem_default_qps", "BaselineMetrics")?,
            nmem_fast_p50_ms: json_req(m, "nmem_fast_p50_ms", "BaselineMetrics")?,
            nmem_threads_p50_ms: json_req(m, "nmem_threads_p50_ms", "BaselineMetrics")?,
            ov_find_p50_ms: json_req(m, "ov_find_p50_ms", "BaselineMetrics")?,
            ov_find_p99_ms: json_req(m, "ov_find_p99_ms", "BaselineMetrics")?,
            ov_find_qps: json_req(m, "ov_find_qps", "BaselineMetrics")?,
            ov_recall_p50_ms: json_req(m, "ov_recall_p50_ms", "BaselineMetrics")?,
            ov_recall_p99_ms: json_req(m, "ov_recall_p99_ms", "BaselineMetrics")?,
            ov_recall_qps: json_req(m, "ov_recall_qps", "BaselineMetrics")?,
            ov_search_p50_ms: json_req(m, "ov_search_p50_ms", "BaselineMetrics")?,
            ov_search_p99_ms: json_req(m, "ov_search_p99_ms", "BaselineMetrics")?,
            ov_search_qps: json_req(m, "ov_search_qps", "BaselineMetrics")?,
            v010_t1_compile_p50_us: json_req(m, "v010_t1_compile_p50_us", "BaselineMetrics")?,
            v010_t1_compile_p99_us: json_req(m, "v010_t1_compile_p99_us", "BaselineMetrics")?,
            v010_t1_compile_qps: json_req(m, "v010_t1_compile_qps", "BaselineMetrics")?,
            v010_t16_compile_p50_us: json_req(m, "v010_t16_compile_p50_us", "BaselineMetrics")?,
            v010_t16_compile_p99_us: json_req(m, "v010_t16_compile_p99_us", "BaselineMetrics")?,
            v010_t16_compile_qps: json_req(m, "v010_t16_compile_qps", "BaselineMetrics")?,
            v010_t32_compile_p50_us: json_req(m, "v010_t32_compile_p50_us", "BaselineMetrics")?,
            v010_t32_compile_p99_us: json_req(m, "v010_t32_compile_p99_us", "BaselineMetrics")?,
            v010_t32_compile_qps: json_req(m, "v010_t32_compile_qps", "BaselineMetrics")?,
            v010_g08_compile_p50_us: json_req(m, "v010_g08_compile_p50_us", "BaselineMetrics")?,
            v010_g08_compile_p99_us: json_req(m, "v010_g08_compile_p99_us", "BaselineMetrics")?,
            v010_seed_atoms_per_sec: json_req(m, "v010_seed_atoms_per_sec", "BaselineMetrics")?,
        })
    }
}

impl Default for BaselineMetrics {
    fn default() -> Self {
        Self {
            loaded_files: Vec::new(),
            nmem_default_p50_ms: 1496.89,
            nmem_default_p99_ms: 1940.73,
            nmem_default_qps: 0.633,
            nmem_fast_p50_ms: 1492.74,
            nmem_threads_p50_ms: 224.86,
            ov_find_p50_ms: 113.93,
            ov_find_p99_ms: 186.56,
            ov_find_qps: 7.94,
            ov_recall_p50_ms: 205.85,
            ov_recall_p99_ms: 400.96,
            ov_recall_qps: 4.451,
            ov_search_p50_ms: 608.60,
            ov_search_p99_ms: 956.14,
            ov_search_qps: 1.669,
            v010_t1_compile_p50_us: 681.0,
            v010_t1_compile_p99_us: 1947.0,
            v010_t1_compile_qps: 1308.0,
            v010_t16_compile_p50_us: 2143.0,
            v010_t16_compile_p99_us: 47586.0,
            v010_t16_compile_qps: 3967.9,
            v010_t32_compile_p50_us: 5390.0,
            v010_t32_compile_p99_us: 84188.0,
            v010_t32_compile_qps: 2887.9,
            v010_g08_compile_p50_us: 2639.0,
            v010_g08_compile_p99_us: 5900.0,
            v010_seed_atoms_per_sec: 2436.2,
        }
    }
}

impl BaselineMetrics {
    pub fn load(paths: &[PathBuf]) -> Result<Self, String> {
        let mut metrics = Self::default();
        let mut to_read: Vec<PathBuf> = paths.to_vec();

        if paths.len() == 1
            && let Some(parent) = paths[0].parent()
            && let Some(fname) = paths[0].file_name().and_then(|s| s.to_str())
        {
            if fname == "source_inventory.json" {
                let sibling = parent.join("kernel_profile.json");
                if sibling.is_file() {
                    to_read.push(sibling);
                }
            } else if fname == "kernel_profile.json" {
                let sibling = parent.join("source_inventory.json");
                if sibling.is_file() {
                    to_read.push(sibling);
                }
            }
        }

        for path in &to_read {
            let text = fs::read_to_string(path)
                .map_err(|e| format!("failed to read baseline json '{}': {e}", path.display()))?;
            let val: JsonValue = parse_json(&text)
                .map_err(|e| format!("failed to parse baseline json '{}': {e}", path.display()))?;
            metrics.merge_json(&val);
            metrics.loaded_files.push(path.display().to_string());
        }

        Ok(metrics)
    }

    fn merge_json(&mut self, val: &JsonValue) {
        if let Some(results) = val
            .get("query_latency_baselines")
            .and_then(|q| q.get("results"))
        {
            if let Some(nm) = results.get("nmem_memories_search_default") {
                assign_f64(&mut self.nmem_default_p50_ms, nm.get("p50_ms"));
                assign_f64(&mut self.nmem_default_p99_ms, nm.get("p99_ms"));
                assign_f64(&mut self.nmem_default_qps, nm.get("sequential_qps"));
            }
            if let Some(nmf) = results.get("nmem_memories_search_fast") {
                assign_f64(&mut self.nmem_fast_p50_ms, nmf.get("p50_ms"));
            }
            if let Some(nmt) = results.get("nmem_threads_search") {
                assign_f64(&mut self.nmem_threads_p50_ms, nmt.get("p50_ms"));
            }
            if let Some(ovf) = results.get("legacy_search_find") {
                assign_f64(&mut self.ov_find_p50_ms, ovf.get("p50_ms"));
                assign_f64(&mut self.ov_find_p99_ms, ovf.get("p99_ms"));
                assign_f64(&mut self.ov_find_qps, ovf.get("sequential_qps"));
            }
            if let Some(ovr) = results.get("legacy_search_recall") {
                assign_f64(&mut self.ov_recall_p50_ms, ovr.get("p50_ms"));
                assign_f64(&mut self.ov_recall_p99_ms, ovr.get("p99_ms"));
                assign_f64(&mut self.ov_recall_qps, ovr.get("sequential_qps"));
            }
            if let Some(ovs) = results.get("legacy_search_search") {
                assign_f64(&mut self.ov_search_p50_ms, ovs.get("p50_ms"));
                assign_f64(&mut self.ov_search_p99_ms, ovs.get("p99_ms"));
                assign_f64(&mut self.ov_search_qps, ovs.get("sequential_qps"));
            }
        }

        if let Some(v010) = val.get("v010_baseline") {
            if let Some(g08) = v010
                .get("norma_eval_all_gates_release")
                .and_then(|r| r.get("gates"))
                .and_then(|g| g.get("G08"))
                .and_then(|g| g.get("compile_us"))
            {
                assign_f64(&mut self.v010_g08_compile_p50_us, g08.get("p50"));
                assign_f64(&mut self.v010_g08_compile_p99_us, g08.get("p99"));
            }
            if let Some(tiers) = v010
                .get("multi_thread_scaling_bench")
                .and_then(|m| m.get("tiers"))
                .and_then(JsonValue::as_array)
            {
                for tier in tiers {
                    let threads = tier.get("threads").and_then(JsonValue::as_u64).unwrap_or(0);
                    match threads {
                        1 => {
                            assign_f64(
                                &mut self.v010_t1_compile_p50_us,
                                tier.get("compile_p50_us"),
                            );
                            assign_f64(
                                &mut self.v010_t1_compile_p99_us,
                                tier.get("compile_p99_us"),
                            );
                            assign_f64(&mut self.v010_t1_compile_qps, tier.get("compile_qps"));
                            assign_f64(
                                &mut self.v010_seed_atoms_per_sec,
                                tier.get("seed_atoms_per_sec"),
                            );
                        }
                        16 => {
                            assign_f64(
                                &mut self.v010_t16_compile_p50_us,
                                tier.get("compile_p50_us"),
                            );
                            assign_f64(
                                &mut self.v010_t16_compile_p99_us,
                                tier.get("compile_p99_us"),
                            );
                            assign_f64(&mut self.v010_t16_compile_qps, tier.get("compile_qps"));
                        }
                        32 => {
                            assign_f64(
                                &mut self.v010_t32_compile_p50_us,
                                tier.get("compile_p50_us"),
                            );
                            assign_f64(
                                &mut self.v010_t32_compile_p99_us,
                                tier.get("compile_p99_us"),
                            );
                            assign_f64(&mut self.v010_t32_compile_qps, tier.get("compile_qps"));
                        }
                        _ => {}
                    }
                }
            }
        }

        assign_f64(
            &mut self.nmem_default_p50_ms,
            val.get("nmem_default_p50_ms"),
        );
        assign_f64(&mut self.ov_find_p50_ms, val.get("ov_find_p50_ms"));
        assign_f64(&mut self.ov_recall_p50_ms, val.get("ov_recall_p50_ms"));
        assign_f64(&mut self.ov_search_p50_ms, val.get("ov_search_p50_ms"));
        assign_f64(
            &mut self.v010_t1_compile_p50_us,
            val.get("v010_t1_compile_p50_us"),
        );
        assign_f64(
            &mut self.v010_t32_compile_p50_us,
            val.get("v010_t32_compile_p50_us"),
        );
    }
}

fn assign_f64(slot: &mut f64, val: Option<&JsonValue>) {
    if let Some(v) = val.and_then(JsonValue::as_f64)
        && v.is_finite()
        && v > 0.0
    {
        *slot = v;
    }
}

#[derive(Clone, Debug)]
pub struct LatencyUsSummary {
    pub count: usize,
    pub min_us: f64,
    pub p50_us: f64,
    pub p95_us: f64,
    pub p99_us: f64,
    pub p999_us: f64,
    pub max_us: f64,
    pub mean_us: f64,
}

impl ToJson for LatencyUsSummary {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("count".into(), self.count.to_json());
        m.insert("min_us".into(), self.min_us.to_json());
        m.insert("p50_us".into(), self.p50_us.to_json());
        m.insert("p95_us".into(), self.p95_us.to_json());
        m.insert("p99_us".into(), self.p99_us.to_json());
        m.insert("p999_us".into(), self.p999_us.to_json());
        m.insert("max_us".into(), self.max_us.to_json());
        m.insert("mean_us".into(), self.mean_us.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for LatencyUsSummary {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "LatencyUsSummary")?;
        Ok(Self {
            count: json_req(m, "count", "LatencyUsSummary")?,
            min_us: json_req(m, "min_us", "LatencyUsSummary")?,
            p50_us: json_req(m, "p50_us", "LatencyUsSummary")?,
            p95_us: json_req(m, "p95_us", "LatencyUsSummary")?,
            p99_us: json_req(m, "p99_us", "LatencyUsSummary")?,
            p999_us: json_req(m, "p999_us", "LatencyUsSummary")?,
            max_us: json_req(m, "max_us", "LatencyUsSummary")?,
            mean_us: json_req(m, "mean_us", "LatencyUsSummary")?,
        })
    }
}

#[must_use]
pub fn compute_latency_us_from_ns(samples_ns: &mut [u64]) -> LatencyUsSummary {
    if samples_ns.is_empty() {
        return LatencyUsSummary {
            count: 0,
            min_us: 0.0,
            p50_us: 0.0,
            p95_us: 0.0,
            p99_us: 0.0,
            p999_us: 0.0,
            max_us: 0.0,
            mean_us: 0.0,
        };
    }
    samples_ns.sort_unstable();
    let count = samples_ns.len();
    let sum_ns: u128 = samples_ns.iter().map(|&v| u128::from(v)).sum();
    let mean_us = (sum_ns as f64 / count as f64) / 1_000.0;
    LatencyUsSummary {
        count,
        min_us: samples_ns[0] as f64 / 1_000.0,
        p50_us: percentile_sorted_ns(samples_ns, 500) as f64 / 1_000.0,
        p95_us: percentile_sorted_ns(samples_ns, 950) as f64 / 1_000.0,
        p99_us: percentile_sorted_ns(samples_ns, 990) as f64 / 1_000.0,
        p999_us: percentile_sorted_ns(samples_ns, 999) as f64 / 1_000.0,
        max_us: samples_ns[count - 1] as f64 / 1_000.0,
        mean_us,
    }
}

fn percentile_sorted_ns(sorted: &[u64], permille: usize) -> u64 {
    let idx = sorted
        .len()
        .saturating_mul(permille)
        .saturating_add(999)
        .saturating_div(1_000)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

#[derive(Clone, Debug)]
pub enum CorpusMode {
    RealImportedDb {
        source_dir: PathBuf,
        source_db: PathBuf,
    },

    SelfContainedFixture,
}

impl CorpusMode {
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::RealImportedDb { .. } => "real_imported_db",
            Self::SelfContainedFixture => "self_contained_fixture",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExactProbe {
    pub cohort: &'static str,
    pub space_id: String,
    pub scope: ScopeKey,
    pub query: String,
    pub expected_literal: String,
    pub source_atom_id: String,
    pub from_real_corpus: bool,
}

#[derive(Clone, Debug)]
pub struct BilingualProbe {
    pub cohort: &'static str,
    pub space_id: String,
    pub scope: ScopeKey,
    pub query: String,
    pub expected_substrings: Vec<String>,
    pub expected_atom_id: Option<String>,
    pub expect_channel: Option<&'static str>,
    pub from_real_corpus: bool,
}

#[derive(Clone, Debug)]
pub struct SpaceIsolationProbe {
    pub owner_space: String,
    pub queried_space: String,
    pub query: String,
    pub forbidden_marker: String,
}

#[derive(Clone, Debug)]
pub struct MultiHopChain {
    pub chain_idx: usize,
    pub space_id: String,
    pub scope: ScopeKey,
    pub query: String,
    pub nmem_atom_id: String,
    pub nmem_expected_lit: String,
    pub ov_operator_id: String,
    pub ov_expected_lit: String,
    pub session_atom_id: String,
    pub blob_id: String,
    pub blob_corroborating_detail: String,
}

#[derive(Clone, Debug)]
pub struct BenchQuery {
    pub space_id: String,
    pub scope: ScopeKey,
    pub query: String,
    pub expected_substring: String,
    pub category: &'static str,
}

#[derive(Clone, Debug)]
pub struct InspectedAtom {
    pub atom_id: String,
    pub space_id: String,
    pub scope: ScopeKey,
    pub kind: AtomKind,
    pub clause: String,
    pub status: String,
    pub tier: String,
    pub token_len: u32,
    pub deref_blobs: Vec<String>,
}
