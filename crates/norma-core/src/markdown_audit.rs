use std::collections::BTreeSet;

use crate::canonical::format_atom_clause;
use crate::types::{Atom, CoreError, EpistemicTier, LifecycleState, collect_atom_blob_refs};

const HEADER_PREFIX: &str = "# Norma Audit View | ";
const ENTRY_PREFIX: &str = "- [atom:";
const MAX_PREALLOC_ENTRIES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownAuditEntry {
    pub atom_id: String,
    pub status: LifecycleState,
    pub tier: EpistemicTier,
    pub revision: u64,
    pub origin_seq: u64,
    pub scope: String,
    pub superseded_by: Option<String>,
    pub evidence_blobs: Vec<String>,
    pub clause: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownAuditView {
    pub space_id: String,
    pub head_seq: u64,
    pub entries: Vec<MarkdownAuditEntry>,
}

#[must_use]
pub fn render_markdown_audit_view(space_id: &str, head_seq: u64, atoms: &[Atom]) -> String {
    let mut ordered: Vec<&Atom> = atoms.iter().collect();
    ordered.sort_by(|a, b| {
        a.origin_seq
            .cmp(&b.origin_seq)
            .then_with(|| a.atom_id.as_str().cmp(b.atom_id.as_str()))
    });

    let mut lines = Vec::with_capacity(ordered.len().saturating_add(1));
    lines.push(format!(
        "{HEADER_PREFIX}space={space_id} | head_seq={head_seq} | count={}",
        ordered.len()
    ));

    for atom in ordered {
        let status_upper = atom.status.as_str().to_ascii_uppercase();
        let tier = atom.tier.as_str();
        let scope = atom.scope.canonical_str();
        let sup_or_none = atom
            .superseded_by
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let unique_blobs: BTreeSet<String> = collect_atom_blob_refs(atom).into_iter().collect();
        let blobs_csv = if unique_blobs.is_empty() {
            "none".to_string()
        } else {
            unique_blobs.into_iter().collect::<Vec<String>>().join(",")
        };
        let escaped_clause = escape_clause_line(&format_atom_clause(atom));
        lines.push(format!(
            "{ENTRY_PREFIX}{}] status={status_upper} tier={tier} rev={} seq={} scope={scope} superseded_by={sup_or_none} blobs={blobs_csv} | {escaped_clause}",
            atom.atom_id, atom.revision, atom.origin_seq
        ));
    }

    lines.join("\n")
}

pub fn parse_markdown_audit_view(markdown: &str) -> Result<MarkdownAuditView, CoreError> {
    let mut non_empty_lines = markdown
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.trim().is_empty());

    let header_line = non_empty_lines
        .next()
        .ok_or_else(|| inv("markdown audit view is empty"))?;

    let (space_id, head_seq, expected_count) = parse_header_line(header_line)?;
    let mut entries = Vec::with_capacity(expected_count.min(MAX_PREALLOC_ENTRIES));

    for (idx, line) in non_empty_lines.enumerate() {
        entries.push(parse_entry_line(line, idx)?);
    }

    if entries.len() != expected_count {
        return Err(inv(format!(
            "markdown audit view count mismatch: header count={expected_count} parsed={}",
            entries.len()
        )));
    }

    Ok(MarkdownAuditView {
        space_id,
        head_seq,
        entries,
    })
}

fn inv(msg: impl Into<String>) -> CoreError {
    CoreError::InvalidInput(msg.into())
}

fn set_once<T>(
    slot: &mut Option<T>,
    value: T,
    key: &str,
    line_idx: Option<usize>,
) -> Result<(), CoreError> {
    if slot.is_some() {
        return Err(match line_idx {
            Some(idx) => inv(format!(
                "duplicate audit metadata key '{key}' at index {idx}"
            )),
            None => inv(format!("duplicate audit header field: {key}")),
        });
    }
    *slot = Some(value);
    Ok(())
}

fn req<T>(value: Option<T>, field: &str, line_idx: Option<usize>) -> Result<T, CoreError> {
    value.ok_or_else(|| match line_idx {
        Some(idx) => inv(format!("missing {field} at index {idx}")),
        None => inv(format!("missing audit header field: {field}")),
    })
}

fn escape_clause_line(clause: &str) -> String {
    clause.replace(['\r', '\n'], " ")
}

fn parse_blobs(value: &str, line_idx: usize) -> Result<Vec<String>, CoreError> {
    if value.is_empty() {
        return Err(inv(format!("empty blobs at index {line_idx}")));
    }
    if value == "none" {
        return Ok(Vec::new());
    }
    let mut blobs = Vec::new();
    for part in value.split(',') {
        if part.is_empty() {
            return Err(inv(format!(
                "empty blob ref in blobs '{value}' at index {line_idx}"
            )));
        }
        blobs.push(part.to_string());
    }
    Ok(blobs)
}

fn parse_header_line(line: &str) -> Result<(String, u64, usize), CoreError> {
    let rest = line
        .strip_prefix(HEADER_PREFIX)
        .ok_or_else(|| inv(format!("invalid audit header prefix: {line}")))?;

    let mut space_id: Option<String> = None;
    let mut head_seq: Option<u64> = None;
    let mut count: Option<usize> = None;

    for segment in rest.split(" | ") {
        let (key, value) = segment
            .split_once('=')
            .ok_or_else(|| inv(format!("malformed audit header segment: {segment}")))?;
        match key {
            "space" => {
                if value.is_empty() {
                    return Err(inv("audit header space cannot be empty"));
                }
                set_once(&mut space_id, value.to_string(), key, None)?;
            }
            "head_seq" => {
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| inv(format!("invalid audit header head_seq: {value}")))?;
                set_once(&mut head_seq, parsed, key, None)?;
            }
            "count" => {
                let parsed = value
                    .parse::<usize>()
                    .map_err(|_| inv(format!("invalid audit header count: {value}")))?;
                set_once(&mut count, parsed, key, None)?;
            }
            _ => return Err(inv(format!("unknown audit header field: {key}"))),
        }
    }

    Ok((
        req(space_id, "space", None)?,
        req(head_seq, "head_seq", None)?,
        req(count, "count", None)?,
    ))
}

fn parse_entry_line(line: &str, line_idx: usize) -> Result<MarkdownAuditEntry, CoreError> {
    let after_prefix = line
        .strip_prefix(ENTRY_PREFIX)
        .ok_or_else(|| inv(format!("invalid audit entry prefix at index {line_idx}")))?;

    let (atom_id, after_bracket) = after_prefix
        .split_once("] ")
        .ok_or_else(|| inv(format!("missing atom id delimiter at index {line_idx}")))?;
    if atom_id.is_empty() {
        return Err(inv(format!("empty atom id at index {line_idx}")));
    }

    let (meta_part, clause_part) = after_bracket
        .split_once(" | ")
        .ok_or_else(|| inv(format!("missing clause separator at index {line_idx}")))?;

    let idx = Some(line_idx);
    let mut status: Option<LifecycleState> = None;
    let mut tier: Option<EpistemicTier> = None;
    let mut revision: Option<u64> = None;
    let mut origin_seq: Option<u64> = None;
    let mut scope: Option<String> = None;
    let mut superseded_by: Option<Option<String>> = None;
    let mut evidence_blobs: Option<Vec<String>> = None;

    for token in meta_part.split_whitespace() {
        let (key, value) = token.split_once('=').ok_or_else(|| {
            inv(format!(
                "malformed audit metadata token '{token}' at index {line_idx}"
            ))
        })?;
        match key {
            "status" => {
                let parsed = LifecycleState::from_str_opt(value).ok_or_else(|| {
                    inv(format!(
                        "invalid lifecycle status '{value}' at index {line_idx}"
                    ))
                })?;
                set_once(&mut status, parsed, key, idx)?;
            }
            "tier" => {
                let parsed = EpistemicTier::from_str_opt(value).ok_or_else(|| {
                    inv(format!(
                        "invalid epistemic tier '{value}' at index {line_idx}"
                    ))
                })?;
                set_once(&mut tier, parsed, key, idx)?;
            }
            "rev" => {
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| inv(format!("invalid revision '{value}' at index {line_idx}")))?;
                set_once(&mut revision, parsed, key, idx)?;
            }
            "seq" => {
                let parsed = value.parse::<u64>().map_err(|_| {
                    inv(format!("invalid origin_seq '{value}' at index {line_idx}"))
                })?;
                set_once(&mut origin_seq, parsed, key, idx)?;
            }
            "scope" => {
                if value.is_empty() {
                    return Err(inv(format!("empty scope at index {line_idx}")));
                }
                set_once(&mut scope, value.to_string(), key, idx)?;
            }
            "superseded_by" => {
                if value.is_empty() {
                    return Err(inv(format!("empty superseded_by at index {line_idx}")));
                }
                let parsed = (value != "none").then(|| value.to_string());
                set_once(&mut superseded_by, parsed, key, idx)?;
            }
            "blobs" => set_once(&mut evidence_blobs, parse_blobs(value, line_idx)?, key, idx)?,
            _ => {
                return Err(inv(format!(
                    "unknown audit metadata key '{key}' at index {line_idx}"
                )));
            }
        }
    }

    Ok(MarkdownAuditEntry {
        atom_id: atom_id.to_string(),
        status: req(status, "status", idx)?,
        tier: req(tier, "tier", idx)?,
        revision: req(revision, "rev", idx)?,
        origin_seq: req(origin_seq, "seq", idx)?,
        scope: req(scope, "scope", idx)?,
        superseded_by: req(superseded_by, "superseded_by", idx)?,
        evidence_blobs: req(evidence_blobs, "blobs", idx)?,
        clause: clause_part.to_string(),
    })
}

#[cfg(test)]
#[path = "markdown_audit_test.rs"]
mod tests;
