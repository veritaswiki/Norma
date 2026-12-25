use std::collections::{BTreeMap, BTreeSet};

use norma_core::{
    Anchor, Atom, EpistemicTier, LifecycleState, Redactor, format_atom_clause, tokenize_query,
};
use norma_engine::epistemic::EpistemicError;

use crate::NormaStore;
use crate::config::current_unix_ms;
use crate::error::StoreError;
use crate::projection::egress_redact_atom;

use super::helpers_anchors::{
    atom_files_drifted_from_batch, probe_file_anchors_batch, resolve_anchor_path,
};
use super::types::{DEFAULT_RECALL_LIMIT, MAX_RECALL_LIMIT, RecallRequest, RecallResponse};

const MAX_EXPLAIN_SCAN_ATOMS: usize = 2_048;
const MAX_EXCLUDED_REPORT: usize = 64;
const RECENCY_WINDOW_SEQ: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExclusionReason {
    Superseded,
    Drifted,
    Quarantine,
    ScopeMismatch,
    BudgetTrimmed,
    Tombstoned,
}

impl ExclusionReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Superseded => "SUPERSEDED",
            Self::Drifted => "Drifted",
            Self::Quarantine => "Quarantine",
            Self::ScopeMismatch => "ScopeMismatch",
            Self::BudgetTrimmed => "BudgetTrimmed",
            Self::Tombstoned => "Tombstoned",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedExplanation {
    pub atom_id: String,
    pub rank: usize,
    pub status: LifecycleState,
    pub tier: EpistemicTier,
    pub scope: String,
    pub clause: String,
    pub matched_channels: Vec<String>,
    pub score_milli: u64,
    pub struct_score_milli: u64,
    pub trig_score_milli: u64,
    pub lex_score_milli: u64,
    pub sem_score_milli: u64,
    pub recency_boost: bool,
    pub conflict_boost: bool,
    pub origin_seq: u64,
    pub conflict_group: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcludedCandidate {
    pub atom_id: String,
    pub status: LifecycleState,
    pub tier: EpistemicTier,
    pub scope: String,
    pub clause: String,
    pub reason: ExclusionReason,
    pub detail: String,
    pub lexical_overlap: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainReport {
    pub space_id: String,
    pub query: String,
    pub scope: String,
    pub snapshot_seq: u64,
    pub total_candidates: usize,
    pub selected: Vec<SelectedExplanation>,
    pub excluded: Vec<ExcludedCandidate>,
    pub exclusion_counts: BTreeMap<String, usize>,
}

fn collect_query_terms(query: &str, active_symbols: &[String]) -> BTreeSet<String> {
    let mut terms = BTreeSet::new();
    for tok in tokenize_query(query) {
        if !tok.text.is_empty() {
            terms.insert(tok.text.to_ascii_lowercase());
        }
    }
    for sym in active_symbols {
        let t = sym.trim().to_ascii_lowercase();
        if !t.is_empty() {
            terms.insert(t);
        }
    }
    terms
}

fn count_lexical_overlap(query_terms: &BTreeSet<String>, clause: &str) -> usize {
    if query_terms.is_empty() {
        return 0;
    }
    let lower = clause.to_ascii_lowercase();
    let doc_terms: BTreeSet<String> = tokenize_query(&lower).into_iter().map(|t| t.text).collect();
    query_terms
        .iter()
        .filter(|q| doc_terms.contains(q.as_str()) || lower.contains(q.as_str()))
        .count()
}

fn lease_expired_at(atom: &Atom, now_ms: i64) -> Option<i64> {
    atom.anchors.iter().find_map(|a| match a {
        Anchor::LeaseUntilMs { unix_ms } if *unix_ms <= now_ms => Some(*unix_ms),
        _ => None,
    })
}

fn build_selected_explanations(resp: &RecallResponse) -> Vec<SelectedExplanation> {
    let snapshot_seq = resp.snapshot_seq;
    resp.hits
        .iter()
        .enumerate()
        .map(|(idx, hit)| {
            let recency_boost = snapshot_seq > 0
                && hit.atom.origin_seq.saturating_add(RECENCY_WINDOW_SEQ) >= snapshot_seq;
            let conflict_boost =
                hit.atom.status == LifecycleState::Contested || hit.atom.conflict_group.is_some();
            SelectedExplanation {
                atom_id: hit.atom.atom_id.clone(),
                rank: idx.saturating_add(1),
                status: hit.atom.status,
                tier: hit.atom.tier,
                scope: hit.atom.scope.canonical_str(),
                clause: hit.clause.clone(),
                matched_channels: hit.matched_channels.clone(),
                score_milli: hit.score_milli,
                struct_score_milli: hit.struct_score_milli,
                trig_score_milli: hit.trig_score_milli,
                lex_score_milli: hit.lex_score_milli,
                sem_score_milli: hit.sem_score_milli,
                recency_boost,
                conflict_boost,
                origin_seq: hit.atom.origin_seq,
                conflict_group: hit.atom.conflict_group.clone(),
            }
        })
        .collect()
}

impl NormaStore {
    pub(super) fn finish_recall(
        &self,
        req: &RecallRequest,
        space_id: &str,
        snapshot_seq: u64,
        total_candidates: usize,
        hits: Vec<super::types::RecallHit>,
    ) -> Result<RecallResponse, StoreError> {
        let mut resp = RecallResponse {
            space_id: space_id.to_owned(),
            snapshot_seq,
            total_candidates,
            hits,
            explanation: None,
        };
        if req.explain {
            resp.explanation = Some(self.build_explain_report(req, &resp)?);
        }
        Ok(resp)
    }

    pub fn explain_recall(&self, req: &RecallRequest) -> Result<ExplainReport, StoreError> {
        let mut base_req = req.clone();
        base_req.explain = false;
        let resp = self.recall(&base_req)?;
        self.build_explain_report(&base_req, &resp)
    }

    pub(super) fn build_explain_report(
        &self,
        req: &RecallRequest,
        resp: &RecallResponse,
    ) -> Result<ExplainReport, StoreError> {
        let space_id = req.space_id.trim();
        let limit = if req.limit == 0 {
            DEFAULT_RECALL_LIMIT
        } else {
            req.limit.min(MAX_RECALL_LIMIT)
        };
        let now_ms = req.now_ms.unwrap_or_else(current_unix_ms);
        let data_dir = &self.config.data_dir;
        let query_terms = collect_query_terms(&req.query, &req.active_symbols);

        let selected = build_selected_explanations(resp);
        let selected_ids: BTreeSet<String> = selected.iter().map(|s| s.atom_id.clone()).collect();

        let mut excluded_raw: Vec<(usize, u64, ExcludedCandidate)> = Vec::new();
        let mut seen_excluded: BTreeSet<String> = BTreeSet::new();
        let mut exclusion_counts: BTreeMap<String, usize> = BTreeMap::new();

        if resp.total_candidates > resp.hits.len() {
            let mut wider_req = req.clone();
            wider_req.explain = false;
            wider_req.limit = limit.saturating_add(32).min(MAX_RECALL_LIMIT);
            if let Ok(wider) = self.recall(&wider_req) {
                for (idx, hit) in wider.hits.into_iter().enumerate() {
                    if selected_ids.contains(&hit.atom.atom_id)
                        || !seen_excluded.insert(hit.atom.atom_id.clone())
                    {
                        continue;
                    }
                    let overlap = count_lexical_overlap(&query_terms, &hit.clause);
                    let reason = ExclusionReason::BudgetTrimmed;
                    *exclusion_counts
                        .entry(reason.as_str().to_string())
                        .or_insert(0) += 1;
                    excluded_raw.push((
                        overlap.saturating_add(1),
                        hit.atom.origin_seq,
                        ExcludedCandidate {
                            atom_id: hit.atom.atom_id,
                            status: hit.atom.status,
                            tier: hit.atom.tier,
                            scope: hit.atom.scope.canonical_str(),
                            clause: hit.clause,
                            reason,
                            detail: format!(
                                "ranked #{} (score_milli={}) beyond limit={limit}",
                                idx.saturating_add(1),
                                hit.score_milli
                            ),
                            lexical_overlap: overlap,
                        },
                    ));
                }
            }
        }

        let redactor = Redactor::global();
        let mut all_atoms: Vec<Atom> = match self.db.with_space_soa(space_id, |soa, ep| {
            let mut list = Vec::with_capacity(soa.len());
            for idx in 0..soa.len() {
                if let Some(a) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid)) {
                    list.push(egress_redact_atom(a, redactor));
                }
            }
            list
        }) {
            Ok(list) => list,
            Err(EpistemicError::NotFound {
                entity: "space", ..
            }) => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        all_atoms.sort_by(|a, b| {
            b.origin_seq
                .cmp(&a.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        all_atoms.truncate(MAX_EXPLAIN_SCAN_ATOMS);

        let ws_dir = req.workspace_dir.as_deref();
        let file_probes = if req.check_file_anchors {
            let paths: BTreeSet<_> = all_atoms
                .iter()
                .flat_map(|a| a.anchors.iter())
                .filter_map(|anc| match anc {
                    Anchor::FileDigest { path, .. } => resolve_anchor_path(path, ws_dir, data_dir),
                    _ => None,
                })
                .collect();
            probe_file_anchors_batch(&paths)
        } else {
            BTreeMap::new()
        };

        for atom in all_atoms {
            if selected_ids.contains(&atom.atom_id) || seen_excluded.contains(&atom.atom_id) {
                continue;
            }
            let clause = format_atom_clause(&atom);
            let overlap = count_lexical_overlap(&query_terms, &clause);
            let classified = match atom.status {
                LifecycleState::Superseded => {
                    let detail = match atom.superseded_by.as_deref() {
                        Some(by) if !by.is_empty() => format!("superseded_by={by}"),
                        _ => "superseded by newer assertion".to_string(),
                    };
                    Some((ExclusionReason::Superseded, detail))
                }
                LifecycleState::Tombstone => Some((
                    ExclusionReason::Tombstoned,
                    "atom retracted/tombstoned".to_string(),
                )),
                LifecycleState::Drifted => {
                    Some((ExclusionReason::Drifted, "atom marked drifted".to_string()))
                }
                LifecycleState::Quarantine => {
                    let detail = if !req.include_quarantine {
                        "E0 quarantine excluded (include_quarantine=false)".to_string()
                    } else {
                        "E0 quarantine outside caller session or scope".to_string()
                    };
                    Some((ExclusionReason::Quarantine, detail))
                }
                LifecycleState::Active | LifecycleState::Contested => {
                    if let Some(exp) = lease_expired_at(&atom, now_ms) {
                        Some((
                            ExclusionReason::Drifted,
                            format!("lease expired at unix_ms={exp} (now_ms={now_ms})"),
                        ))
                    } else if req.check_file_anchors
                        && atom_files_drifted_from_batch(&atom, ws_dir, data_dir, &file_probes)
                    {
                        Some((
                            ExclusionReason::Drifted,
                            "file anchor BLAKE3 digest drifted".to_string(),
                        ))
                    } else if !atom.scope.subsumes(&req.target_scope) {
                        Some((
                            ExclusionReason::ScopeMismatch,
                            format!(
                                "atom scope '{}' does not subsume target '{}'",
                                atom.scope.canonical_str(),
                                req.target_scope.canonical_str()
                            ),
                        ))
                    } else if overlap > 0 {
                        Some((
                            ExclusionReason::BudgetTrimmed,
                            format!("ranked below recall limit={limit}"),
                        ))
                    } else {
                        None
                    }
                }
            };

            if let Some((reason, detail)) = classified {
                *exclusion_counts
                    .entry(reason.as_str().to_string())
                    .or_insert(0) += 1;
                if query_terms.is_empty() || overlap > 0 {
                    seen_excluded.insert(atom.atom_id.clone());
                    excluded_raw.push((
                        overlap,
                        atom.origin_seq,
                        ExcludedCandidate {
                            atom_id: atom.atom_id,
                            status: atom.status,
                            tier: atom.tier,
                            scope: atom.scope.canonical_str(),
                            clause,
                            reason,
                            detail,
                            lexical_overlap: overlap,
                        },
                    ));
                }
            }
        }

        excluded_raw.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.atom_id.cmp(&b.2.atom_id))
        });
        let excluded: Vec<ExcludedCandidate> = excluded_raw
            .into_iter()
            .take(MAX_EXCLUDED_REPORT)
            .map(|(_, _, item)| item)
            .collect();

        Ok(ExplainReport {
            space_id: space_id.to_owned(),
            query: req.query.clone(),
            scope: req.target_scope.canonical_str(),
            snapshot_seq: resp.snapshot_seq,
            total_candidates: resp.total_candidates,
            selected,
            excluded,
            exclusion_counts,
        })
    }
}
