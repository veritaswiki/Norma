use std::collections::BTreeMap;

use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::json::{ToJson, to_json_string};
use norma_core::{
    Atom, AtomKind, AtomValue, EpistemicTier, EventType, LifecycleState, Redactor,
    SlotCollisionResolution, WitnessKind, collect_atom_blob_refs, compute_body_hash,
    compute_slot_key, estimate_tokens, extract_subjects, format_atom_clause, ingest_policy,
    resolve_slot_collision,
};
use norma_engine::epistemic::{
    AssertRequest as EngineAssertRequest, EpistemicError,
    TransitionAction as EngineTransitionAction, TransitionRequest as EngineTransitionRequest,
};
use norma_engine::{GlobalEventInput, NativeDb};

use crate::NormaStore;
use crate::error::StoreError;
use crate::ops::normalize_atom_kind_blobs;
use crate::projection::{LedgerPayload, ProjectionOp, non_empty_or, normalize_blob_id};

use super::types::{BulkAtomInput, BulkAtomStatus, BulkIngestReport};

pub(super) fn atom_raw_content_bytes(inp: &BulkAtomInput) -> usize {
    let base = match &inp.kind {
        AtomKind::State {
            subject,
            slot,
            value,
            ..
        } => {
            let vlen = match value {
                AtomValue::Literal(s) | AtomValue::Sym(s) | AtomValue::BlobRef(s) => s.len(),
                AtomValue::Int(_) | AtomValue::Bool(_) => 16,
                AtomValue::Tuple(items) => items.len() * 32,
            };
            subject.len() + slot.len() + vlen
        }
        AtomKind::Guard {
            target,
            rule,
            redirect,
            ..
        } => target.len() + rule.len() + redirect.as_ref().map_or(0, String::len),
        AtomKind::Operator {
            domain,
            match_terms,
            steps,
            postcondition,
        } => {
            domain.len()
                + postcondition.len()
                + match_terms.iter().map(String::len).sum::<usize>()
                + steps
                    .iter()
                    .map(|s| s.cmd.len() + s.expect.as_ref().map_or(0, String::len))
                    .sum::<usize>()
        }
    };
    base + inp.deref_blobs.len() * 72 + inp.anchors.len() * 48
}

pub(super) fn to_engine_req(mut inp: BulkAtomInput, default_now: i64) -> EngineAssertRequest {
    normalize_atom_kind_blobs(&mut inp.kind);
    let witness_kind = if inp.witness_kind == WitnessKind::Corroboration {
        WitnessKind::ToolReceipt
    } else {
        inp.witness_kind
    };
    let deref_blobs: Vec<String> = inp
        .deref_blobs
        .into_iter()
        .map(|b| normalize_blob_id(&b))
        .collect();
    EngineAssertRequest {
        space_id: inp.space_id,
        scope: inp.scope,
        kind: inp.kind,
        witness_kind,
        evidence_ref: inp.evidence_ref,
        actor_harness: inp.actor_harness,
        actor_agent: inp.actor_agent,
        session_id: inp.session_id,
        read_cut_seq: inp.read_cut_seq.unwrap_or(u64::MAX),
        frame_id: None,
        causal_parents: Vec::new(),
        corroboration_sources: Vec::new(),
        anchors: inp.anchors,
        deref_blobs,
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: inp.custom_atom_id,
        idempotency_key: None,
        now_ms: Some(inp.now_ms.unwrap_or(default_now)),
    }
}

pub(super) fn estimate_clause_tokens(inp: &BulkAtomInput) -> u32 {
    let (tier, status, credit) = ingest_policy(inp.witness_kind);
    let probe = Atom {
        atom_id: "000000000000000000000000".into(),
        space_id: inp.space_id.clone(),
        revision: 1,
        scope: inp.scope.clone(),
        kind: inp.kind.clone(),
        slot_key: None,
        subjects: extract_subjects(&inp.kind),
        body_hash: String::new(),
        tier,
        status,
        origin_seq: 1,
        verified_seq: None,
        superseded_by: None,
        conflict_group: None,
        anchors: inp.anchors.clone(),
        credit,
        token_len: 1,
        deref_blobs: inp.deref_blobs.clone(),
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    estimate_tokens(&format_atom_clause(&probe))
}

const SUPERSEDE_EDGE_WEIGHT_Q16: u16 = 52_428;

pub(super) fn preflight_validate_slot_conflicts(
    db: &NativeDb,
    pending: &[(BulkAtomInput, BulkAtomStatus)],
) -> Result<(), StoreError> {
    let mut prepared_slots: Vec<(usize, String, Option<String>)> =
        Vec::with_capacity(pending.len());
    let mut slots_by_space: FxHashMap<&str, Vec<String>> = FxHashMap::default();
    for (idx, (inp, _)) in pending.iter().enumerate() {
        let mut norm_kind = inp.kind.clone();
        normalize_atom_kind_blobs(&mut norm_kind);
        let slot_key = compute_slot_key(&inp.space_id, &inp.scope, &norm_kind);
        if let Some(ref sk) = slot_key {
            slots_by_space
                .entry(inp.space_id.as_str())
                .or_default()
                .push(sk.clone());
        }
        prepared_slots.push((idx, inp.space_id.clone(), slot_key));
    }

    let mut existing_slots: FxHashMap<(String, String), Atom> = FxHashMap::default();
    for (sp, keys) in slots_by_space {
        let _ = db.with_space_epistemic(sp, |ep| {
            for sk in keys {
                let map_key = (sp.to_owned(), sk.clone());
                if !existing_slots.contains_key(&map_key)
                    && let Some(atom) = ep.active_in_slot(sp, &sk)
                {
                    existing_slots.insert(map_key, atom.clone());
                }
            }
        });
    }

    let mut in_batch_slots: FxHashMap<(String, String), Atom> = FxHashMap::default();
    for (idx, _, slot_opt) in prepared_slots {
        let Some(slot_key) = slot_opt else {
            continue;
        };
        let Some((inp, _)) = pending.get(idx) else {
            continue;
        };
        let mut norm_kind = inp.kind.clone();
        normalize_atom_kind_blobs(&mut norm_kind);
        let (new_tier, new_status, new_credit) = ingest_policy(inp.witness_kind);
        let body_hash = compute_body_hash(&norm_kind);
        let read_cut = inp.read_cut_seq.unwrap_or(u64::MAX);
        let incoming_id = inp
            .custom_atom_id
            .clone()
            .unwrap_or_else(|| format!("preflight_{idx}"));
        let key = (inp.space_id.clone(), slot_key.clone());

        let existing = if let Some(prev) = in_batch_slots.get(&key) {
            Some(prev.clone())
        } else {
            existing_slots.get(&key).cloned()
        };

        let make_virtual_atom = |origin_seq: u64| Atom {
            atom_id: incoming_id.clone(),
            space_id: inp.space_id.clone(),
            revision: 1,
            scope: inp.scope.clone(),
            kind: norm_kind.clone(),
            slot_key: Some(slot_key.clone()),
            subjects: Vec::new(),
            body_hash: body_hash.clone(),
            tier: new_tier,
            status: new_status,
            origin_seq,
            verified_seq: None,
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            credit: new_credit,
            token_len: 1,
            deref_blobs: Vec::new(),
            created_at_ms: 0,
            updated_at_ms: 0,
        };

        if let Some(mut ex) = existing {
            match resolve_slot_collision(&ex, new_tier, &body_hash, read_cut, false, &incoming_id) {
                SlotCollisionResolution::RejectSlotOccupied => {
                    return Err(StoreError::SlotOccupied {
                        existing_atom_id: ex.atom_id,
                        existing_revision: ex.revision,
                        existing_tier: ex.tier,
                    });
                }
                SlotCollisionResolution::SupersedeExisting => {
                    let next_seq = ex.origin_seq.saturating_add(1);
                    in_batch_slots.insert(key, make_virtual_atom(next_seq));
                }
                SlotCollisionResolution::IdempotentMerge => {
                    ex.tier = ex.tier.max(new_tier);
                    ex.revision = ex.revision.saturating_add(1);
                    in_batch_slots.insert(key, ex);
                }
                SlotCollisionResolution::ContestedFork { .. } => {
                    in_batch_slots.remove(&key);
                }
                SlotCollisionResolution::QuarantineIncoming { .. } => {}
            }
        } else if new_tier >= EpistemicTier::E1Corroborated {
            in_batch_slots.insert(key, make_virtual_atom(1));
        }
    }
    Ok(())
}

pub(super) struct BulkEventGroup {
    pub ops: Vec<ProjectionOp>,
    pub max_eng_seq: u64,
    pub harness: String,
    pub session: String,
    pub ts: i64,
    pub event_type: EventType,
    pub read_cut_seq: u64,
}

pub(super) type BulkEventGroups = BTreeMap<(String, String), BulkEventGroup>;

pub(super) struct PendingEdge {
    pub space_id: String,
    pub old_id: String,
    pub new_id: String,
    pub relation: String,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: i64,
}

pub(super) fn detect_supersession_cycles(
    db: &NativeDb,
    edges: &[PendingEdge],
) -> Result<(), StoreError> {
    let mut adj: FxHashMap<String, String> = FxHashMap::default();
    let mut seed_ids: FxHashSet<String> = FxHashSet::default();
    for e in edges {
        let rel = e.relation.trim();
        if rel.is_empty() || rel == "supersedes" {
            seed_ids.insert(e.old_id.clone());
            seed_ids.insert(e.new_id.clone());
        }
    }
    let mut frontier: Vec<String> = seed_ids.into_iter().collect();
    let mut visited: FxHashSet<String> = FxHashSet::default();
    while let Some(id) = frontier.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        if let Ok(Some(atom)) = db.get_atom(&id)
            && let Some(next_id) = atom.superseded_by
        {
            adj.insert(id, next_id.clone());
            frontier.push(next_id);
        }
    }

    for e in edges {
        let rel = e.relation.trim();
        if !rel.is_empty() && rel != "supersedes" {
            continue;
        }
        let mut cursor = e.new_id.as_str();
        let mut hops = 0usize;
        while let Some(next) = adj.get(cursor) {
            if next == &e.old_id {
                return Err(StoreError::SupersessionCycle {
                    from_id: e.old_id.clone(),
                    to_id: e.new_id.clone(),
                });
            }
            cursor = next.as_str();
            hops += 1;
            if hops > 10_000 {
                return Err(StoreError::SupersessionCycle {
                    from_id: e.old_id.clone(),
                    to_id: e.new_id.clone(),
                });
            }
        }
        adj.insert(e.old_id.clone(), e.new_id.clone());
    }
    Ok(())
}

pub(super) fn atom_to_upsert_ref(atom: &Atom) -> ProjectionOp {
    let fast_no_blobs = atom.deref_blobs.is_empty()
        && atom.anchors.is_empty()
        && match &atom.kind {
            AtomKind::State { value, .. } => match value {
                AtomValue::Int(_) | AtomValue::Bool(_) => true,
                AtomValue::Literal(s) | AtomValue::Sym(s) => {
                    !s.contains("b3:") && !s.contains("@blob:")
                }
                AtomValue::BlobRef(_) | AtomValue::Tuple(_) => false,
            },
            AtomKind::Guard { .. } | AtomKind::Operator { .. } => false,
        };
    let blob_ids = if fast_no_blobs {
        Vec::new()
    } else {
        collect_atom_blob_refs(atom)
            .into_iter()
            .map(|b| normalize_blob_id(&b))
            .collect()
    };
    ProjectionOp::UpsertAtomRef {
        atom_id: atom.atom_id.clone(),
        space_id: atom.space_id.clone(),
        body_hash: atom.body_hash.clone(),
        revision: atom.revision,
        status: atom.status,
        blob_ids,
    }
}

impl NormaStore {
    pub(super) fn apply_pending_edges(
        &self,
        edges: Vec<PendingEdge>,
        report: &mut BulkIngestReport,
    ) -> Result<(), StoreError> {
        detect_supersession_cycles(&self.db, &edges)?;
        for edge in edges {
            let trimmed_rel = edge.relation.trim();
            if trimmed_rel.is_empty() || trimmed_rel == "supersedes" {
                let tr = EngineTransitionRequest {
                    space_id: edge.space_id.clone(),
                    atom_id: edge.old_id.clone(),
                    expected_rev: None,
                    action: EngineTransitionAction::Supersede {
                        new_atom_id: edge.new_id.clone(),
                    },
                    witness_kind: WitnessKind::ToolReceipt,
                    evidence_ref: "bulk_supersession_edge".into(),
                    reason: None,
                    actor_harness: edge.actor_harness,
                    actor_agent: edge.actor_agent,
                    session_id: edge.session_id,
                    read_cut_seq: 0,
                    causal_parents: Vec::new(),
                    now_ms: Some(edge.now_ms),
                };
                match self.db.transition_atom(tr) {
                    Ok(resp) => {
                        report.edges_inserted = report.edges_inserted.saturating_add(1);
                        report.events_appended = report.events_appended.saturating_add(1);
                        report.head_seq = report.head_seq.max(resp.event_seq);
                    }
                    Err(err @ EpistemicError::SupersessionCycle { .. }) => {
                        return Err(StoreError::from(err));
                    }
                    Err(_) => {}
                }
            } else if self
                .db
                .add_hyperedge(
                    &edge.space_id,
                    &edge.old_id,
                    trimmed_rel,
                    &edge.new_id,
                    SUPERSEDE_EDGE_WEIGHT_Q16,
                )
                .is_ok()
            {
                report.edges_inserted = report.edges_inserted.saturating_add(1);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_bulk_post_status(
        &self,
        space_id: &str,
        atom_id: &str,
        witness_kind: WitnessKind,
        actor_harness: &str,
        actor_agent: &str,
        session_id: &str,
        now_ms: i64,
        st: BulkAtomStatus,
        report: &mut BulkIngestReport,
    ) -> Result<(), StoreError> {
        let action = match st {
            BulkAtomStatus::DefaultFromWitness => return Ok(()),
            BulkAtomStatus::Quarantine => EngineTransitionAction::Quarantine,
            BulkAtomStatus::Tombstone => EngineTransitionAction::Tombstone,
            BulkAtomStatus::Superseded {
                superseded_by: Some(new_id),
            } => EngineTransitionAction::Supersede {
                new_atom_id: new_id,
            },
            BulkAtomStatus::Superseded {
                superseded_by: None,
            } => return Ok(()),
        };
        let req = EngineTransitionRequest {
            space_id: space_id.to_owned(),
            atom_id: atom_id.to_owned(),
            expected_rev: None,
            action,
            witness_kind,
            evidence_ref: "bulk_target_status".into(),
            reason: None,
            actor_harness: actor_harness.to_owned(),
            actor_agent: actor_agent.to_owned(),
            session_id: session_id.to_owned(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: Some(now_ms),
        };
        if let Ok(tr) = self.db.transition_atom(req) {
            report.events_appended = report.events_appended.saturating_add(1);
            report.head_seq = report.head_seq.max(tr.event_seq);
        }
        Ok(())
    }

    pub(super) fn record_bulk_global_events(
        &self,
        ops_by_group: BulkEventGroups,
        report: &mut BulkIngestReport,
    ) -> Result<(), StoreError> {
        let redactor = Redactor::global();
        for ((sp, ev_ref), group) in ops_by_group {
            let BulkEventGroup {
                ops,
                max_eng_seq,
                harness,
                session,
                ts,
                event_type,
                read_cut_seq,
            } = group;
            if ops.is_empty() {
                continue;
            }
            let first_aid = ops
                .iter()
                .find_map(|op| match op {
                    ProjectionOp::UpsertAtomRef { atom_id, .. } => Some(atom_id.clone()),
                    ProjectionOp::UpsertAtom { atom } => Some(atom.atom_id.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let witness_ref = if ev_ref.trim().is_empty() {
                "bulk_ingest".to_owned()
            } else {
                redactor.redact_text(ev_ref.trim())
            };
            let eng_cnt = ops.len() as u64;
            let payload_json = to_json_string(
                &LedgerPayload {
                    ops,
                    frame_id: None,
                    note: None,
                }
                .to_json(),
            );
            let gseq = self.db.append_global_event(GlobalEventInput {
                space_id: sp,
                atom_id: first_aid,
                event_type,
                actor_harness: redactor.redact_text(non_empty_or(&harness, "bulk")),
                actor_session: redactor.redact_text(non_empty_or(&session, "default")),
                read_cut_seq,
                causal_parents: Vec::new(),
                witness_kind: WitnessKind::ToolReceipt,
                witness_ref,
                expected_rev: None,
                resulting_rev: 1,
                payload_json,
                created_at_ms: ts,
                engine_seq: max_eng_seq,
                engine_event_count: eng_cnt,
            })?;
            report.head_seq = report.head_seq.max(gseq);
        }
        Ok(())
    }

    pub(super) fn record_bulk_atom_group_ops(
        &self,
        entry: &mut BulkEventGroup,
        sp: &str,
        atom: &Atom,
        event_seq: u64,
        read_cut: Option<u64>,
        superseded_ids: &[String],
    ) {
        entry.max_eng_seq = entry.max_eng_seq.max(event_seq);
        if atom.status == LifecycleState::Contested {
            entry.event_type = EventType::MarkContested;
            if let Some(rc) = read_cut {
                entry.read_cut_seq = rc;
            }
        }
        entry.ops.push(atom_to_upsert_ref(atom));
        for sid in superseded_ids {
            if let Ok(Some(old_a)) = self.db.get_atom(sid) {
                entry.ops.push(atom_to_upsert_ref(&old_a));
            }
        }
        if atom.status == LifecycleState::Contested
            && let Some(ref sk) = atom.slot_key
            && let Ok(peers) = self.db.with_space_epistemic(sp, |ep| {
                ep.contested_in_slot(sp, sk)
                    .into_iter()
                    .filter(|a| a.atom_id != atom.atom_id)
                    .cloned()
                    .collect::<Vec<_>>()
            })
        {
            for peer in peers {
                entry.ops.push(atom_to_upsert_ref(&peer));
            }
        }
    }
}
