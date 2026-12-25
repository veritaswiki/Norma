use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use norma_core::{Anchor, EpistemicTier, JsonValue, ToJson, WitnessKind};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, ExplainReport, FeedbackNoteRequest,
    MAX_RECALL_LIMIT, NormaStore, RecallHit, RecallRequest, TransitionAction, TransitionRequest,
    resolve_and_hash_file_anchor, validate_file_anchor_path_and_digest,
};

use super::{emit_json, emit_output, err_arg};
use crate::cli::{
    AssertArgs, CompileArgs, CompileFormat, DerefArgs, FeedbackNoteArgs, RecallArgs,
    TransitionArgs, build_atom_kind, build_recall_scope, parse_prefix_ratio_milli,
    parse_witness_kind, resolve_temporal_anchor,
};
use crate::error::CliError;
use crate::format::{print_explain_summary, print_recall_summary};

#[derive(Debug)]
pub struct RecallHitOutput {
    pub atom_id: String,
    pub revision: u64,
    pub tier: String,
    pub status: String,
    pub scope: String,
    pub blob_refs: Vec<String>,
    pub hit: RecallHit,
}

impl ToJson for RecallHitOutput {
    fn to_json(&self) -> JsonValue {
        let mut m = match self.hit.to_json() {
            JsonValue::Object(map) => map,
            _ => BTreeMap::new(),
        };
        m.insert("atom_id".into(), self.atom_id.to_json());
        m.insert("revision".into(), self.revision.to_json());
        m.insert("tier".into(), self.tier.to_json());
        m.insert("status".into(), self.status.to_json());
        m.insert("scope".into(), self.scope.to_json());
        m.insert("blob_refs".into(), self.blob_refs.to_json());
        JsonValue::Object(m)
    }
}

impl Deref for RecallHitOutput {
    type Target = RecallHit;
    fn deref(&self) -> &Self::Target {
        &self.hit
    }
}

#[derive(Debug)]
pub struct RecallCliOutput {
    pub space_id: String,
    pub query: String,
    pub scope: String,
    pub snapshot_seq: u64,
    pub total_candidates: usize,
    pub elapsed_us: u64,
    pub hits: Vec<RecallHitOutput>,
    pub explanation: Option<ExplainReport>,
}

impl ToJson for RecallCliOutput {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("query".into(), self.query.to_json());
        m.insert("scope".into(), self.scope.to_json());
        m.insert("snapshot_seq".into(), self.snapshot_seq.to_json());
        m.insert("total_candidates".into(), self.total_candidates.to_json());
        m.insert("elapsed_us".into(), self.elapsed_us.to_json());
        m.insert("hits".into(), self.hits.to_json());
        if let Some(ref exp) = self.explanation {
            m.insert("explanation".into(), exp.to_json());
        }
        JsonValue::Object(m)
    }
}

pub(super) fn compute_lease_anchor(
    now_ms: i64,
    lease_seconds: Option<u64>,
) -> Result<Option<Anchor>, CliError> {
    lease_seconds
        .map(|secs| {
            if secs == 0 {
                return Err(err_arg("--lease-seconds must be >= 1"));
            }
            let delta = i64::try_from(secs)
                .unwrap_or(i64::MAX / 1_000)
                .saturating_mul(1_000);
            Ok(Anchor::LeaseUntilMs {
                unix_ms: now_ms.saturating_add(delta),
            })
        })
        .transpose()
}

pub(super) fn compute_file_anchor(
    anchor_file: Option<&str>,
    anchor_digest: Option<&str>,
    workspace_dir: Option<&Path>,
) -> Result<Option<Anchor>, CliError> {
    let file = match anchor_file {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(err_arg("--anchor-file must not be empty"));
            }
            Some(trimmed)
        }
        None => None,
    };
    let digest = match anchor_digest {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(err_arg("--anchor-digest must not be empty"));
            }
            Some(trimmed)
        }
        None => None,
    };
    match (file, digest) {
        (Some(path), Some(hex)) => {
            validate_file_anchor_path_and_digest(path, hex, workspace_dir)?;
            Ok(Some(Anchor::FileDigest {
                path: path.to_owned(),
                blake3_hex: hex.to_owned(),
            }))
        }
        (Some(path), None) => {
            let hex = resolve_and_hash_file_anchor(path, workspace_dir)?;
            Ok(Some(Anchor::FileDigest {
                path: path.to_owned(),
                blake3_hex: hex,
            }))
        }
        (None, Some(_)) => Err(err_arg("--anchor-digest requires --anchor-file")),
        (None, None) => Ok(None),
    }
}

pub(crate) fn run_compile_cmd(store: &NormaStore, a: &CompileArgs) -> Result<(), CliError> {
    let sc = a.scope.to_scope_key();
    let (question_date, reference_timestamp_ms) =
        resolve_temporal_anchor(a.question_date.as_deref(), a.reference_timestamp_ms)?;
    let mut req = CompileRequest::new(a.scope.space.clone());
    req.session_id = sc.session.clone().unwrap_or_else(|| "default".into());
    req.target_scope = sc;
    req.query = a.query.clone();
    req.active_symbols = a.symbols.clone();
    req.budget_tokens = a.max_tokens;
    req.prefix_ratio_milli = parse_prefix_ratio_milli(a.prefix_ratio)?;
    req.prev_frame_id = a.prev_frame.clone();
    req.known_prefix_hash = a.known_prefix_hash.clone();
    req.include_quarantine = a.include_quarantine;
    req.check_file_anchors = a.check_file_anchors;
    req.workspace_dir = a.workspace_dir.clone();
    req.question_date = question_date;
    req.reference_timestamp_ms = reference_timestamp_ms;
    emit_output(a.format == CompileFormat::Json, &store.compile(req)?, |r| {
        print!("{}", r.full_text);
        if !r.full_text.ends_with('\n') {
            println!();
        }
    })
}

pub(crate) fn build_recall_output(
    store: &NormaStore,
    a: &RecallArgs,
) -> Result<RecallCliOutput, CliError> {
    let space = a.space.trim();
    if space.is_empty() {
        return Err(err_arg("--space must not be empty"));
    }
    if a.limit == 0 {
        return Err(err_arg("--limit must be >= 1"));
    }
    let (question_date, reference_timestamp_ms) =
        resolve_temporal_anchor(a.question_date.as_deref(), a.reference_timestamp_ms)?;
    let sc = build_recall_scope(
        a.scope.as_deref(),
        a.workspace.as_deref(),
        a.repo.as_deref(),
        a.task.as_deref(),
        a.session.as_deref(),
    );
    let scope = sc.canonical_str();
    let mut req = RecallRequest::new(space, a.query.clone());
    req.session_id = sc.session.clone();
    req.target_scope = sc;
    req.active_symbols = a.symbols.clone();
    req.limit = a.limit.min(MAX_RECALL_LIMIT);
    req.include_quarantine = a.include_quarantine;
    req.check_file_anchors = a.check_file_anchors;
    req.workspace_dir = a.workspace_dir.clone();
    req.explain = a.explain;
    req.question_date = question_date;
    req.reference_timestamp_ms = reference_timestamp_ms;
    let t0 = Instant::now();
    let resp = store.recall(&req)?;
    let explanation = resp.explanation;
    let hits = resp
        .hits
        .into_iter()
        .map(|hit| {
            let mut seen = BTreeSet::new();
            let blob_refs = hit
                .blobs
                .iter()
                .map(|m| m.blob_id.clone())
                .chain(norma_core::collect_atom_blob_refs(&hit.atom))
                .filter(|id| !id.is_empty() && seen.insert(id.clone()))
                .collect();
            RecallHitOutput {
                atom_id: hit.atom.atom_id.clone(),
                revision: hit.atom.revision,
                tier: hit.atom.tier.to_string(),
                status: hit.atom.status.to_string(),
                scope: hit.atom.scope.canonical_str(),
                blob_refs,
                hit,
            }
        })
        .collect();
    Ok(RecallCliOutput {
        space_id: resp.space_id,
        query: a.query.clone(),
        scope,
        snapshot_seq: resp.snapshot_seq,
        total_candidates: resp.total_candidates,
        elapsed_us: u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX),
        hits,
        explanation,
    })
}

pub(crate) fn run_recall_cmd(store: &NormaStore, a: &RecallArgs) -> Result<(), CliError> {
    emit_output(
        a.json,
        &build_recall_output(store, a)?,
        print_recall_summary,
    )
}

pub(crate) fn run_explain_cmd(store: &NormaStore, a: &RecallArgs) -> Result<(), CliError> {
    let space = a.space.trim();
    if space.is_empty() {
        return Err(err_arg("--space must not be empty"));
    }
    if a.limit == 0 {
        return Err(err_arg("--limit must be >= 1"));
    }
    let (question_date, reference_timestamp_ms) =
        resolve_temporal_anchor(a.question_date.as_deref(), a.reference_timestamp_ms)?;
    let sc = build_recall_scope(
        a.scope.as_deref(),
        a.workspace.as_deref(),
        a.repo.as_deref(),
        a.task.as_deref(),
        a.session.as_deref(),
    );
    let mut req = RecallRequest::new(space, a.query.clone());
    req.session_id = sc.session.clone();
    req.target_scope = sc;
    req.active_symbols = a.symbols.clone();
    req.limit = a.limit.min(MAX_RECALL_LIMIT);
    req.include_quarantine = a.include_quarantine;
    req.check_file_anchors = a.check_file_anchors;
    req.workspace_dir = a.workspace_dir.clone();
    req.explain = true;
    req.question_date = question_date;
    req.reference_timestamp_ms = reference_timestamp_ms;
    let report = store.explain_recall(&req)?;
    emit_output(a.json, &report, print_explain_summary)
}

pub(crate) fn run_feedback_note_cmd(
    store: &NormaStore,
    a: &FeedbackNoteArgs,
) -> Result<(), CliError> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let mut req = FeedbackNoteRequest::new(
        a.scope.space.clone(),
        a.subject.clone(),
        a.slot.clone(),
        a.value.clone(),
    );
    req.target_scope = a.scope.to_scope_key();
    req.evidence_ref = a.evidence_ref.clone();
    req.frame_id = a.frame_id.clone();
    req.session_id = a
        .scope
        .session
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "default".into());
    req.now_ms = Some(now_ms);
    emit_output(a.json, &store.record_feedback_note(req)?, |r| {
        let at = &r.atom;
        println!(
            "atom_id={} rev={} status={} tier={} event_seq={} cas_etag={} merged={}",
            at.atom_id, at.revision, at.status, at.tier, r.event_seq, r.cas_etag, r.merged_existing
        );
    })
}

pub(crate) fn run_assert_cmd(store: &NormaStore, a: &AssertArgs) -> Result<(), CliError> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let mut anchors = Vec::new();
    if let Some(file_anc) = compute_file_anchor(
        a.anchor_file.as_deref(),
        a.anchor_digest.as_deref(),
        a.workspace_dir.as_deref(),
    )? {
        anchors.push(file_anc);
    }
    if let Some(lease_anc) = compute_lease_anchor(now_ms, a.lease_seconds)? {
        anchors.push(lease_anc);
    }
    let mut req = AssertRequest::new(
        a.scope.space.clone(),
        a.scope.to_scope_key(),
        build_atom_kind(a)?,
        parse_witness_kind(&a.witness)?,
    );
    req.evidence_ref = a.evidence_ref.clone();
    req.actor_harness = "cli".into();
    req.actor_agent = "norma-cli".into();
    req.session_id = a
        .scope
        .session
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "default".into());
    req.read_cut_seq = a.read_cut_seq;
    req.anchors = anchors;
    req.deref_blobs = a.blob_ids.clone();
    req.update_atom_id = a.update_atom_id.clone();
    req.expected_rev = a.expected_rev;
    req.supersedes_id = a.supersedes_id.clone();
    req.override_supersession = a.override_supersession;
    req.now_ms = Some(now_ms);
    emit_output(a.json, &store.assert_atom(req)?, |r| {
        let at = &r.atom;
        println!(
            "atom_id={} rev={} status={} tier={} event_seq={} cas_etag={} merged={}",
            at.atom_id, at.revision, at.status, at.tier, r.event_seq, r.cas_etag, r.merged_existing
        );
        if !r.superseded_ids.is_empty() {
            println!("superseded={}", r.superseded_ids.join(","));
        }
        if let Some(ref cg) = r.contested_conflict_group {
            println!("contested_conflict_group={cg}");
        }
        if !r.redact_hits.is_empty() {
            println!("redacted_hits={}", r.redact_hits.len());
        }
    })
}

pub(crate) fn run_transition_cmd(store: &NormaStore, a: &TransitionArgs) -> Result<(), CliError> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let ak = a.action.trim().to_ascii_lowercase().replace('-', "_");
    let (action, default_witness) = match ak.as_str() {
        "promote" => {
            let raw_tier = a
                .target_tier
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err_arg("--target-tier is required for --action promote"))?;
            let target_tier = EpistemicTier::from_str_opt(raw_tier).ok_or_else(|| {
                err_arg(format!(
                    "invalid --target-tier '{raw_tier}' (expected e0_hypothesis|e1_corroborated|e2_verified|e3_axiom)"
                ))
            })?;
            (
                TransitionAction::Promote { target_tier },
                WitnessKind::ModelAssertion,
            )
        }
        "corroborate" => (
            TransitionAction::Corroborate {
                source_event_seqs: a.source_event_seqs.clone(),
            },
            WitnessKind::Corroboration,
        ),
        "drift" => (TransitionAction::Drift, WitnessKind::ToolReceipt),
        "reverify" => {
            let mut refreshed_anchors = Vec::new();
            if let Some(file_anc) = compute_file_anchor(
                a.anchor_file.as_deref(),
                a.anchor_digest.as_deref(),
                a.workspace_dir.as_deref(),
            )? {
                refreshed_anchors.push(file_anc);
            }
            if let Some(lease_anc) = compute_lease_anchor(now_ms, a.lease_seconds)? {
                refreshed_anchors.push(lease_anc);
            }
            (
                TransitionAction::Reverify { refreshed_anchors },
                WitnessKind::ModelAssertion,
            )
        }
        "quarantine" => (TransitionAction::Quarantine, WitnessKind::ToolReceipt),
        "supersede" => {
            let new_atom_id = a
                .new_atom_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err_arg("--new-atom-id is required for --action supersede"))?
                .to_owned();
            (
                TransitionAction::Supersede { new_atom_id },
                WitnessKind::ToolReceipt,
            )
        }
        "retract" => (TransitionAction::Retract, WitnessKind::ToolReceipt),
        "gc_compact" => (
            TransitionAction::GcCompact {
                retention_seq_delta: a.retention_seq_delta.unwrap_or(0),
            },
            WitnessKind::SystemGc,
        ),
        other => {
            return Err(err_arg(format!(
                "invalid --action '{other}' (expected promote|corroborate|drift|reverify|quarantine|supersede|retract|gc_compact)"
            )));
        }
    };
    let witness_kind = match a
        .witness
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => parse_witness_kind(raw)?,
        None => default_witness,
    };
    let is_gc = matches!(action, TransitionAction::GcCompact { .. });
    let atom_id = a
        .atom_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    if !is_gc && atom_id.is_empty() {
        return Err(err_arg(format!("--atom-id is required for --action {ak}")));
    }
    let space_id = a
        .space
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if is_gc {
                "global".into()
            } else {
                String::new()
            }
        });
    let req = TransitionRequest {
        space_id,
        atom_id,
        expected_rev: a.expected_rev,
        action,
        witness_kind,
        evidence_ref: a.evidence_ref.clone(),
        reason: a
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        actor_harness: "cli".into(),
        actor_agent: "norma-cli".into(),
        session_id: a
            .session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "default".into()),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: Some(now_ms),
    };
    emit_output(a.json, &store.transition_atom(req)?, |r| {
        if let Some(ref at) = r.atom {
            println!(
                "event_seq={} atom_id={} rev={} status={} tier={}",
                r.event_seq, at.atom_id, at.revision, at.status, at.tier
            );
        } else {
            println!(
                "event_seq={} compressed_chains={} tombstoned_atoms={} swept_blobs={}",
                r.event_seq, r.compressed_chains, r.tombstoned_atoms, r.swept_blobs
            );
        }
    })
}

pub(crate) fn run_deref_cmd(store: &NormaStore, a: &DerefArgs) -> Result<(), CliError> {
    emit_json(&store.deref(DerefRequest {
        space_id: a.space.clone(),
        atom_ids: a.atoms.clone(),
        blob_ids: a.blobs.clone(),
        byte_offset: a.byte_offset,
        byte_limit: a.byte_limit,
        include_provenance: a.include_provenance,
        include_quarantined: a.include_quarantined,
        include_superseded: a.include_superseded,
        ..DerefRequest::default()
    })?)
}
