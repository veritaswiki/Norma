use norma_core::canonical::compute_payload_digest_v2_bin;
use norma_core::hex::encode as hex_encode;
use norma_core::json::{ToJson, to_json_string};
use norma_core::{
    Anchor, Atom, BlobMeta, EventRecord, LifecycleState, RedactMode, Redactor, ScopeKey,
    compute_event_hash_v2, redact_atom_kind,
};
use norma_engine::ledger::{EventRecord as EngineEventRecord, LedgerOp as EngineLedgerOp};

#[path = "projection_offload.rs"]
mod offload;

pub use offload::{
    ChronologicalTimeline, SetEnumeration, SetEnumerationItem, TimelineEntry,
    project_chronological_timeline, project_deduplicated_set_enumeration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionOp {
    UpsertAtom {
        atom: Box<Atom>,
    },
    UpsertAtomRef {
        atom_id: String,
        space_id: String,
        body_hash: String,
        revision: u64,
        status: LifecycleState,
        blob_ids: Vec<String>,
    },
    AddSupersessionEdge {
        old_atom_id: String,
        new_atom_id: String,
        relation: String,
    },
    PathCompressSupersession {
        atom_id: String,
        terminal_id: String,
        updated_at_ms: i64,
    },
    PutBlob {
        meta: BlobMeta,
        blake3: Option<String>,
        data_utf8: Option<String>,
        data_bytes: Vec<u8>,
    },
    SweepBlob {
        blob_id: String,
    },
    SpaceCheckpoint {
        space_id: String,
        atom_count: u64,
        active_atom_count: u64,
        dag_edge_count: u64,
        blob_count: u64,
        space_projection_hash: String,
        pre_merkle_root: String,
        folded_events: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerPayload {
    pub ops: Vec<ProjectionOp>,
    pub frame_id: Option<String>,
    pub note: Option<String>,
}

#[must_use]
pub fn mint_ulid() -> String {
    norma_core::id::mint_ulid()
}

#[must_use]
pub fn non_empty_or<'a>(s: &'a str, fb: &'a str) -> &'a str {
    let t = s.trim();
    if t.is_empty() { fb } else { t }
}

#[must_use]
pub fn strip_handle_prefix<'a>(raw: &'a str, prefix: &str) -> &'a str {
    let trimmed = raw.trim();
    trimmed.strip_prefix(prefix).unwrap_or(trimmed)
}

#[must_use]
pub(crate) fn is_hex_digest_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[must_use]
pub(crate) fn normalize_blob_id(raw: &str) -> String {
    let stripped = strip_handle_prefix(raw, "@blob:");
    if let Some(hex_part) = stripped.strip_prefix("b3:") {
        if is_hex_digest_64(hex_part) {
            return format!("b3:{}", hex_part.to_ascii_lowercase());
        }
        return stripped.to_owned();
    }
    if is_hex_digest_64(stripped) {
        return format!("b3:{}", stripped.to_ascii_lowercase());
    }
    stripped.to_owned()
}

#[must_use]
pub(crate) fn engine_blob_id(raw: &str) -> &str {
    let stripped = strip_handle_prefix(raw, "@blob:");
    stripped.strip_prefix("b3:").unwrap_or(stripped)
}

fn is_benign_blob_id(raw: &str) -> bool {
    let stripped = strip_handle_prefix(raw, "@blob:");
    if let Some(hex_part) = stripped.strip_prefix("b3:") {
        return is_hex_digest_64(hex_part);
    }
    is_hex_digest_64(stripped)
}

#[must_use]
pub fn egress_redact_atom(atom: &Atom, redactor: &Redactor) -> Atom {
    let mut out = atom.clone();
    out.scope = ScopeKey {
        workspace: out
            .scope
            .workspace
            .as_deref()
            .map(|s| redactor.redact_text(s)),
        repo: out.scope.repo.as_deref().map(|s| redactor.redact_text(s)),
        task: out.scope.task.as_deref().map(|s| redactor.redact_text(s)),
        session: out
            .scope
            .session
            .as_deref()
            .map(|s| redactor.redact_text(s)),
    };
    if let Ok((kind, _)) = redact_atom_kind(&out.kind, redactor, RedactMode::Redact) {
        out.kind = kind;
    }
    out.anchors = out
        .anchors
        .iter()
        .map(|a| match a {
            Anchor::FileDigest { path, blake3_hex } => Anchor::FileDigest {
                path: redactor.redact_text(path),
                blake3_hex: redactor.redact_text(blake3_hex),
            },
            Anchor::VcsRevision { repo, oid } => Anchor::VcsRevision {
                repo: redactor.redact_text(repo),
                oid: redactor.redact_text(oid),
            },
            Anchor::ProbeHash {
                probe_key,
                expected_blake3_hex,
            } => Anchor::ProbeHash {
                probe_key: redactor.redact_text(probe_key),
                expected_blake3_hex: redactor.redact_text(expected_blake3_hex),
            },
            Anchor::SchemaRev { target, rev } => Anchor::SchemaRev {
                target: redactor.redact_text(target),
                rev: *rev,
            },
            Anchor::LeaseUntilMs { unix_ms } => Anchor::LeaseUntilMs { unix_ms: *unix_ms },
        })
        .collect();
    out.deref_blobs = out
        .deref_blobs
        .iter()
        .map(|b| {
            if is_benign_blob_id(b) {
                normalize_blob_id(b)
            } else {
                redactor.redact_text(b)
            }
        })
        .collect();
    out.subjects = if out.status == LifecycleState::Tombstone {
        Vec::new()
    } else {
        Atom::extract_subjects(&out.kind)
    };
    out
}

fn convert_engine_op(op: &EngineLedgerOp, redactor: &Redactor) -> ProjectionOp {
    match op {
        EngineLedgerOp::UpsertAtomRef {
            atom_id,
            space_id,
            body_hash,
            revision,
            status,
            blob_ids,
        } => ProjectionOp::UpsertAtomRef {
            atom_id: atom_id.clone(),
            space_id: space_id.clone(),
            body_hash: body_hash.clone(),
            revision: *revision,
            status: *status,
            blob_ids: blob_ids.iter().map(|b| normalize_blob_id(b)).collect(),
        },
        EngineLedgerOp::UpsertAtom { atom } => ProjectionOp::UpsertAtom {
            atom: Box::new(egress_redact_atom(atom, redactor)),
        },
        EngineLedgerOp::AddSupersessionEdge {
            old_atom_id,
            new_atom_id,
            relation,
        } => ProjectionOp::AddSupersessionEdge {
            old_atom_id: old_atom_id.clone(),
            new_atom_id: new_atom_id.clone(),
            relation: relation.clone(),
        },
        EngineLedgerOp::PathCompressSupersession {
            atom_id,
            terminal_id,
            updated_at_ms,
        } => ProjectionOp::PathCompressSupersession {
            atom_id: atom_id.clone(),
            terminal_id: terminal_id.clone(),
            updated_at_ms: *updated_at_ms,
        },
        EngineLedgerOp::SpaceCheckpoint {
            space_id,
            atom_count,
            active_atom_count,
            dag_edge_count,
            space_projection_hash,
            pre_merkle_root,
            folded_events,
        } => ProjectionOp::SpaceCheckpoint {
            space_id: space_id.clone(),
            atom_count: *atom_count,
            active_atom_count: *active_atom_count,
            dag_edge_count: *dag_edge_count,
            blob_count: 0,
            space_projection_hash: hex_encode(space_projection_hash),
            pre_merkle_root: hex_encode(pre_merkle_root),
            folded_events: *folded_events,
        },
    }
}

#[must_use]
pub(crate) fn convert_engine_event(
    ev: &EngineEventRecord,
    seq_override: Option<u64>,
    prev_hash: [u8; 32],
    redactor: &Redactor,
) -> EventRecord {
    let seq = seq_override.unwrap_or(ev.event_seq);
    let payload = LedgerPayload {
        ops: ev
            .payload
            .ops
            .iter()
            .map(|op| convert_engine_op(op, redactor))
            .collect(),
        frame_id: ev.payload.frame_id.clone(),
        note: ev.payload.note.as_deref().map(|n| redactor.redact_text(n)),
    };
    let payload_json = to_json_string(&payload.to_json());
    let payload_digest = compute_payload_digest_v2_bin(payload_json.as_bytes());
    let witness_ref = redactor.redact_text(&ev.evidence_ref);
    let event_hash = compute_event_hash_v2(
        &prev_hash,
        seq,
        &ev.space_id,
        &ev.atom_id,
        ev.event_kind.as_u8(),
        &payload_digest,
    );
    EventRecord {
        seq,
        event_id: ev.event_id.clone(),
        space_id: ev.space_id.clone(),
        atom_id: ev.atom_id.clone(),
        event_type: ev.event_kind,
        actor_harness: redactor.redact_text(&ev.actor_harness),
        actor_session: redactor.redact_text(&ev.session_id),
        read_cut_seq: ev.read_cut_seq,
        causal_parents: ev.causal_parents.clone(),
        witness_kind: ev.witness_kind,
        witness_ref,
        expected_rev: ev.expected_rev,
        resulting_rev: ev.resulting_rev,
        payload_json,
        prev_hash,
        event_hash,
        hash_version: 2,
        payload_digest,
        created_at_ms: ev.created_at_ms,
    }
}
