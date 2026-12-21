use std::collections::BTreeMap;

use crate::epistemic::{
    ChannelRoutingWeights, CorroborationSource, EpistemicPosture, EpistemicProjectionSignal,
    QualifierMismatchReport, QueryOutcomeKind, SlotCollisionResolution,
};
use crate::evolution::{
    ArithmeticHeaderSnapshot, BootstrapEvidenceKind, ClaimAssertion, EvolutionReceipt,
    ShadowAliasCandidate, ShadowBootstrapConfig, ShadowStatus, SymbolicPartition,
    SymbolicWriteAudit, VerificationReport, VerifierIssue, VerifierIssueKind,
};
use crate::json::{FromJson, JsonError, JsonValue, ToJson, write_json_escaped_str};
use crate::markdown_audit::{MarkdownAuditEntry, MarkdownAuditView};
use crate::markdown_wiki::{MarkdownWikiBundle, MarkdownWikiPage};
use crate::messy_corpus::{MessyCorpusSuite, MessyDocument, MessyQueryCase, MessySourceKind};

use super::{
    as_obj, impl_json_str_enum, impl_json_struct, opt_field, req_field, req_str, write_field_val,
    write_opt_field_skip_none,
};

impl_json_str_enum!(
    SymbolicPartition,
    "SymbolicPartition",
    |s: &SymbolicPartition| match s {
        SymbolicPartition::FactSingle => "fact_single",
        SymbolicPartition::EpisodeSet => "episode_set",
        SymbolicPartition::UserProfile => "user_profile",
        SymbolicPartition::RuleSchema => "rule_schema",
    },
    |s: &str| match s {
        "fact_single" => Some(SymbolicPartition::FactSingle),
        "episode_set" => Some(SymbolicPartition::EpisodeSet),
        "user_profile" => Some(SymbolicPartition::UserProfile),
        "rule_schema" => Some(SymbolicPartition::RuleSchema),
        _ => None,
    }
);

impl_json_str_enum!(
    BootstrapEvidenceKind,
    "BootstrapEvidenceKind",
    |s: &BootstrapEvidenceKind| match s {
        BootstrapEvidenceKind::ExplicitRename => "explicit_rename",
        BootstrapEvidenceKind::SharedSubjectCooccurrence => "shared_subject_cooccurrence",
        BootstrapEvidenceKind::SlotSynonym => "slot_synonym",
        BootstrapEvidenceKind::ConceptFacetCooccurrence => "concept_facet_cooccurrence",
    },
    |s: &str| match s {
        "explicit_rename" => Some(BootstrapEvidenceKind::ExplicitRename),
        "shared_subject_cooccurrence" => Some(BootstrapEvidenceKind::SharedSubjectCooccurrence),
        "slot_synonym" => Some(BootstrapEvidenceKind::SlotSynonym),
        "concept_facet_cooccurrence" => Some(BootstrapEvidenceKind::ConceptFacetCooccurrence),
        _ => None,
    }
);

impl_json_str_enum!(
    ShadowStatus,
    "ShadowStatus",
    |s: &ShadowStatus| match s {
        ShadowStatus::Staged => "staged",
        ShadowStatus::Promoted => "promoted",
        ShadowStatus::RolledBack => "rolled_back",
        ShadowStatus::Rejected => "rejected",
    },
    |s: &str| match s {
        "staged" => Some(ShadowStatus::Staged),
        "promoted" => Some(ShadowStatus::Promoted),
        "rolled_back" => Some(ShadowStatus::RolledBack),
        "rejected" => Some(ShadowStatus::Rejected),
        _ => None,
    }
);

impl_json_str_enum!(
    VerifierIssueKind,
    "VerifierIssueKind",
    |s: &VerifierIssueKind| match s {
        VerifierIssueKind::MissingEvidenceCitation => "missing_evidence_citation",
        VerifierIssueKind::SupersededCitation => "superseded_citation",
        VerifierIssueKind::InactiveOrUnknownCitation => "inactive_or_unknown_citation",
        VerifierIssueKind::CountMismatch => "count_mismatch",
        VerifierIssueKind::DateMismatch => "date_mismatch",
        VerifierIssueKind::SpanDaysMismatch => "span_days_mismatch",
        VerifierIssueKind::AbstentionRequired => "abstention_required",
    },
    |s: &str| match s {
        "missing_evidence_citation" => Some(VerifierIssueKind::MissingEvidenceCitation),
        "superseded_citation" => Some(VerifierIssueKind::SupersededCitation),
        "inactive_or_unknown_citation" => Some(VerifierIssueKind::InactiveOrUnknownCitation),
        "count_mismatch" => Some(VerifierIssueKind::CountMismatch),
        "date_mismatch" => Some(VerifierIssueKind::DateMismatch),
        "span_days_mismatch" => Some(VerifierIssueKind::SpanDaysMismatch),
        "abstention_required" => Some(VerifierIssueKind::AbstentionRequired),
        _ => None,
    }
);

impl_json_str_enum!(
    EpistemicPosture,
    "EpistemicPosture",
    |s: &EpistemicPosture| match s {
        EpistemicPosture::StrictActive => "strict_active",
        EpistemicPosture::ProfileGrounded => "profile_grounded",
        EpistemicPosture::RuleGrounded => "rule_grounded",
    },
    |s: &str| match s {
        "strict_active" => Some(EpistemicPosture::StrictActive),
        "profile_grounded" => Some(EpistemicPosture::ProfileGrounded),
        "rule_grounded" => Some(EpistemicPosture::RuleGrounded),
        _ => None,
    }
);

impl_json_str_enum!(
    QueryOutcomeKind,
    "QueryOutcomeKind",
    |s: &QueryOutcomeKind| s.as_str(),
    QueryOutcomeKind::from_str_opt
);

impl_json_str_enum!(
    MessySourceKind,
    "MessySourceKind",
    |s: &MessySourceKind| match s {
        MessySourceKind::SlackThread => "SlackThread",
        MessySourceKind::PrDiff => "PrDiff",
        MessySourceKind::IncidentLog => "IncidentLog",
        MessySourceKind::MeetingNote => "MeetingNote",
    },
    |s: &str| match s {
        "SlackThread" => Some(MessySourceKind::SlackThread),
        "PrDiff" => Some(MessySourceKind::PrDiff),
        "IncidentLog" => Some(MessySourceKind::IncidentLog),
        "MeetingNote" => Some(MessySourceKind::MeetingNote),
        _ => None,
    }
);

impl ToJson for SlotCollisionResolution {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::IdempotentMerge => JsonValue::String("IdempotentMerge".to_owned()),
            Self::SupersedeExisting => JsonValue::String("SupersedeExisting".to_owned()),
            Self::RejectSlotOccupied => JsonValue::String("RejectSlotOccupied".to_owned()),
            Self::QuarantineIncoming { conflict } => {
                let mut inner = BTreeMap::new();
                inner.insert("conflict".to_owned(), conflict.to_json());
                let mut outer = BTreeMap::new();
                outer.insert("QuarantineIncoming".to_owned(), JsonValue::Object(inner));
                JsonValue::Object(outer)
            }
            Self::ContestedFork { conflict_group } => {
                let mut inner = BTreeMap::new();
                inner.insert("conflict_group".to_owned(), conflict_group.to_json());
                let mut outer = BTreeMap::new();
                outer.insert("ContestedFork".to_owned(), JsonValue::Object(inner));
                JsonValue::Object(outer)
            }
        }
    }
}

impl FromJson for SlotCollisionResolution {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        if let Some(s) = v.as_str() {
            return match s {
                "IdempotentMerge" => Ok(Self::IdempotentMerge),
                "SupersedeExisting" => Ok(Self::SupersedeExisting),
                "RejectSlotOccupied" => Ok(Self::RejectSlotOccupied),
                other => Err(JsonError::new(format!(
                    "unknown SlotCollisionResolution '{other}'"
                ))),
            };
        }
        let outer = as_obj(v, "SlotCollisionResolution")?;
        if let Some(val) = outer.get("QuarantineIncoming") {
            let map = as_obj(val, "SlotCollisionResolution::QuarantineIncoming")?;
            return Ok(Self::QuarantineIncoming {
                conflict: req_field(
                    map,
                    "conflict",
                    "SlotCollisionResolution::QuarantineIncoming",
                )?,
            });
        }
        if let Some(val) = outer.get("ContestedFork") {
            let map = as_obj(val, "SlotCollisionResolution::ContestedFork")?;
            return Ok(Self::ContestedFork {
                conflict_group: req_field(
                    map,
                    "conflict_group",
                    "SlotCollisionResolution::ContestedFork",
                )?,
            });
        }
        Err(JsonError::new("unknown SlotCollisionResolution variant"))
    }
}

impl_json_struct!(
    SymbolicWriteAudit,
    "SymbolicWriteAudit" {
        partition,
        recommended_cardinality,
        cardinality_aligned
    }
);
impl_json_struct!(
    ShadowAliasCandidate,
    "ShadowAliasCandidate" {
        candidate_id,
        space_id,
        trigger,
        target,
        evidence_kind,
        support_count,
        pmi_milli,
        weight_milli,
        provenance_atom_ids,
        status,
        created_seq,
        promoted_seq
    }
);
impl_json_struct!(
    ShadowBootstrapConfig,
    "ShadowBootstrapConfig" {
        min_support_count,
        min_pmi_milli,
        max_candidates_per_space,
        max_expansion_terms_per_trigger
    }
);
impl_json_struct!(
    ClaimAssertion,
    "ClaimAssertion" {
        claim_id,
        cited_atom_ids,
        claimed_count,
        claimed_date_iso,
        claimed_span_days
    }
);
impl_json_struct!(
    ArithmeticHeaderSnapshot,
    "ArithmeticHeaderSnapshot" {
        active_set_count,
        timeline_event_count,
        timeline_span_days,
        timeline_dates_iso
    }
);
impl_json_struct!(VerifierIssue, "VerifierIssue" { claim_id, kind, detail });
impl_json_struct!(
    VerificationReport,
    "VerificationReport" {
        passed,
        abstention_triggered,
        verified_claims,
        rejected_claims,
        active_evidence_count,
        issues
    }
);
impl_json_struct!(
    EvolutionReceipt,
    "EvolutionReceipt" {
        receipt_id,
        evolution_space_id,
        target_space_id,
        failure_category,
        root_cause,
        lesson_rule,
        supersedes_receipt_id,
        outcome_kind,
        created_seq,
        active
    }
);
impl_json_struct!(
    CorroborationSource,
    "CorroborationSource" {
        session_id,
        e0_ancestors
    }
);
impl_json_struct!(
    EpistemicProjectionSignal,
    "EpistemicProjectionSignal" {
        posture,
        active_evidence_count,
        profile_partition_count,
        rule_partition_count,
        contested_count,
        abstention_recommended
    }
);
impl_json_struct!(
    ChannelRoutingWeights,
    "ChannelRoutingWeights" {
        canonical_key_milli,
        bm25_milli,
        concept_facet_milli,
        multihop_csr_milli,
        blob_index_milli,
        pinned_partition_milli,
        set_cardinality_cap,
        abstention_min_score_milli,
        revision
    }
);
impl_json_struct!(
    QualifierMismatchReport,
    "QualifierMismatchReport" {
        has_mismatch,
        unmatched_qualifiers,
        role_conflicts,
        entity_mismatch
    }
);
impl_json_struct!(
    MarkdownAuditEntry,
    "MarkdownAuditEntry" {
        atom_id,
        status,
        tier,
        revision,
        origin_seq,
        scope,
        superseded_by,
        evidence_blobs,
        clause
    }
);
impl_json_struct!(
    MarkdownAuditView,
    "MarkdownAuditView" {
        space_id,
        head_seq,
        entries
    }
);
impl_json_struct!(
    MessyDocument,
    "MessyDocument" {
        id,
        session_id,
        group_id,
        kind,
        timestamp_iso,
        author,
        body,
        tags
    }
);
impl_json_struct!(
    MessyQueryCase,
    "MessyQueryCase" {
        id,
        group_id,
        query,
        expected_evidence_ids,
        expected_min_sessions,
        expected_day_diff
    }
);
impl_json_struct!(
    MessyCorpusSuite,
    "MessyCorpusSuite" {
        documents,
        queries
    }
);

impl ToJson for MarkdownWikiPage {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("rel_path".to_owned(), self.rel_path.to_json());
        map.insert("title".to_owned(), self.title.to_json());
        map.insert("space_id".to_owned(), self.space_id.to_json());
        if let Some(ref sub) = self.subject {
            map.insert("subject".to_owned(), sub.to_json());
        }
        map.insert("content".to_owned(), self.content.to_json());
        map.insert("blake3_hex".to_owned(), self.blake3_hex.to_json());
        JsonValue::Object(map)
    }
    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field_val(out, &mut first, "rel_path", &self.rel_path);
        write_field_val(out, &mut first, "title", &self.title);
        write_field_val(out, &mut first, "space_id", &self.space_id);
        write_opt_field_skip_none(out, &mut first, "subject", &self.subject);
        write_field_val(out, &mut first, "content", &self.content);
        write_field_val(out, &mut first, "blake3_hex", &self.blake3_hex);
        out.push('}');
    }
}

impl FromJson for MarkdownWikiPage {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "MarkdownWikiPage")?;
        Ok(Self {
            rel_path: req_field(map, "rel_path", "MarkdownWikiPage")?,
            title: req_field(map, "title", "MarkdownWikiPage")?,
            space_id: req_field(map, "space_id", "MarkdownWikiPage")?,
            subject: opt_field(map, "subject", "MarkdownWikiPage")?,
            content: req_field(map, "content", "MarkdownWikiPage")?,
            blake3_hex: req_field(map, "blake3_hex", "MarkdownWikiPage")?,
        })
    }
}

impl ToJson for MarkdownWikiBundle {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        if let Some(ref sf) = self.space_filter {
            map.insert("space_filter".to_owned(), sf.to_json());
        }
        map.insert("head_seq".to_owned(), self.head_seq.to_json());
        map.insert("atom_count".to_owned(), self.atom_count.to_json());
        map.insert("contested_count".to_owned(), self.contested_count.to_json());
        map.insert("pages".to_owned(), self.pages.to_json());
        map.insert(
            "bundle_blake3_hex".to_owned(),
            self.bundle_blake3_hex.to_json(),
        );
        JsonValue::Object(map)
    }
    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_opt_field_skip_none(out, &mut first, "space_filter", &self.space_filter);
        write_field_val(out, &mut first, "head_seq", &self.head_seq);
        write_field_val(out, &mut first, "atom_count", &self.atom_count);
        write_field_val(out, &mut first, "contested_count", &self.contested_count);
        write_field_val(out, &mut first, "pages", &self.pages);
        write_field_val(
            out,
            &mut first,
            "bundle_blake3_hex",
            &self.bundle_blake3_hex,
        );
        out.push('}');
    }
}

impl FromJson for MarkdownWikiBundle {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "MarkdownWikiBundle")?;
        Ok(Self {
            space_filter: opt_field(map, "space_filter", "MarkdownWikiBundle")?,
            head_seq: req_field(map, "head_seq", "MarkdownWikiBundle")?,
            atom_count: req_field(map, "atom_count", "MarkdownWikiBundle")?,
            contested_count: req_field(map, "contested_count", "MarkdownWikiBundle")?,
            pages: req_field(map, "pages", "MarkdownWikiBundle")?,
            bundle_blake3_hex: req_field(map, "bundle_blake3_hex", "MarkdownWikiBundle")?,
        })
    }
}
