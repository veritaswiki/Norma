use std::collections::BTreeMap;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson};
use norma_core::{Atom, ScopeKey};

use crate::epistemic::{AssertRequest, FeedbackRequest, TransitionAction, TransitionRequest};
use crate::ledger::{EventRecord, LedgerOp, LedgerPayload};
use crate::native_db::aux::GlobalEventInput;
use crate::native_db::json::{
    as_obj, engine_json_struct, opt_field, req_field, req_str, write_field, write_opt_skip_none,
};

engine_json_struct!(EventRecord, "EventRecord" {
    event_seq, event_id, space_id, atom_id, event_kind, actor_harness, actor_agent,
    session_id, read_cut_seq, expected_rev, resulting_rev, witness_kind, evidence_ref,
    causal_parents, payload, prev_hash, event_hash, created_at_ms
});

engine_json_struct!(GlobalEventInput, "GlobalEventInput" {
    space_id, atom_id, event_type, actor_harness, actor_session, read_cut_seq,
    causal_parents, witness_kind, witness_ref, expected_rev, resulting_rev, payload_json,
    created_at_ms, engine_seq, engine_event_count
});

impl ToJson for LedgerOp {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::UpsertAtomRef {
                atom_id,
                space_id,
                body_hash,
                revision,
                status,
                blob_ids,
            } => {
                map.insert("op".into(), JsonValue::String("upsert_atom_ref".into()));
                map.insert("atom_id".into(), atom_id.to_json());
                map.insert("space_id".into(), space_id.to_json());
                map.insert("body_hash".into(), body_hash.to_json());
                map.insert("revision".into(), revision.to_json());
                map.insert("status".into(), status.to_json());
                if !blob_ids.is_empty() {
                    map.insert("blob_ids".into(), blob_ids.to_json());
                }
            }
            Self::UpsertAtom { atom } => {
                map.insert("op".into(), JsonValue::String("upsert_atom".into()));
                map.insert("atom".into(), atom.to_json());
            }
            Self::AddSupersessionEdge {
                old_atom_id,
                new_atom_id,
                relation,
            } => {
                map.insert(
                    "op".into(),
                    JsonValue::String("add_supersession_edge".into()),
                );
                map.insert("old_atom_id".into(), old_atom_id.to_json());
                map.insert("new_atom_id".into(), new_atom_id.to_json());
                map.insert("relation".into(), relation.to_json());
            }
            Self::PathCompressSupersession {
                atom_id,
                terminal_id,
                updated_at_ms,
            } => {
                map.insert(
                    "op".into(),
                    JsonValue::String("path_compress_supersession".into()),
                );
                map.insert("atom_id".into(), atom_id.to_json());
                map.insert("terminal_id".into(), terminal_id.to_json());
                map.insert("updated_at_ms".into(), updated_at_ms.to_json());
            }
            Self::SpaceCheckpoint {
                space_id,
                atom_count,
                active_atom_count,
                dag_edge_count,
                space_projection_hash,
                pre_merkle_root,
                folded_events,
            } => {
                map.insert("op".into(), JsonValue::String("space_checkpoint".into()));
                map.insert("space_id".into(), space_id.to_json());
                map.insert("atom_count".into(), atom_count.to_json());
                map.insert("active_atom_count".into(), active_atom_count.to_json());
                map.insert("dag_edge_count".into(), dag_edge_count.to_json());
                map.insert(
                    "space_projection_hash".into(),
                    space_projection_hash.to_json(),
                );
                map.insert("pre_merkle_root".into(), pre_merkle_root.to_json());
                map.insert("folded_events".into(), folded_events.to_json());
            }
        }
        JsonValue::Object(map)
    }
}

impl FromJson for LedgerOp {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "LedgerOp")?;
        let tag = map
            .get("op")
            .ok_or_else(|| JsonError::new("missing 'op' tag on LedgerOp"))?;
        match req_str(tag, "LedgerOp.op")? {
            "upsert_atom_ref" => Ok(Self::UpsertAtomRef {
                atom_id: req_field(map, "atom_id", "LedgerOp")?,
                space_id: req_field(map, "space_id", "LedgerOp")?,
                body_hash: req_field(map, "body_hash", "LedgerOp")?,
                revision: req_field(map, "revision", "LedgerOp")?,
                status: req_field(map, "status", "LedgerOp")?,
                blob_ids: opt_field(map, "blob_ids", "LedgerOp")?.unwrap_or_default(),
            }),
            "upsert_atom" => Ok(Self::UpsertAtom {
                atom: Box::new(req_field::<Atom>(map, "atom", "LedgerOp")?),
            }),
            "add_supersession_edge" => Ok(Self::AddSupersessionEdge {
                old_atom_id: req_field(map, "old_atom_id", "LedgerOp")?,
                new_atom_id: req_field(map, "new_atom_id", "LedgerOp")?,
                relation: req_field(map, "relation", "LedgerOp")?,
            }),
            "path_compress_supersession" => Ok(Self::PathCompressSupersession {
                atom_id: req_field(map, "atom_id", "LedgerOp")?,
                terminal_id: req_field(map, "terminal_id", "LedgerOp")?,
                updated_at_ms: req_field(map, "updated_at_ms", "LedgerOp")?,
            }),
            "space_checkpoint" => Ok(Self::SpaceCheckpoint {
                space_id: req_field(map, "space_id", "LedgerOp")?,
                atom_count: req_field(map, "atom_count", "LedgerOp")?,
                active_atom_count: req_field(map, "active_atom_count", "LedgerOp")?,
                dag_edge_count: req_field(map, "dag_edge_count", "LedgerOp")?,
                space_projection_hash: req_field(map, "space_projection_hash", "LedgerOp")?,
                pre_merkle_root: req_field(map, "pre_merkle_root", "LedgerOp")?,
                folded_events: req_field(map, "folded_events", "LedgerOp")?,
            }),
            other => Err(JsonError::new(format!("invalid LedgerOp tag '{other}'"))),
        }
    }
}

impl ToJson for LedgerPayload {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("ops".into(), self.ops.to_json());
        if let Some(ref f) = self.frame_id {
            map.insert("frame_id".into(), f.to_json());
        }
        if let Some(ref n) = self.note {
            map.insert("note".into(), n.to_json());
        }
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "ops", &self.ops);
        write_opt_skip_none(out, &mut first, "frame_id", &self.frame_id);
        write_opt_skip_none(out, &mut first, "note", &self.note);
        out.push('}');
    }
}

impl FromJson for LedgerPayload {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "LedgerPayload")?;
        Ok(Self {
            ops: req_field(map, "ops", "LedgerPayload")?,
            frame_id: opt_field(map, "frame_id", "LedgerPayload")?,
            note: opt_field(map, "note", "LedgerPayload")?,
        })
    }
}

impl ToJson for TransitionAction {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::Promote { target_tier } => {
                map.insert("type".into(), JsonValue::String("promote".into()));
                map.insert("target_tier".into(), target_tier.to_json());
            }
            Self::Corroborate { source_event_seqs } => {
                map.insert("type".into(), JsonValue::String("corroborate".into()));
                map.insert("source_event_seqs".into(), source_event_seqs.to_json());
            }
            Self::Drift => {
                map.insert("type".into(), JsonValue::String("drift".into()));
            }
            Self::Reverify { refreshed_anchors } => {
                map.insert("type".into(), JsonValue::String("reverify".into()));
                map.insert("refreshed_anchors".into(), refreshed_anchors.to_json());
            }
            Self::Quarantine => {
                map.insert("type".into(), JsonValue::String("quarantine".into()));
            }
            Self::Supersede { new_atom_id } => {
                map.insert("type".into(), JsonValue::String("supersede".into()));
                map.insert("new_atom_id".into(), new_atom_id.to_json());
            }
            Self::Tombstone => {
                map.insert("type".into(), JsonValue::String("tombstone".into()));
            }
        }
        JsonValue::Object(map)
    }
}

impl FromJson for TransitionAction {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "TransitionAction")?;
        let tag = map
            .get("type")
            .ok_or_else(|| JsonError::new("missing 'type' on TransitionAction"))?;
        match req_str(tag, "TransitionAction.type")? {
            "promote" => Ok(Self::Promote {
                target_tier: req_field(map, "target_tier", "TransitionAction")?,
            }),
            "corroborate" => Ok(Self::Corroborate {
                source_event_seqs: req_field(map, "source_event_seqs", "TransitionAction")?,
            }),
            "drift" => Ok(Self::Drift),
            "reverify" => Ok(Self::Reverify {
                refreshed_anchors: req_field(map, "refreshed_anchors", "TransitionAction")?,
            }),
            "quarantine" => Ok(Self::Quarantine),
            "supersede" => Ok(Self::Supersede {
                new_atom_id: req_field(map, "new_atom_id", "TransitionAction")?,
            }),
            "tombstone" => Ok(Self::Tombstone),
            other => Err(JsonError::new(format!(
                "invalid TransitionAction type '{other}'"
            ))),
        }
    }
}

impl ToJson for AssertRequest {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("space_id".into(), self.space_id.to_json());
        map.insert("scope".into(), self.scope.to_json());
        map.insert("kind".into(), self.kind.to_json());
        map.insert("witness_kind".into(), self.witness_kind.to_json());
        map.insert("evidence_ref".into(), self.evidence_ref.to_json());
        map.insert("actor_harness".into(), self.actor_harness.to_json());
        map.insert("actor_agent".into(), self.actor_agent.to_json());
        map.insert("session_id".into(), self.session_id.to_json());
        map.insert("read_cut_seq".into(), self.read_cut_seq.to_json());
        map.insert("frame_id".into(), self.frame_id.to_json());
        map.insert("causal_parents".into(), self.causal_parents.to_json());
        map.insert(
            "corroboration_sources".into(),
            self.corroboration_sources.to_json(),
        );
        map.insert("anchors".into(), self.anchors.to_json());
        map.insert("deref_blobs".into(), self.deref_blobs.to_json());
        map.insert("update_atom_id".into(), self.update_atom_id.to_json());
        map.insert("expected_rev".into(), self.expected_rev.to_json());
        map.insert("supersedes_id".into(), self.supersedes_id.to_json());
        map.insert(
            "override_supersession".into(),
            self.override_supersession.to_json(),
        );
        map.insert(
            "attribution_verdict".into(),
            self.attribution_verdict.to_json(),
        );
        map.insert("learning_edge".into(), self.learning_edge.to_json());
        map.insert("custom_atom_id".into(), self.custom_atom_id.to_json());
        map.insert("idempotency_key".into(), self.idempotency_key.to_json());
        map.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(map)
    }
}

impl FromJson for AssertRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "AssertRequest")?;
        Ok(Self {
            space_id: req_field(map, "space_id", "AssertRequest")?,
            scope: opt_field::<ScopeKey>(map, "scope", "AssertRequest")?.unwrap_or_default(),
            kind: req_field(map, "kind", "AssertRequest")?,
            witness_kind: req_field(map, "witness_kind", "AssertRequest")?,
            evidence_ref: opt_field(map, "evidence_ref", "AssertRequest")?.unwrap_or_default(),
            actor_harness: opt_field(map, "actor_harness", "AssertRequest")?
                .unwrap_or_else(|| "engine".into()),
            actor_agent: opt_field(map, "actor_agent", "AssertRequest")?
                .unwrap_or_else(|| "agent".into()),
            session_id: opt_field(map, "session_id", "AssertRequest")?
                .unwrap_or_else(|| "default".into()),
            read_cut_seq: opt_field(map, "read_cut_seq", "AssertRequest")?.unwrap_or(0),
            frame_id: opt_field(map, "frame_id", "AssertRequest")?,
            causal_parents: opt_field(map, "causal_parents", "AssertRequest")?.unwrap_or_default(),
            corroboration_sources: opt_field(map, "corroboration_sources", "AssertRequest")?
                .unwrap_or_default(),
            anchors: opt_field(map, "anchors", "AssertRequest")?.unwrap_or_default(),
            deref_blobs: opt_field(map, "deref_blobs", "AssertRequest")?.unwrap_or_default(),
            update_atom_id: opt_field(map, "update_atom_id", "AssertRequest")?,
            expected_rev: opt_field(map, "expected_rev", "AssertRequest")?,
            supersedes_id: opt_field(map, "supersedes_id", "AssertRequest")?,
            override_supersession: opt_field(map, "override_supersession", "AssertRequest")?
                .unwrap_or(false),
            attribution_verdict: opt_field(map, "attribution_verdict", "AssertRequest")?,
            learning_edge: opt_field(map, "learning_edge", "AssertRequest")?,
            custom_atom_id: opt_field(map, "custom_atom_id", "AssertRequest")?,
            idempotency_key: opt_field(map, "idempotency_key", "AssertRequest")?,
            now_ms: opt_field(map, "now_ms", "AssertRequest")?,
        })
    }
}

impl ToJson for TransitionRequest {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("space_id".into(), self.space_id.to_json());
        map.insert("atom_id".into(), self.atom_id.to_json());
        map.insert("expected_rev".into(), self.expected_rev.to_json());
        map.insert("action".into(), self.action.to_json());
        map.insert("witness_kind".into(), self.witness_kind.to_json());
        map.insert("evidence_ref".into(), self.evidence_ref.to_json());
        map.insert("reason".into(), self.reason.to_json());
        map.insert("actor_harness".into(), self.actor_harness.to_json());
        map.insert("actor_agent".into(), self.actor_agent.to_json());
        map.insert("session_id".into(), self.session_id.to_json());
        map.insert("read_cut_seq".into(), self.read_cut_seq.to_json());
        map.insert("causal_parents".into(), self.causal_parents.to_json());
        map.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(map)
    }
}

impl FromJson for TransitionRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "TransitionRequest")?;
        Ok(Self {
            space_id: opt_field(map, "space_id", "TransitionRequest")?.unwrap_or_default(),
            atom_id: req_field(map, "atom_id", "TransitionRequest")?,
            expected_rev: opt_field(map, "expected_rev", "TransitionRequest")?,
            action: req_field(map, "action", "TransitionRequest")?,
            witness_kind: req_field(map, "witness_kind", "TransitionRequest")?,
            evidence_ref: opt_field(map, "evidence_ref", "TransitionRequest")?.unwrap_or_default(),
            reason: opt_field(map, "reason", "TransitionRequest")?,
            actor_harness: opt_field(map, "actor_harness", "TransitionRequest")?
                .unwrap_or_else(|| "engine".into()),
            actor_agent: opt_field(map, "actor_agent", "TransitionRequest")?
                .unwrap_or_else(|| "agent".into()),
            session_id: opt_field(map, "session_id", "TransitionRequest")?
                .unwrap_or_else(|| "default".into()),
            read_cut_seq: opt_field(map, "read_cut_seq", "TransitionRequest")?.unwrap_or(0),
            causal_parents: opt_field(map, "causal_parents", "TransitionRequest")?
                .unwrap_or_default(),
            now_ms: opt_field(map, "now_ms", "TransitionRequest")?,
        })
    }
}

impl ToJson for FeedbackRequest {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("frame_id".into(), self.frame_id.to_json());
        map.insert("cited_atoms".into(), self.cited_atoms.to_json());
        map.insert("verdict".into(), self.verdict.to_json());
        map.insert("evidence_ref".into(), self.evidence_ref.to_json());
        map.insert("actor_harness".into(), self.actor_harness.to_json());
        map.insert("actor_agent".into(), self.actor_agent.to_json());
        map.insert("session_id".into(), self.session_id.to_json());
        map.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(map)
    }
}

impl FromJson for FeedbackRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "FeedbackRequest")?;
        Ok(Self {
            frame_id: req_field(map, "frame_id", "FeedbackRequest")?,
            cited_atoms: opt_field(map, "cited_atoms", "FeedbackRequest")?.unwrap_or_default(),
            verdict: req_field(map, "verdict", "FeedbackRequest")?,
            evidence_ref: opt_field(map, "evidence_ref", "FeedbackRequest")?.unwrap_or_default(),
            actor_harness: opt_field(map, "actor_harness", "FeedbackRequest")?
                .unwrap_or_else(|| "engine".into()),
            actor_agent: opt_field(map, "actor_agent", "FeedbackRequest")?
                .unwrap_or_else(|| "agent".into()),
            session_id: opt_field(map, "session_id", "FeedbackRequest")?
                .unwrap_or_else(|| "default".into()),
            now_ms: opt_field(map, "now_ms", "FeedbackRequest")?,
        })
    }
}
