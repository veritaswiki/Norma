use std::collections::{BTreeMap, BTreeSet};

use norma_core::{Atom, LifecycleState, collect_atom_blob_refs, compute_body_hash};

use crate::epistemic::{EpistemicResult, EpistemicState};
use crate::ledger::LedgerOp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionParityReport {
    pub parity_ok: bool,
    pub events_replayed: u64,
    pub live_atom_count: usize,
    pub replayed_atom_count: usize,
    pub live_active_atom_count: usize,
    pub replayed_active_atom_count: usize,
    pub live_active_merkle_root: [u8; 32],
    pub replayed_active_merkle_root: [u8; 32],
    pub live_ledger_merkle_root: [u8; 32],
    pub replayed_ledger_merkle_root: [u8; 32],
    pub first_mismatch: Option<String>,
}

pub fn verify_projection_parity(state: &EpistemicState) -> EpistemicResult<ProjectionParityReport> {
    let live_atom_count = state.atoms().len();
    let live_active_atom_count = state
        .atoms()
        .values()
        .filter(|a| a.status == LifecycleState::Active)
        .count();
    let live_active_merkle_root = state.active_merkle_root();
    let live_ledger_merkle_root = state.ledger().merkle_root();
    let events_replayed = state.ledger().len() as u64;

    let fail = |replayed: &EpistemicState, reason: String| ProjectionParityReport {
        parity_ok: false,
        events_replayed,
        live_atom_count,
        replayed_atom_count: replayed.atoms().len(),
        live_active_atom_count,
        replayed_active_atom_count: replayed
            .atoms()
            .values()
            .filter(|a| a.status == LifecycleState::Active)
            .count(),
        live_active_merkle_root,
        replayed_active_merkle_root: replayed.active_merkle_root(),
        live_ledger_merkle_root,
        replayed_ledger_merkle_root: replayed.ledger().merkle_root(),
        first_mismatch: Some(reason),
    };

    let chain = state.ledger().verify_chain();
    if !chain.valid {
        return Ok(fail(
            &EpistemicState::new(),
            format!(
                "event chain invalid at {:?}: {:?}",
                chain.broken_at_seq, chain.reason
            ),
        ));
    }

    let mut last_ref: BTreeMap<&str, (usize, usize, &LedgerOp)> = BTreeMap::new();
    let mut ledger_atom_ids: BTreeSet<&str> = BTreeSet::new();
    for (ev_idx, ev) in state.ledger().records().iter().enumerate() {
        for (op_idx, op) in ev.payload.ops.iter().enumerate() {
            match op {
                LedgerOp::UpsertAtomRef { atom_id, .. } => {
                    ledger_atom_ids.insert(atom_id.as_str());
                    last_ref.insert(atom_id.as_str(), (ev_idx, op_idx, op));
                }
                LedgerOp::UpsertAtom { atom } => {
                    ledger_atom_ids.insert(atom.atom_id.as_str());
                    last_ref.remove(atom.atom_id.as_str());
                }
                _ => {}
            }
        }
    }

    let mut hydrate_at: BTreeMap<(usize, usize), &Atom> = BTreeMap::new();
    for (atom_id, (ev_idx, op_idx, op)) in last_ref {
        let LedgerOp::UpsertAtomRef {
            space_id,
            body_hash,
            revision,
            status,
            blob_ids,
            ..
        } = op
        else {
            continue;
        };
        let Some(live) = state.get_atom(atom_id) else {
            return Ok(fail(
                &EpistemicState::new(),
                format!("UpsertAtomRef references missing live atom '{atom_id}'"),
            ));
        };
        let computed = compute_body_hash(&live.kind);
        if computed != live.body_hash || live.body_hash != *body_hash {
            return Ok(fail(
                &EpistemicState::new(),
                format!("body_hash mismatch on atom '{atom_id}'"),
            ));
        }
        if live.space_id != *space_id || live.revision != *revision || live.status != *status {
            return Ok(fail(
                &EpistemicState::new(),
                format!("metadata mismatch on atom '{atom_id}'"),
            ));
        }
        let mut live_blobs = collect_atom_blob_refs(live);
        live_blobs.sort();
        let mut ref_blobs = blob_ids.clone();
        ref_blobs.sort();
        if live_blobs != ref_blobs {
            return Ok(fail(
                &EpistemicState::new(),
                format!("blob_ids mismatch on atom '{atom_id}'"),
            ));
        }
        hydrate_at.insert((ev_idx, op_idx), live);
    }

    let mut replayed = EpistemicState::new();
    for (ev_idx, ev) in state.ledger().records().iter().enumerate() {
        replayed.ledger_mut().push_verified(ev.clone())?;
        replayed.advance_space_head(&ev.space_id, ev.event_seq, ev.created_at_ms);
        let mut ops = Vec::with_capacity(ev.payload.ops.len());
        for (op_idx, op) in ev.payload.ops.iter().enumerate() {
            if let Some(&live) = hydrate_at.get(&(ev_idx, op_idx)) {
                ops.push(LedgerOp::UpsertAtom {
                    atom: Box::new(live.clone()),
                });
            } else {
                ops.push(op.clone());
            }
        }
        replayed.apply_replay_ops(&ops, ev.event_seq, ev.created_at_ms);
    }

    for atom_id in state.atoms().keys() {
        if !ledger_atom_ids.contains(atom_id.as_str()) {
            return Ok(fail(
                &replayed,
                format!("live atom '{atom_id}' absent from event ledger"),
            ));
        }
    }

    let replayed_active_merkle_root = replayed.active_merkle_root();
    let replayed_ledger_merkle_root = replayed.ledger().merkle_root();
    if live_active_merkle_root != replayed_active_merkle_root {
        return Ok(fail(&replayed, "active_merkle_root mismatch".into()));
    }
    if state.state_merkle_root() != replayed.state_merkle_root() {
        return Ok(fail(&replayed, "state_merkle_root mismatch".into()));
    }
    if live_ledger_merkle_root != replayed_ledger_merkle_root {
        return Ok(fail(&replayed, "ledger merkle_root mismatch".into()));
    }
    let replayed_active_atom_count = replayed
        .atoms()
        .values()
        .filter(|a| a.status == LifecycleState::Active)
        .count();
    Ok(ProjectionParityReport {
        parity_ok: true,
        events_replayed,
        live_atom_count,
        replayed_atom_count: replayed.atoms().len(),
        live_active_atom_count,
        replayed_active_atom_count,
        live_active_merkle_root,
        replayed_active_merkle_root,
        live_ledger_merkle_root,
        replayed_ledger_merkle_root,
        first_mismatch: None,
    })
}
