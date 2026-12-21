use std::collections::{BTreeMap, BTreeSet};

use crate::epistemic::QueryOutcomeKind;
use crate::json::{ToJson, from_json_str, to_json_string};
use crate::types::{Atom, CoreError, LifecycleState};

type IdSet = BTreeSet<String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimAssertion {
    pub claim_id: String,
    pub cited_atom_ids: Vec<String>,
    pub claimed_count: Option<usize>,
    pub claimed_date_iso: Option<String>,
    pub claimed_span_days: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArithmeticHeaderSnapshot {
    pub active_set_count: Option<usize>,
    pub timeline_event_count: Option<usize>,
    pub timeline_span_days: Option<i64>,
    pub timeline_dates_iso: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VerifierIssueKind {
    MissingEvidenceCitation,
    SupersededCitation,
    InactiveOrUnknownCitation,
    CountMismatch,
    DateMismatch,
    SpanDaysMismatch,
    AbstentionRequired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifierIssue {
    pub claim_id: String,
    pub kind: VerifierIssueKind,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationReport {
    pub passed: bool,
    pub abstention_triggered: bool,
    pub verified_claims: usize,
    pub rejected_claims: usize,
    pub active_evidence_count: usize,
    pub issues: Vec<VerifierIssue>,
}

fn resolve_cited_status(
    atom_map: &BTreeMap<&str, LifecycleState>,
    raw_id: &str,
) -> Option<LifecycleState> {
    let trimmed = raw_id.trim();
    let normalized = trimmed.strip_prefix("@atom:").unwrap_or(trimmed);
    if normalized.is_empty() {
        return None;
    }
    if let Some(&status) = atom_map.get(normalized) {
        return Some(status);
    }
    if normalized.len() >= 8 {
        let mut matched: Option<LifecycleState> = None;
        for (&id, &status) in atom_map {
            if id.starts_with(normalized) {
                if matched.is_some() {
                    return None;
                }
                matched = Some(status);
            }
        }
        return matched;
    }
    None
}

fn push_issue(
    issues: &mut Vec<VerifierIssue>,
    claim_id: &str,
    kind: VerifierIssueKind,
    detail: String,
) {
    issues.push(VerifierIssue {
        claim_id: claim_id.to_string(),
        kind,
        detail,
    });
}

#[must_use]
pub fn verify_claims_against_evidence(
    claims: &[ClaimAssertion],
    exposed_atoms: &[Atom],
    arith: Option<&ArithmeticHeaderSnapshot>,
) -> VerificationReport {
    let mut atom_map: BTreeMap<&str, LifecycleState> = BTreeMap::new();
    let mut active_evidence_count: usize = 0;
    for atom in exposed_atoms {
        atom_map.insert(atom.atom_id.as_str(), atom.status);
        if atom.status == LifecycleState::Active {
            active_evidence_count += 1;
        }
    }

    if active_evidence_count == 0 {
        let mut issues = Vec::new();
        for claim in claims {
            push_issue(
                &mut issues,
                &claim.claim_id,
                VerifierIssueKind::AbstentionRequired,
                "no active evidence available".to_string(),
            );
        }
        return VerificationReport {
            passed: claims.is_empty(),
            abstention_triggered: true,
            verified_claims: 0,
            rejected_claims: claims.len(),
            active_evidence_count: 0,
            issues,
        };
    }

    let (mut verified_claims, mut rejected_claims) = (0usize, 0usize);
    let mut issues = Vec::new();

    for claim in claims {
        let mut claim_ok = true;
        if claim.cited_atom_ids.is_empty() {
            push_issue(
                &mut issues,
                &claim.claim_id,
                VerifierIssueKind::MissingEvidenceCitation,
                "claim has no cited evidence atom ids".to_string(),
            );
            claim_ok = false;
        } else {
            for cited in &claim.cited_atom_ids {
                match resolve_cited_status(&atom_map, cited) {
                    Some(LifecycleState::Active) => {}
                    Some(LifecycleState::Superseded) => {
                        push_issue(
                            &mut issues,
                            &claim.claim_id,
                            VerifierIssueKind::SupersededCitation,
                            format!("cited atom {cited} is superseded"),
                        );
                        claim_ok = false;
                    }
                    Some(_) | None => {
                        push_issue(
                            &mut issues,
                            &claim.claim_id,
                            VerifierIssueKind::InactiveOrUnknownCitation,
                            format!("cited atom {cited} is inactive or unknown"),
                        );
                        claim_ok = false;
                    }
                }
            }
        }

        if let Some(header) = arith {
            if let Some(claimed_count) = claim.claimed_count {
                let has_expected =
                    header.active_set_count.is_some() || header.timeline_event_count.is_some();
                if has_expected
                    && header.active_set_count != Some(claimed_count)
                    && header.timeline_event_count != Some(claimed_count)
                {
                    push_issue(
                        &mut issues,
                        &claim.claim_id,
                        VerifierIssueKind::CountMismatch,
                        format!(
                            "claimed count {claimed_count} mismatches ({:?}, {:?})",
                            header.active_set_count, header.timeline_event_count
                        ),
                    );
                    claim_ok = false;
                }
            }
            if let Some(ref claimed_date) = claim.claimed_date_iso {
                let target = claimed_date.trim();
                if !header.timeline_dates_iso.is_empty()
                    && !header.timeline_dates_iso.iter().any(|d| d.trim() == target)
                {
                    push_issue(
                        &mut issues,
                        &claim.claim_id,
                        VerifierIssueKind::DateMismatch,
                        format!("claimed date {target} not in timeline header"),
                    );
                    claim_ok = false;
                }
            }
            if let Some(claimed_span) = claim.claimed_span_days
                && let Some(expected_span) = header.timeline_span_days
                && claimed_span != expected_span
            {
                push_issue(
                    &mut issues,
                    &claim.claim_id,
                    VerifierIssueKind::SpanDaysMismatch,
                    format!("claimed span {claimed_span} != expected {expected_span}"),
                );
                claim_ok = false;
            }
        }

        if claim_ok {
            verified_claims += 1;
        } else {
            rejected_claims += 1;
        }
    }

    VerificationReport {
        passed: issues.is_empty() && rejected_claims == 0,
        abstention_triggered: false,
        verified_claims,
        rejected_claims,
        active_evidence_count,
        issues,
    }
}

pub const EVOLUTION_LEDGER_SPACE_PREFIX: &str = "_evolution:";

#[must_use]
pub fn is_isolated_evolution_space(space_id: &str) -> bool {
    space_id.starts_with(EVOLUTION_LEDGER_SPACE_PREFIX)
        && space_id.len() > EVOLUTION_LEDGER_SPACE_PREFIX.len()
        && !space_id.chars().any(char::is_whitespace)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvolutionReceipt {
    pub receipt_id: String,
    pub evolution_space_id: String,
    pub target_space_id: String,
    pub failure_category: String,
    pub root_cause: String,
    pub lesson_rule: String,
    pub supersedes_receipt_id: Option<String>,
    pub outcome_kind: QueryOutcomeKind,
    pub created_seq: u64,
    pub active: bool,
}

fn evolution_error(message: String) -> CoreError {
    CoreError::InvalidInput(message)
}

pub fn serialize_evolution_ledger(receipts: &[EvolutionReceipt]) -> Result<String, CoreError> {
    let mut lines = Vec::with_capacity(receipts.len());
    for receipt in receipts {
        if !is_isolated_evolution_space(&receipt.evolution_space_id) {
            return Err(evolution_error(format!(
                "non-isolated evolution space: {}",
                receipt.evolution_space_id
            )));
        }
        if receipt.receipt_id.trim().is_empty() {
            return Err(evolution_error("empty evolution receipt_id".to_string()));
        }
        let line = to_json_string(&receipt.to_json());
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

pub fn replay_evolution_ledger(jsonl: &str) -> Result<Vec<EvolutionReceipt>, CoreError> {
    let mut receipts = Vec::new();
    let mut superseded: IdSet = IdSet::new();

    for raw_line in jsonl.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let receipt: EvolutionReceipt = from_json_str(line)
            .map_err(|err| evolution_error(format!("evolution ledger parse failed: {err}")))?;
        if !is_isolated_evolution_space(&receipt.evolution_space_id) {
            return Err(evolution_error(format!(
                "non-isolated evolution space: {}",
                receipt.evolution_space_id
            )));
        }
        if let Some(ref old_id) = receipt.supersedes_receipt_id
            && !old_id.trim().is_empty()
        {
            superseded.insert(old_id.clone());
        }
        receipts.push(receipt);
    }

    receipts.sort_by(|a, b| {
        (a.created_seq, a.receipt_id.as_str()).cmp(&(b.created_seq, b.receipt_id.as_str()))
    });
    for receipt in &mut receipts {
        if superseded.contains(&receipt.receipt_id) {
            receipt.active = false;
        }
    }
    Ok(receipts)
}

pub const FORBIDDEN_NEURAL_CRATES: &[&str] = &[
    "fastembed",
    "candle",
    "ort",
    "onnxruntime",
    "tokenizers",
    "hf-hub",
    "sentence-transformers",
    "bge-",
    "e5-",
];

fn token_matches_forbidden_crate(candidate: &str, forbidden: &str) -> bool {
    if forbidden.ends_with('-') {
        candidate.starts_with(forbidden)
    } else {
        candidate == forbidden
            || candidate
                .strip_prefix(forbidden)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
    }
}

#[must_use]
pub fn audit_zero_embedding_manifest(cargo_toml: &str) -> Vec<String> {
    let mut found: IdSet = IdSet::new();
    for raw_line in cargo_toml.lines() {
        let code = raw_line
            .split_once('#')
            .map_or(raw_line, |(lhs, _)| lhs)
            .trim();
        if code.is_empty() || code.starts_with('[') {
            continue;
        }
        let lower = code.to_ascii_lowercase();
        for tok in lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
            if tok.is_empty() {
                continue;
            }
            for &crate_name in FORBIDDEN_NEURAL_CRATES {
                if token_matches_forbidden_crate(tok, crate_name) {
                    found.insert(crate_name.to_string());
                }
            }
        }
    }
    found.into_iter().collect()
}

#[must_use]
pub fn audit_anti_cheat_source(source_text: &str, forbidden_markers: &[&str]) -> Vec<String> {
    let lower_source = source_text.to_ascii_lowercase();
    let mut found: IdSet = IdSet::new();
    for &marker in forbidden_markers {
        if !marker.is_empty() && lower_source.contains(&marker.to_ascii_lowercase()) {
            found.insert(marker.to_string());
        }
    }
    found.into_iter().collect()
}
