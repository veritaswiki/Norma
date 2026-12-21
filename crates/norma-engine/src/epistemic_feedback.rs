use std::collections::BTreeSet;

use norma_core::{
    EpistemicTier, EventType, LifecycleState, OutcomeVerdict, Redactor, WitnessKind,
    apply_attention_rent, apply_cited_feedback, beta_mean_milli,
};

use crate::epistemic::helpers::{SanitizedActor, current_unix_ms};
use crate::epistemic::{
    EpistemicError, EpistemicResult, EpistemicState, FeedbackRequest, FeedbackResponse,
};
use crate::ledger::{LedgerOp, LedgerPayload, NewEventInput};

const POISON_MU_THRESHOLD_MILLI: u64 = 250;

fn strip_atom_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("@atom:").unwrap_or(trimmed)
}

impl EpistemicState {
    pub fn apply_feedback(&mut self, req: FeedbackRequest) -> EpistemicResult<FeedbackResponse> {
        let fid = req.frame_id.trim();
        if fid.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "frame_id must not be empty".into(),
            ));
        }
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
        let now = req.now_ms.unwrap_or_else(current_unix_ms);
        let frame = self
            .frames
            .get(fid)
            .cloned()
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "frame",
                id: fid.to_owned(),
            })?;
        let next_seq = self.ledger.next_seq();

        let mut exposed: Vec<String> = Vec::new();
        for (aid, _) in &frame.pinned_atoms {
            if !exposed.contains(aid) {
                exposed.push(aid.clone());
            }
        }
        for aid in &frame.delta_exposed {
            if !exposed.contains(aid) {
                exposed.push(aid.clone());
            }
        }

        let mut cited: BTreeSet<String> = BTreeSet::new();
        for raw in &req.cited_atoms {
            let c = strip_atom_prefix(raw);
            if c.is_empty() {
                continue;
            }
            if let Some(exact) = exposed.iter().find(|id| id.as_str() == c) {
                cited.insert(exact.clone());
            } else if c.len() >= 8 {
                let mut matches = exposed.iter().filter(|id| id.starts_with(c));
                if let (Some(first), None) = (matches.next(), matches.next()) {
                    cited.insert(first.clone());
                }
            }
        }

        let mut updated_atoms = Vec::new();
        let mut cited_updated = Vec::new();
        let mut rent_charged = Vec::new();
        let mut auto_quarantined = Vec::new();

        for aid in &exposed {
            if cited.contains(aid)
                && let Some(mut atom) = self.atoms.get(aid).cloned()
            {
                atom.credit.exposures = atom.credit.exposures.saturating_add(1);
                let direct_poison =
                    apply_cited_feedback(&mut atom.credit, atom.tier, req.verdict, next_seq);
                let mu_poison = matches!(
                    req.verdict,
                    OutcomeVerdict::VerifiedFailure | OutcomeVerdict::Contradicted
                ) && atom.tier < EpistemicTier::E3Axiom
                    && beta_mean_milli(&atom.credit) < POISON_MU_THRESHOLD_MILLI;
                if (direct_poison || mu_poison) && !atom.status.is_absorbing() {
                    atom.status = LifecycleState::Quarantine;
                    atom.conflict_group = None;
                    auto_quarantined.push(atom.atom_id.clone());
                }
                atom.revision = atom.revision.saturating_add(1);
                atom.updated_at_ms = now;
                cited_updated.push(atom.atom_id.clone());
                updated_atoms.push(atom);
            }
        }

        let mut seen_delta = BTreeSet::new();
        for aid in &frame.delta_exposed {
            if !cited.contains(aid)
                && seen_delta.insert(aid.as_str())
                && let Some(mut atom) = self.atoms.get(aid).cloned()
            {
                atom.credit.exposures = atom.credit.exposures.saturating_add(1);
                let before_ghost = atom.credit.ghost_exposures;
                let is_pin_axiom = atom.is_hard_pin() && atom.tier == EpistemicTier::E3Axiom;
                apply_attention_rent(&mut atom.credit, is_pin_axiom);
                if atom.credit.ghost_exposures > before_ghost {
                    rent_charged.push(atom.atom_id.clone());
                }
                if !is_pin_axiom
                    && atom.tier < EpistemicTier::E3Axiom
                    && beta_mean_milli(&atom.credit) < POISON_MU_THRESHOLD_MILLI
                    && !atom.status.is_absorbing()
                    && atom.status != LifecycleState::Quarantine
                {
                    atom.status = LifecycleState::Quarantine;
                    atom.conflict_group = None;
                    auto_quarantined.push(atom.atom_id.clone());
                }
                atom.revision = atom.revision.saturating_add(1);
                atom.updated_at_ms = now;
                updated_atoms.push(atom);
            }
        }

        let primary = cited_updated
            .first()
            .or_else(|| rent_charged.first())
            .cloned()
            .unwrap_or_else(|| format!("frame:{fid}"));
        let ops: Vec<LedgerOp> = updated_atoms
            .iter()
            .map(LedgerOp::atom_ref_from_atom)
            .collect();
        self.ensure_space(&frame.space_id, now);
        let event_seq = self
            .ledger
            .append(NewEventInput {
                space_id: &frame.space_id,
                atom_id: &primary,
                event_kind: EventType::CreditFeedback,
                actor_harness: &actor.harness,
                actor_agent: &actor.agent,
                session_id: &actor.session,
                read_cut_seq: frame.read_seq,
                expected_rev: None,
                resulting_rev: 1,
                witness_kind: WitnessKind::OutcomeFeedback,
                evidence_ref: &actor.evidence_ref,
                causal_parents: &[],
                payload: LedgerPayload {
                    ops,
                    frame_id: Some(fid.to_owned()),
                    note: Some(format!("verdict={}", req.verdict)),
                },
                created_at_ms: now,
            })?
            .event_seq;
        self.advance_space_head(&frame.space_id, event_seq, now);
        for atom in updated_atoms {
            self.upsert_atom_state(atom);
        }
        Ok(FeedbackResponse {
            event_seq,
            frame_id: fid.to_owned(),
            cited_updated,
            rent_charged,
            auto_quarantined,
        })
    }
}
