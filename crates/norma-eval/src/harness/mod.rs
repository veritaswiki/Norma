mod metrics;
mod proc;
mod report_meta;
mod rng;

#[cfg(test)]
mod harness_test;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson, to_json_string};

#[macro_export]
#[doc(hidden)]
macro_rules! eval_json_fields {
    ($map:ident,) => {};
    ($map:ident, $key:tt : { $($inner:tt)* } , $($rest:tt)*) => {
        $map.insert(::std::string::String::from($key), $crate::eval_json!({ $($inner)* }));
        $crate::eval_json_fields!($map, $($rest)*);
    };
    ($map:ident, $key:tt : { $($inner:tt)* }) => {
        $map.insert(::std::string::String::from($key), $crate::eval_json!({ $($inner)* }));
    };
    ($map:ident, $key:tt : [ $($inner:tt)* ] , $($rest:tt)*) => {
        $map.insert(::std::string::String::from($key), $crate::eval_json!([ $($inner)* ]));
        $crate::eval_json_fields!($map, $($rest)*);
    };
    ($map:ident, $key:tt : [ $($inner:tt)* ]) => {
        $map.insert(::std::string::String::from($key), $crate::eval_json!([ $($inner)* ]));
    };
    ($map:ident, $key:tt : $val:expr , $($rest:tt)*) => {
        $map.insert(::std::string::String::from($key), norma_core::json::ToJson::to_json(&($val)));
        $crate::eval_json_fields!($map, $($rest)*);
    };
    ($map:ident, $key:tt : $val:expr) => {
        $map.insert(::std::string::String::from($key), norma_core::json::ToJson::to_json(&($val)));
    };
}

#[macro_export]
#[doc(hidden)]
macro_rules! eval_json {
    (null) => {
        norma_core::json::JsonValue::Null
    };
    (true) => {
        norma_core::json::JsonValue::Bool(true)
    };
    (false) => {
        norma_core::json::JsonValue::Bool(false)
    };
    ([]) => {
        norma_core::json::JsonValue::Array(::std::vec::Vec::new())
    };
    ([ $($elem:expr),+ $(,)? ]) => {
        norma_core::json::JsonValue::Array(::std::vec![ $( norma_core::json::ToJson::to_json(&($elem)) ),+ ])
    };
    ({}) => {
        norma_core::json::JsonValue::Object(::std::collections::BTreeMap::new())
    };
    ({ $($tt:tt)* }) => {{
        let mut map = ::std::collections::BTreeMap::new();
        $crate::eval_json_fields!(map, $($tt)*);
        norma_core::json::JsonValue::Object(map)
    }};
    ($other:expr) => {
        norma_core::json::ToJson::to_json(&($other))
    };
}

pub(crate) fn json_obj<'a>(
    v: &'a JsonValue,
    ctx: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, JsonError> {
    v.as_object()
        .ok_or_else(|| JsonError::new(format!("expected object for {ctx}")))
}

pub(crate) fn json_req<T: FromJson>(
    m: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<T, JsonError> {
    let v = m
        .get(key)
        .ok_or_else(|| JsonError::new(format!("missing field '{key}' on {ctx}")))?;
    T::from_json(v).map_err(|e| JsonError::new(format!("{ctx}.{key}: {e}")))
}

pub(crate) fn json_opt<T: FromJson>(
    m: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<Option<T>, JsonError> {
    match m.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => T::from_json(v)
            .map(Some)
            .map_err(|e| JsonError::new(format!("{ctx}.{key}: {e}"))),
    }
}

pub(crate) fn json_req_path(
    m: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<std::path::PathBuf, JsonError> {
    json_req::<String>(m, key, ctx).map(std::path::PathBuf::from)
}

pub use self::metrics::{
    LatencySummary, compute_latency_summary, contains_subslice, verify_norm1_framing,
};
pub use self::proc::{ChildGuard, TempWorkDir, locate_norma_binary, read_vm_rss_kib};
pub use self::report_meta::{
    CheckDependencySpec, EvalEnvironment, GateMetadata, OptionalLexiconImpact,
    ScorecardCorrectness, ScorecardTiming, gate_metadata,
};
pub use self::rng::DeterministicRng;

pub const FIXED_SEED: u64 = 0x4E4F_524D_4100_0001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalTrack {
    Regression,
    Capability,
}

impl ToJson for EvalTrack {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Regression => JsonValue::String("regression".into()),
            Self::Capability => JsonValue::String("capability".into()),
        }
    }
}

impl FromJson for EvalTrack {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        match v
            .as_str()
            .ok_or_else(|| JsonError::new("expected string for EvalTrack"))?
        {
            "regression" => Ok(Self::Regression),
            "capability" => Ok(Self::Capability),
            other => Err(JsonError::new(format!("unknown EvalTrack '{other}'"))),
        }
    }
}

#[must_use]
pub fn gate_eval_track(gate_id: &str) -> EvalTrack {
    match gate_id.trim().to_ascii_uppercase().as_str() {
        "G11" | "G12" | "G13" | "G14" | "G15" | "G16" | "G17" => EvalTrack::Capability,
        _ => EvalTrack::Regression,
    }
}

#[derive(Clone, Debug)]
pub struct EvalTraceRecord {
    pub gate_id: String,
    pub track: EvalTrack,
    pub pass: bool,
    pub failure_mode: Option<String>,
    pub latency_ms: u64,
    pub detail: String,
}

impl ToJson for EvalTraceRecord {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("gate_id".into(), self.gate_id.to_json());
        m.insert("track".into(), self.track.to_json());
        m.insert("pass".into(), self.pass.to_json());
        m.insert("failure_mode".into(), self.failure_mode.to_json());
        m.insert("latency_ms".into(), self.latency_ms.to_json());
        m.insert("detail".into(), self.detail.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for EvalTraceRecord {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "EvalTraceRecord")?;
        Ok(Self {
            gate_id: json_req(m, "gate_id", "EvalTraceRecord")?,
            track: json_req(m, "track", "EvalTraceRecord")?,
            pass: json_req(m, "pass", "EvalTraceRecord")?,
            failure_mode: json_opt(m, "failure_mode", "EvalTraceRecord")?,
            latency_ms: json_req(m, "latency_ms", "EvalTraceRecord")?,
            detail: json_req(m, "detail", "EvalTraceRecord")?,
        })
    }
}

pub fn export_traces_jsonl(card: &EvalScorecard, path: &Path) -> Result<usize, String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create trace parent dir '{}': {e}", parent.display()))?;
    }
    let redactor = norma_core::Redactor::global();
    let mut out = String::new();
    for g in &card.gates {
        let safe_detail = redactor.redact_text(&g.detail);
        let failure_mode = if g.passed {
            None
        } else {
            let raw_err = g
                .metrics
                .get("error")
                .and_then(JsonValue::as_str)
                .unwrap_or(&g.detail);
            Some(redactor.redact_text(raw_err))
        };
        let rec = EvalTraceRecord {
            gate_id: g.id.clone(),
            track: g.track,
            pass: g.passed,
            failure_mode,
            latency_ms: g.duration_ms,
            detail: safe_detail,
        };
        let line = to_json_string(&rec.to_json());
        out.push_str(&line);
        out.push('\n');
    }
    fs::write(path, out).map_err(|e| format!("write traces '{}': {e}", path.display()))?;
    Ok(card.gates.len())
}

#[derive(Clone, Debug)]
pub struct GateResult {
    pub track: EvalTrack,
    pub id: String,
    pub name: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub metrics: JsonValue,
    pub detail: String,
}

impl ToJson for GateResult {
    fn to_json(&self) -> JsonValue {
        let meta = gate_metadata(&self.id);
        let mut m = BTreeMap::new();
        m.insert("track".into(), self.track.to_json());
        m.insert("id".into(), self.id.to_json());
        m.insert("name".into(), self.name.to_json());
        m.insert("passed".into(), self.passed.to_json());
        m.insert("duration_ms".into(), self.duration_ms.to_json());
        m.insert("timing_sensitive".into(), meta.timing_sensitive.to_json());
        m.insert(
            "requires_optional_lexicon_pack".into(),
            meta.requires_optional_lexicon_pack.to_json(),
        );
        m.insert(
            "optional_lexicon_pack_impact".into(),
            meta.optional_lexicon_pack_impact.to_json(),
        );
        m.insert("metrics".into(), self.metrics.clone());
        m.insert("detail".into(), self.detail.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for GateResult {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "GateResult")?;
        Ok(Self {
            track: json_opt(m, "track", "GateResult")?.unwrap_or(EvalTrack::Regression),
            id: json_req(m, "id", "GateResult")?,
            name: json_req(m, "name", "GateResult")?,
            passed: json_req(m, "passed", "GateResult")?,
            duration_ms: json_req(m, "duration_ms", "GateResult")?,
            metrics: json_req(m, "metrics", "GateResult")?,
            detail: json_req(m, "detail", "GateResult")?,
        })
    }
}

#[derive(Clone)]
pub struct EvalScorecard {
    pub seed: String,
    pub norma_binary: String,
    pub all_passed: bool,
    pub passed_count: usize,
    pub total_count: usize,
    pub total_duration_ms: u64,
    pub correctness: ScorecardCorrectness,
    pub timing: ScorecardTiming,
    pub environment: EvalEnvironment,
    pub gates: Vec<GateResult>,
}

// Use the explicit report format for details. A failed gate can include
// unredacted input in its error message, metrics or command line.
impl std::fmt::Debug for EvalScorecard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvalScorecard")
            .field("all_passed", &self.all_passed)
            .field("passed_count", &self.passed_count)
            .field("total_count", &self.total_count)
            .field("total_duration_ms", &self.total_duration_ms)
            .finish_non_exhaustive()
    }
}

impl EvalScorecard {
    #[must_use]
    pub fn from_gates(
        seed: impl Into<String>,
        norma_binary: impl Into<String>,
        total_duration_ms: u64,
        gates: Vec<GateResult>,
    ) -> Self {
        let passed_count = gates.iter().filter(|g| g.passed).count();
        let total_count = gates.len();
        let all_passed = passed_count == total_count && total_count > 0;
        let correctness = ScorecardCorrectness::from_gates(&gates);
        let timing = ScorecardTiming::from_gates(&gates, total_duration_ms);
        Self {
            seed: seed.into(),
            norma_binary: norma_binary.into(),
            all_passed,
            passed_count,
            total_count,
            total_duration_ms,
            correctness,
            timing,
            environment: EvalEnvironment::current(),
            gates,
        }
    }
}

impl ToJson for EvalScorecard {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("seed".into(), self.seed.to_json());
        m.insert("norma_binary".into(), self.norma_binary.to_json());
        m.insert("all_passed".into(), self.all_passed.to_json());
        m.insert("passed_count".into(), self.passed_count.to_json());
        m.insert("total_count".into(), self.total_count.to_json());
        m.insert("total_duration_ms".into(), self.total_duration_ms.to_json());
        m.insert("correctness".into(), self.correctness.to_json());
        m.insert("timing".into(), self.timing.to_json());
        m.insert("environment".into(), self.environment.to_json());
        m.insert("gates".into(), self.gates.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for EvalScorecard {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "EvalScorecard")?;
        let total_duration_ms: u64 = json_req(m, "total_duration_ms", "EvalScorecard")?;
        let gates: Vec<GateResult> = json_req(m, "gates", "EvalScorecard")?;
        let correctness = json_opt(m, "correctness", "EvalScorecard")?
            .unwrap_or_else(|| ScorecardCorrectness::from_gates(&gates));
        let timing = json_opt(m, "timing", "EvalScorecard")?
            .unwrap_or_else(|| ScorecardTiming::from_gates(&gates, total_duration_ms));
        let environment =
            json_opt(m, "environment", "EvalScorecard")?.unwrap_or_else(EvalEnvironment::current);
        Ok(Self {
            seed: json_req(m, "seed", "EvalScorecard")?,
            norma_binary: json_req(m, "norma_binary", "EvalScorecard")?,
            all_passed: json_req(m, "all_passed", "EvalScorecard")?,
            passed_count: json_req(m, "passed_count", "EvalScorecard")?,
            total_count: json_req(m, "total_count", "EvalScorecard")?,
            total_duration_ms,
            correctness,
            timing,
            environment,
            gates,
        })
    }
}

pub struct GateOutcome {
    pub passed: bool,
    pub metrics: JsonValue,
    pub detail: String,
}

impl GateOutcome {
    #[must_use]
    pub fn pass(metrics: JsonValue, detail: impl Into<String>) -> Self {
        Self {
            passed: true,
            metrics,
            detail: detail.into(),
        }
    }

    #[must_use]
    pub fn fail(metrics: JsonValue, detail: impl Into<String>) -> Self {
        Self {
            passed: false,
            metrics,
            detail: detail.into(),
        }
    }
}

pub fn execute_gate<F>(id: &str, name: &str, f: F) -> GateResult
where
    F: FnOnce() -> Result<GateOutcome, String>,
{
    let t0 = Instant::now();
    let outcome = match f() {
        Ok(o) => o,
        Err(err) => GateOutcome::fail(crate::eval_json!({ "error": err }), err),
    };
    let duration_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
    GateResult {
        track: gate_eval_track(id),
        id: id.to_string(),
        name: name.to_string(),
        passed: outcome.passed,
        duration_ms,
        metrics: outcome.metrics,
        detail: outcome.detail,
    }
}
