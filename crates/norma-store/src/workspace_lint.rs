use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use norma_core::{Anchor, Atom, LifecycleState};

use crate::NormaStore;
use crate::config::current_unix_ms;
use crate::error::StoreError;
use crate::recall::helpers_anchors::{
    hash_regular_file_checked, resolve_anchor_path, validate_workspace_dir,
};

#[path = "workspace_lint_md.rs"]
mod md;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileAnchorDriftIssue {
    pub atom_id: String,
    pub space_id: String,
    pub path: String,
    pub expected_blake3: String,
    pub actual_blake3: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContestedForkSummary {
    pub space_id: String,
    pub conflict_group: String,
    pub atom_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpiredLeaseIssue {
    pub atom_id: String,
    pub space_id: String,
    pub expired_at_ms: i64,
    pub now_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontmatterCollisionIssue {
    pub file: String,
    pub key: String,
    pub lines: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokenWikilinkIssue {
    pub file: String,
    pub line: usize,
    pub raw_link: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretPatternIssue {
    pub file: String,
    pub rule_id: String,
    pub hit_count: usize,
}

#[derive(Clone, PartialEq, Eq)]
pub struct WorkspaceLintReport {
    pub workspace_dir: PathBuf,
    pub space_filter: Option<String>,
    pub clean: bool,
    pub markdown_files_scanned: usize,
    pub contested_atom_count: usize,
    pub file_anchor_drifts: Vec<FileAnchorDriftIssue>,
    pub unresolved_conflict_groups: Vec<ContestedForkSummary>,
    pub expired_leases: Vec<ExpiredLeaseIssue>,
    pub frontmatter_collisions: Vec<FrontmatterCollisionIssue>,
    pub broken_wikilinks: Vec<BrokenWikilinkIssue>,
    pub secret_pattern_hits: Vec<SecretPatternIssue>,
    pub total_issues: usize,
}

impl std::fmt::Debug for WorkspaceLintReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceLintReport")
            .field("clean", &self.clean)
            .field("markdown_files_scanned", &self.markdown_files_scanned)
            .field("contested_atom_count", &self.contested_atom_count)
            .field("total_issues", &self.total_issues)
            .finish_non_exhaustive()
    }
}

fn collect_live_atoms_for_lint(
    store: &NormaStore,
    space_filter: Option<&str>,
) -> Result<Vec<Atom>, StoreError> {
    let spaces: Vec<String> = match space_filter {
        Some(sp) => vec![sp.to_owned()],
        None => store
            .db
            .list_spaces_summary()?
            .into_iter()
            .map(|s| s.space_id)
            .collect(),
    };
    let mut atoms = Vec::new();
    for sp in spaces {
        match store.db.with_space_soa(&sp, |soa, ep| {
            for idx in 0..soa.len() {
                if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                    && matches!(
                        atom.status,
                        LifecycleState::Active
                            | LifecycleState::Contested
                            | LifecycleState::Drifted
                            | LifecycleState::Quarantine
                    )
                {
                    atoms.push(atom.clone());
                }
            }
        }) {
            Ok(()) => {}
            Err(norma_engine::epistemic::EpistemicError::NotFound {
                entity: "space", ..
            }) => {}
            Err(e) => return Err(e.into()),
        }
    }
    atoms.sort_by(|a, b| {
        a.space_id
            .cmp(&b.space_id)
            .then_with(|| a.origin_seq.cmp(&b.origin_seq))
            .then_with(|| a.atom_id.cmp(&b.atom_id))
    });
    Ok(atoms)
}

fn hash_regular_file(path: &Path) -> Result<String, String> {
    hash_regular_file_checked(path).map(|h| h.to_hex().to_string())
}

impl NormaStore {
    pub fn lint_workspace(
        &self,
        workspace_dir: &Path,
        space_id: Option<&str>,
        now_ms: Option<i64>,
    ) -> Result<WorkspaceLintReport, StoreError> {
        validate_workspace_dir(Some(workspace_dir))?;
        let filter = space_id.map(str::trim).filter(|s| !s.is_empty());
        let now = now_ms.unwrap_or_else(current_unix_ms);

        let atoms = collect_live_atoms_for_lint(self, filter)?;

        let mut file_anchor_drifts = Vec::new();
        let mut contested_map: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        let mut contested_atom_count = 0usize;
        let mut expired_leases = Vec::new();
        let mut digest_cache: BTreeMap<PathBuf, Result<String, String>> = BTreeMap::new();

        for atom in &atoms {
            if atom.status == LifecycleState::Contested {
                contested_atom_count = contested_atom_count.saturating_add(1);
                let grp = atom
                    .conflict_group
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("unassigned-{}", atom.atom_id));
                contested_map
                    .entry((atom.space_id.clone(), grp))
                    .or_default()
                    .push(atom.atom_id.clone());
            }

            for anchor in &atom.anchors {
                match anchor {
                    Anchor::LeaseUntilMs { unix_ms } => {
                        if *unix_ms <= now {
                            expired_leases.push(ExpiredLeaseIssue {
                                atom_id: atom.atom_id.clone(),
                                space_id: atom.space_id.clone(),
                                expired_at_ms: *unix_ms,
                                now_ms: now,
                            });
                        }
                    }
                    Anchor::FileDigest { path, blake3_hex } => {
                        let expected = blake3_hex.strip_prefix("b3:").unwrap_or(blake3_hex);
                        let resolved_opt =
                            resolve_anchor_path(path, Some(workspace_dir), &self.config.data_dir);
                        let Some(resolved) = resolved_opt else {
                            file_anchor_drifts.push(FileAnchorDriftIssue {
                                atom_id: atom.atom_id.clone(),
                                space_id: atom.space_id.clone(),
                                path: path.clone(),
                                expected_blake3: expected.to_string(),
                                actual_blake3: None,
                                reason: "path escapes workspace or traverses a symlink".to_string(),
                            });
                            continue;
                        };
                        let res = digest_cache
                            .entry(resolved.clone())
                            .or_insert_with(|| hash_regular_file(&resolved));
                        match res {
                            Ok(actual) if actual.eq_ignore_ascii_case(expected) => {}
                            Ok(actual) => {
                                file_anchor_drifts.push(FileAnchorDriftIssue {
                                    atom_id: atom.atom_id.clone(),
                                    space_id: atom.space_id.clone(),
                                    path: path.clone(),
                                    expected_blake3: expected.to_string(),
                                    actual_blake3: Some(actual.clone()),
                                    reason: "BLAKE3 digest mismatch".to_string(),
                                });
                            }
                            Err(reason) => {
                                file_anchor_drifts.push(FileAnchorDriftIssue {
                                    atom_id: atom.atom_id.clone(),
                                    space_id: atom.space_id.clone(),
                                    path: path.clone(),
                                    expected_blake3: expected.to_string(),
                                    actual_blake3: None,
                                    reason: reason.clone(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let unresolved_conflict_groups: Vec<ContestedForkSummary> = contested_map
            .into_iter()
            .map(
                |((space_id, conflict_group), atom_ids)| ContestedForkSummary {
                    space_id,
                    conflict_group,
                    atom_ids,
                },
            )
            .collect();

        let md_files = md::collect_markdown_files(workspace_dir)?;
        let valid_targets = md::build_wikilink_targets(&md_files);
        let mut frontmatter_collisions = Vec::new();
        let mut broken_wikilinks = Vec::new();
        let mut secret_pattern_hits = Vec::new();

        for (rel, full_path) in &md_files {
            let Ok(content) = fs::read_to_string(full_path) else {
                continue;
            };
            md::lint_frontmatter_collisions(rel, &content, &mut frontmatter_collisions);
            md::lint_wikilinks(rel, &content, &valid_targets, &mut broken_wikilinks);
            md::lint_secrets(rel, &content, &mut secret_pattern_hits);
        }

        let total_issues = file_anchor_drifts
            .len()
            .saturating_add(unresolved_conflict_groups.len())
            .saturating_add(expired_leases.len())
            .saturating_add(frontmatter_collisions.len())
            .saturating_add(broken_wikilinks.len())
            .saturating_add(secret_pattern_hits.len());

        Ok(WorkspaceLintReport {
            workspace_dir: workspace_dir.to_path_buf(),
            space_filter: filter.map(ToOwned::to_owned),
            clean: total_issues == 0,
            markdown_files_scanned: md_files.len(),
            contested_atom_count,
            file_anchor_drifts,
            unresolved_conflict_groups,
            expired_leases,
            frontmatter_collisions,
            broken_wikilinks,
            secret_pattern_hits,
            total_issues,
        })
    }
}
