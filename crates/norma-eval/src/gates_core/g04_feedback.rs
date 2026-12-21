use norma_core::{
    AtomKind, AtomValue, Cardinality, GuardPolarity, LifecycleState, OutcomeVerdict, ScopeKey,
    WitnessKind, beta_mean_milli,
};
use norma_store::{AssertRequest, CompileRequest, FeedbackRequest, NormaStore};

use crate::eval_json as json;

use crate::harness::GateOutcome;

use super::g04_quarantine::PhaseResult;

pub(super) struct CircuitBreakerMetrics {
    pub(super) circuit_breaker_tripped_round: Option<usize>,
    pub(super) e2_demoted_mu_milli: u64,
    pub(super) e3_immune_after_10_contradictions: bool,
}

pub(super) struct AttentionRentMetrics {
    pub(super) attention_rent_beta_delta: u32,
    pub(super) attention_rent_ghost_exposures: u32,
    pub(super) hard_pin_e3_rent_exempt: bool,
}

pub(super) fn verify_poison_circuit_breaker(
    store: &NormaStore,
) -> Result<PhaseResult<CircuitBreakerMetrics>, String> {
    let cb_space = "g04-circuit";
    let e2_poison = store
        .assert_atom(AssertRequest::new(
            cb_space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:retry".to_string(),
                slot: "backoff".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("poison_linear_backoff".to_string()),
            },
            WitnessKind::ToolReceipt,
        ))
        .map_err(|e| format!("seed e2_poison: {e}"))?;

    let e3_immune = store
        .assert_atom(AssertRequest::new(
            cb_space,
            ScopeKey::global(),
            AtomKind::Guard {
                target: "svc:retry".to_string(),
                polarity: GuardPolarity::Require,
                rule: "bounded_retry_ceiling".to_string(),
                redirect: None,
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        ))
        .map_err(|e| format!("seed e3_immune: {e}"))?;

    let cb_frame = store
        .compile(CompileRequest::new(cb_space))
        .map_err(|e| format!("compile cb_frame: {e}"))?;

    let mut tripped_round = None;
    for round in 1..=5usize {
        let fb = store
            .apply_feedback(FeedbackRequest {
                frame_id: cb_frame.frame_id.clone(),
                cited_atoms: vec![e2_poison.atom.atom_id.clone()],
                verdict: OutcomeVerdict::Contradicted,
                evidence_ref: format!("g04:contradict_e2:{round}"),
                actor_harness: "eval".to_string(),
                actor_agent: "g04".to_string(),
                session_id: "cb-sess".to_string(),
                now_ms: None,
            })
            .map_err(|e| format!("feedback contradict e2 round {round}: {e}"))?;
        if fb.auto_quarantined.contains(&e2_poison.atom.atom_id) {
            tripped_round = Some(round);
            break;
        }
    }

    let e2_after = store
        .get_atom(&e2_poison.atom.atom_id)
        .map_err(|e| format!("get e2_poison after: {e}"))?
        .ok_or_else(|| "e2_poison missing".to_string())?;
    let e2_mu_after = beta_mean_milli(&e2_after.credit);

    if tripped_round.is_none()
        || e2_after.status != LifecycleState::Quarantine
        || e2_mu_after >= 250
    {
        return Ok(PhaseResult::Fail(GateOutcome::fail(
            json!({
                "tripped_round": tripped_round,
                "status": e2_after.status,
                "mu_milli": e2_mu_after,
            }),
            "poison circuit-breaker failed to auto-quarantine E2 atom when mu < 0.25",
        )));
    }

    let cb_after_compile = store
        .compile(CompileRequest::new(cb_space))
        .map_err(|e| format!("compile after circuit breaker: {e}"))?;
    if cb_after_compile.full_text.contains("poison_linear_backoff")
        || cb_after_compile
            .full_text
            .contains(e2_poison.atom.short_id())
    {
        return Ok(PhaseResult::Fail(GateOutcome::fail(
            json!({ "full_text": cb_after_compile.full_text }),
            "auto-quarantined E2 atom still appeared in subsequent compile",
        )));
    }

    for round in 1..=10usize {
        let fb = store
            .apply_feedback(FeedbackRequest {
                frame_id: cb_frame.frame_id.clone(),
                cited_atoms: vec![e3_immune.atom.atom_id.clone()],
                verdict: OutcomeVerdict::Contradicted,
                evidence_ref: format!("g04:contradict_e3:{round}"),
                actor_harness: "eval".to_string(),
                actor_agent: "g04".to_string(),
                session_id: "cb-sess".to_string(),
                now_ms: None,
            })
            .map_err(|e| format!("feedback contradict e3 round {round}: {e}"))?;
        if fb.auto_quarantined.contains(&e3_immune.atom.atom_id) {
            return Ok(PhaseResult::Fail(GateOutcome::fail(
                json!({ "round": round }),
                "E3Axiom was illegally auto-quarantined by Contradicted feedback",
            )));
        }
    }
    let e3_after = store
        .get_atom(&e3_immune.atom.atom_id)
        .map_err(|e| format!("get e3_immune after: {e}"))?
        .ok_or_else(|| "e3_immune missing".to_string())?;
    if e3_after.status != LifecycleState::Active || beta_mean_milli(&e3_after.credit) >= 250 {
        return Ok(PhaseResult::Fail(GateOutcome::fail(
            json!({
                "status": e3_after.status,
                "mu_milli": beta_mean_milli(&e3_after.credit),
            }),
            "E3Axiom immunity invariant failed (must remain Active even when mu < 0.25)",
        )));
    }

    Ok(PhaseResult::Pass(CircuitBreakerMetrics {
        circuit_breaker_tripped_round: tripped_round,
        e2_demoted_mu_milli: e2_mu_after,
        e3_immune_after_10_contradictions: true,
    }))
}

pub(super) fn verify_attention_rent(
    store: &NormaStore,
) -> Result<PhaseResult<AttentionRentMetrics>, String> {
    let rent_space = "g04-rent";
    let rent_e3 = store
        .assert_atom(AssertRequest::new(
            rent_space,
            ScopeKey::global(),
            AtomKind::Guard {
                target: "svc:rent".to_string(),
                polarity: GuardPolarity::Require,
                rule: "exempt_hard_pin_axiom".to_string(),
                redirect: None,
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        ))
        .map_err(|e| format!("seed rent_e3: {e}"))?;

    let rent_cited = store
        .assert_atom(AssertRequest::new(
            rent_space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:rent".to_string(),
                slot: "cited_slot".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("used_by_agent".to_string()),
            },
            WitnessKind::ToolReceipt,
        ))
        .map_err(|e| format!("seed rent_cited: {e}"))?;

    let rent_uncited = store
        .assert_atom(AssertRequest::new(
            rent_space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:rent".to_string(),
                slot: "uncited_slot".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("ignored_by_agent".to_string()),
            },
            WitnessKind::ToolReceipt,
        ))
        .map_err(|e| format!("seed rent_uncited: {e}"))?;

    let before_uncited_beta = rent_uncited.atom.credit.beta_milli;
    let before_e3_beta = rent_e3.atom.credit.beta_milli;

    let mut rent_compile = CompileRequest::new(rent_space);
    rent_compile.prefix_ratio_milli = 0;
    rent_compile.budget_tokens = 1_500;
    let rent_frame = store
        .compile(rent_compile)
        .map_err(|e| format!("compile rent_frame: {e}"))?;

    let rent_fb = store
        .apply_feedback(FeedbackRequest {
            frame_id: rent_frame.frame_id,
            cited_atoms: vec![rent_cited.atom.atom_id.clone()],
            verdict: OutcomeVerdict::VerifiedSuccess,
            evidence_ref: "g04:attention_rent".to_string(),
            actor_harness: "eval".to_string(),
            actor_agent: "g04".to_string(),
            session_id: "rent-sess".to_string(),
            now_ms: None,
        })
        .map_err(|e| format!("apply_feedback rent: {e}"))?;

    let after_uncited = store
        .get_atom(&rent_uncited.atom.atom_id)
        .map_err(|e| format!("get rent_uncited: {e}"))?
        .ok_or_else(|| "rent_uncited missing".to_string())?;
    let after_e3 = store
        .get_atom(&rent_e3.atom.atom_id)
        .map_err(|e| format!("get rent_e3: {e}"))?
        .ok_or_else(|| "rent_e3 missing".to_string())?;

    let rent_ok = rent_fb.rent_charged.contains(&rent_uncited.atom.atom_id)
        && !rent_fb.rent_charged.contains(&rent_e3.atom.atom_id)
        && after_uncited.credit.ghost_exposures == 1
        && after_uncited.credit.beta_milli == before_uncited_beta.saturating_add(20)
        && after_e3.credit.ghost_exposures == 0
        && after_e3.credit.beta_milli == before_e3_beta;

    if !rent_ok {
        return Ok(PhaseResult::Fail(GateOutcome::fail(
            json!({
                "rent_charged": rent_fb.rent_charged,
                "uncited_ghost": after_uncited.credit.ghost_exposures,
                "uncited_beta_before": before_uncited_beta,
                "uncited_beta_after": after_uncited.credit.beta_milli,
                "e3_ghost": after_e3.credit.ghost_exposures,
                "e3_beta_before": before_e3_beta,
                "e3_beta_after": after_e3.credit.beta_milli,
            }),
            "attention-rent invariant failed (expected +1 ghost/+20 beta on uncited E2 and 0 change on hard_pin E3)",
        )));
    }

    Ok(PhaseResult::Pass(AttentionRentMetrics {
        attention_rent_beta_delta: after_uncited
            .credit
            .beta_milli
            .saturating_sub(before_uncited_beta),
        attention_rent_ghost_exposures: after_uncited.credit.ghost_exposures,
        hard_pin_e3_rent_exempt: true,
    }))
}
