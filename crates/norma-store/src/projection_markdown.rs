use std::io::Write;
use std::path::{Component, Path, PathBuf};

use norma_core::{
    Atom, EventRecord, LifecycleState, MarkdownWikiBundle, Redactor, WikiSpaceInput,
    render_markdown_audit_view, render_markdown_wiki_bundle,
};

use crate::derived_cache::collect_all_space_events;
use crate::fs_guard::{ensure_dir_0700, ensure_file_0600, open_or_create_file_0600};
use crate::projection::{convert_engine_event, egress_redact_atom};
use crate::{NormaStore, StoreError};

const MAX_WIKI_LOG_EVENTS_PER_SPACE: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownWikiExportReport {
    pub out_dir: PathBuf,
    pub space_filter: Option<String>,
    pub head_seq: u64,
    pub page_count: usize,
    pub atom_count: usize,
    pub contested_count: usize,
    pub total_bytes: u64,
    pub bundle_blake3_hex: String,
    pub files: Vec<String>,
}

fn validate_safe_rel_path(rel_path: &str) -> Result<&Path, StoreError> {
    let path = Path::new(rel_path);
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(StoreError::InvalidInput(format!(
            "unsafe wiki relative path: '{rel_path}'"
        )));
    }
    for comp in path.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(StoreError::InvalidInput(format!(
                "unsafe wiki path component in '{rel_path}'"
            )));
        }
    }
    Ok(path)
}

impl NormaStore {
    fn audit_atoms_for_space(
        &self,
        space_id: &str,
        include_superseded: bool,
    ) -> Result<(u64, Vec<Atom>), StoreError> {
        let redactor = Redactor::global();
        let (head_seq, mut atoms) = self.db.with_space_soa(space_id, |soa, ep| {
            let mut list = Vec::new();
            for idx in 0..soa.len() {
                if let Some(a) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                    && (matches!(
                        a.status,
                        LifecycleState::Active
                            | LifecycleState::Contested
                            | LifecycleState::Drifted
                    ) || (include_superseded && a.status == LifecycleState::Superseded))
                {
                    list.push(egress_redact_atom(a, redactor));
                }
            }
            (soa.header.head_seq, list)
        })?;
        atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        Ok((head_seq, atoms))
    }

    fn wiki_events_for_space(&self, space_id: &str) -> Result<Vec<EventRecord>, StoreError> {
        let redactor = Redactor::global();
        let raw = collect_all_space_events(&self.db, space_id)?;
        let mut prev_hash = [0u8; 32];
        let mut out = Vec::with_capacity(raw.len().min(MAX_WIKI_LOG_EVENTS_PER_SPACE));
        for ev in raw.iter().take(MAX_WIKI_LOG_EVENTS_PER_SPACE) {
            let converted = convert_engine_event(ev, None, prev_hash, redactor);
            prev_hash = converted.event_hash;
            out.push(converted);
        }
        Ok(out)
    }

    pub fn export_markdown_audit_view(
        &self,
        space_id: &str,
        include_superseded: bool,
    ) -> Result<String, StoreError> {
        let space_id = space_id.trim();
        if space_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "space_id must be non-empty".into(),
            ));
        }
        let (head_seq, atoms) = self.audit_atoms_for_space(space_id, include_superseded)?;
        Ok(render_markdown_audit_view(space_id, head_seq, &atoms))
    }

    pub fn render_markdown_wiki(
        &self,
        space_id: Option<&str>,
        include_superseded: bool,
    ) -> Result<MarkdownWikiBundle, StoreError> {
        let filter = space_id.map(str::trim).filter(|s| !s.is_empty());
        let target_spaces: Vec<String> = match filter {
            Some(sp) => vec![sp.to_owned()],
            None => self
                .db
                .list_spaces_summary()?
                .into_iter()
                .map(|s| s.space_id)
                .collect(),
        };
        let mut loaded = Vec::with_capacity(target_spaces.len());
        for sp in target_spaces {
            let (head_seq, atoms) = self.audit_atoms_for_space(&sp, include_superseded)?;
            let events = self.wiki_events_for_space(&sp)?;
            loaded.push((sp, head_seq, atoms, events));
        }
        let inputs: Vec<WikiSpaceInput<'_>> = loaded
            .iter()
            .map(|(sp, head_seq, atoms, events)| WikiSpaceInput {
                space_id: sp.as_str(),
                head_seq: *head_seq,
                atoms: atoms.as_slice(),
                events: events.as_slice(),
            })
            .collect();
        Ok(render_markdown_wiki_bundle(filter, &inputs))
    }

    pub fn export_markdown_wiki(
        &self,
        out_dir: &Path,
        space_id: Option<&str>,
        include_superseded: bool,
    ) -> Result<MarkdownWikiExportReport, StoreError> {
        if out_dir.as_os_str().is_empty() {
            return Err(StoreError::InvalidInput(
                "wiki export output directory must be non-empty".into(),
            ));
        }
        let bundle = self.render_markdown_wiki(space_id, include_superseded)?;
        ensure_dir_0700(out_dir)?;
        let mut total_bytes = 0u64;
        let mut files = Vec::with_capacity(bundle.pages.len());
        for page in &bundle.pages {
            let rel = validate_safe_rel_path(&page.rel_path)?;
            let dest = out_dir.join(rel);
            if let Some(parent) = dest.parent() {
                ensure_dir_0700(parent)?;
            }
            let mut f = open_or_create_file_0600(&dest, true)?;
            f.write_all(page.content.as_bytes())?;
            f.sync_all()?;
            ensure_file_0600(&dest)?;
            total_bytes = total_bytes.saturating_add(page.content.len() as u64);
            files.push(page.rel_path.clone());
        }
        Ok(MarkdownWikiExportReport {
            out_dir: out_dir.to_path_buf(),
            space_filter: bundle.space_filter,
            head_seq: bundle.head_seq,
            page_count: bundle.pages.len(),
            atom_count: bundle.atom_count,
            contested_count: bundle.contested_count,
            total_bytes,
            bundle_blake3_hex: bundle.bundle_blake3_hex,
            files,
        })
    }
}
