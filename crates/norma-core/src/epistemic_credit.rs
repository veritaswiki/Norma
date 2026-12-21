use crate::types::{CreditStats, EpistemicTier, OutcomeVerdict};

use super::policy::prior_credit_for_tier;

pub const AUTHORITY_NEUTRAL_OFFSET: i64 = 22_000;

#[must_use]
pub const fn isqrt_u128(n: u128) -> u128 {
    n.isqrt()
}

const fn clamp_i64(v: i64, lo: i64, hi: i64) -> i64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

#[must_use]
pub const fn beta_mean_milli(credit: &CreditStats) -> u64 {
    let (a, b) = (credit.alpha_milli as u128, credit.beta_milli as u128);
    match (a * 1_000).checked_div(a + b) {
        Some(v) => v as u64,
        None => 500,
    }
}

#[must_use]
pub const fn beta_std_milli(credit: &CreditStats) -> u64 {
    let (a, b) = (credit.alpha_milli as u128, credit.beta_milli as u128);
    let sum = a + b;
    if sum == 0 {
        return 288;
    }
    let den = sum * sum * (sum + 1_000);
    match (1_000_000_000_u128 * a * b).checked_div(den) {
        Some(q) => isqrt_u128(q) as u64,
        None => 0,
    }
}

#[must_use]
pub const fn utility_milli(credit: &CreditStats, tier: EpistemicTier) -> u64 {
    let diff = beta_mean_milli(credit).saturating_sub(beta_std_milli(credit));
    let lcb = if diff < 50 { 50 } else { diff };
    (tier.weight_milli() * lcb) / 1_000
}

#[must_use]
pub const fn credit_feedback_delta_rank(credit: &CreditStats, tier: EpistemicTier) -> i64 {
    let (a0, b0) = prior_credit_for_tier(tier);
    let prior_mu = match ((a0 as u64) * 1_000).checked_div((a0 as u64) + (b0 as u64)) {
        Some(v) => v,
        None => 500,
    };
    let mu = beta_mean_milli(credit);
    let mu_term = ((mu as i64) - (prior_mu as i64)) * 30;
    let alpha_gain = credit.alpha_milli.saturating_sub(a0);
    let beta_gain = credit.beta_milli.saturating_sub(b0);

    let citation_bonus = if credit.citations > 0 && mu >= prior_mu && alpha_gain >= beta_gain {
        let capped = if credit.citations > 16 {
            16
        } else {
            credit.citations as u128
        };
        (isqrt_u128(capped * 1_000_000) as i64 * 38) / 10
    } else {
        0
    };
    let uncited = if credit.citations == 0 && credit.exposures > credit.ghost_exposures {
        credit.exposures
    } else {
        credit.ghost_exposures
    };
    let rent_penalty = (if uncited > 24 { 24 } else { uncited as i64 }) * 350;
    let excess = beta_gain.saturating_sub(alpha_gain);
    let failure_penalty = ((if excess > 8_000 { 8_000 } else { excess as i64 }) * 5) / 2;
    clamp_i64(
        mu_term + citation_bonus - rent_penalty - failure_penalty,
        -20_000,
        18_000,
    )
}

#[must_use]
pub const fn recall_authority_milli(credit: &CreditStats, tier: EpistemicTier) -> u16 {
    let u = utility_milli(credit, tier);
    let u_cap = if u > 6_000 { 6_000 } else { u as i64 };
    let raw = AUTHORITY_NEUTRAL_OFFSET + u_cap * 3 + credit_feedback_delta_rank(credit, tier);
    clamp_i64(raw, 0, 60_000) as u16
}

#[must_use]
pub const fn credit_quality_mult_milli(credit: &CreditStats, tier: EpistemicTier) -> u16 {
    let mult = 1_000_i64 + credit_feedback_delta_rank(credit, tier) / 110;
    clamp_i64(mult, 700, 1_150) as u16
}

pub fn apply_cited_feedback(
    credit: &mut CreditStats,
    tier: EpistemicTier,
    verdict: OutcomeVerdict,
    event_seq: u64,
) -> bool {
    credit.last_outcome_seq = credit.last_outcome_seq.max(event_seq);
    match verdict {
        OutcomeVerdict::VerifiedSuccess => {
            credit.alpha_milli = credit.alpha_milli.saturating_add(1_000);
            credit.citations = credit.citations.saturating_add(1);
            credit.ghost_exposures = 0;
            false
        }
        OutcomeVerdict::VerifiedFailure => {
            credit.beta_milli = credit.beta_milli.saturating_add(2_000);
            credit.citations = credit.citations.saturating_add(1);
            credit.ghost_exposures = 0;
            false
        }
        OutcomeVerdict::Contradicted => {
            credit.beta_milli = credit.beta_milli.saturating_add(4_000);
            tier < EpistemicTier::E3Axiom && beta_mean_milli(credit) < 250
        }
    }
}

pub fn apply_attention_rent(credit: &mut CreditStats, is_hard_pin_axiom: bool) {
    if !is_hard_pin_axiom {
        credit.ghost_exposures = credit.ghost_exposures.saturating_add(1);
        credit.beta_milli = credit.beta_milli.saturating_add(20);
    }
}

pub const WEIGHT_MIN_MILLI: u16 = 600;
pub const WEIGHT_MAX_MILLI: u16 = 1_500;
pub const WEIGHT_DEFAULT_MILLI: u16 = 1_000;
pub const MAX_WEIGHT_STEP_MILLI: u16 = 35;
pub const SET_CARDINALITY_MIN_CAP: u8 = 8;
pub const SET_CARDINALITY_MAX_CAP: u8 = 24;
pub const SET_CARDINALITY_DEFAULT_CAP: u8 = 16;
pub const ABSTENTION_MIN_SCORE_CAP: u16 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryOutcomeKind {
    Hit,
    Miss,
    LateDerefRescue,
    FalseAbstention,
    StaleConflict,
}

impl QueryOutcomeKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
            Self::LateDerefRescue => "late_deref_rescue",
            Self::FalseAbstention => "false_abstention",
            Self::StaleConflict => "stale_conflict",
        }
    }

    #[must_use]
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hit" => Some(Self::Hit),
            "miss" => Some(Self::Miss),
            "late_deref_rescue" => Some(Self::LateDerefRescue),
            "false_abstention" => Some(Self::FalseAbstention),
            "stale_conflict" => Some(Self::StaleConflict),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelRoutingWeights {
    pub canonical_key_milli: u16,
    pub bm25_milli: u16,
    pub concept_facet_milli: u16,
    pub multihop_csr_milli: u16,
    pub blob_index_milli: u16,
    pub pinned_partition_milli: u16,
    pub set_cardinality_cap: u8,
    pub abstention_min_score_milli: u16,
    pub revision: u64,
}

impl Default for ChannelRoutingWeights {
    fn default() -> Self {
        Self {
            canonical_key_milli: WEIGHT_DEFAULT_MILLI,
            bm25_milli: WEIGHT_DEFAULT_MILLI,
            concept_facet_milli: WEIGHT_DEFAULT_MILLI,
            multihop_csr_milli: WEIGHT_DEFAULT_MILLI,
            blob_index_milli: WEIGHT_DEFAULT_MILLI,
            pinned_partition_milli: WEIGHT_DEFAULT_MILLI,
            set_cardinality_cap: SET_CARDINALITY_DEFAULT_CAP,
            abstention_min_score_milli: 100,
            revision: 0,
        }
    }
}

#[must_use]
pub fn validate_shadow_weights(w: &ChannelRoutingWeights) -> bool {
    (700..=1_400).contains(&w.canonical_key_milli)
        && (700..=1_400).contains(&w.bm25_milli)
        && (WEIGHT_MIN_MILLI..=WEIGHT_MAX_MILLI).contains(&w.concept_facet_milli)
        && (WEIGHT_MIN_MILLI..=WEIGHT_MAX_MILLI).contains(&w.multihop_csr_milli)
        && (WEIGHT_MIN_MILLI..=WEIGHT_MAX_MILLI).contains(&w.blob_index_milli)
        && (700..=WEIGHT_MAX_MILLI).contains(&w.pinned_partition_milli)
        && (SET_CARDINALITY_MIN_CAP..=SET_CARDINALITY_MAX_CAP).contains(&w.set_cardinality_cap)
        && w.abstention_min_score_milli <= ABSTENTION_MIN_SCORE_CAP
}

const fn clamp_u16(val: u16, min: u16, max: u16) -> u16 {
    if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    }
}

const fn bounded_add(val: u16, delta: u16, min: u16, max: u16) -> u16 {
    let step = if delta > MAX_WEIGHT_STEP_MILLI {
        MAX_WEIGHT_STEP_MILLI
    } else {
        delta
    };
    clamp_u16(val.saturating_add(step), min, max)
}

const fn bounded_sub(val: u16, delta: u16, min: u16, max: u16) -> u16 {
    let step = if delta > MAX_WEIGHT_STEP_MILLI {
        MAX_WEIGHT_STEP_MILLI
    } else {
        delta
    };
    clamp_u16(val.saturating_sub(step), min, max)
}

#[must_use]
pub fn apply_outcome_telemetry(
    weights: &ChannelRoutingWeights,
    outcome: QueryOutcomeKind,
    active_channels: u8,
) -> ChannelRoutingWeights {
    let mut next = ChannelRoutingWeights {
        canonical_key_milli: clamp_u16(weights.canonical_key_milli, 700, 1_400),
        bm25_milli: clamp_u16(weights.bm25_milli, 700, 1_400),
        concept_facet_milli: clamp_u16(
            weights.concept_facet_milli,
            WEIGHT_MIN_MILLI,
            WEIGHT_MAX_MILLI,
        ),
        multihop_csr_milli: clamp_u16(
            weights.multihop_csr_milli,
            WEIGHT_MIN_MILLI,
            WEIGHT_MAX_MILLI,
        ),
        blob_index_milli: clamp_u16(weights.blob_index_milli, WEIGHT_MIN_MILLI, WEIGHT_MAX_MILLI),
        pinned_partition_milli: clamp_u16(weights.pinned_partition_milli, 700, WEIGHT_MAX_MILLI),
        set_cardinality_cap: weights
            .set_cardinality_cap
            .clamp(SET_CARDINALITY_MIN_CAP, SET_CARDINALITY_MAX_CAP),
        abstention_min_score_milli: clamp_u16(
            weights.abstention_min_score_milli,
            0,
            ABSTENTION_MIN_SCORE_CAP,
        ),
        revision: weights.revision.saturating_add(1),
    };

    match outcome {
        QueryOutcomeKind::Hit => {
            if (active_channels & ((1 << 0) | (1 << 2))) != 0 {
                next.bm25_milli = bounded_add(next.bm25_milli, 15, 700, 1_400);
            }
            if (active_channels & ((1 << 1) | (1 << 5))) != 0 {
                next.concept_facet_milli = bounded_add(
                    next.concept_facet_milli,
                    15,
                    WEIGHT_MIN_MILLI,
                    WEIGHT_MAX_MILLI,
                );
            }
            if (active_channels & (1 << 3)) != 0 {
                next.canonical_key_milli = bounded_add(next.canonical_key_milli, 15, 700, 1_400);
            }
            if (active_channels & (1 << 4)) != 0 {
                next.multihop_csr_milli = bounded_add(
                    next.multihop_csr_milli,
                    15,
                    WEIGHT_MIN_MILLI,
                    WEIGHT_MAX_MILLI,
                );
            }
            if (active_channels & (1 << 6)) != 0 {
                next.pinned_partition_milli =
                    bounded_add(next.pinned_partition_milli, 15, 700, WEIGHT_MAX_MILLI);
            }
            if (active_channels & (1 << 7)) != 0 {
                next.blob_index_milli = bounded_add(
                    next.blob_index_milli,
                    15,
                    WEIGHT_MIN_MILLI,
                    WEIGHT_MAX_MILLI,
                );
            }
        }
        QueryOutcomeKind::Miss => {
            next.concept_facet_milli = bounded_add(
                next.concept_facet_milli,
                25,
                WEIGHT_MIN_MILLI,
                WEIGHT_MAX_MILLI,
            );
            next.multihop_csr_milli = bounded_add(
                next.multihop_csr_milli,
                25,
                WEIGHT_MIN_MILLI,
                WEIGHT_MAX_MILLI,
            );
            next.blob_index_milli = bounded_add(
                next.blob_index_milli,
                20,
                WEIGHT_MIN_MILLI,
                WEIGHT_MAX_MILLI,
            );
            next.set_cardinality_cap = next
                .set_cardinality_cap
                .saturating_add(1)
                .clamp(SET_CARDINALITY_MIN_CAP, SET_CARDINALITY_MAX_CAP);
        }
        QueryOutcomeKind::LateDerefRescue => {
            next.blob_index_milli = bounded_add(
                next.blob_index_milli,
                35,
                WEIGHT_MIN_MILLI,
                WEIGHT_MAX_MILLI,
            );
            next.bm25_milli = bounded_add(next.bm25_milli, 15, 700, 1_400);
        }
        QueryOutcomeKind::FalseAbstention => {
            next.abstention_min_score_milli = bounded_sub(
                next.abstention_min_score_milli,
                25,
                0,
                ABSTENTION_MIN_SCORE_CAP,
            );
            next.concept_facet_milli = bounded_add(
                next.concept_facet_milli,
                20,
                WEIGHT_MIN_MILLI,
                WEIGHT_MAX_MILLI,
            );
            next.pinned_partition_milli =
                bounded_add(next.pinned_partition_milli, 20, 700, WEIGHT_MAX_MILLI);
        }
        QueryOutcomeKind::StaleConflict => {
            next.canonical_key_milli = bounded_add(next.canonical_key_milli, 30, 700, 1_400);
            next.abstention_min_score_milli = bounded_add(
                next.abstention_min_score_milli,
                20,
                0,
                ABSTENTION_MIN_SCORE_CAP,
            );
            next.concept_facet_milli = bounded_sub(
                next.concept_facet_milli,
                15,
                WEIGHT_MIN_MILLI,
                WEIGHT_MAX_MILLI,
            );
        }
    }

    next
}
