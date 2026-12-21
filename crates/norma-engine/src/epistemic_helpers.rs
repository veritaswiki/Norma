use std::time::{SystemTime, UNIX_EPOCH};

use norma_core::{
    Anchor, Atom, LifecycleState, RedactError, RedactHit, RedactMode, Redactor, ScopeKey,
};

use crate::epistemic::EpistemicError;

pub(crate) fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn non_empty_or<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

pub(crate) fn cas_conflict(a: &Atom, expected_rev: u64) -> EpistemicError {
    EpistemicError::CasConflict {
        atom_id: a.atom_id.clone(),
        expected_rev,
        actual_rev: a.revision,
        actual_status: a.status,
        superseded_by: a.superseded_by.clone(),
    }
}

pub(crate) fn slot_occupied(a: &Atom) -> EpistemicError {
    EpistemicError::SlotOccupied {
        existing_atom_id: a.atom_id.clone(),
        existing_revision: a.revision,
        existing_tier: a.tier,
    }
}

pub(crate) fn mark_superseded(mut a: Atom, new_id: &str, now_ms: i64) -> Atom {
    a.status = LifecycleState::Superseded;
    a.superseded_by = Some(new_id.to_owned());
    a.conflict_group = None;
    a.revision = a.revision.saturating_add(1);
    a.updated_at_ms = now_ms;
    a
}

pub(crate) fn scan_field(
    r: &Redactor,
    field: &str,
    val: &str,
    mode: RedactMode,
    hits: &mut Vec<RedactHit>,
) -> Result<String, RedactError> {
    let out = r.scan_and_redact(field, val, mode)?;
    hits.extend(out.hits);
    Ok(out.sanitized)
}

pub(crate) fn redact_scope_key(
    sc: &ScopeKey,
    r: &Redactor,
    mode: RedactMode,
    hits: &mut Vec<RedactHit>,
) -> Result<ScopeKey, RedactError> {
    let mut opt = |f, v: &Option<String>| {
        v.as_deref()
            .map(|s| scan_field(r, f, s, mode, hits))
            .transpose()
    };
    Ok(ScopeKey {
        workspace: opt("scope.workspace", &sc.workspace)?,
        repo: opt("scope.repo", &sc.repo)?,
        task: opt("scope.task", &sc.task)?,
        session: opt("scope.session", &sc.session)?,
    })
}

pub(crate) fn redact_anchors(
    anchors: &[Anchor],
    r: &Redactor,
    mode: RedactMode,
    hits: &mut Vec<RedactHit>,
) -> Result<Vec<Anchor>, RedactError> {
    anchors
        .iter()
        .map(|a| match a {
            Anchor::FileDigest { path, blake3_hex } => Ok(Anchor::FileDigest {
                path: scan_field(r, "anchor.path", path, mode, hits)?,
                blake3_hex: blake3_hex.clone(),
            }),
            Anchor::VcsRevision { repo, oid } => Ok(Anchor::VcsRevision {
                repo: scan_field(r, "anchor.repo", repo, mode, hits)?,
                oid: oid.clone(),
            }),
            Anchor::ProbeHash {
                probe_key,
                expected_blake3_hex,
            } => Ok(Anchor::ProbeHash {
                probe_key: scan_field(r, "anchor.probe_key", probe_key, mode, hits)?,
                expected_blake3_hex: expected_blake3_hex.clone(),
            }),
            Anchor::SchemaRev { target, rev } => Ok(Anchor::SchemaRev {
                target: scan_field(r, "anchor.target", target, mode, hits)?,
                rev: *rev,
            }),
            Anchor::LeaseUntilMs { unix_ms } => Ok(Anchor::LeaseUntilMs { unix_ms: *unix_ms }),
        })
        .collect()
}

pub(crate) struct SanitizedActor {
    pub(crate) harness: String,
    pub(crate) agent: String,
    pub(crate) session: String,
    pub(crate) evidence_ref: String,
}

impl SanitizedActor {
    pub(crate) fn scan(
        r: &Redactor,
        mode: RedactMode,
        harness: &str,
        agent: &str,
        session: &str,
        evidence_ref: &str,
        hits: &mut Vec<RedactHit>,
    ) -> Result<Self, RedactError> {
        Ok(Self {
            harness: scan_field(
                r,
                "actor_harness",
                non_empty_or(harness, "engine"),
                mode,
                hits,
            )?,
            agent: scan_field(r, "actor_agent", non_empty_or(agent, "agent"), mode, hits)?,
            session: scan_field(
                r,
                "session_id",
                non_empty_or(session, "default"),
                mode,
                hits,
            )?,
            evidence_ref: scan_field(r, "evidence_ref", evidence_ref, mode, hits)?,
        })
    }
}
