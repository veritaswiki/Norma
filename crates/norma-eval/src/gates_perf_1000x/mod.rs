mod g18;
mod g19;
mod g20;
mod g21;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use norma_core::ScopeKey;
use norma_core::json::{FromJson, JsonError, JsonValue, ToJson, from_json_str, to_json_string};
use norma_store::ensure_file_0600;

use crate::corpus_loader::{BaselineMetrics, BenchQuery, EvalCorpus};
use crate::harness::{GateResult, TempWorkDir, json_obj, json_req, json_req_path};

pub use g18::run_g18;
pub(crate) use g18::run_g18_from_isolated_spec;
pub use g19::run_g19;
pub use g20::run_g20;
pub(crate) use g20::{run_g20_from_isolated_spec, run_g20_with_params};
pub use g21::{run_g21, run_g21_with_seed};
pub(crate) use g21::{run_g21_from_isolated_spec, run_g21_isolated};

pub(crate) const ENV_ISOLATED_MODE: &str = "NORMA_EVAL_ISOLATED";
pub(crate) const ENV_G18_SPEC: &str = "NORMA_EVAL_G18_SPEC";
pub(crate) const ENV_G18_OUT: &str = "NORMA_EVAL_G18_OUT";
pub(crate) const ENV_G20_SPEC: &str = "NORMA_EVAL_G20_SPEC";
pub(crate) const ENV_G20_OUT: &str = "NORMA_EVAL_G20_OUT";
pub(crate) const ENV_G21_SPEC: &str = "NORMA_EVAL_G21_SPEC";
pub(crate) const ENV_G21_OUT: &str = "NORMA_EVAL_G21_OUT";

#[derive(Clone, Debug)]
pub(super) struct IsolatedBenchQuery {
    pub(super) space_id: String,
    scope: ScopeKey,
    pub(super) query: String,
    expected_substring: String,
    category: String,
}

impl ToJson for IsolatedBenchQuery {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("scope".into(), self.scope.to_json());
        m.insert("query".into(), self.query.to_json());
        m.insert(
            "expected_substring".into(),
            self.expected_substring.to_json(),
        );
        m.insert("category".into(), self.category.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for IsolatedBenchQuery {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "IsolatedBenchQuery")?;
        Ok(Self {
            space_id: json_req(m, "space_id", "IsolatedBenchQuery")?,
            scope: json_req(m, "scope", "IsolatedBenchQuery")?,
            query: json_req(m, "query", "IsolatedBenchQuery")?,
            expected_substring: json_req(m, "expected_substring", "IsolatedBenchQuery")?,
            category: json_req(m, "category", "IsolatedBenchQuery")?,
        })
    }
}

impl From<&BenchQuery> for IsolatedBenchQuery {
    fn from(q: &BenchQuery) -> Self {
        Self {
            space_id: q.space_id.clone(),
            scope: q.scope.clone(),
            query: q.query.clone(),
            expected_substring: q.expected_substring.clone(),
            category: q.category.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct IsolatedG18Spec {
    pub(super) work_dir: PathBuf,
    corpus_mode_label: String,
    queries: Vec<IsolatedBenchQuery>,
    pub(super) baselines: BaselineMetrics,
    pub(super) seed: u64,
    pub(super) prereq: EffectivenessPrerequisite,
}

impl ToJson for IsolatedG18Spec {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert(
            "work_dir".into(),
            JsonValue::String(self.work_dir.to_string_lossy().into_owned()),
        );
        m.insert("corpus_mode_label".into(), self.corpus_mode_label.to_json());
        m.insert("queries".into(), self.queries.to_json());
        m.insert("baselines".into(), self.baselines.to_json());
        m.insert("seed".into(), self.seed.to_json());
        m.insert("prereq".into(), self.prereq.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for IsolatedG18Spec {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "IsolatedG18Spec")?;
        Ok(Self {
            work_dir: json_req_path(m, "work_dir", "IsolatedG18Spec")?,
            corpus_mode_label: json_req(m, "corpus_mode_label", "IsolatedG18Spec")?,
            queries: json_req(m, "queries", "IsolatedG18Spec")?,
            baselines: json_req(m, "baselines", "IsolatedG18Spec")?,
            seed: json_req(m, "seed", "IsolatedG18Spec")?,
            prereq: json_req(m, "prereq", "IsolatedG18Spec")?,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct IsolatedG20Spec {
    pub(super) seed: u64,
    pub(super) v010_seed_atoms_per_sec: f64,
    pub(super) prereq: EffectivenessPrerequisite,
}

impl ToJson for IsolatedG20Spec {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("seed".into(), self.seed.to_json());
        m.insert(
            "v010_seed_atoms_per_sec".into(),
            self.v010_seed_atoms_per_sec.to_json(),
        );
        m.insert("prereq".into(), self.prereq.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for IsolatedG20Spec {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "IsolatedG20Spec")?;
        Ok(Self {
            seed: json_req(m, "seed", "IsolatedG20Spec")?,
            v010_seed_atoms_per_sec: json_req(m, "v010_seed_atoms_per_sec", "IsolatedG20Spec")?,
            prereq: json_req(m, "prereq", "IsolatedG20Spec")?,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct IsolatedG21Spec {
    pub(super) seed: u64,
    pub(super) prereq: EffectivenessPrerequisite,
}

impl ToJson for IsolatedG21Spec {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("seed".into(), self.seed.to_json());
        m.insert("prereq".into(), self.prereq.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for IsolatedG21Spec {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "IsolatedG21Spec")?;
        Ok(Self {
            seed: json_req(m, "seed", "IsolatedG21Spec")?,
            prereq: json_req(m, "prereq", "IsolatedG21Spec")?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct EffectivenessPrerequisite {
    pub all_passed: bool,
    pub failed_gates: Vec<String>,
}

impl ToJson for EffectivenessPrerequisite {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("all_passed".into(), self.all_passed.to_json());
        m.insert("failed_gates".into(), self.failed_gates.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for EffectivenessPrerequisite {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "EffectivenessPrerequisite")?;
        Ok(Self {
            all_passed: json_req(m, "all_passed", "EffectivenessPrerequisite")?,
            failed_gates: json_req(m, "failed_gates", "EffectivenessPrerequisite")?,
        })
    }
}

impl EffectivenessPrerequisite {
    #[must_use]
    pub fn from_results(results: &[GateResult]) -> Self {
        let failed_gates: Vec<String> = results
            .iter()
            .filter(|g| !g.passed)
            .map(|g| g.id.clone())
            .collect();
        let all_passed = !results.is_empty() && failed_gates.is_empty();
        Self {
            all_passed,
            failed_gates,
        }
    }
}

pub(super) const G18_RECALL_P50_LIMIT_US: f64 = 50.0;
pub(super) const G18_RECALL_P99_LIMIT_US: f64 = 250.0;
pub(super) const G18_COMPILE_P50_LIMIT_US: f64 = 100.0;
pub(super) const G18_COMPILE_P99_LIMIT_US: f64 = 500.0;
pub(super) const G18_SHORT_CIRCUIT_P50_LIMIT_US: f64 = 25.0;
pub(super) const G18_SHORT_CIRCUIT_P99_LIMIT_US: f64 = 100.0;
pub(super) const G18_SPEEDUP_LEGACY_MIN: f64 = 1_000.0;
pub(super) const G18_RSS_LIMIT_MIB: f64 = 256.0;
pub(super) const G18_RSS_LEAK_GROWTH_MAX_PCT: f64 = 2.0;

pub(super) const G19_RECALL_PEAK_QPS_MIN: f64 = 100_000.0;
pub(super) const G19_COMPILE_PEAK_QPS_MIN: f64 = 50_000.0;
pub(super) const G19_SCALING_16_MIN: f64 = 6.0;
pub(super) const G19_T32_P99_LIMIT_US: f64 = 2_000.0;
pub(super) const G19_WRITER_MIN_WPS: f64 = 50.0;

pub(super) const G20_ATOMS_PER_SEC_MIN: f64 = 10_000.0;
pub(super) const G20_DOCS_PER_SEC_MIN: f64 = 5_000.0;
pub(super) const G20_SESSIONS_PER_SEC_MIN: f64 = 1_000.0;

pub(super) fn spawn_isolated_worker<T: ToJson>(
    gate_id: &str,
    ipc_prefix: &str,
    spec_env: &str,
    out_env: &str,
    spec: &T,
) -> Result<GateResult, String> {
    let ipc_dir = TempWorkDir::new(ipc_prefix)?;
    let spec_path = ipc_dir.path().join("spec.json");
    let out_path = ipc_dir.path().join("result.json");

    let encoded = to_json_string(&spec.to_json());
    fs::write(&spec_path, encoded).map_err(|e| format!("write {gate_id} isolated spec: {e}"))?;
    ensure_file_0600(&spec_path).map_err(|e| format!("chmod 0600 {gate_id} isolated spec: {e}"))?;

    let exe = std::env::current_exe()
        .map_err(|e| format!("locate current_exe for isolated {gate_id}: {e}"))?;
    let mut cmd = Command::new(&exe);
    if cfg!(test) {
        cmd.args([
            "--exact",
            "tests::g11_to_g20_ultra_strict_full_suite_isolated",
            "--nocapture",
        ]);
    } else {
        cmd.args(["--gate", gate_id, "--json"]);
    }
    cmd.env(ENV_ISOLATED_MODE, "1")
        .env(spec_env, &spec_path)
        .env(out_env, &out_path)
        .env_remove("NORMA_G11_G20_ISOLATED")
        .env_remove("NORMA_G08_ISOLATED")
        .env_remove(crate::gates_bench::ENV_G08_OUT);
    if spec_env != ENV_G18_SPEC {
        cmd.env_remove(ENV_G18_SPEC).env_remove(ENV_G18_OUT);
    }
    if spec_env != ENV_G20_SPEC {
        cmd.env_remove(ENV_G20_SPEC).env_remove(ENV_G20_OUT);
    }
    if spec_env != ENV_G21_SPEC {
        cmd.env_remove(ENV_G21_SPEC).env_remove(ENV_G21_OUT);
    }

    let output = cmd.output().map_err(|e| {
        format!(
            "spawn isolated {gate_id} subprocess '{}': {e}",
            exe.display()
        )
    })?;

    if out_path.is_file() {
        let res_raw = fs::read_to_string(&out_path)
            .map_err(|e| format!("read isolated {gate_id} result: {e}"))?;
        let res: GateResult = from_json_str(&res_raw)
            .map_err(|e| format!("parse isolated {gate_id} result JSON: {e}"))?;
        return Ok(res);
    }

    Err(format!(
        "isolated {gate_id} worker exited with {} without writing result:\nSTDOUT:\n{}\nSTDERR:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

pub(super) fn effective_bench_queries(corpus: &EvalCorpus) -> Vec<BenchQuery> {
    if !corpus.bench_queries.is_empty() {
        return corpus.bench_queries.clone();
    }
    vec![BenchQuery {
        space_id: "infra-lab".to_string(),
        scope: ScopeKey::global(),
        query: "Norma内核 127.0.0.1:19420".to_string(),
        expected_substring: "19420".to_string(),
        category: "fallback",
    }]
}
