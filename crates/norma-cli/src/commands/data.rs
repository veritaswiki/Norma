use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use norma_core::{Anchor, JsonValue, ToJson};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, ExplainReport, FeedbackNoteRequest,
    MAX_RECALL_LIMIT, NormaStore, RecallHit, RecallRequest,
};

use super::{emit_json, emit_output, err_arg};
use crate::cli::{
    AssertArgs, CompileArgs, CompileFormat, DerefArgs, FeedbackNoteArgs, RecallArgs,
    build_atom_kind, build_recall_scope, parse_prefix_ratio_milli, parse_witness_kind,
    resolve_temporal_anchor,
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
    let anchors = compute_lease_anchor(now_ms, a.lease_seconds)?
        .into_iter()
        .collect();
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
