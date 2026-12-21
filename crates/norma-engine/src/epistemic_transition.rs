use norma_core::{
    Atom, CorroborationSource, EpistemicTier, EventType, LifecycleState, Redactor, WitnessKind,
    ingest_policy, validate_corroboration, validate_lifecycle_transition,
};

use crate::epistemic::helpers::{
    SanitizedActor, cas_conflict, current_unix_ms, mark_superseded, redact_anchors, slot_occupied,
};
use crate::epistemic::{
    EpistemicError, EpistemicResult, EpistemicState, SupersessionEdge, TransitionAction,
    TransitionRequest, TransitionResponse,
};
use crate::ledger::{LedgerOp, LedgerPayload, NewEventInput};

const fn is_det_witness(wk: WitnessKind) -> bool {
    matches!(
        wk,
        WitnessKind::ToolReceipt
            | WitnessKind::TestPass
            | WitnessKind::CommandExit
            | WitnessKind::FileHash
            | WitnessKind::PrincipalDirective
    )
}

fn self_promo(reason: &str) -> EpistemicError {
    EpistemicError::SelfPromotionBlocked {
        reason: reason.to_owned(),
    }
}

fn mark_tombstone(a: &mut Atom, now_ms: i64) {
    a.status = LifecycleState::Tombstone;
    a.conflict_group = None;
    a.anchors.clear();
    a.deref_blobs.clear();
    a.subjects.clear();
    a.updated_at_ms = now_ms;
}

impl EpistemicState {
    pub fn transition_atom(
        &mut self,
        req: TransitionRequest,
    ) -> EpistemicResult<TransitionResponse> {
        let (r, mode) = (Redactor::global(), self.redact_mode);
        let mut hits = Vec::new();
        let actor = SanitizedActor::scan(
            r,
            mode,
            &req.actor_harness,
            &req.actor_agent,
            &req.session_id,
            &req.evidence_ref,
            &mut hits,
        )?;
        let reason = req
            .reason
            .as_deref()
            .map(|s| r.scan_and_redact("reason", s, mode).map(|o| o.sanitized))
            .transpose()?;
        let now = req.now_ms.unwrap_or_else(current_unix_ms);
        let tid = req.atom_id.trim();
        if tid.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "atom_id must not be empty for atom transition".into(),
            ));
        }
        let ex = self
            .atoms
            .get(tid)
            .cloned()
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "atom",
                id: tid.to_owned(),
            })?;
        let rsp = req.space_id.trim();
        if !rsp.is_empty() && ex.space_id != rsp {
            return Err(EpistemicError::InvalidInput(format!(
                "atom '{}' belongs to space '{}', not '{rsp}'",
                ex.atom_id, ex.space_id
            )));
        }
        if let Some(exp) = req.expected_rev
            && ex.revision != exp
        {
            return Err(cas_conflict(&ex, exp));
        }

        let next_seq = self.ledger.next_seq();
        let mut upd = ex.clone();
        let mut extra_atoms: Vec<Atom> = Vec::new();
        let mut new_edges: Vec<(String, String)> = Vec::new();

        let event_kind = match &req.action {
            TransitionAction::Promote { target_tier } => {
                if *target_tier == EpistemicTier::E0Hypothesis || *target_tier < ex.tier {
                    return Err(EpistemicError::InvalidInput(format!(
                        "cannot promote atom from {} to {target_tier}",
                        ex.tier
                    )));
                }
                if req.witness_kind == WitnessKind::ModelAssertion {
                    return Err(self_promo("model_assertion cannot promote epistemic tier"));
                }
                match target_tier {
                    EpistemicTier::E3Axiom
                        if req.witness_kind != WitnessKind::PrincipalDirective =>
                    {
                        return Err(self_promo(
                            "promotion to e3_axiom requires principal_directive witness",
                        ));
                    }
                    EpistemicTier::E2Verified if !is_det_witness(req.witness_kind) => {
                        return Err(self_promo(
                            "promotion to e2_verified requires deterministic tool/test/principal witness",
                        ));
                    }
                    EpistemicTier::E1Corroborated
                        if ex.tier == EpistemicTier::E0Hypothesis
                            && !is_det_witness(req.witness_kind) =>
                    {
                        return Err(self_promo(
                            "E0 -> E1 promotion requires Corroborate action with >= 2 disjoint sessions or >= E2 witness",
                        ));
                    }
                    _ => {}
                }
                self.activate_promoted(
                    &ex,
                    &mut upd,
                    *target_tier,
                    next_seq,
                    now,
                    &mut extra_atoms,
                    &mut new_edges,
                )?;
                let (_, _, prior) = ingest_policy(match target_tier {
                    EpistemicTier::E3Axiom => WitnessKind::PrincipalDirective,
                    EpistemicTier::E2Verified => WitnessKind::ToolReceipt,
                    EpistemicTier::E1Corroborated => WitnessKind::Corroboration,
                    EpistemicTier::E0Hypothesis => WitnessKind::ModelAssertion,
                });
                upd.credit.alpha_milli = upd.credit.alpha_milli.max(prior.alpha_milli);
                upd.credit.beta_milli = upd.credit.beta_milli.min(prior.beta_milli);
                EventType::Promote
            }
            TransitionAction::Corroborate { source_event_seqs } => {
                let sources: Vec<CorroborationSource> = source_event_seqs
                    .iter()
                    .map(|&s| {
                        self.compute_corroboration_anc_e0(s)
                            .map(|(session_id, e0_ancestors)| CorroborationSource {
                                session_id,
                                e0_ancestors,
                            })
                    })
                    .collect::<EpistemicResult<_>>()?;
                validate_corroboration(&sources)?;
                self.activate_promoted(
                    &ex,
                    &mut upd,
                    ex.tier.max(EpistemicTier::E1Corroborated),
                    next_seq,
                    now,
                    &mut extra_atoms,
                    &mut new_edges,
                )?;
                if ex.tier == EpistemicTier::E0Hypothesis {
                    upd.credit.alpha_milli = upd.credit.alpha_milli.max(2_000);
                    upd.credit.beta_milli = upd.credit.beta_milli.min(1_000);
                } else {
                    upd.credit.alpha_milli = upd.credit.alpha_milli.saturating_add(500);
                }
                EventType::Corroborate
            }
            TransitionAction::Drift => {
                validate_lifecycle_transition(ex.status, LifecycleState::Drifted)?;
                upd.status = LifecycleState::Drifted;
                EventType::MarkDrifted
            }
            TransitionAction::Reverify { refreshed_anchors } => {
                let (wt, _, _) = ingest_policy(req.witness_kind);
                if wt < EpistemicTier::E2Verified {
                    return Err(self_promo("reverify requires >= E2 deterministic witness"));
                }
                let clean = redact_anchors(refreshed_anchors, r, mode, &mut Vec::new())?;
                self.activate_promoted(
                    &ex,
                    &mut upd,
                    ex.tier.max(wt),
                    next_seq,
                    now,
                    &mut extra_atoms,
                    &mut new_edges,
                )?;
                upd.anchors = clean;
                EventType::Promote
            }
            TransitionAction::Quarantine => {
                validate_lifecycle_transition(ex.status, LifecycleState::Quarantine)?;
                upd.status = LifecycleState::Quarantine;
                upd.conflict_group = None;
                EventType::Quarantine
            }
            TransitionAction::Supersede { new_atom_id } => {
                let nid = new_atom_id.trim();
                if nid.is_empty() {
                    return Err(EpistemicError::InvalidInput(
                        "new_atom_id must not be empty".into(),
                    ));
                }
                let tgt = self
                    .atoms
                    .get(nid)
                    .ok_or_else(|| EpistemicError::NotFound {
                        entity: "atom",
                        id: nid.to_owned(),
                    })?;
                if tgt.space_id != ex.space_id {
                    return Err(EpistemicError::InvalidInput(format!(
                        "cannot supersede atom '{}' in space '{}' with atom '{}' in space '{}'",
                        ex.atom_id, ex.space_id, tgt.atom_id, tgt.space_id
                    )));
                }
                if self.would_create_supersession_cycle(&ex.atom_id, nid) {
                    return Err(EpistemicError::SupersessionCycle {
                        from_id: ex.atom_id.clone(),
                        to_id: nid.to_owned(),
                    });
                }
                if tgt.status.is_absorbing() {
                    return Err(EpistemicError::InvalidInput(format!(
                        "cannot supersede atom '{}' onto absorbing target '{}' (status={})",
                        ex.atom_id, tgt.atom_id, tgt.status
                    )));
                }
                validate_lifecycle_transition(ex.status, LifecycleState::Superseded)?;
                if ex.status == LifecycleState::Superseded {
                    if ex.superseded_by.as_deref() == Some(nid) {
                        return Ok(TransitionResponse {
                            event_seq: ex.origin_seq,
                            atom: ex,
                            tombstoned_atoms: 0,
                        });
                    }
                    return Err(cas_conflict(&ex, req.expected_rev.unwrap_or(ex.revision)));
                }
                upd.status = LifecycleState::Superseded;
                upd.superseded_by = Some(nid.to_owned());
                upd.conflict_group = None;
                new_edges.push((ex.atom_id.clone(), nid.to_owned()));
                EventType::Supersede
            }
            TransitionAction::Tombstone => {
                validate_lifecycle_transition(ex.status, LifecycleState::Tombstone)?;
                mark_tombstone(&mut upd, now);
                EventType::TombstoneGc
            }
        };

        upd.revision = ex.revision.saturating_add(1);
        upd.updated_at_ms = now;

        let mut ops = Vec::with_capacity(extra_atoms.len() + 1 + new_edges.len());
        for a in &extra_atoms {
            ops.push(LedgerOp::atom_ref_from_atom(a));
        }
        ops.push(LedgerOp::atom_ref_from_atom(&upd));
        for (old_id, new_id) in &new_edges {
            ops.push(LedgerOp::AddSupersessionEdge {
                old_atom_id: old_id.clone(),
                new_atom_id: new_id.clone(),
                relation: "supersedes".into(),
            });
        }

        let sp = upd.space_id.clone();
        self.ensure_space(&sp, now);
        let event_seq = self
            .ledger
            .append(NewEventInput {
                space_id: &sp,
                atom_id: &upd.atom_id,
                event_kind,
                actor_harness: &actor.harness,
                actor_agent: &actor.agent,
                session_id: &actor.session,
                read_cut_seq: req.read_cut_seq,
                expected_rev: req.expected_rev,
                resulting_rev: upd.revision,
                witness_kind: req.witness_kind,
                evidence_ref: &actor.evidence_ref,
                causal_parents: &req.causal_parents,
                payload: LedgerPayload {
                    ops,
                    frame_id: None,
                    note: reason,
                },
                created_at_ms: now,
            })?
            .event_seq;
        self.advance_space_head(&sp, event_seq, now);
        for a in extra_atoms {
            self.upsert_atom_state(a);
        }
        self.upsert_atom_state(upd.clone());
        for (old_id, new_id) in new_edges {
            self.add_supersession_edge_state(SupersessionEdge {
                old_atom_id: old_id,
                new_atom_id: new_id,
                relation: "supersedes".into(),
                event_seq,
                created_at_ms: now,
            });
        }
        let tombstoned_atoms = usize::from(upd.status == LifecycleState::Tombstone);
        Ok(TransitionResponse {
            event_seq,
            atom: upd,
            tombstoned_atoms,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn activate_promoted(
        &self,
        ex: &Atom,
        upd: &mut Atom,
        target_tier: EpistemicTier,
        next_seq: u64,
        now_ms: i64,
        extra_atoms: &mut Vec<Atom>,
        new_edges: &mut Vec<(String, String)>,
    ) -> EpistemicResult<()> {
        validate_lifecycle_transition(ex.status, LifecycleState::Active)?;
        if let Some(ref sk) = ex.slot_key
            && let Some(act) = self.active_in_slot(&ex.space_id, sk)
            && act.atom_id != ex.atom_id
        {
            if target_tier > act.tier
                && !self.would_create_supersession_cycle(&act.atom_id, &ex.atom_id)
            {
                let old_id = act.atom_id.clone();
                extra_atoms.push(mark_superseded(act.clone(), &ex.atom_id, now_ms));
                new_edges.push((old_id, ex.atom_id.clone()));
            } else {
                return Err(slot_occupied(act));
            }
        }
        upd.tier = target_tier;
        upd.status = LifecycleState::Active;
        upd.verified_seq = Some(next_seq);
        upd.conflict_group = None;
        Ok(())
    }
}
