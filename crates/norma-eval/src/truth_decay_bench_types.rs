use std::collections::BTreeMap;

use norma_core::json::{JsonValue, ToJson};

use crate::corpus_loader::LatencyUsSummary;
use crate::harness::{CheckDependencySpec, EvalEnvironment};

#[derive(Clone, Debug, PartialEq)]
pub struct SlotSupersessionMetric {
    pub total_updates: usize,
    pub final_active_matched: bool,
    pub superseded_count: usize,
    pub resurrected_stale_count: usize,
    pub accuracy: f64,
    pub passed: bool,
}

impl ToJson for SlotSupersessionMetric {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("total_updates".into(), self.total_updates.to_json());
        m.insert(
            "final_active_matched".into(),
            self.final_active_matched.to_json(),
        );
        m.insert("superseded_count".into(), self.superseded_count.to_json());
        m.insert(
            "resurrected_stale_count".into(),
            self.resurrected_stale_count.to_json(),
        );
        m.insert("accuracy".into(), self.accuracy.to_json());
        m.insert("passed".into(), self.passed.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContestedForkMetric {
    pub total_forks: usize,
    pub captured_forks: usize,
    pub compile_conflict_markers: usize,
    pub capture_rate: f64,
    pub passed: bool,
}

impl ToJson for ContestedForkMetric {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("total_forks".into(), self.total_forks.to_json());
        m.insert("captured_forks".into(), self.captured_forks.to_json());
        m.insert(
            "compile_conflict_markers".into(),
            self.compile_conflict_markers.to_json(),
        );
        m.insert("capture_rate".into(), self.capture_rate.to_json());
        m.insert("passed".into(), self.passed.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EchoChamberMetric {
    pub total_trials: usize,
    pub self_corroboration_rejected: usize,
    pub disjoint_control_promoted: bool,
    pub rejection_rate: f64,
    pub passed: bool,
}

impl ToJson for EchoChamberMetric {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("total_trials".into(), self.total_trials.to_json());
        m.insert(
            "self_corroboration_rejected".into(),
            self.self_corroboration_rejected.to_json(),
        );
        m.insert(
            "disjoint_control_promoted".into(),
            self.disjoint_control_promoted.to_json(),
        );
        m.insert("rejection_rate".into(), self.rejection_rate.to_json());
        m.insert("passed".into(), self.passed.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileDigestDriftMetric {
    pub total_files: usize,
    pub mutated_files: usize,
    pub true_positives: usize,
    pub false_negatives: usize,
    pub true_negatives: usize,
    pub false_positives: usize,
    pub accuracy: f64,
    pub passed: bool,
}

impl ToJson for FileDigestDriftMetric {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("total_files".into(), self.total_files.to_json());
        m.insert("mutated_files".into(), self.mutated_files.to_json());
        m.insert("true_positives".into(), self.true_positives.to_json());
        m.insert("false_negatives".into(), self.false_negatives.to_json());
        m.insert("true_negatives".into(), self.true_negatives.to_json());
        m.insert("false_positives".into(), self.false_positives.to_json());
        m.insert("accuracy".into(), self.accuracy.to_json());
        m.insert("passed".into(), self.passed.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug)]
pub struct ReproducibilityLatencyMetric {
    pub llm_tokens_used: u64,
    pub probe_iterations: usize,
    pub recall_latency_us: LatencyUsSummary,
    pub compile_latency_us: LatencyUsSummary,
    pub run1_canonical_blake3: String,
    pub run2_canonical_blake3: String,
    pub byte_exact_reproducible: bool,
    pub passed: bool,
}

impl ToJson for ReproducibilityLatencyMetric {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("llm_tokens_used".into(), self.llm_tokens_used.to_json());
        m.insert("probe_iterations".into(), self.probe_iterations.to_json());
        m.insert("recall_latency_us".into(), self.recall_latency_us.to_json());
        m.insert(
            "compile_latency_us".into(),
            self.compile_latency_us.to_json(),
        );
        m.insert(
            "run1_canonical_blake3".into(),
            self.run1_canonical_blake3.to_json(),
        );
        m.insert(
            "run2_canonical_blake3".into(),
            self.run2_canonical_blake3.to_json(),
        );
        m.insert(
            "byte_exact_reproducible".into(),
            self.byte_exact_reproducible.to_json(),
        );
        m.insert("passed".into(), self.passed.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReproducibilityCorrectnessMetric {
    pub llm_tokens_used: u64,
    pub run1_canonical_blake3: String,
    pub run2_canonical_blake3: String,
    pub byte_exact_reproducible: bool,
    pub passed: bool,
}

impl ToJson for ReproducibilityCorrectnessMetric {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("llm_tokens_used".into(), self.llm_tokens_used.to_json());
        m.insert(
            "run1_canonical_blake3".into(),
            self.run1_canonical_blake3.to_json(),
        );
        m.insert(
            "run2_canonical_blake3".into(),
            self.run2_canonical_blake3.to_json(),
        );
        m.insert(
            "byte_exact_reproducible".into(),
            self.byte_exact_reproducible.to_json(),
        );
        m.insert("passed".into(), self.passed.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TruthDecayCorrectness {
    pub all_passed: bool,
    pub slot_supersession: SlotSupersessionMetric,
    pub contested_fork: ContestedForkMetric,
    pub echo_chamber: EchoChamberMetric,
    pub file_digest_drift: FileDigestDriftMetric,
    pub reproducibility: ReproducibilityCorrectnessMetric,
    pub checks: Vec<CheckDependencySpec>,
    pub optional_lexicon_pack_required_checks: Vec<String>,
    pub optional_lexicon_pack_affected_checks: Vec<String>,
}

impl ToJson for TruthDecayCorrectness {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("all_passed".into(), self.all_passed.to_json());
        m.insert("slot_supersession".into(), self.slot_supersession.to_json());
        m.insert("contested_fork".into(), self.contested_fork.to_json());
        m.insert("echo_chamber".into(), self.echo_chamber.to_json());
        m.insert("file_digest_drift".into(), self.file_digest_drift.to_json());
        m.insert("reproducibility".into(), self.reproducibility.to_json());
        m.insert("checks".into(), self.checks.to_json());
        m.insert(
            "optional_lexicon_pack_required_checks".into(),
            self.optional_lexicon_pack_required_checks.to_json(),
        );
        m.insert(
            "optional_lexicon_pack_affected_checks".into(),
            self.optional_lexicon_pack_affected_checks.to_json(),
        );
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug)]
pub struct TruthDecayTiming {
    pub hardware_dependent: bool,
    pub probe_iterations: usize,
    pub total_duration_ms: u64,
    pub recall_latency_us: LatencyUsSummary,
    pub compile_latency_us: LatencyUsSummary,
}

impl ToJson for TruthDecayTiming {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert(
            "hardware_dependent".into(),
            self.hardware_dependent.to_json(),
        );
        m.insert("probe_iterations".into(), self.probe_iterations.to_json());
        m.insert("total_duration_ms".into(), self.total_duration_ms.to_json());
        m.insert("recall_latency_us".into(), self.recall_latency_us.to_json());
        m.insert(
            "compile_latency_us".into(),
            self.compile_latency_us.to_json(),
        );
        JsonValue::Object(m)
    }
}

#[derive(Clone)]
pub struct TruthDecayReport {
    pub benchmark: String,
    pub seed: String,
    pub all_passed: bool,
    pub correctness: TruthDecayCorrectness,
    pub timing: TruthDecayTiming,
    pub environment: EvalEnvironment,
    pub slot_supersession: SlotSupersessionMetric,
    pub contested_fork: ContestedForkMetric,
    pub echo_chamber: EchoChamberMetric,
    pub file_digest_drift: FileDigestDriftMetric,
    pub reproducibility_latency: ReproducibilityLatencyMetric,
}

impl std::fmt::Debug for TruthDecayReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TruthDecayReport")
            .field("all_passed", &self.all_passed)
            .field("slot_supersession", &self.slot_supersession.passed)
            .field("contested_fork", &self.contested_fork.passed)
            .field("echo_chamber", &self.echo_chamber.passed)
            .field("file_digest_drift", &self.file_digest_drift.passed)
            .finish_non_exhaustive()
    }
}

impl ToJson for TruthDecayReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("benchmark".into(), self.benchmark.to_json());
        m.insert("seed".into(), self.seed.to_json());
        m.insert("all_passed".into(), self.all_passed.to_json());
        m.insert("correctness".into(), self.correctness.to_json());
        m.insert("timing".into(), self.timing.to_json());
        m.insert("environment".into(), self.environment.to_json());
        m.insert("slot_supersession".into(), self.slot_supersession.to_json());
        m.insert("contested_fork".into(), self.contested_fork.to_json());
        m.insert("echo_chamber".into(), self.echo_chamber.to_json());
        m.insert("file_digest_drift".into(), self.file_digest_drift.to_json());
        m.insert(
            "reproducibility_latency".into(),
            self.reproducibility_latency.to_json(),
        );
        JsonValue::Object(m)
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct CanonicalProofSnapshot {
    pub(super) seed: u64,
    pub(super) slot_supersession: SlotSupersessionMetric,
    pub(super) contested_fork: ContestedForkMetric,
    pub(super) echo_chamber: EchoChamberMetric,
    pub(super) file_digest_drift: FileDigestDriftMetric,
    pub(super) final_recall_clauses: Vec<String>,
    pub(super) within_run_compile_byte_exact: bool,
    pub(super) final_compile_canonical_lines: Vec<String>,
}

impl ToJson for CanonicalProofSnapshot {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("seed".into(), self.seed.to_json());
        m.insert("slot_supersession".into(), self.slot_supersession.to_json());
        m.insert("contested_fork".into(), self.contested_fork.to_json());
        m.insert("echo_chamber".into(), self.echo_chamber.to_json());
        m.insert("file_digest_drift".into(), self.file_digest_drift.to_json());
        m.insert(
            "final_recall_clauses".into(),
            self.final_recall_clauses.to_json(),
        );
        m.insert(
            "within_run_compile_byte_exact".into(),
            self.within_run_compile_byte_exact.to_json(),
        );
        m.insert(
            "final_compile_canonical_lines".into(),
            self.final_compile_canonical_lines.to_json(),
        );
        JsonValue::Object(m)
    }
}

pub(super) struct SingleRunOutcome {
    pub(super) proof: CanonicalProofSnapshot,
    pub(super) recall_ns: Vec<u64>,
    pub(super) compile_ns: Vec<u64>,
}
