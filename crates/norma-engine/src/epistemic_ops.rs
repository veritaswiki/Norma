use std::collections::BTreeSet;

use norma_core::{
    Atom, CoreError, CorroborationSource, EpistemicTier, EventType, LifecycleState,
    MAX_ATOM_TOKENS, RedactHit, WitnessKind, estimate_tokens, format_atom_clause,
    validate_corroboration, validate_lifecycle_transition,
};

#[path = "epistemic_ops_batch.rs"]
mod batch;

pub(crate) use batch::prepare_presanitized_batch;
use batch::{CleanScanCache, PreSanitizedAtom, PreSanitizedItem, pre_sanitize_assert};

use crate::epistemic::codec::{decode_assert_response, encode_assert_response};
use crate::epistemic::helpers::{SanitizedActor, cas_conflict, current_unix_ms, slot_occupied};
use crate::epistemic::{
    AssertRequest, AssertResponse, EpistemicError, EpistemicResult, EpistemicState,
    SupersessionEdge,
};
use crate::ledger::{LedgerOp, LedgerPayload, NewEventInput};

pub(crate) struct CommitArgs<'a> {
    pub(crate) actor: &'a SanitizedActor,
    pub(crate) req: &'a AssertRequest,
    pub(crate) event_kind: EventType,
    pub(crate) read_cut: u64,
    pub(crate) parents: &'a [u64],
    pub(crate) atoms_to_upsert: Vec<Atom>,
    pub(crate) superseded_ids: Vec<String>,
    pub(crate) primary: Atom,
    pub(crate) merged_existing: bool,
    pub(crate) conflict_group: Option<String>,
    pub(crate) note: Option<&'a str>,
    pub(crate) redact_hits: Vec<RedactHit>,
}

impl EpistemicState {
    pub fn assert_atoms_batch(
        &mut self,
        reqs: Vec<AssertRequest>,
    ) -> Vec<EpistemicResult<AssertResponse>> {
        let prepared = prepare_presanitized_batch(reqs, self.redact_mode, current_unix_ms());
        prepared
            .into_iter()
            .map(|item| self.assert_presanitized(item))
            .collect()
    }

    pub fn assert_atom(&mut self, req: AssertRequest) -> EpistemicResult<AssertResponse> {
        let mut cache = CleanScanCache::default();
        let pre = pre_sanitize_assert(req, self.redact_mode, current_unix_ms(), &mut cache);
        self.assert_presanitized(pre)
    }

    pub(crate) fn assert_presanitized(
        &mut self,
        item: PreSanitizedItem,
    ) -> EpistemicResult<AssertResponse> {
        let pre = match item {
            Ok(p) => p,
            Err(fail) => {
                if let Some(ref key) = fail.idem_scoped
                    && let Some(cached) = self.idempotency_keys.get(key)
                {
                    return decode_assert_response(cached);
                }
                return Err(fail.err);
            }
        };
        if let Some(ref key) = pre.idem_scoped
            && let Some(cached) = self.idempotency_keys.get(key)
        {
            return decode_assert_response(cached);
        }
        if pre.redact_mode != self.redact_mode {
            return self.assert_atom(pre.req);
        }

        let PreSanitizedAtom {
            req,
            space_id,
            idem_scoped,
            scope,
            kind,
            actor,
            anchors,
            deref_blobs,
            tier,
            default_status,
            credit,
            slot_key,
            body_hash,
            subjects,
            now,
            pre_token_len,
            redact_hits,
            ..
        } = pre;

        if req.witness_kind == WitnessKind::Corroboration {
            let src_seqs = if req.corroboration_sources.is_empty() {
                &req.causal_parents
            } else {
                &req.corroboration_sources
            };
            let sources: Vec<CorroborationSource> = src_seqs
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
        }

        let next_seq = self.ledger.next_seq();
        let custom_id = req
            .custom_atom_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let atom_id = match custom_id {
            Some(cid) if !self.atoms.contains_key(cid) => cid.to_owned(),
            _ => self.mint_atom_id(&space_id, &body_hash, now),
        };
        let mut base = Atom {
            atom_id,
            space_id,
            revision: 1,
            scope,
            kind,
            slot_key,
            subjects,
            body_hash,
            tier,
            status: default_status,
            origin_seq: next_seq,
            verified_seq: (tier >= EpistemicTier::E1Corroborated).then_some(next_seq),
            superseded_by: None,
            conflict_group: None,
            anchors,
            credit,
            token_len: 1,
            deref_blobs,
            created_at_ms: now,
            updated_at_ms: now,
        };
        if let Some(tok) = pre_token_len {
            base.token_len = tok;
        } else {
            let clause = format_atom_clause(&base);
            let tok = estimate_tokens(&clause).max(1);
            if tok > u32::from(MAX_ATOM_TOKENS) {
                return Err(CoreError::AtomTooLarge {
                    tokens: tok,
                    max: MAX_ATOM_TOKENS,
                }
                .into());
            }
            base.token_len = u16::try_from(tok).unwrap_or(MAX_ATOM_TOKENS);
        }

        let (read_cut, parents) = self.resolve_causal_context(&req);

        let resp = if let Some(uid) = req
            .update_atom_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.assert_update_existing(uid, base, &actor, &req, read_cut, &parents, redact_hits)?
        } else if self.tombstone_body_hashes.is_empty()
            && self.contested_slot_index.is_empty()
            && req
                .supersedes_id
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && (self.active_slot_index.is_empty()
                || base
                    .slot_key
                    .as_deref()
                    .is_none_or(|sk| self.active_in_slot(&base.space_id, sk).is_none()))
        {
            self.commit_assert(CommitArgs {
                actor: &actor,
                req: &req,
                event_kind: EventType::Assert,
                read_cut,
                parents: &parents,
                atoms_to_upsert: vec![base.clone()],
                superseded_ids: Vec::new(),
                primary: base,
                merged_existing: false,
                conflict_group: None,
                note: None,
                redact_hits,
            })?
        } else {
            self.assert_create_or_collide(base, &actor, &req, read_cut, &parents, redact_hits)?
        };

        if let Some(key) = idem_scoped {
            let encoded = encode_assert_response(&resp)?;
            self.idempotency_keys.insert(key, encoded);
        }
        Ok(resp)
    }

    fn resolve_causal_context(&self, req: &AssertRequest) -> (u64, Vec<u64>) {
        let mut read_cut = req.read_cut_seq;
        let mut parents: BTreeSet<u64> = req
            .causal_parents
            .iter()
            .copied()
            .filter(|&s| s > 0)
            .collect();
        if let Some(fid) = req
            .frame_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(frame) = self.frames.peek(fid)
        {
            read_cut = read_cut.max(frame.read_seq);
            for (aid, _) in &frame.pinned_atoms {
                self.insert_e0_parent_if_any(aid, &mut parents);
            }
            for aid in &frame.delta_exposed {
                self.insert_e0_parent_if_any(aid, &mut parents);
            }
        }
        (read_cut, parents.into_iter().collect())
    }

    fn insert_e0_parent_if_any(&self, aid: &str, parents: &mut BTreeSet<u64>) {
        if let Some(atom) = self.atoms.get(aid)
            && atom.tier == EpistemicTier::E0Hypothesis
            && atom.origin_seq > 0
        {
            parents.insert(atom.origin_seq);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_update_existing(
        &mut self,
        uid: &str,
        mut upd: Atom,
        actor: &SanitizedActor,
        req: &AssertRequest,
        read_cut: u64,
        parents: &[u64],
        hits: Vec<RedactHit>,
    ) -> EpistemicResult<AssertResponse> {
        let ex = self
            .atoms
            .get(uid)
            .cloned()
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "atom",
                id: uid.to_owned(),
            })?;
        if ex.space_id != upd.space_id {
            return Err(EpistemicError::InvalidInput(format!(
                "cannot update atom '{}' belonging to space '{}' from space '{}'",
                ex.atom_id, ex.space_id, upd.space_id
            )));
        }
        if let Some(exp) = req.expected_rev
            && (ex.revision != exp || ex.status.is_absorbing())
        {
            return Err(cas_conflict(&ex, exp));
        }
        let next_tier = ex.tier.max(upd.tier);
        let st = if next_tier == EpistemicTier::E0Hypothesis {
            LifecycleState::Quarantine
        } else {
            upd.status
        };
        validate_lifecycle_transition(ex.status, st)?;
        if st == LifecycleState::Active
            && let Some(ref sk) = upd.slot_key
            && let Some(other) = self.active_in_slot(&upd.space_id, sk)
            && other.atom_id != ex.atom_id
        {
            return Err(slot_occupied(other));
        }
        let next_seq = self.ledger.next_seq();
        upd.atom_id = ex.atom_id;
        upd.origin_seq = ex.origin_seq;
        upd.revision = ex.revision.saturating_add(1);
        upd.tier = next_tier;
        upd.status = st;
        upd.verified_seq = if upd.tier >= EpistemicTier::E1Corroborated {
            Some(next_seq)
        } else {
            ex.verified_seq
        };
        upd.credit = ex.credit;
        upd.created_at_ms = ex.created_at_ms;
        self.commit_assert(CommitArgs {
            actor,
            req,
            event_kind: EventType::Assert,
            read_cut,
            parents,
            atoms_to_upsert: vec![upd.clone()],
            superseded_ids: Vec::new(),
            primary: upd,
            merged_existing: false,
            conflict_group: None,
            note: None,
            redact_hits: hits,
        })
    }

    pub(crate) fn commit_assert(
        &mut self,
        args: CommitArgs<'_>,
    ) -> EpistemicResult<AssertResponse> {
        let now = args.primary.updated_at_ms;
        let sp = args.primary.space_id.clone();
        self.ensure_space(&sp, now);

        let mut ops = Vec::with_capacity(args.atoms_to_upsert.len() + args.superseded_ids.len());
        for atom in &args.atoms_to_upsert {
            ops.push(LedgerOp::atom_ref_from_atom(atom));
        }
        for old_id in &args.superseded_ids {
            ops.push(LedgerOp::AddSupersessionEdge {
                old_atom_id: old_id.clone(),
                new_atom_id: args.primary.atom_id.clone(),
                relation: "supersedes".into(),
            });
        }
        let event_seq = self
            .ledger
            .append(NewEventInput {
                space_id: &sp,
                atom_id: &args.primary.atom_id,
                event_kind: args.event_kind,
                actor_harness: &args.actor.harness,
                actor_agent: &args.actor.agent,
                session_id: &args.actor.session,
                read_cut_seq: args.read_cut,
                expected_rev: args.req.expected_rev,
                resulting_rev: args.primary.revision,
                witness_kind: args.req.witness_kind,
                evidence_ref: &args.actor.evidence_ref,
                causal_parents: args.parents,
                payload: LedgerPayload {
                    ops,
                    frame_id: args.req.frame_id.clone(),
                    note: args.note.map(ToOwned::to_owned),
                },
                created_at_ms: now,
            })?
            .event_seq;
        self.advance_space_head(&sp, event_seq, now);
        for atom in args.atoms_to_upsert {
            self.upsert_atom_state(atom);
        }
        for old_id in &args.superseded_ids {
            self.add_supersession_edge_state(SupersessionEdge {
                old_atom_id: old_id.clone(),
                new_atom_id: args.primary.atom_id.clone(),
                relation: "supersedes".into(),
                event_seq,
                created_at_ms: now,
            });
        }
        let cas_etag = args.primary.cas_etag();
        Ok(AssertResponse {
            event_seq,
            atom: args.primary,
            cas_etag,
            merged_existing: args.merged_existing,
            superseded_ids: args.superseded_ids,
            contested_conflict_group: args.conflict_group,
            redact_hits: args.redact_hits,
        })
    }
}
