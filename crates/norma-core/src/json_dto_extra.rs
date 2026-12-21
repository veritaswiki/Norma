use crate::canonical::{ConceptFacet, EntityProfileCluster, ExtendedConceptFacet};
use crate::compiler::{PairwiseDateDiff, PinnedPartition, TemporalDurationAnswer};
use crate::folding::{
    ChapterSynopsis, DocumentSynopsis, FoldSectionRange, MicroAtomSlice, NarrativeTile,
    SalientEntity, StructuralFoldIndex, SynopsisPhase,
};
use crate::g26_budget::{
    EqualBudgetConfig, EqualBudgetPack, EqualBudgetTelemetry, EvidenceCandidate,
    EvidencePackingPlan, G26QueryMode, QueryIntent, SelectedEvidence,
};
use crate::geo_hierarchy::{GeoHop, GeoResolveResult, HierarchyLevel};
use crate::json::{FromJson, JsonError, JsonValue, ToJson, write_json_escaped_str};
use crate::redact::{RedactHit, RedactMode, RedactOutcome};
use crate::tokenize::{TokenKind, TokenizedTerm};

use super::{impl_json_str_enum, impl_json_struct, req_str};

impl_json_str_enum!(
    PinnedPartition,
    "PinnedPartition",
    |s: &PinnedPartition| match s {
        PinnedPartition::General => "general",
        PinnedPartition::UserProfilePreference => "user_profile_preference",
        PinnedPartition::PinnedRuleSchema => "pinned_rule_schema",
    },
    |s: &str| match s {
        "general" => Some(PinnedPartition::General),
        "user_profile_preference" => Some(PinnedPartition::UserProfilePreference),
        "pinned_rule_schema" => Some(PinnedPartition::PinnedRuleSchema),
        _ => None,
    }
);

impl_json_str_enum!(
    G26QueryMode,
    "G26QueryMode",
    |s: &G26QueryMode| match s {
        G26QueryMode::SingleFact => "SingleFact",
        G26QueryMode::Aggregation => "Aggregation",
        G26QueryMode::MultiSession => "MultiSession",
        G26QueryMode::Comparison => "Comparison",
        G26QueryMode::Temporal => "Temporal",
    },
    |s: &str| match s {
        "SingleFact" => Some(G26QueryMode::SingleFact),
        "Aggregation" => Some(G26QueryMode::Aggregation),
        "MultiSession" => Some(G26QueryMode::MultiSession),
        "Comparison" => Some(G26QueryMode::Comparison),
        "Temporal" => Some(G26QueryMode::Temporal),
        _ => None,
    }
);

impl_json_str_enum!(
    QueryIntent,
    "QueryIntent",
    |s: &QueryIntent| match s {
        QueryIntent::SingleFact => "SingleFact",
        QueryIntent::MultiSessionEnumeration => "MultiSessionEnumeration",
        QueryIntent::MultiHopRelational => "MultiHopRelational",
        QueryIntent::TemporalReasoning => "TemporalReasoning",
        QueryIntent::LongDocumentSummary => "LongDocumentSummary",
        QueryIntent::InContextClassification => "InContextClassification",
        QueryIntent::AbstentionCheck => "AbstentionCheck",
    },
    |s: &str| match s {
        "SingleFact" => Some(QueryIntent::SingleFact),
        "MultiSessionEnumeration" => Some(QueryIntent::MultiSessionEnumeration),
        "MultiHopRelational" => Some(QueryIntent::MultiHopRelational),
        "TemporalReasoning" => Some(QueryIntent::TemporalReasoning),
        "LongDocumentSummary" => Some(QueryIntent::LongDocumentSummary),
        "InContextClassification" => Some(QueryIntent::InContextClassification),
        "AbstentionCheck" => Some(QueryIntent::AbstentionCheck),
        _ => None,
    }
);

impl_json_str_enum!(
    HierarchyLevel,
    "HierarchyLevel",
    |s: &HierarchyLevel| match s {
        HierarchyLevel::City => "City",
        HierarchyLevel::AdminRegion => "AdminRegion",
        HierarchyLevel::Country => "Country",
        HierarchyLevel::Continent => "Continent",
        HierarchyLevel::CloudZone => "CloudZone",
        HierarchyLevel::Category => "Category",
    },
    |s: &str| match s {
        "City" => Some(HierarchyLevel::City),
        "AdminRegion" => Some(HierarchyLevel::AdminRegion),
        "Country" => Some(HierarchyLevel::Country),
        "Continent" => Some(HierarchyLevel::Continent),
        "CloudZone" => Some(HierarchyLevel::CloudZone),
        "Category" => Some(HierarchyLevel::Category),
        _ => None,
    }
);

impl_json_str_enum!(
    ConceptFacet,
    "ConceptFacet",
    |s: &ConceptFacet| match s {
        ConceptFacet::DietFood => "diet_food",
        ConceptFacet::ResidenceLocation => "residence_location",
        ConceptFacet::CareerWork => "career_work",
        ConceptFacet::HobbyInterest => "hobby_interest",
        ConceptFacet::FamilyRelations => "family_relations",
        ConceptFacet::ScheduleEvent => "schedule_event",
        ConceptFacet::PurchaseItem => "purchase_item",
        ConceptFacet::RulePolicy => "rule_policy",
    },
    |s: &str| match s {
        "diet_food" => Some(ConceptFacet::DietFood),
        "residence_location" => Some(ConceptFacet::ResidenceLocation),
        "career_work" => Some(ConceptFacet::CareerWork),
        "hobby_interest" => Some(ConceptFacet::HobbyInterest),
        "family_relations" => Some(ConceptFacet::FamilyRelations),
        "schedule_event" => Some(ConceptFacet::ScheduleEvent),
        "purchase_item" => Some(ConceptFacet::PurchaseItem),
        "rule_policy" => Some(ConceptFacet::RulePolicy),
        _ => None,
    }
);

impl_json_str_enum!(
    ExtendedConceptFacet,
    "ExtendedConceptFacet",
    |s: &ExtendedConceptFacet| match s {
        ExtendedConceptFacet::MaritalRelationship => "MaritalRelationship",
        ExtendedConceptFacet::NationalityOrigin => "NationalityOrigin",
        ExtendedConceptFacet::HobbiesActivities => "HobbiesActivities",
        ExtendedConceptFacet::EducationCareer => "EducationCareer",
        ExtendedConceptFacet::FamilyPets => "FamilyPets",
        ExtendedConceptFacet::HealthSelfCare => "HealthSelfCare",
        ExtendedConceptFacet::TravelEvents => "TravelEvents",
        ExtendedConceptFacet::ShoppingCoupons => "ShoppingCoupons",
        ExtendedConceptFacet::PreferencesHabits => "PreferencesHabits",
        ExtendedConceptFacet::DietFood => "DietFood",
        ExtendedConceptFacet::ResidenceLocation => "ResidenceLocation",
        ExtendedConceptFacet::RulePolicy => "RulePolicy",
    },
    |s: &str| match s {
        "MaritalRelationship" => Some(ExtendedConceptFacet::MaritalRelationship),
        "NationalityOrigin" => Some(ExtendedConceptFacet::NationalityOrigin),
        "HobbiesActivities" => Some(ExtendedConceptFacet::HobbiesActivities),
        "EducationCareer" => Some(ExtendedConceptFacet::EducationCareer),
        "FamilyPets" => Some(ExtendedConceptFacet::FamilyPets),
        "HealthSelfCare" => Some(ExtendedConceptFacet::HealthSelfCare),
        "TravelEvents" => Some(ExtendedConceptFacet::TravelEvents),
        "ShoppingCoupons" => Some(ExtendedConceptFacet::ShoppingCoupons),
        "PreferencesHabits" => Some(ExtendedConceptFacet::PreferencesHabits),
        "DietFood" => Some(ExtendedConceptFacet::DietFood),
        "ResidenceLocation" => Some(ExtendedConceptFacet::ResidenceLocation),
        "RulePolicy" => Some(ExtendedConceptFacet::RulePolicy),
        _ => None,
    }
);

impl_json_str_enum!(
    SynopsisPhase,
    "SynopsisPhase",
    |s: &SynopsisPhase| match s {
        SynopsisPhase::Beginning => "Beginning",
        SynopsisPhase::MiddleTurningPoint => "MiddleTurningPoint",
        SynopsisPhase::Ending => "Ending",
    },
    |s: &str| match s {
        "Beginning" => Some(SynopsisPhase::Beginning),
        "MiddleTurningPoint" => Some(SynopsisPhase::MiddleTurningPoint),
        "Ending" => Some(SynopsisPhase::Ending),
        _ => None,
    }
);

impl_json_str_enum!(
    TokenKind,
    "TokenKind",
    |s: &TokenKind| match s {
        TokenKind::ExactCompound => "exact_compound",
        TokenKind::SubCompound => "sub_compound",
        TokenKind::CjkTrigram => "cjk_trigram",
        TokenKind::SepFolded => "sep_folded",
        TokenKind::CjkBigram => "cjk_bigram",
        TokenKind::SubToken => "sub_token",
        TokenKind::CjkUnigram => "cjk_unigram",
    },
    |s: &str| match s {
        "exact_compound" => Some(TokenKind::ExactCompound),
        "sub_compound" => Some(TokenKind::SubCompound),
        "cjk_trigram" => Some(TokenKind::CjkTrigram),
        "sep_folded" => Some(TokenKind::SepFolded),
        "cjk_bigram" => Some(TokenKind::CjkBigram),
        "sub_token" => Some(TokenKind::SubToken),
        "cjk_unigram" => Some(TokenKind::CjkUnigram),
        _ => None,
    }
);

impl_json_str_enum!(
    RedactMode,
    "RedactMode",
    |s: &RedactMode| match s {
        RedactMode::Redact => "Redact",
        RedactMode::StrictReject => "StrictReject",
    },
    |s: &str| match s {
        "Redact" => Some(RedactMode::Redact),
        "StrictReject" => Some(RedactMode::StrictReject),
        _ => None,
    }
);

impl_json_struct!(PairwiseDateDiff, "PairwiseDateDiff" { from_iso, to_iso, days_diff });
impl_json_struct!(
    TemporalDurationAnswer,
    "TemporalDurationAnswer" {
        answer,
        days_diff,
        years_diff,
        from_iso,
        to_iso,
        supporting_ids
    }
);
impl_json_struct!(
    EvidenceCandidate,
    "EvidenceCandidate" {
        id,
        session_id,
        timestamp_iso,
        text,
        relevance_milli,
        pinned
    }
);
impl_json_struct!(
    EqualBudgetConfig,
    "EqualBudgetConfig" {
        max_tokens,
        query_mode,
        max_per_session,
        static_header,
        group_id
    }
);
impl_json_struct!(
    SelectedEvidence,
    "SelectedEvidence" {
        id,
        session_id,
        tokens,
        marginal_gain_milli,
        covered_facets
    }
);
impl_json_struct!(
    EqualBudgetTelemetry,
    "EqualBudgetTelemetry" {
        total_tokens,
        prefix_tokens,
        dynamic_tokens,
        distinct_sessions,
        covered_query_facets,
        total_query_facets,
        snr_per_1k_tokens_milli,
        prefix_hash_hex,
        prefix_unchanged
    }
);
impl_json_struct!(
    EqualBudgetPack,
    "EqualBudgetPack" {
        frozen_prefix,
        dynamic_body,
        full_prompt,
        selected,
        telemetry
    }
);
impl_json_struct!(
    EvidencePackingPlan,
    "EvidencePackingPlan" {
        intent,
        g26_mode,
        prefix_ratio_milli,
        delta_ratio_milli,
        max_per_session,
        target_snippet_tokens,
        max_distinct_items
    }
);
impl_json_struct!(
    FoldSectionRange,
    "FoldSectionRange" {
        section_index,
        title,
        byte_start,
        byte_end,
        entities,
        transitions,
        sequence_markers
    }
);
impl_json_struct!(
    StructuralFoldIndex,
    "StructuralFoldIndex" {
        doc_id,
        total_bytes,
        section_count,
        sections,
        global_entities
    }
);
impl_json_struct!(
    SalientEntity,
    "SalientEntity" {
        name,
        mentions,
        section_spread,
        salience_score
    }
);
impl_json_struct!(
    ChapterSynopsis,
    "ChapterSynopsis" {
        chapter_index,
        phase,
        title,
        key_sentence,
        entities,
        byte_start,
        byte_end
    }
);
impl_json_struct!(
    DocumentSynopsis,
    "DocumentSynopsis" {
        doc_id,
        total_bytes,
        token_count,
        chapters,
        salient_entities,
        rendered
    }
);
impl_json_struct!(
    NarrativeTile,
    "NarrativeTile" {
        tile_index,
        byte_start,
        byte_end,
        char_start,
        char_end,
        excerpt
    }
);
impl_json_struct!(
    MicroAtomSlice,
    "MicroAtomSlice" {
        slice_index,
        byte_start,
        byte_end,
        token_len,
        text
    }
);
impl_json_struct!(GeoHop, "GeoHop" { from, relation, to });
impl_json_struct!(GeoResolveResult, "GeoResolveResult" { answer, hops });
impl_json_struct!(
    EntityProfileCluster,
    "EntityProfileCluster" {
        canonical_entity,
        aliases,
        item_ids,
        facets
    }
);
impl_json_struct!(
    TokenizedTerm,
    "TokenizedTerm" {
        hash,
        text,
        kind,
        weight_milli,
        tf
    }
);
impl_json_struct!(RedactHit, "RedactHit" { rule_id, count });
impl_json_struct!(RedactOutcome, "RedactOutcome" { sanitized, hits });
