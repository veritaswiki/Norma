use std::collections::BTreeMap;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson};
use norma_core::{DEFAULT_PREFIX_RATIO_MILLI, ScopeKey};

use crate::bulk::{BulkAtomInput, BulkAtomStatus, BulkBlobInput, BulkIngestItem, BulkIngestReport};
use crate::projection::{LedgerPayload, ProjectionOp};
use crate::recall::{CompileRequest, CompileResponse};
use crate::store_json::{
    as_obj, def_field, def_with, opt_field, req_field, req_str, write_field, write_opt_skip_none,
};
use crate::store_json_struct;

impl ToJson for CompileRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("target_scope".into(), self.target_scope.to_json());
        m.insert("query".into(), self.query.to_json());
        m.insert("active_symbols".into(), self.active_symbols.to_json());
        m.insert("budget_tokens".into(), self.budget_tokens.to_json());
        m.insert(
            "prefix_ratio_milli".into(),
            self.prefix_ratio_milli.to_json(),
        );
        m.insert("prev_frame_id".into(), self.prev_frame_id.to_json());
        m.insert("known_prefix_hash".into(), self.known_prefix_hash.to_json());
        m.insert(
            "include_quarantine".into(),
            self.include_quarantine.to_json(),
        );
        m.insert(
            "check_file_anchors".into(),
            self.check_file_anchors.to_json(),
        );
        m.insert(
            "workspace_dir".into(),
            self.workspace_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .to_json(),
        );
        m.insert("frame_ttl_ms".into(), self.frame_ttl_ms.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        m.insert("question_date".into(), self.question_date.to_json());
        m.insert(
            "reference_timestamp_ms".into(),
            self.reference_timestamp_ms.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for CompileRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "CompileRequest")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "CompileRequest")?,
            session_id: def_with(m, "session_id", "CompileRequest", || "default".into())?,
            target_scope: def_with(m, "target_scope", "CompileRequest", ScopeKey::global)?,
            query: def_field(m, "query", "CompileRequest")?,
            active_symbols: def_field(m, "active_symbols", "CompileRequest")?,
            budget_tokens: def_with(m, "budget_tokens", "CompileRequest", || 1_500)?,
            prefix_ratio_milli: def_with(m, "prefix_ratio_milli", "CompileRequest", || {
                DEFAULT_PREFIX_RATIO_MILLI
            })?,
            prev_frame_id: opt_field(m, "prev_frame_id", "CompileRequest")?,
            known_prefix_hash: opt_field(m, "known_prefix_hash", "CompileRequest")?,
            include_quarantine: def_field(m, "include_quarantine", "CompileRequest")?,
            check_file_anchors: def_field(m, "check_file_anchors", "CompileRequest")?,
            workspace_dir: opt_field::<String>(m, "workspace_dir", "CompileRequest")?
                .map(std::path::PathBuf::from),
            frame_ttl_ms: opt_field(m, "frame_ttl_ms", "CompileRequest")?,
            now_ms: opt_field(m, "now_ms", "CompileRequest")?,
            question_date: opt_field(m, "question_date", "CompileRequest")?,
            reference_timestamp_ms: opt_field(m, "reference_timestamp_ms", "CompileRequest")?,
            external_semantic_seeds: Vec::new(),
            hybrid_mode: false,
        })
    }
}

impl ToJson for CompileResponse {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("epoch_num".into(), self.epoch_num.to_json());
        m.insert("epoch_base_seq".into(), self.epoch_base_seq.to_json());
        m.insert("prefix_hash".into(), self.prefix_hash.to_json());
        m.insert("tokens_budget".into(), self.tokens_budget.to_json());
        m.insert("pinned_prefix".into(), self.pinned_prefix.to_json());
        m.insert("prefix_block".into(), self.prefix_block.to_json());
        m.insert("prefix_unchanged".into(), self.prefix_unchanged.to_json());
        m.insert("snapshot_seq".into(), self.snapshot_seq.to_json());
        m.insert("tokens_used".into(), self.tokens_used.to_json());
        m.insert("frame_id".into(), self.frame_id.to_json());
        m.insert("handles_block".into(), self.handles_block.to_json());
        m.insert("delta_block".into(), self.delta_block.to_json());
        m.insert("delta_exposed".into(), self.delta_exposed.to_json());
        m.insert("emitted_blobs".into(), self.emitted_blobs.to_json());
        m.insert("overflow_handles".into(), self.overflow_handles.to_json());
        m.insert("full_text".into(), self.full_text.to_json());
        if let Some(ref ans) = self.tier0_direct_answer {
            m.insert("tier0_direct_answer".into(), ans.to_json());
        }
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "space_id", &self.space_id);
        write_field(out, &mut first, "epoch_num", &self.epoch_num);
        write_field(out, &mut first, "epoch_base_seq", &self.epoch_base_seq);
        write_field(out, &mut first, "prefix_hash", &self.prefix_hash);
        write_field(out, &mut first, "tokens_budget", &self.tokens_budget);
        write_field(out, &mut first, "pinned_prefix", &self.pinned_prefix);
        write_field(out, &mut first, "prefix_block", &self.prefix_block);
        write_field(out, &mut first, "prefix_unchanged", &self.prefix_unchanged);
        write_field(out, &mut first, "snapshot_seq", &self.snapshot_seq);
        write_field(out, &mut first, "tokens_used", &self.tokens_used);
        write_field(out, &mut first, "frame_id", &self.frame_id);
        write_field(out, &mut first, "handles_block", &self.handles_block);
        write_field(out, &mut first, "delta_block", &self.delta_block);
        write_field(out, &mut first, "delta_exposed", &self.delta_exposed);
        write_field(out, &mut first, "emitted_blobs", &self.emitted_blobs);
        write_field(out, &mut first, "overflow_handles", &self.overflow_handles);
        write_field(out, &mut first, "full_text", &self.full_text);
        write_opt_skip_none(
            out,
            &mut first,
            "tier0_direct_answer",
            &self.tier0_direct_answer,
        );
        out.push('}');
    }
}

impl FromJson for CompileResponse {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "CompileResponse")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "CompileResponse")?,
            epoch_num: req_field(m, "epoch_num", "CompileResponse")?,
            epoch_base_seq: req_field(m, "epoch_base_seq", "CompileResponse")?,
            prefix_hash: req_field(m, "prefix_hash", "CompileResponse")?,
            tokens_budget: req_field(m, "tokens_budget", "CompileResponse")?,
            pinned_prefix: req_field(m, "pinned_prefix", "CompileResponse")?,
            prefix_block: req_field(m, "prefix_block", "CompileResponse")?,
            prefix_unchanged: req_field(m, "prefix_unchanged", "CompileResponse")?,
            snapshot_seq: req_field(m, "snapshot_seq", "CompileResponse")?,
            tokens_used: req_field(m, "tokens_used", "CompileResponse")?,
            frame_id: req_field(m, "frame_id", "CompileResponse")?,
            handles_block: req_field(m, "handles_block", "CompileResponse")?,
            delta_block: req_field(m, "delta_block", "CompileResponse")?,
            delta_exposed: req_field(m, "delta_exposed", "CompileResponse")?,
            emitted_blobs: req_field(m, "emitted_blobs", "CompileResponse")?,
            overflow_handles: req_field(m, "overflow_handles", "CompileResponse")?,
            full_text: req_field(m, "full_text", "CompileResponse")?,
            tier0_direct_answer: opt_field(m, "tier0_direct_answer", "CompileResponse")?,
        })
    }
}

impl ToJson for BulkAtomStatus {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        match self {
            Self::DefaultFromWitness => {
                m.insert("mode".into(), "default_from_witness".to_json());
            }
            Self::Quarantine => {
                m.insert("mode".into(), "quarantine".to_json());
            }
            Self::Superseded { superseded_by } => {
                m.insert("mode".into(), "superseded".to_json());
                m.insert("superseded_by".into(), superseded_by.to_json());
            }
            Self::Tombstone => {
                m.insert("mode".into(), "tombstone".to_json());
            }
        }
        JsonValue::Object(m)
    }
}

impl FromJson for BulkAtomStatus {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "BulkAtomStatus")?;
        let tag = req_str(
            m.get("mode")
                .ok_or_else(|| JsonError::new("BulkAtomStatus: missing 'mode'"))?,
            "BulkAtomStatus.mode",
        )?;
        match tag {
            "default_from_witness" => Ok(Self::DefaultFromWitness),
            "quarantine" => Ok(Self::Quarantine),
            "superseded" => Ok(Self::Superseded {
                superseded_by: opt_field(m, "superseded_by", "BulkAtomStatus")?,
            }),
            "tombstone" => Ok(Self::Tombstone),
            other => Err(JsonError::new(format!("unknown BulkAtomStatus '{other}'"))),
        }
    }
}

impl ToJson for BulkBlobInput {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("kind".into(), self.kind.to_json());
        m.insert("hint".into(), self.hint.to_json());
        m.insert("data".into(), self.data.to_json());
        m.insert("actor_harness".into(), self.actor_harness.to_json());
        m.insert("actor_agent".into(), self.actor_agent.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        m.insert("pre_redact_hits".into(), self.pre_redact_hits.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for BulkBlobInput {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "BulkBlobInput")?;
        Ok(Self {
            space_id: def_with(m, "space_id", "BulkBlobInput", || "default".into())?,
            kind: req_field(m, "kind", "BulkBlobInput")?,
            hint: def_field(m, "hint", "BulkBlobInput")?,
            data: req_field(m, "data", "BulkBlobInput")?,
            actor_harness: def_with(m, "actor_harness", "BulkBlobInput", || {
                "bulk_importer".into()
            })?,
            actor_agent: def_with(m, "actor_agent", "BulkBlobInput", || "importer".into())?,
            session_id: def_with(m, "session_id", "BulkBlobInput", || "bulk_import".into())?,
            now_ms: opt_field(m, "now_ms", "BulkBlobInput")?,
            pre_redact_hits: def_field(m, "pre_redact_hits", "BulkBlobInput")?,
        })
    }
}

impl ToJson for BulkAtomInput {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("scope".into(), self.scope.to_json());
        m.insert("kind".into(), self.kind.to_json());
        m.insert("witness_kind".into(), self.witness_kind.to_json());
        m.insert("evidence_ref".into(), self.evidence_ref.to_json());
        m.insert("actor_harness".into(), self.actor_harness.to_json());
        m.insert("actor_agent".into(), self.actor_agent.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("anchors".into(), self.anchors.to_json());
        m.insert("deref_blobs".into(), self.deref_blobs.to_json());
        m.insert("custom_atom_id".into(), self.custom_atom_id.to_json());
        m.insert("target_status".into(), self.target_status.to_json());
        m.insert("read_cut_seq".into(), self.read_cut_seq.to_json());
        m.insert("note".into(), self.note.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for BulkAtomInput {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "BulkAtomInput")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "BulkAtomInput")?,
            scope: def_field(m, "scope", "BulkAtomInput")?,
            kind: req_field(m, "kind", "BulkAtomInput")?,
            witness_kind: req_field(m, "witness_kind", "BulkAtomInput")?,
            evidence_ref: def_field(m, "evidence_ref", "BulkAtomInput")?,
            actor_harness: def_with(m, "actor_harness", "BulkAtomInput", || {
                "bulk_importer".into()
            })?,
            actor_agent: def_with(m, "actor_agent", "BulkAtomInput", || "importer".into())?,
            session_id: def_with(m, "session_id", "BulkAtomInput", || "bulk_import".into())?,
            anchors: def_field(m, "anchors", "BulkAtomInput")?,
            deref_blobs: def_field(m, "deref_blobs", "BulkAtomInput")?,
            custom_atom_id: opt_field(m, "custom_atom_id", "BulkAtomInput")?,
            target_status: def_field(m, "target_status", "BulkAtomInput")?,
            read_cut_seq: opt_field(m, "read_cut_seq", "BulkAtomInput")?,
            note: opt_field(m, "note", "BulkAtomInput")?,
            now_ms: opt_field(m, "now_ms", "BulkAtomInput")?,
        })
    }
}

impl ToJson for BulkIngestItem {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Blob(b) => {
                let mut m = match b.to_json() {
                    JsonValue::Object(map) => map,
                    _ => BTreeMap::new(),
                };
                m.insert("item_type".into(), "blob".to_json());
                JsonValue::Object(m)
            }
            Self::Atom(a) => {
                let mut m = match a.to_json() {
                    JsonValue::Object(map) => map,
                    _ => BTreeMap::new(),
                };
                m.insert("item_type".into(), "atom".to_json());
                JsonValue::Object(m)
            }
            Self::DocumentWithAtoms { blob, atoms } => {
                let mut m = BTreeMap::new();
                m.insert("item_type".into(), "document_with_atoms".to_json());
                m.insert("blob".into(), blob.to_json());
                m.insert("atoms".into(), atoms.to_json());
                JsonValue::Object(m)
            }
            Self::SupersessionEdge {
                space_id,
                old_atom_id,
                new_atom_id,
                relation,
                actor_harness,
                actor_agent,
                session_id,
                now_ms,
            } => {
                let mut m = BTreeMap::new();
                m.insert("item_type".into(), "supersession_edge".to_json());
                m.insert("space_id".into(), space_id.to_json());
                m.insert("old_atom_id".into(), old_atom_id.to_json());
                m.insert("new_atom_id".into(), new_atom_id.to_json());
                m.insert("relation".into(), relation.to_json());
                m.insert("actor_harness".into(), actor_harness.to_json());
                m.insert("actor_agent".into(), actor_agent.to_json());
                m.insert("session_id".into(), session_id.to_json());
                m.insert("now_ms".into(), now_ms.to_json());
                JsonValue::Object(m)
            }
        }
    }
}

impl FromJson for BulkIngestItem {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "BulkIngestItem")?;
        let tag = req_str(
            m.get("item_type")
                .ok_or_else(|| JsonError::new("BulkIngestItem: missing 'item_type'"))?,
            "BulkIngestItem.item_type",
        )?;
        match tag {
            "blob" => Ok(Self::Blob(BulkBlobInput::from_json(v)?)),
            "atom" => Ok(Self::Atom(Box::new(BulkAtomInput::from_json(v)?))),
            "document_with_atoms" => Ok(Self::DocumentWithAtoms {
                blob: req_field(m, "blob", "BulkIngestItem")?,
                atoms: req_field(m, "atoms", "BulkIngestItem")?,
            }),
            "supersession_edge" => Ok(Self::SupersessionEdge {
                space_id: req_field(m, "space_id", "BulkIngestItem")?,
                old_atom_id: req_field(m, "old_atom_id", "BulkIngestItem")?,
                new_atom_id: req_field(m, "new_atom_id", "BulkIngestItem")?,
                relation: req_field(m, "relation", "BulkIngestItem")?,
                actor_harness: def_with(m, "actor_harness", "BulkIngestItem", || {
                    "bulk_importer".into()
                })?,
                actor_agent: def_with(m, "actor_agent", "BulkIngestItem", || "importer".into())?,
                session_id: def_with(m, "session_id", "BulkIngestItem", || "bulk_import".into())?,
                now_ms: opt_field(m, "now_ms", "BulkIngestItem")?,
            }),
            other => Err(JsonError::new(format!("unknown BulkIngestItem '{other}'"))),
        }
    }
}

store_json_struct!(BulkIngestReport, "BulkIngestReport" {
    atoms_inserted,
    atoms_superseded,
    atoms_deduped,
    atoms_skipped_tombstone,
    blobs_inserted,
    blobs_deduped,
    blob_bytes_ingested,
    edges_inserted,
    events_appended,
    redact_hits_total,
    elapsed_ms,
    head_seq,
});

impl ToJson for ProjectionOp {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        match self {
            Self::UpsertAtom { atom } => {
                m.insert("op".into(), "upsert_atom".to_json());
                m.insert("atom".into(), atom.to_json());
            }
            Self::UpsertAtomRef {
                atom_id,
                space_id,
                body_hash,
                revision,
                status,
                blob_ids,
            } => {
                m.insert("op".into(), "upsert_atom_ref".to_json());
                m.insert("atom_id".into(), atom_id.to_json());
                m.insert("space_id".into(), space_id.to_json());
                m.insert("body_hash".into(), body_hash.to_json());
                m.insert("revision".into(), revision.to_json());
                m.insert("status".into(), status.to_json());
                if !blob_ids.is_empty() {
                    m.insert("blob_ids".into(), blob_ids.to_json());
                }
            }
            Self::AddSupersessionEdge {
                old_atom_id,
                new_atom_id,
                relation,
            } => {
                m.insert("op".into(), "add_supersession_edge".to_json());
                m.insert("old_atom_id".into(), old_atom_id.to_json());
                m.insert("new_atom_id".into(), new_atom_id.to_json());
                m.insert("relation".into(), relation.to_json());
            }
            Self::PathCompressSupersession {
                atom_id,
                terminal_id,
                updated_at_ms,
            } => {
                m.insert("op".into(), "path_compress_supersession".to_json());
                m.insert("atom_id".into(), atom_id.to_json());
                m.insert("terminal_id".into(), terminal_id.to_json());
                m.insert("updated_at_ms".into(), updated_at_ms.to_json());
            }
            Self::PutBlob {
                meta,
                blake3,
                data_utf8,
                data_bytes,
            } => {
                m.insert("op".into(), "put_blob".to_json());
                m.insert("meta".into(), meta.to_json());
                if let Some(b) = blake3 {
                    m.insert("blake3".into(), b.to_json());
                }
                if let Some(u) = data_utf8 {
                    m.insert("data_utf8".into(), u.to_json());
                }
                if !data_bytes.is_empty() {
                    m.insert("data_bytes".into(), data_bytes.to_json());
                }
            }
            Self::SweepBlob { blob_id } => {
                m.insert("op".into(), "sweep_blob".to_json());
                m.insert("blob_id".into(), blob_id.to_json());
            }
            Self::SpaceCheckpoint {
                space_id,
                atom_count,
                active_atom_count,
                dag_edge_count,
                blob_count,
                space_projection_hash,
                pre_merkle_root,
                folded_events,
            } => {
                m.insert("op".into(), "space_checkpoint".to_json());
                m.insert("space_id".into(), space_id.to_json());
                m.insert("atom_count".into(), atom_count.to_json());
                m.insert("active_atom_count".into(), active_atom_count.to_json());
                m.insert("dag_edge_count".into(), dag_edge_count.to_json());
                m.insert("blob_count".into(), blob_count.to_json());
                m.insert(
                    "space_projection_hash".into(),
                    space_projection_hash.to_json(),
                );
                m.insert("pre_merkle_root".into(), pre_merkle_root.to_json());
                m.insert("folded_events".into(), folded_events.to_json());
            }
        }
        JsonValue::Object(m)
    }
}

impl FromJson for ProjectionOp {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "ProjectionOp")?;
        let tag = req_str(
            m.get("op")
                .ok_or_else(|| JsonError::new("ProjectionOp: missing 'op'"))?,
            "ProjectionOp.op",
        )?;
        match tag {
            "upsert_atom" => Ok(Self::UpsertAtom {
                atom: Box::new(req_field(m, "atom", "ProjectionOp")?),
            }),
            "upsert_atom_ref" => Ok(Self::UpsertAtomRef {
                atom_id: req_field(m, "atom_id", "ProjectionOp")?,
                space_id: req_field(m, "space_id", "ProjectionOp")?,
                body_hash: req_field(m, "body_hash", "ProjectionOp")?,
                revision: req_field(m, "revision", "ProjectionOp")?,
                status: req_field(m, "status", "ProjectionOp")?,
                blob_ids: def_field(m, "blob_ids", "ProjectionOp")?,
            }),
            "add_supersession_edge" => Ok(Self::AddSupersessionEdge {
                old_atom_id: req_field(m, "old_atom_id", "ProjectionOp")?,
                new_atom_id: req_field(m, "new_atom_id", "ProjectionOp")?,
                relation: req_field(m, "relation", "ProjectionOp")?,
            }),
            "path_compress_supersession" => Ok(Self::PathCompressSupersession {
                atom_id: req_field(m, "atom_id", "ProjectionOp")?,
                terminal_id: req_field(m, "terminal_id", "ProjectionOp")?,
                updated_at_ms: req_field(m, "updated_at_ms", "ProjectionOp")?,
            }),
            "put_blob" => Ok(Self::PutBlob {
                meta: req_field(m, "meta", "ProjectionOp")?,
                blake3: opt_field(m, "blake3", "ProjectionOp")?,
                data_utf8: opt_field(m, "data_utf8", "ProjectionOp")?,
                data_bytes: def_field(m, "data_bytes", "ProjectionOp")?,
            }),
            "sweep_blob" => Ok(Self::SweepBlob {
                blob_id: req_field(m, "blob_id", "ProjectionOp")?,
            }),
            "space_checkpoint" => Ok(Self::SpaceCheckpoint {
                space_id: req_field(m, "space_id", "ProjectionOp")?,
                atom_count: req_field(m, "atom_count", "ProjectionOp")?,
                active_atom_count: req_field(m, "active_atom_count", "ProjectionOp")?,
                dag_edge_count: req_field(m, "dag_edge_count", "ProjectionOp")?,
                blob_count: req_field(m, "blob_count", "ProjectionOp")?,
                space_projection_hash: req_field(m, "space_projection_hash", "ProjectionOp")?,
                pre_merkle_root: req_field(m, "pre_merkle_root", "ProjectionOp")?,
                folded_events: req_field(m, "folded_events", "ProjectionOp")?,
            }),
            other => Err(JsonError::new(format!("unknown ProjectionOp '{other}'"))),
        }
    }
}

impl ToJson for LedgerPayload {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("ops".into(), self.ops.to_json());
        if let Some(ref fid) = self.frame_id {
            m.insert("frame_id".into(), fid.to_json());
        }
        if let Some(ref note) = self.note {
            m.insert("note".into(), note.to_json());
        }
        JsonValue::Object(m)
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
        let m = as_obj(v, "LedgerPayload")?;
        Ok(Self {
            ops: req_field(m, "ops", "LedgerPayload")?,
            frame_id: opt_field(m, "frame_id", "LedgerPayload")?,
            note: opt_field(m, "note", "LedgerPayload")?,
        })
    }
}
