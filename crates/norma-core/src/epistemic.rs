#[path = "epistemic_credit.rs"]
mod credit;
#[path = "epistemic_policy.rs"]
mod policy;
#[path = "epistemic_qualifier.rs"]
mod qualifier;

pub use credit::{
    ABSTENTION_MIN_SCORE_CAP, AUTHORITY_NEUTRAL_OFFSET, ChannelRoutingWeights,
    MAX_WEIGHT_STEP_MILLI, QueryOutcomeKind, SET_CARDINALITY_DEFAULT_CAP, SET_CARDINALITY_MAX_CAP,
    SET_CARDINALITY_MIN_CAP, WEIGHT_DEFAULT_MILLI, WEIGHT_MAX_MILLI, WEIGHT_MIN_MILLI,
    apply_attention_rent, apply_cited_feedback, apply_outcome_telemetry, beta_mean_milli,
    beta_std_milli, credit_feedback_delta_rank, credit_quality_mult_milli, isqrt_u128,
    recall_authority_milli, utility_milli, validate_shadow_weights,
};
pub use policy::{
    CorroborationSource, EpistemicPosture, EpistemicProjectionSignal, SlotCollisionResolution,
    compute_epistemic_projection_signal, ingest_policy, prior_credit_for_tier,
    resolve_slot_collision, validate_corroboration, validate_lifecycle_transition,
};
pub use qualifier::{
    QualifierMismatchReport, verify_query_evidence_alignment, verify_query_text_evidence_alignment,
};

#[cfg(test)]
#[path = "epistemic_test.rs"]
mod epistemic_test;

#[cfg(test)]
#[path = "epistemic_proptest.rs"]
mod epistemic_proptest;
