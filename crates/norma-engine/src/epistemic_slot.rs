use norma_core::{
    Atom, EpistemicTier, EventType, LifecycleState, RedactHit, SlotCollisionResolution,
    compute_conflict_group, resolve_slot_collision,
};

use crate::epistemic::helpers::{SanitizedActor, cas_conflict, mark_superseded, slot_occupied};
use crate::epistemic::ops::CommitArgs;
use crate::epistemic::{
    AssertRequest, AssertResponse, EpistemicError, EpistemicResult, EpistemicState,
};

impl EpistemicState {
    pub(crate) fn assert_create_or_collide(
        &mut self,
        mut base: Atom,
        actor: &SanitizedActor,
        req: &AssertRequest,
        read_cut: u64,
        parents: &[u64],
        hits: Vec<RedactHit>,
    ) -> EpistemicResult<AssertResponse> {
        let tb_key = (
            base.space_id.clone(),
            base.scope.canonical_str(),
            base.slot_key.clone(),
            base.body_hash.clone(),
        );
        if let Some((tid, sby)) = self.tombstone_body_hashes.get(&tb_key).cloned()
            && !(req.override_supersession && base.tier >= EpistemicTier::E2Verified)
        {
            return Err(EpistemicError::StaleResurrectionBlocked {
                tombstone_id: tid,
                superseded_by: sby,
            });
        }

        let nid = base.atom_id.clone();
        let now = base.updated_at_ms;
        if let Some(old_id) = req
            .supersedes_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self
                .assert_explicit_supersede(old_id, base, actor, req, read_cut, parents, hits);
        }

        if let Some(sk) = base.slot_key.clone() {
            if let Some(ex) = self.active_in_slot(&base.space_id, &sk).cloned() {
                return self.resolve_active_slot_collision(
                    ex, &sk, &nid, base, actor, req, read_cut, parents, hits,
                );
            }
            let peers: Vec<Atom> = self
                .contested_in_slot(&base.space_id, &sk)
                .into_iter()
                .cloned()
                .collect();
            if !peers.is_empty()
                && let Some(resp) = self.resolve_contested_slot_peers(
                    peers, &sk, &nid, &mut base, now, actor, req, read_cut, parents, &hits,
                )?
            {
                return Ok(resp);
            }
        }

        self.commit_assert(CommitArgs {
            actor,
            req,
            event_kind: EventType::Assert,
            read_cut,
            parents,
            atoms_to_upsert: vec![base.clone()],
            superseded_ids: Vec::new(),
            primary: base,
            merged_existing: false,
            conflict_group: None,
            note: None,
            redact_hits: hits,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_explicit_supersede(
        &mut self,
        old_id: &str,
        base: Atom,
        actor: &SanitizedActor,
        req: &AssertRequest,
        read_cut: u64,
        parents: &[u64],
        hits: Vec<RedactHit>,
    ) -> EpistemicResult<AssertResponse> {
        let nid = base.atom_id.clone();
        let now = base.updated_at_ms;
        let old = self
            .atoms
            .get(old_id)
            .cloned()
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "atom",
                id: old_id.to_owned(),
            })?;
        if old.space_id != base.space_id {
            return Err(EpistemicError::InvalidInput(format!(
                "cannot supersede atom '{}' in space '{}' from space '{}'",
                old.atom_id, old.space_id, base.space_id
            )));
        }
        if self.would_create_supersession_cycle(old_id, &nid) {
            return Err(EpistemicError::SupersessionCycle {
                from_id: old_id.to_owned(),
                to_id: nid,
            });
        }
        if old.status.is_absorbing() || req.expected_rev.is_some_and(|e| old.revision != e) {
            return Err(cas_conflict(&old, req.expected_rev.unwrap_or(old.revision)));
        }
        let (mut to_upsert, mut sup_ids) = (Vec::new(), Vec::new());
        let old_cg = old.conflict_group.clone();
        sup_ids.push(old.atom_id.clone());
        to_upsert.push(mark_superseded(old, &nid, now));
        if let Some(ref cg) = old_cg {
            let peers: Vec<Atom> = self
                .contested_in_group(&base.space_id, cg)
                .into_iter()
                .cloned()
                .collect();
            for peer in peers {
                if !sup_ids.contains(&peer.atom_id)
                    && read_cut >= peer.origin_seq
                    && !self.would_create_supersession_cycle(&peer.atom_id, &nid)
                {
                    sup_ids.push(peer.atom_id.clone());
                    to_upsert.push(mark_superseded(peer, &nid, now));
                }
            }
        }
        if base.status == LifecycleState::Active
            && let Some(ref sk) = base.slot_key
            && let Some(other) = self.active_in_slot(&base.space_id, sk).cloned()
            && !sup_ids.contains(&other.atom_id)
        {
            if base.tier >= other.tier {
                if self.would_create_supersession_cycle(&other.atom_id, &nid) {
                    return Err(EpistemicError::SupersessionCycle {
                        from_id: other.atom_id,
                        to_id: nid,
                    });
                }
                sup_ids.push(other.atom_id.clone());
                to_upsert.push(mark_superseded(other, &nid, now));
            } else {
                return Err(slot_occupied(&other));
            }
        }
        to_upsert.push(base.clone());
        self.commit_assert(CommitArgs {
            actor,
            req,
            event_kind: EventType::Supersede,
            read_cut,
            parents,
            atoms_to_upsert: to_upsert,
            superseded_ids: sup_ids,
            primary: base,
            merged_existing: false,
            conflict_group: None,
            note: None,
            redact_hits: hits,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_active_slot_collision(
        &mut self,
        ex: Atom,
        sk: &str,
        nid: &str,
        mut base: Atom,
        actor: &SanitizedActor,
        req: &AssertRequest,
        read_cut: u64,
        parents: &[u64],
        hits: Vec<RedactHit>,
    ) -> EpistemicResult<AssertResponse> {
        let now = base.updated_at_ms;
        if let Some(exp) = req.expected_rev
            && ex.revision != exp
        {
            return Err(cas_conflict(&ex, exp));
        }
        match resolve_slot_collision(&ex, base.tier, &base.body_hash, read_cut, false, nid) {
            SlotCollisionResolution::IdempotentMerge => {
                let next_seq = self.ledger.next_seq();
                let mut m = ex;
                m.tier = m.tier.max(base.tier);
                m.credit.alpha_milli = m.credit.alpha_milli.saturating_add(500);
                if base.tier >= EpistemicTier::E1Corroborated {
                    m.verified_seq = Some(next_seq);
                }
                if !base.anchors.is_empty() {
                    m.anchors = base.anchors;
                }
                for b in &base.deref_blobs {
                    if !m.deref_blobs.contains(b) {
                        m.deref_blobs.push(b.clone());
                    }
                }
                m.revision = m.revision.saturating_add(1);
                m.updated_at_ms = now;
                self.commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::Assert,
                    read_cut,
                    parents,
                    atoms_to_upsert: vec![m.clone()],
                    superseded_ids: Vec::new(),
                    primary: m,
                    merged_existing: true,
                    conflict_group: None,
                    note: Some("idempotent_slot_merge"),
                    redact_hits: hits,
                })
            }
            SlotCollisionResolution::SupersedeExisting => {
                if self.would_create_supersession_cycle(&ex.atom_id, nid) {
                    return Err(EpistemicError::SupersessionCycle {
                        from_id: ex.atom_id,
                        to_id: nid.to_owned(),
                    });
                }
                let sup_id = ex.atom_id.clone();
                let s_ex = mark_superseded(ex, nid, now);
                self.commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::Supersede,
                    read_cut,
                    parents,
                    atoms_to_upsert: vec![s_ex, base.clone()],
                    superseded_ids: vec![sup_id],
                    primary: base,
                    merged_existing: false,
                    conflict_group: None,
                    note: None,
                    redact_hits: hits,
                })
            }
            SlotCollisionResolution::QuarantineIncoming { conflict } => {
                base.status = LifecycleState::Quarantine;
                let cg = conflict.then(|| compute_conflict_group(sk, &ex.atom_id, nid));
                base.conflict_group.clone_from(&cg);
                let note = if conflict {
                    "quarantined_conflict"
                } else {
                    "quarantined_hypothesis"
                };
                self.commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::Assert,
                    read_cut,
                    parents,
                    atoms_to_upsert: vec![base.clone()],
                    superseded_ids: Vec::new(),
                    primary: base,
                    merged_existing: false,
                    conflict_group: cg,
                    note: Some(note),
                    redact_hits: hits,
                })
            }
            SlotCollisionResolution::ContestedFork { conflict_group } => {
                let mut cx = ex;
                cx.status = LifecycleState::Contested;
                cx.conflict_group = Some(conflict_group.clone());
                cx.revision = cx.revision.saturating_add(1);
                cx.updated_at_ms = now;
                base.status = LifecycleState::Contested;
                base.conflict_group = Some(conflict_group.clone());
                self.commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::MarkContested,
                    read_cut,
                    parents,
                    atoms_to_upsert: vec![cx, base.clone()],
                    superseded_ids: Vec::new(),
                    primary: base,
                    merged_existing: false,
                    conflict_group: Some(conflict_group),
                    note: Some("contested_causal_fork"),
                    redact_hits: hits,
                })
            }
            SlotCollisionResolution::RejectSlotOccupied => Err(slot_occupied(&ex)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_contested_slot_peers(
        &mut self,
        peers: Vec<Atom>,
        sk: &str,
        nid: &str,
        base: &mut Atom,
        now: i64,
        actor: &SanitizedActor,
        req: &AssertRequest,
        read_cut: u64,
        parents: &[u64],
        hits: &[RedactHit],
    ) -> EpistemicResult<Option<AssertResponse>> {
        let Some(first_peer) = peers.first() else {
            return Ok(None);
        };
        if let Some(exp) = req.expected_rev {
            let latest = peers
                .iter()
                .max_by_key(|a| (a.origin_seq, a.revision))
                .unwrap_or(first_peer);
            if latest.revision != exp {
                return Err(cas_conflict(latest, exp));
            }
        }
        if base.tier < EpistemicTier::E1Corroborated {
            return Ok(None);
        }
        let max_tier = peers
            .iter()
            .map(|a| a.tier)
            .max()
            .unwrap_or(EpistemicTier::E1Corroborated);
        let max_seq = peers.iter().map(|a| a.origin_seq).max().unwrap_or(0);
        if base.tier > max_tier || (base.tier == max_tier && read_cut >= max_seq) {
            let (mut to_upsert, mut sup_ids) = (Vec::new(), Vec::new());
            for peer in peers {
                if self.would_create_supersession_cycle(&peer.atom_id, nid) {
                    return Err(EpistemicError::SupersessionCycle {
                        from_id: peer.atom_id,
                        to_id: nid.to_owned(),
                    });
                }
                sup_ids.push(peer.atom_id.clone());
                to_upsert.push(mark_superseded(peer, nid, now));
            }
            to_upsert.push(base.clone());
            return self
                .commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::Supersede,
                    read_cut,
                    parents,
                    atoms_to_upsert: to_upsert,
                    superseded_ids: sup_ids,
                    primary: base.clone(),
                    merged_existing: false,
                    conflict_group: None,
                    note: Some("resolved_contested_fork"),
                    redact_hits: hits.to_vec(),
                })
                .map(Some);
        }
        if base.tier == max_tier {
            let cg = first_peer
                .conflict_group
                .clone()
                .unwrap_or_else(|| compute_conflict_group(sk, &first_peer.atom_id, nid));
            base.status = LifecycleState::Contested;
            base.conflict_group = Some(cg.clone());
            return self
                .commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::MarkContested,
                    read_cut,
                    parents,
                    atoms_to_upsert: vec![base.clone()],
                    superseded_ids: Vec::new(),
                    primary: base.clone(),
                    merged_existing: false,
                    conflict_group: Some(cg),
                    note: Some("joined_contested_fork"),
                    redact_hits: hits.to_vec(),
                })
                .map(Some);
        }
        let top_peer = peers
            .iter()
            .max_by_key(|a| (a.tier, a.origin_seq))
            .unwrap_or(first_peer);
        if max_tier == EpistemicTier::E3Axiom && base.tier == EpistemicTier::E2Verified {
            let cg = compute_conflict_group(sk, &top_peer.atom_id, nid);
            base.status = LifecycleState::Quarantine;
            base.conflict_group = Some(cg.clone());
            return self
                .commit_assert(CommitArgs {
                    actor,
                    req,
                    event_kind: EventType::Assert,
                    read_cut,
                    parents,
                    atoms_to_upsert: vec![base.clone()],
                    superseded_ids: Vec::new(),
                    primary: base.clone(),
                    merged_existing: false,
                    conflict_group: Some(cg),
                    note: Some("quarantined_conflict"),
                    redact_hits: hits.to_vec(),
                })
                .map(Some);
        }
        Err(slot_occupied(top_peer))
    }
}
