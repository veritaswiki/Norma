use std::collections::BTreeMap;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson};

use super::{GateResult, json_obj, json_opt, json_req};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionalLexiconImpact {
    None,
    OptionalExpansion,
    Required,
}

impl OptionalLexiconImpact {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OptionalExpansion => "optional_expansion",
            Self::Required => "required",
        }
    }
}

impl ToJson for OptionalLexiconImpact {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.as_str().to_owned())
    }
}

impl FromJson for OptionalLexiconImpact {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        match v
            .as_str()
            .ok_or_else(|| JsonError::new("expected string for OptionalLexiconImpact"))?
        {
            "none" => Ok(Self::None),
            "optional_expansion" => Ok(Self::OptionalExpansion),
            "required" => Ok(Self::Required),
            other => Err(JsonError::new(format!(
                "unknown OptionalLexiconImpact '{other}'"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateMetadata {
    pub timing_sensitive: bool,
    pub requires_optional_lexicon_pack: bool,
    pub optional_lexicon_pack_impact: OptionalLexiconImpact,
}

#[must_use]
pub fn gate_metadata(gate_id: &str) -> GateMetadata {
    let norm = gate_id.trim().to_ascii_uppercase();
    let timing_sensitive = matches!(norm.as_str(), "G08" | "G18" | "G19" | "G20" | "G21");
    let optional_lexicon_pack_impact = match norm.as_str() {
        "G11" | "G12" | "G13" => OptionalLexiconImpact::OptionalExpansion,
        _ => OptionalLexiconImpact::None,
    };
    GateMetadata {
        timing_sensitive,
        requires_optional_lexicon_pack: matches!(
            optional_lexicon_pack_impact,
            OptionalLexiconImpact::Required
        ),
        optional_lexicon_pack_impact,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalEnvironment {
    pub norma_version: String,
    pub rustc: String,
    pub target: String,
    pub profile: String,
    pub os: String,
    pub arch: String,
    pub logical_cpus: usize,
    pub optional_lexicon_pack_loaded: bool,
}

impl EvalEnvironment {
    #[must_use]
    pub fn current() -> Self {
        Self {
            norma_version: env!("CARGO_PKG_VERSION").to_owned(),
            rustc: env!("NORMA_BUILD_RUSTC").to_owned(),
            target: env!("NORMA_BUILD_TARGET").to_owned(),
            profile: env!("NORMA_BUILD_PROFILE").to_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            logical_cpus: std::thread::available_parallelism().map_or(1, std::num::NonZero::get),
            optional_lexicon_pack_loaded: norma_store::optional_lexicon_pack_loaded(),
        }
    }
}

impl ToJson for EvalEnvironment {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("norma_version".into(), self.norma_version.to_json());
        m.insert("rustc".into(), self.rustc.to_json());
        m.insert("target".into(), self.target.to_json());
        m.insert("profile".into(), self.profile.to_json());
        m.insert("os".into(), self.os.to_json());
        m.insert("arch".into(), self.arch.to_json());
        m.insert("logical_cpus".into(), self.logical_cpus.to_json());
        m.insert(
            "optional_lexicon_pack_loaded".into(),
            self.optional_lexicon_pack_loaded.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for EvalEnvironment {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "EvalEnvironment")?;
        Ok(Self {
            norma_version: json_opt(m, "norma_version", "EvalEnvironment")?
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned()),
            rustc: json_req(m, "rustc", "EvalEnvironment")?,
            target: json_req(m, "target", "EvalEnvironment")?,
            profile: json_opt(m, "profile", "EvalEnvironment")?
                .unwrap_or_else(|| env!("NORMA_BUILD_PROFILE").to_owned()),
            os: json_req(m, "os", "EvalEnvironment")?,
            arch: json_req(m, "arch", "EvalEnvironment")?,
            logical_cpus: json_req(m, "logical_cpus", "EvalEnvironment")?,
            optional_lexicon_pack_loaded: json_opt(
                m,
                "optional_lexicon_pack_loaded",
                "EvalEnvironment",
            )?
            .unwrap_or(false),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckDependencySpec {
    pub id: String,
    pub passed: bool,
    pub timing_sensitive: bool,
    pub requires_optional_lexicon_pack: bool,
    pub optional_lexicon_pack_impact: OptionalLexiconImpact,
}

impl ToJson for CheckDependencySpec {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("id".into(), self.id.to_json());
        m.insert("passed".into(), self.passed.to_json());
        m.insert("timing_sensitive".into(), self.timing_sensitive.to_json());
        m.insert(
            "requires_optional_lexicon_pack".into(),
            self.requires_optional_lexicon_pack.to_json(),
        );
        m.insert(
            "optional_lexicon_pack_impact".into(),
            self.optional_lexicon_pack_impact.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for CheckDependencySpec {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "CheckDependencySpec")?;
        Ok(Self {
            id: json_req(m, "id", "CheckDependencySpec")?,
            passed: json_req(m, "passed", "CheckDependencySpec")?,
            timing_sensitive: json_req(m, "timing_sensitive", "CheckDependencySpec")?,
            requires_optional_lexicon_pack: json_req(
                m,
                "requires_optional_lexicon_pack",
                "CheckDependencySpec",
            )?,
            optional_lexicon_pack_impact: json_req(
                m,
                "optional_lexicon_pack_impact",
                "CheckDependencySpec",
            )?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScorecardCorrectness {
    pub all_passed: bool,
    pub passed_count: usize,
    pub total_count: usize,
    pub gate_ids: Vec<String>,
    pub failed_gate_ids: Vec<String>,
    pub checks: Vec<CheckDependencySpec>,
    pub optional_lexicon_pack_required_gates: Vec<String>,
    pub optional_lexicon_pack_affected_gates: Vec<String>,
}

impl ScorecardCorrectness {
    #[must_use]
    pub fn from_gates(gates: &[GateResult]) -> Self {
        let mut gate_ids = Vec::new();
        let mut failed_gate_ids = Vec::new();
        let mut checks = Vec::new();
        let mut required_lex = Vec::new();
        let mut affected_lex = Vec::new();
        let mut passed_count = 0usize;

        for g in gates {
            let meta = gate_metadata(&g.id);
            if meta.requires_optional_lexicon_pack {
                required_lex.push(g.id.clone());
            }
            if meta.optional_lexicon_pack_impact != OptionalLexiconImpact::None {
                affected_lex.push(g.id.clone());
            }
            if !meta.timing_sensitive {
                gate_ids.push(g.id.clone());
                if g.passed {
                    passed_count += 1;
                } else {
                    failed_gate_ids.push(g.id.clone());
                }
                checks.push(CheckDependencySpec {
                    id: g.id.clone(),
                    passed: g.passed,
                    timing_sensitive: false,
                    requires_optional_lexicon_pack: meta.requires_optional_lexicon_pack,
                    optional_lexicon_pack_impact: meta.optional_lexicon_pack_impact,
                });
            }
        }

        let total_count = gate_ids.len();
        Self {
            all_passed: failed_gate_ids.is_empty(),
            passed_count,
            total_count,
            gate_ids,
            failed_gate_ids,
            checks,
            optional_lexicon_pack_required_gates: required_lex,
            optional_lexicon_pack_affected_gates: affected_lex,
        }
    }
}

impl ToJson for ScorecardCorrectness {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("all_passed".into(), self.all_passed.to_json());
        m.insert("passed_count".into(), self.passed_count.to_json());
        m.insert("total_count".into(), self.total_count.to_json());
        m.insert("gate_ids".into(), self.gate_ids.to_json());
        m.insert("failed_gate_ids".into(), self.failed_gate_ids.to_json());
        m.insert("checks".into(), self.checks.to_json());
        m.insert(
            "optional_lexicon_pack_required_gates".into(),
            self.optional_lexicon_pack_required_gates.to_json(),
        );
        m.insert(
            "optional_lexicon_pack_affected_gates".into(),
            self.optional_lexicon_pack_affected_gates.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for ScorecardCorrectness {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "ScorecardCorrectness")?;
        Ok(Self {
            all_passed: json_req(m, "all_passed", "ScorecardCorrectness")?,
            passed_count: json_req(m, "passed_count", "ScorecardCorrectness")?,
            total_count: json_req(m, "total_count", "ScorecardCorrectness")?,
            gate_ids: json_req(m, "gate_ids", "ScorecardCorrectness")?,
            failed_gate_ids: json_req(m, "failed_gate_ids", "ScorecardCorrectness")?,
            checks: json_req(m, "checks", "ScorecardCorrectness")?,
            optional_lexicon_pack_required_gates: json_req(
                m,
                "optional_lexicon_pack_required_gates",
                "ScorecardCorrectness",
            )?,
            optional_lexicon_pack_affected_gates: json_req(
                m,
                "optional_lexicon_pack_affected_gates",
                "ScorecardCorrectness",
            )?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScorecardTiming {
    pub has_timing_sensitive_gates: bool,
    pub all_passed: bool,
    pub passed_count: usize,
    pub total_count: usize,
    pub timing_sensitive_gate_ids: Vec<String>,
    pub failed_gate_ids: Vec<String>,
    pub total_duration_ms: u64,
    pub per_gate_duration_ms: BTreeMap<String, u64>,
}

impl ScorecardTiming {
    #[must_use]
    pub fn from_gates(gates: &[GateResult], total_duration_ms: u64) -> Self {
        let mut timing_sensitive_gate_ids = Vec::new();
        let mut failed_gate_ids = Vec::new();
        let mut per_gate_duration_ms = BTreeMap::new();
        let mut passed_count = 0usize;

        for g in gates {
            per_gate_duration_ms.insert(g.id.clone(), g.duration_ms);
            if gate_metadata(&g.id).timing_sensitive {
                timing_sensitive_gate_ids.push(g.id.clone());
                if g.passed {
                    passed_count += 1;
                } else {
                    failed_gate_ids.push(g.id.clone());
                }
            }
        }

        let total_count = timing_sensitive_gate_ids.len();
        Self {
            has_timing_sensitive_gates: total_count > 0,
            all_passed: failed_gate_ids.is_empty(),
            passed_count,
            total_count,
            timing_sensitive_gate_ids,
            failed_gate_ids,
            total_duration_ms,
            per_gate_duration_ms,
        }
    }
}

impl ToJson for ScorecardTiming {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert(
            "has_timing_sensitive_gates".into(),
            self.has_timing_sensitive_gates.to_json(),
        );
        m.insert("all_passed".into(), self.all_passed.to_json());
        m.insert("passed_count".into(), self.passed_count.to_json());
        m.insert("total_count".into(), self.total_count.to_json());
        m.insert(
            "timing_sensitive_gate_ids".into(),
            self.timing_sensitive_gate_ids.to_json(),
        );
        m.insert("failed_gate_ids".into(), self.failed_gate_ids.to_json());
        m.insert("total_duration_ms".into(), self.total_duration_ms.to_json());
        m.insert(
            "per_gate_duration_ms".into(),
            self.per_gate_duration_ms.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for ScorecardTiming {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = json_obj(v, "ScorecardTiming")?;
        Ok(Self {
            has_timing_sensitive_gates: json_req(
                m,
                "has_timing_sensitive_gates",
                "ScorecardTiming",
            )?,
            all_passed: json_req(m, "all_passed", "ScorecardTiming")?,
            passed_count: json_req(m, "passed_count", "ScorecardTiming")?,
            total_count: json_req(m, "total_count", "ScorecardTiming")?,
            timing_sensitive_gate_ids: json_req(m, "timing_sensitive_gate_ids", "ScorecardTiming")?,
            failed_gate_ids: json_req(m, "failed_gate_ids", "ScorecardTiming")?,
            total_duration_ms: json_req(m, "total_duration_ms", "ScorecardTiming")?,
            per_gate_duration_ms: json_req(m, "per_gate_duration_ms", "ScorecardTiming")?,
        })
    }
}
