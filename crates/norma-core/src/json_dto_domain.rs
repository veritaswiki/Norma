use std::collections::BTreeMap;

use crate::causal_extract::{DeclarativeTriple, RelationPolarity};
use crate::causal_state::{CausalChainHop, CausalEntry, CausalEvent, CausalOp, Tier0DirectAnswer};
use crate::distill_contract::{
    ArbitrationSource, DistillCandidateInput, DistillSignalKind, DistilledAtomDraft,
    NoiseGateDecision, SlotArbitrationOutcome, SlotCollisionCase,
};
use crate::exemplar_knn::{
    BoundaryExemplar, KnnNeighbor, KnnVoteResult, LabeledExemplar, MultiScaleClassification,
    SymbolicEnsembleDecision,
};
use crate::json::{FromJson, JsonError, JsonValue, ToJson, write_json_escaped_str};
use crate::tier0_solver::{
    DatedEvidence, DeduplicatedCountAnswer, ExactDateDiffAnswer, GraphHopStep, GraphResolveResult,
    SvoFact, SymbolicClassification, SymbolicSample, Tier0Decision,
};

use super::{as_obj, impl_json_str_enum, impl_json_struct, req_field, req_str};

impl_json_str_enum!(
    Tier0Decision,
    "Tier0Decision",
    |s: &Tier0Decision| match s {
        Tier0Decision::DirectAnswer => "DirectAnswer",
        Tier0Decision::Tier1TieBreak => "Tier1TieBreak",
    },
    |s: &str| match s {
        "DirectAnswer" => Some(Tier0Decision::DirectAnswer),
        "Tier1TieBreak" => Some(Tier0Decision::Tier1TieBreak),
        _ => None,
    }
);

impl_json_str_enum!(
    DistillSignalKind,
    "DistillSignalKind",
    |s: &DistillSignalKind| match s {
        DistillSignalKind::UserCorrection => "user_correction",
        DistillSignalKind::ExplicitPreference => "explicit_preference",
        DistillSignalKind::StateChange => "state_change",
        DistillSignalKind::RelativeDate => "relative_date",
        DistillSignalKind::ArchitecturalDecision => "architectural_decision",
    },
    |s: &str| match s {
        "user_correction" => Some(DistillSignalKind::UserCorrection),
        "explicit_preference" => Some(DistillSignalKind::ExplicitPreference),
        "state_change" => Some(DistillSignalKind::StateChange),
        "relative_date" => Some(DistillSignalKind::RelativeDate),
        "architectural_decision" => Some(DistillSignalKind::ArchitecturalDecision),
        _ => None,
    }
);

impl ToJson for RelationPolarity {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Assert => JsonValue::String("Assert".to_owned()),
            Self::Update => JsonValue::String("Update".to_owned()),
            Self::Negate => JsonValue::String("Negate".to_owned()),
            Self::Replace { old_value } => {
                let mut inner = BTreeMap::new();
                inner.insert("old_value".to_owned(), old_value.to_json());
                let mut outer = BTreeMap::new();
                outer.insert("Replace".to_owned(), JsonValue::Object(inner));
                JsonValue::Object(outer)
            }
        }
    }
}

impl FromJson for RelationPolarity {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        if let Some(s) = v.as_str() {
            return match s {
                "Assert" => Ok(Self::Assert),
                "Update" => Ok(Self::Update),
                "Negate" => Ok(Self::Negate),
                other => Err(JsonError::new(format!(
                    "unknown RelationPolarity '{other}'"
                ))),
            };
        }
        let outer = as_obj(v, "RelationPolarity")?;
        let inner = outer
            .get("Replace")
            .ok_or_else(|| JsonError::new("expected Replace variant"))?;
        let map = as_obj(inner, "RelationPolarity::Replace")?;
        Ok(Self::Replace {
            old_value: req_field(map, "old_value", "RelationPolarity::Replace")?,
        })
    }
}

impl ToJson for CausalOp {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Assert => JsonValue::String("Assert".to_owned()),
            Self::Update => JsonValue::String("Update".to_owned()),
            Self::Negate => JsonValue::String("Negate".to_owned()),
            Self::Replace { old_value } => {
                let mut inner = BTreeMap::new();
                inner.insert("old_value".to_owned(), old_value.to_json());
                let mut outer = BTreeMap::new();
                outer.insert("Replace".to_owned(), JsonValue::Object(inner));
                JsonValue::Object(outer)
            }
        }
    }
}

impl FromJson for CausalOp {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        if let Some(s) = v.as_str() {
            return match s {
                "Assert" => Ok(Self::Assert),
                "Update" => Ok(Self::Update),
                "Negate" => Ok(Self::Negate),
                other => Err(JsonError::new(format!("unknown CausalOp '{other}'"))),
            };
        }
        let outer = as_obj(v, "CausalOp")?;
        let inner = outer
            .get("Replace")
            .ok_or_else(|| JsonError::new("expected Replace variant"))?;
        let map = as_obj(inner, "CausalOp::Replace")?;
        Ok(Self::Replace {
            old_value: req_field(map, "old_value", "CausalOp::Replace")?,
        })
    }
}

impl ToJson for SymbolicEnsembleDecision {
    fn to_json(&self) -> JsonValue {
        let mut outer = BTreeMap::new();
        match self {
            Self::DirectAnswer(ans) => {
                outer.insert("DirectAnswer".to_owned(), ans.to_json());
            }
            Self::TieBreak {
                boundary_exemplars,
                formatted_hint,
            } => {
                let mut inner = BTreeMap::new();
                inner.insert(
                    "boundary_exemplars".to_owned(),
                    boundary_exemplars.to_json(),
                );
                inner.insert("formatted_hint".to_owned(), formatted_hint.to_json());
                outer.insert("TieBreak".to_owned(), JsonValue::Object(inner));
            }
        }
        JsonValue::Object(outer)
    }
}

impl FromJson for SymbolicEnsembleDecision {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let outer = as_obj(v, "SymbolicEnsembleDecision")?;
        if let Some(val) = outer.get("DirectAnswer") {
            return Ok(Self::DirectAnswer(Tier0DirectAnswer::from_json(val)?));
        }
        if let Some(val) = outer.get("TieBreak") {
            let map = as_obj(val, "SymbolicEnsembleDecision::TieBreak")?;
            return Ok(Self::TieBreak {
                boundary_exemplars: req_field(
                    map,
                    "boundary_exemplars",
                    "SymbolicEnsembleDecision::TieBreak",
                )?,
                formatted_hint: req_field(
                    map,
                    "formatted_hint",
                    "SymbolicEnsembleDecision::TieBreak",
                )?,
            });
        }
        Err(JsonError::new("unknown SymbolicEnsembleDecision variant"))
    }
}

impl ToJson for ArbitrationSource {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::DecisionModel => {
                map.insert("kind".to_owned(), "decision_model".to_json());
            }
            Self::DeterministicFallback { reason } => {
                map.insert("kind".to_owned(), "deterministic_fallback".to_json());
                map.insert("reason".to_owned(), reason.to_json());
            }
        }
        JsonValue::Object(map)
    }
}

impl FromJson for ArbitrationSource {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "ArbitrationSource")?;
        let kind: String = req_field(map, "kind", "ArbitrationSource")?;
        match kind.as_str() {
            "decision_model" => Ok(Self::DecisionModel),
            "deterministic_fallback" => Ok(Self::DeterministicFallback {
                reason: req_field(map, "reason", "ArbitrationSource")?,
            }),
            other => Err(JsonError::new(format!(
                "unknown ArbitrationSource '{other}'"
            ))),
        }
    }
}

impl ToJson for NoiseGateDecision {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::Skip { reason } => {
                map.insert("decision".to_owned(), "skip".to_json());
                map.insert("reason".to_owned(), reason.to_json());
            }
            Self::Compile { priority, signals } => {
                map.insert("decision".to_owned(), "compile".to_json());
                map.insert("priority".to_owned(), priority.to_json());
                map.insert("signals".to_owned(), signals.to_json());
            }
        }
        JsonValue::Object(map)
    }
}

impl FromJson for NoiseGateDecision {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "NoiseGateDecision")?;
        let decision: String = req_field(map, "decision", "NoiseGateDecision")?;
        match decision.as_str() {
            "skip" => {
                let raw: String = req_field(map, "reason", "NoiseGateDecision")?;
                let reason = match raw.as_str() {
                    "distill_self_echo" => "distill_self_echo",
                    "diagnostic_log_blob" => "diagnostic_log_blob",
                    "empty_text" => "empty_text",
                    "system_injected_context" => "system_injected_context",
                    "diagnostic_log_dump" => "diagnostic_log_dump",
                    "low_signal_chatter" => "low_signal_chatter",
                    other => {
                        return Err(JsonError::new(format!(
                            "unknown NoiseGateDecision skip reason '{other}'"
                        )));
                    }
                };
                Ok(Self::Skip { reason })
            }
            "compile" => Ok(Self::Compile {
                priority: req_field(map, "priority", "NoiseGateDecision")?,
                signals: req_field(map, "signals", "NoiseGateDecision")?,
            }),
            other => Err(JsonError::new(format!(
                "unknown NoiseGateDecision '{other}'"
            ))),
        }
    }
}

impl_json_struct!(
    DeclarativeTriple,
    "DeclarativeTriple" {
        subject,
        relation,
        object,
        polarity,
        temporal_marker,
        source_id,
        tx_seq
    }
);
impl_json_struct!(
    CausalEvent,
    "CausalEvent" {
        subject,
        slot,
        value,
        op,
        effective_day,
        anchor_iso,
        seq,
        source_id,
        is_set
    }
);
impl_json_struct!(
    CausalEntry,
    "CausalEntry" {
        subject,
        slot,
        value,
        effective_day,
        anchor_iso,
        seq,
        source_id
    }
);
impl_json_struct!(
    Tier0DirectAnswer,
    "Tier0DirectAnswer" {
        answer,
        confidence_milli,
        supporting_atom_ids,
        audit_trail
    }
);
impl_json_struct!(
    CausalChainHop,
    "CausalChainHop" {
        subject,
        relation,
        object,
        source_id,
        tx_seq
    }
);
impl_json_struct!(
    SvoFact,
    "SvoFact" {
        subject,
        relation,
        object,
        timestamp_ms,
        active
    }
);
impl_json_struct!(
    GraphHopStep,
    "GraphHopStep" {
        subject,
        relation,
        object,
        timestamp_ms
    }
);
impl_json_struct!(
    GraphResolveResult,
    "GraphResolveResult" {
        answer,
        hops,
        visited_nodes
    }
);
impl_json_struct!(DatedEvidence, "DatedEvidence" { id, text, anchor_iso });
impl_json_struct!(
    ExactDateDiffAnswer,
    "ExactDateDiffAnswer" {
        from_iso,
        to_iso,
        abs_days,
        matched_ids
    }
);
impl_json_struct!(
    DeduplicatedCountAnswer,
    "DeduplicatedCountAnswer" {
        count,
        canonical_items
    }
);
impl_json_struct!(SymbolicSample, "SymbolicSample" { id, text, label });
impl_json_struct!(
    SymbolicClassification,
    "SymbolicClassification" {
        predicted_label,
        decision,
        confidence_milli,
        margin_milli,
        top_candidates
    }
);
impl_json_struct!(LabeledExemplar, "LabeledExemplar" { id, text, label });
impl_json_struct!(KnnNeighbor, "KnnNeighbor" { id, label, score_milli });
impl_json_struct!(
    KnnVoteResult,
    "KnnVoteResult" {
        predicted_label,
        confidence_milli,
        margin_milli,
        top_neighbors,
        label_votes
    }
);
impl_json_struct!(
    BoundaryExemplar,
    "BoundaryExemplar" {
        id,
        label,
        text,
        score_milli
    }
);
impl_json_struct!(
    MultiScaleClassification,
    "MultiScaleClassification" {
        predicted_label,
        confidence_milli,
        margin_milli,
        class_votes,
        decision
    }
);
impl_json_struct!(
    DistillCandidateInput,
    "DistillCandidateInput" {
        event_seq,
        space_id,
        scope,
        blob_id,
        blob_kind,
        source_atom_id,
        actor_harness,
        session_id,
        anchor_iso_date,
        text
    }
);
impl_json_struct!(
    DistilledAtomDraft,
    "DistilledAtomDraft" {
        subject,
        slot,
        cardinality,
        value,
        confidence_milli,
        source_event_seq,
        source_blob_id
    }
);
impl_json_struct!(
    SlotCollisionCase,
    "SlotCollisionCase" {
        space_id,
        subject,
        slot,
        existing_atom_id,
        existing_value,
        existing_cardinality,
        candidate_value,
        candidate_cardinality,
        candidate_confidence_milli
    }
);
impl_json_struct!(
    SlotArbitrationOutcome,
    "SlotArbitrationOutcome" {
        resolved_cardinality,
        supersede_existing,
        score_milli,
        source
    }
);
