use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use norma_core::ScopeKey;
use norma_core::json::{FromJson, JsonError, JsonValue, ToJson, write_json_escaped_str};

use crate::config::SnapshotStats;
use crate::ops::{
    AssertRequest, AssertResponse, BlobSlice, DerefResponse, FeedbackNoteRequest, FeedbackRequest,
    FeedbackResponse, PutBlobRequest, SpacePrefixInfo, SpaceSummaryRow, StatusRequest,
    StatusResponse, TransitionAction, TransitionRequest, TransitionResponse,
};
use crate::recall::{DEFAULT_RECALL_LIMIT, RecallHit, RecallRequest, RecallResponse};

pub(crate) fn as_obj<'a>(
    v: &'a JsonValue,
    ty: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, JsonError> {
    v.as_object()
        .ok_or_else(|| JsonError::new(format!("expected object for {ty}")))
}

pub(crate) fn req_str<'a>(v: &'a JsonValue, ty: &str) -> Result<&'a str, JsonError> {
    v.as_str()
        .ok_or_else(|| JsonError::new(format!("expected string for {ty}")))
}

pub(crate) fn req_field<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<T, JsonError> {
    let val = map
        .get(key)
        .ok_or_else(|| JsonError::new(format!("missing field '{key}' on {ty}")))?;
    T::from_json(val).map_err(|e| JsonError::new(format!("{ty}.{key}: {e}")))
}

pub(crate) fn opt_field<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<Option<T>, JsonError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => T::from_json(val)
            .map(Some)
            .map_err(|e| JsonError::new(format!("{ty}.{key}: {e}"))),
    }
}

pub(crate) fn def_field<T: FromJson + Default>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<T, JsonError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(T::default()),
        Some(val) => T::from_json(val).map_err(|e| JsonError::new(format!("{ty}.{key}: {e}"))),
    }
}

pub(crate) fn def_with<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
    f: impl FnOnce() -> T,
) -> Result<T, JsonError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(f()),
        Some(val) => T::from_json(val).map_err(|e| JsonError::new(format!("{ty}.{key}: {e}"))),
    }
}

pub(crate) fn write_field<T: ToJson>(out: &mut String, first: &mut bool, key: &str, val: &T) {
    if !*first {
        out.push(',');
    }
    *first = false;
    write_json_escaped_str(out, key);
    out.push(':');
    val.write_json(out);
}

pub(crate) fn write_opt_skip_none<T: ToJson>(
    out: &mut String,
    first: &mut bool,
    key: &str,
    val: &Option<T>,
) {
    if let Some(inner) = val {
        write_field(out, first, key, inner);
    }
}

pub(crate) fn path_to_json(path: &Path) -> JsonValue {
    JsonValue::String(path.to_string_lossy().into_owned())
}

pub(crate) fn write_path_field(out: &mut String, first: &mut bool, key: &str, path: &Path) {
    if !*first {
        out.push(',');
    }
    *first = false;
    write_json_escaped_str(out, key);
    out.push(':');
    write_json_escaped_str(out, &path.to_string_lossy());
}

pub(crate) fn req_path_field(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<PathBuf, JsonError> {
    req_field::<String>(map, key, ty).map(PathBuf::from)
}

pub(crate) fn f32_to_json(v: f32) -> JsonValue {
    f64::from(v).to_json()
}

pub(crate) fn write_f32_field(out: &mut String, first: &mut bool, key: &str, v: f32) {
    write_field(out, first, key, &f64::from(v));
}

pub(crate) fn req_f32_field(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<f32, JsonError> {
    req_field::<f64>(map, key, ty).map(|v| v as f32)
}

#[macro_export]
#[doc(hidden)]
macro_rules! store_json_struct {
    ($ty:ty, $name:literal { $($field:ident),+ $(,)? }) => {
        impl ToJson for $ty {
            fn to_json(&self) -> JsonValue {
                let mut map = BTreeMap::new();
                $(
                    map.insert(stringify!($field).to_owned(), self.$field.to_json());
                )+
                JsonValue::Object(map)
            }

            fn write_json(&self, out: &mut String) {
                out.push('{');
                let mut first = true;
                $(
                    $crate::store_json::write_field(out, &mut first, stringify!($field), &self.$field);
                )+
                out.push('}');
            }
        }

        impl FromJson for $ty {
            fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
                let map = $crate::store_json::as_obj(v, $name)?;
                Ok(Self {
                    $(
                        $field: $crate::store_json::req_field(map, stringify!($field), $name)?,
                    )+
                })
            }
        }
    };
}

store_json_struct!(SnapshotStats, "SnapshotStats" {
    catalog_epoch,
    global_head_seq,
    spaces_count,
    total_active_atoms,
    total_delta_entries,
    total_blobs_indexed,
});

store_json_struct!(AssertResponse, "AssertResponse" {
    event_seq,
    atom,
    cas_etag,
    merged_existing,
    superseded_ids,
    contested_conflict_group,
    redact_hits,
});

store_json_struct!(BlobSlice, "BlobSlice" {
    meta,
    byte_offset,
    byte_len,
    total_bytes,
    truncated,
    data,
    text_utf8,
});

store_json_struct!(TransitionResponse, "TransitionResponse" {
    event_seq,
    atom,
    compressed_chains,
    tombstoned_atoms,
    swept_blobs,
});

store_json_struct!(FeedbackResponse, "FeedbackResponse" {
    event_seq,
    frame_id,
    cited_updated,
    rent_charged,
    auto_quarantined,
});

store_json_struct!(DerefResponse, "DerefResponse" {
    atoms,
    blobs,
    provenance,
    excluded_ids,
    not_found_ids,
    total_bytes,
    truncated,
});

store_json_struct!(StatusResponse, "StatusResponse" {
    space_id,
    head_seq,
    prefix_epoch,
    prefix_hash,
    total_atoms,
    total_events,
    total_blobs,
    counts_by_status,
    counts_by_tier,
    quarantined_atoms,
    contested_atoms,
    drifted_atoms,
});

store_json_struct!(SpacePrefixInfo, "SpacePrefixInfo" {
    space_id,
    head_seq,
    prefix_epoch,
    prefix_hash,
});

store_json_struct!(SpaceSummaryRow, "SpaceSummaryRow" {
    space_id,
    head_seq,
    prefix_epoch,
    prefix_hash,
    active_atoms,
    total_atoms,
});

store_json_struct!(RecallHit, "RecallHit" {
    atom,
    clause,
    score_milli,
    struct_score_milli,
    trig_score_milli,
    lex_score_milli,
    sem_score_milli,
    matched_channels,
    blobs,
});

impl ToJson for AssertRequest {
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
        m.insert("read_cut_seq".into(), self.read_cut_seq.to_json());
        m.insert("frame_id".into(), self.frame_id.to_json());
        m.insert("causal_parents".into(), self.causal_parents.to_json());
        m.insert("anchors".into(), self.anchors.to_json());
        m.insert("deref_blobs".into(), self.deref_blobs.to_json());
        m.insert("update_atom_id".into(), self.update_atom_id.to_json());
        m.insert("expected_rev".into(), self.expected_rev.to_json());
        m.insert("supersedes_id".into(), self.supersedes_id.to_json());
        m.insert(
            "override_supersession".into(),
            self.override_supersession.to_json(),
        );
        m.insert(
            "attribution_verdict".into(),
            self.attribution_verdict.to_json(),
        );
        m.insert("learning_edge".into(), self.learning_edge.to_json());
        m.insert("custom_atom_id".into(), self.custom_atom_id.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for AssertRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "AssertRequest")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "AssertRequest")?,
            scope: def_field(m, "scope", "AssertRequest")?,
            kind: req_field(m, "kind", "AssertRequest")?,
            witness_kind: req_field(m, "witness_kind", "AssertRequest")?,
            evidence_ref: def_field(m, "evidence_ref", "AssertRequest")?,
            actor_harness: def_with(m, "actor_harness", "AssertRequest", || "cli".into())?,
            actor_agent: def_with(m, "actor_agent", "AssertRequest", || "agent".into())?,
            session_id: def_with(m, "session_id", "AssertRequest", || "default".into())?,
            read_cut_seq: def_field(m, "read_cut_seq", "AssertRequest")?,
            frame_id: opt_field(m, "frame_id", "AssertRequest")?,
            causal_parents: def_field(m, "causal_parents", "AssertRequest")?,
            anchors: def_field(m, "anchors", "AssertRequest")?,
            deref_blobs: def_field(m, "deref_blobs", "AssertRequest")?,
            update_atom_id: opt_field(m, "update_atom_id", "AssertRequest")?,
            expected_rev: opt_field(m, "expected_rev", "AssertRequest")?,
            supersedes_id: opt_field(m, "supersedes_id", "AssertRequest")?,
            override_supersession: def_field(m, "override_supersession", "AssertRequest")?,
            attribution_verdict: opt_field(m, "attribution_verdict", "AssertRequest")?,
            learning_edge: opt_field(m, "learning_edge", "AssertRequest")?,
            custom_atom_id: opt_field(m, "custom_atom_id", "AssertRequest")?,
            now_ms: opt_field(m, "now_ms", "AssertRequest")?,
        })
    }
}

impl ToJson for PutBlobRequest {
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
        JsonValue::Object(m)
    }
}

impl FromJson for PutBlobRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "PutBlobRequest")?;
        Ok(Self {
            space_id: def_with(m, "space_id", "PutBlobRequest", || "global".into())?,
            kind: req_field(m, "kind", "PutBlobRequest")?,
            hint: def_field(m, "hint", "PutBlobRequest")?,
            data: req_field(m, "data", "PutBlobRequest")?,
            actor_harness: def_with(m, "actor_harness", "PutBlobRequest", || "cli".into())?,
            actor_agent: def_with(m, "actor_agent", "PutBlobRequest", || "agent".into())?,
            session_id: def_with(m, "session_id", "PutBlobRequest", || "default".into())?,
            now_ms: opt_field(m, "now_ms", "PutBlobRequest")?,
        })
    }
}

impl ToJson for TransitionAction {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        match self {
            Self::Promote { target_tier } => {
                m.insert("type".into(), "promote".to_json());
                m.insert("target_tier".into(), target_tier.to_json());
            }
            Self::Corroborate { source_event_seqs } => {
                m.insert("type".into(), "corroborate".to_json());
                m.insert("source_event_seqs".into(), source_event_seqs.to_json());
            }
            Self::Drift => {
                m.insert("type".into(), "drift".to_json());
            }
            Self::Reverify { refreshed_anchors } => {
                m.insert("type".into(), "reverify".to_json());
                m.insert("refreshed_anchors".into(), refreshed_anchors.to_json());
            }
            Self::Quarantine => {
                m.insert("type".into(), "quarantine".to_json());
            }
            Self::Supersede { new_atom_id } => {
                m.insert("type".into(), "supersede".to_json());
                m.insert("new_atom_id".into(), new_atom_id.to_json());
            }
            Self::Retract => {
                m.insert("type".into(), "retract".to_json());
            }
            Self::GcCompact {
                retention_seq_delta,
            } => {
                m.insert("type".into(), "gc_compact".to_json());
                m.insert("retention_seq_delta".into(), retention_seq_delta.to_json());
            }
        }
        JsonValue::Object(m)
    }
}

impl FromJson for TransitionAction {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "TransitionAction")?;
        let tag = req_str(
            m.get("type")
                .ok_or_else(|| JsonError::new("TransitionAction: missing 'type'"))?,
            "TransitionAction.type",
        )?;
        match tag {
            "promote" => Ok(Self::Promote {
                target_tier: req_field(m, "target_tier", "TransitionAction")?,
            }),
            "corroborate" => Ok(Self::Corroborate {
                source_event_seqs: req_field(m, "source_event_seqs", "TransitionAction")?,
            }),
            "drift" => Ok(Self::Drift),
            "reverify" => Ok(Self::Reverify {
                refreshed_anchors: req_field(m, "refreshed_anchors", "TransitionAction")?,
            }),
            "quarantine" => Ok(Self::Quarantine),
            "supersede" => Ok(Self::Supersede {
                new_atom_id: req_field(m, "new_atom_id", "TransitionAction")?,
            }),
            "retract" => Ok(Self::Retract),
            "gc_compact" => Ok(Self::GcCompact {
                retention_seq_delta: req_field(m, "retention_seq_delta", "TransitionAction")?,
            }),
            other => Err(JsonError::new(format!(
                "unknown TransitionAction '{other}'"
            ))),
        }
    }
}

impl ToJson for TransitionRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("atom_id".into(), self.atom_id.to_json());
        m.insert("expected_rev".into(), self.expected_rev.to_json());
        m.insert("action".into(), self.action.to_json());
        m.insert("witness_kind".into(), self.witness_kind.to_json());
        m.insert("evidence_ref".into(), self.evidence_ref.to_json());
        m.insert("reason".into(), self.reason.to_json());
        m.insert("actor_harness".into(), self.actor_harness.to_json());
        m.insert("actor_agent".into(), self.actor_agent.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("read_cut_seq".into(), self.read_cut_seq.to_json());
        m.insert("causal_parents".into(), self.causal_parents.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for TransitionRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "TransitionRequest")?;
        Ok(Self {
            space_id: def_field(m, "space_id", "TransitionRequest")?,
            atom_id: def_field(m, "atom_id", "TransitionRequest")?,
            expected_rev: opt_field(m, "expected_rev", "TransitionRequest")?,
            action: req_field(m, "action", "TransitionRequest")?,
            witness_kind: req_field(m, "witness_kind", "TransitionRequest")?,
            evidence_ref: def_field(m, "evidence_ref", "TransitionRequest")?,
            reason: opt_field(m, "reason", "TransitionRequest")?,
            actor_harness: def_with(m, "actor_harness", "TransitionRequest", || "cli".into())?,
            actor_agent: def_with(m, "actor_agent", "TransitionRequest", || "agent".into())?,
            session_id: def_with(m, "session_id", "TransitionRequest", || "default".into())?,
            read_cut_seq: def_field(m, "read_cut_seq", "TransitionRequest")?,
            causal_parents: def_field(m, "causal_parents", "TransitionRequest")?,
            now_ms: opt_field(m, "now_ms", "TransitionRequest")?,
        })
    }
}

impl ToJson for FeedbackRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("frame_id".into(), self.frame_id.to_json());
        m.insert("cited_atoms".into(), self.cited_atoms.to_json());
        m.insert("verdict".into(), self.verdict.to_json());
        m.insert("evidence_ref".into(), self.evidence_ref.to_json());
        m.insert("actor_harness".into(), self.actor_harness.to_json());
        m.insert("actor_agent".into(), self.actor_agent.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for FeedbackRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "FeedbackRequest")?;
        Ok(Self {
            frame_id: req_field(m, "frame_id", "FeedbackRequest")?,
            cited_atoms: def_field(m, "cited_atoms", "FeedbackRequest")?,
            verdict: req_field(m, "verdict", "FeedbackRequest")?,
            evidence_ref: def_field(m, "evidence_ref", "FeedbackRequest")?,
            actor_harness: def_with(m, "actor_harness", "FeedbackRequest", || "cli".into())?,
            actor_agent: def_with(m, "actor_agent", "FeedbackRequest", || "agent".into())?,
            session_id: def_with(m, "session_id", "FeedbackRequest", || "default".into())?,
            now_ms: opt_field(m, "now_ms", "FeedbackRequest")?,
        })
    }
}

impl ToJson for FeedbackNoteRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("target_scope".into(), self.target_scope.to_json());
        m.insert("subject".into(), self.subject.to_json());
        m.insert("slot".into(), self.slot.to_json());
        m.insert("finding".into(), self.finding.to_json());
        m.insert("evidence_ref".into(), self.evidence_ref.to_json());
        m.insert("frame_id".into(), self.frame_id.to_json());
        m.insert("actor_harness".into(), self.actor_harness.to_json());
        m.insert("actor_agent".into(), self.actor_agent.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("now_ms".into(), self.now_ms.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for FeedbackNoteRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "FeedbackNoteRequest")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "FeedbackNoteRequest")?,
            target_scope: def_field(m, "target_scope", "FeedbackNoteRequest")?,
            subject: req_field(m, "subject", "FeedbackNoteRequest")?,
            slot: req_field(m, "slot", "FeedbackNoteRequest")?,
            finding: req_field(m, "finding", "FeedbackNoteRequest")?,
            evidence_ref: def_field(m, "evidence_ref", "FeedbackNoteRequest")?,
            frame_id: opt_field(m, "frame_id", "FeedbackNoteRequest")?,
            actor_harness: def_field(m, "actor_harness", "FeedbackNoteRequest")?,
            actor_agent: def_field(m, "actor_agent", "FeedbackNoteRequest")?,
            session_id: def_field(m, "session_id", "FeedbackNoteRequest")?,
            now_ms: opt_field(m, "now_ms", "FeedbackNoteRequest")?,
        })
    }
}

impl ToJson for StatusRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("list_quarantined".into(), self.list_quarantined.to_json());
        m.insert("list_contested".into(), self.list_contested.to_json());
        m.insert("list_drifted".into(), self.list_drifted.to_json());
        m.insert("limit".into(), self.limit.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for StatusRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "StatusRequest")?;
        Ok(Self {
            space_id: opt_field(m, "space_id", "StatusRequest")?,
            list_quarantined: def_field(m, "list_quarantined", "StatusRequest")?,
            list_contested: def_field(m, "list_contested", "StatusRequest")?,
            list_drifted: def_field(m, "list_drifted", "StatusRequest")?,
            limit: def_field(m, "limit", "StatusRequest")?,
        })
    }
}

impl ToJson for RecallRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("target_scope".into(), self.target_scope.to_json());
        m.insert("query".into(), self.query.to_json());
        m.insert("active_symbols".into(), self.active_symbols.to_json());
        m.insert("limit".into(), self.limit.to_json());
        m.insert(
            "include_quarantine".into(),
            self.include_quarantine.to_json(),
        );
        m.insert("session_id".into(), self.session_id.to_json());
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
        m.insert("now_ms".into(), self.now_ms.to_json());
        m.insert("question_date".into(), self.question_date.to_json());
        m.insert(
            "reference_timestamp_ms".into(),
            self.reference_timestamp_ms.to_json(),
        );
        m.insert("explain".into(), self.explain.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for RecallRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "RecallRequest")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "RecallRequest")?,
            target_scope: def_with(m, "target_scope", "RecallRequest", ScopeKey::global)?,
            query: def_field(m, "query", "RecallRequest")?,
            active_symbols: def_field(m, "active_symbols", "RecallRequest")?,
            limit: def_with(m, "limit", "RecallRequest", || DEFAULT_RECALL_LIMIT)?,
            include_quarantine: def_field(m, "include_quarantine", "RecallRequest")?,
            session_id: opt_field(m, "session_id", "RecallRequest")?,
            check_file_anchors: def_field(m, "check_file_anchors", "RecallRequest")?,
            workspace_dir: opt_field::<String>(m, "workspace_dir", "RecallRequest")?
                .map(std::path::PathBuf::from),
            now_ms: opt_field(m, "now_ms", "RecallRequest")?,
            question_date: opt_field(m, "question_date", "RecallRequest")?,
            reference_timestamp_ms: opt_field(m, "reference_timestamp_ms", "RecallRequest")?,
            external_semantic_seeds: Vec::new(),
            explain: def_field(m, "explain", "RecallRequest")?,
        })
    }
}

impl ToJson for RecallResponse {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("snapshot_seq".into(), self.snapshot_seq.to_json());
        m.insert("total_candidates".into(), self.total_candidates.to_json());
        m.insert("hits".into(), self.hits.to_json());
        if let Some(ref exp) = self.explanation {
            m.insert("explanation".into(), exp.to_json());
        }
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "space_id", &self.space_id);
        write_field(out, &mut first, "snapshot_seq", &self.snapshot_seq);
        write_field(out, &mut first, "total_candidates", &self.total_candidates);
        write_field(out, &mut first, "hits", &self.hits);
        write_opt_skip_none(out, &mut first, "explanation", &self.explanation);
        out.push('}');
    }
}

impl FromJson for RecallResponse {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "RecallResponse")?;
        Ok(Self {
            space_id: req_field(m, "space_id", "RecallResponse")?,
            snapshot_seq: req_field(m, "snapshot_seq", "RecallResponse")?,
            total_candidates: req_field(m, "total_candidates", "RecallResponse")?,
            hits: req_field(m, "hits", "RecallResponse")?,
            explanation: opt_field(m, "explanation", "RecallResponse")?,
        })
    }
}
