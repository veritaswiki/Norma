use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::canonical::format_atom_clause;
use crate::types::{
    Atom, AtomKind, EventRecord, LifecycleState, collect_atom_blob_refs, extract_subjects,
};

#[derive(Clone, Debug)]
pub struct WikiSpaceInput<'a> {
    pub space_id: &'a str,
    pub head_seq: u64,
    pub atoms: &'a [Atom],
    pub events: &'a [EventRecord],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownWikiPage {
    pub rel_path: String,
    pub title: String,
    pub space_id: String,
    pub subject: Option<String>,
    pub content: String,
    pub blake3_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownWikiBundle {
    pub space_filter: Option<String>,
    pub head_seq: u64,
    pub atom_count: usize,
    pub contested_count: usize,
    pub pages: Vec<MarkdownWikiPage>,
    pub bundle_blake3_hex: String,
}

fn primary_subject_for_atom(atom: &Atom) -> String {
    let raw = match &atom.kind {
        AtomKind::State { subject, .. } => subject.as_str(),
        AtomKind::Operator { domain, .. } => domain.as_str(),
        AtomKind::Guard { target, .. } => target.as_str(),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "general".to_string()
    } else {
        trimmed.to_string()
    }
}

fn slugify_wiki_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' || ch == '-' {
            if !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        let h = blake3::hash(raw.as_bytes()).to_hex();
        let prefix: String = h.as_str().chars().take(8).collect();
        format!("item-{prefix}")
    } else {
        out
    }
}

fn assign_unique_slugs(keys: &[String]) -> BTreeMap<String, String> {
    let mut base_counts: BTreeMap<String, usize> = BTreeMap::new();
    for k in keys {
        *base_counts.entry(slugify_wiki_segment(k)).or_insert(0) += 1;
    }
    let mut assigned = BTreeMap::new();
    for k in keys {
        let base = slugify_wiki_segment(k);
        let slug = if base_counts.get(&base).copied().unwrap_or(0) > 1 {
            let h = blake3::hash(k.as_bytes()).to_hex();
            let suffix: String = h.as_str().chars().take(8).collect();
            format!("{base}-{suffix}")
        } else {
            base
        };
        assigned.insert(k.clone(), slug);
    }
    assigned
}

fn yaml_quote(raw: &str) -> String {
    let cleaned = raw.replace(['\r', '\n'], " ");
    let escaped = cleaned.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn escape_inline(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
}

fn finalize_page(
    rel_path: String,
    title: String,
    space_id: String,
    subject: Option<String>,
    body: String,
    head_seq: u64,
) -> MarkdownWikiPage {
    let blake3_hex = blake3::hash(body.as_bytes()).to_hex().to_string();
    let mut content = body;
    if !content.ends_with('\n') {
        content.push('\n');
    }
    let _ = writeln!(
        content,
        "---\n_Provenance: space={} | head_seq={head_seq} | blake3={blake3_hex}_",
        escape_inline(&space_id)
    );
    MarkdownWikiPage {
        rel_path,
        title,
        space_id,
        subject,
        content,
        blake3_hex,
    }
}

fn format_atom_bullet(atom: &Atom) -> String {
    let status = atom.status.as_str().to_ascii_uppercase();
    let tier = atom.tier.as_str();
    let scope = atom.scope.canonical_str();
    let sup = atom
        .superseded_by
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let blobs: BTreeSet<String> = collect_atom_blob_refs(atom).into_iter().collect();
    let blobs_csv = if blobs.is_empty() {
        "none".to_string()
    } else {
        blobs.into_iter().collect::<Vec<_>>().join(",")
    };
    let clause = escape_inline(&format_atom_clause(atom));
    format!(
        "- `[atom:{}]` status=`{status}` tier=`{tier}` rev=`{}` seq=`{}` scope=`{scope}` superseded_by=`{sup}` blobs=`{blobs_csv}` | {clause}",
        atom.atom_id, atom.revision, atom.origin_seq
    )
}

fn render_subject_page(
    space_id: &str,
    space_slug: &str,
    head_seq: u64,
    subject: &str,
    subject_slug: &str,
    atoms: &[&Atom],
    all_subject_slugs: &BTreeMap<String, String>,
) -> MarkdownWikiPage {
    let mut ordered: Vec<&Atom> = atoms.to_vec();
    ordered.sort_by(|a, b| {
        a.origin_seq
            .cmp(&b.origin_seq)
            .then_with(|| a.atom_id.cmp(&b.atom_id))
    });

    let mut contested_groups: BTreeMap<String, Vec<&Atom>> = BTreeMap::new();
    let mut active_atoms = Vec::new();
    let mut drifted_atoms = Vec::new();
    let mut superseded_atoms = Vec::new();

    for &atom in &ordered {
        match atom.status {
            LifecycleState::Contested => {
                let grp = atom
                    .conflict_group
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("unassigned-{}", atom.atom_id));
                contested_groups.entry(grp).or_default().push(atom);
            }
            LifecycleState::Drifted => drifted_atoms.push(atom),
            LifecycleState::Superseded | LifecycleState::Tombstone => superseded_atoms.push(atom),
            LifecycleState::Active | LifecycleState::Quarantine => active_atoms.push(atom),
        }
    }

    let contested_count: usize = contested_groups.values().map(Vec::len).sum();
    let mut related_links = BTreeSet::new();
    for &atom in &ordered {
        for cand in extract_subjects(&atom.kind) {
            if cand != subject
                && let Some(slug) = all_subject_slugs.get(&cand)
            {
                related_links.insert((cand, format!("spaces/{space_slug}/{slug}")));
            }
        }
    }

    let mut body = String::new();
    let _ = writeln!(body, "---");
    let _ = writeln!(body, "space_id: {}", yaml_quote(space_id));
    let _ = writeln!(body, "subject: {}", yaml_quote(subject));
    let _ = writeln!(body, "head_seq: {head_seq}");
    let _ = writeln!(body, "atom_count: {}", ordered.len());
    let _ = writeln!(body, "contested_count: {contested_count}");
    let _ = writeln!(body, "projection_mode: \"one-way-read-only\"");
    let _ = writeln!(body, "---\n");

    let _ = writeln!(
        body,
        "# {} ({})\n",
        escape_inline(subject),
        escape_inline(space_id)
    );
    let _ = writeln!(body, "Navigation: [[index]] | [[log]]\n");

    if !related_links.is_empty() {
        let _ = writeln!(body, "## Related Subjects\n");
        for (name, target) in &related_links {
            let _ = writeln!(body, "- [[{target}|{}]]", escape_inline(name));
        }
        body.push('\n');
    }

    if !contested_groups.is_empty() {
        let _ = writeln!(body, "## Contested Conflicts\n");
        for (group, group_atoms) in &contested_groups {
            let _ = writeln!(
                body,
                "> [!WARNING] ContestedFork `{}` ({} competing atoms)",
                escape_inline(group),
                group_atoms.len()
            );
            for atom in group_atoms {
                let _ = writeln!(body, "> {}", format_atom_bullet(atom));
            }
            body.push('\n');
        }
    }

    if !active_atoms.is_empty() {
        let _ = writeln!(body, "## Active Assertions\n");
        for atom in &active_atoms {
            let _ = writeln!(body, "{}", format_atom_bullet(atom));
        }
        body.push('\n');
    }

    if !drifted_atoms.is_empty() {
        let _ = writeln!(body, "## Drifted Assertions\n");
        for atom in &drifted_atoms {
            let _ = writeln!(body, "{}", format_atom_bullet(atom));
        }
        body.push('\n');
    }

    if !superseded_atoms.is_empty() {
        let _ = writeln!(body, "## Superseded History\n");
        for atom in &superseded_atoms {
            let _ = writeln!(body, "{}", format_atom_bullet(atom));
        }
        body.push('\n');
    }

    let rel_path = format!("spaces/{space_slug}/{subject_slug}.md");
    finalize_page(
        rel_path,
        format!("{space_id} / {subject}"),
        space_id.to_string(),
        Some(subject.to_string()),
        body,
        head_seq,
    )
}

fn render_index_page(
    ordered_spaces: &[&WikiSpaceInput<'_>],
    space_slugs: &BTreeMap<String, String>,
    subject_index: &BTreeMap<String, Vec<(String, String, usize, usize)>>,
    max_head_seq: u64,
    total_atoms: usize,
    total_contested: usize,
) -> MarkdownWikiPage {
    let mut body = String::new();
    let _ = writeln!(body, "---");
    let _ = writeln!(body, "title: \"Norma Compiled Wiki Index\"");
    let _ = writeln!(body, "head_seq: {max_head_seq}");
    let _ = writeln!(body, "space_count: {}", ordered_spaces.len());
    let _ = writeln!(body, "atom_count: {total_atoms}");
    let _ = writeln!(body, "contested_count: {total_contested}");
    let _ = writeln!(body, "projection_mode: \"one-way-read-only\"");
    let _ = writeln!(body, "---\n");

    let _ = writeln!(body, "# Norma Compiled Wiki\n");
    let _ = writeln!(
        body,
        "One-way read-only projection from NMG1 ledger. Chronological audit trail: [[log]]\n"
    );

    if total_contested > 0 {
        let _ = writeln!(
            body,
            "> [!WARNING] Unresolved ContestedFork atoms detected: {total_contested}\n"
        );
    }

    let _ = writeln!(body, "## Spaces\n");
    for sp in ordered_spaces {
        let sslug = space_slugs.get(sp.space_id).map_or("space", String::as_str);
        let _ = writeln!(
            body,
            "### `{}` (head_seq={}, atoms={})\n",
            escape_inline(sp.space_id),
            sp.head_seq,
            sp.atoms.len()
        );
        if let Some(subjects) = subject_index.get(sp.space_id) {
            for (subj, sub_slug, count, contested) in subjects {
                if *contested > 0 {
                    let _ = writeln!(
                        body,
                        "- [[spaces/{sslug}/{sub_slug}|{}]] ({count} atoms, {contested} contested)",
                        escape_inline(subj)
                    );
                } else {
                    let _ = writeln!(
                        body,
                        "- [[spaces/{sslug}/{sub_slug}|{}]] ({count} atoms)",
                        escape_inline(subj)
                    );
                }
            }
        }
        body.push('\n');
    }

    finalize_page(
        "index.md".to_string(),
        "Norma Compiled Wiki Index".to_string(),
        "all".to_string(),
        None,
        body,
        max_head_seq,
    )
}

fn render_log_page(ordered_spaces: &[&WikiSpaceInput<'_>], max_head_seq: u64) -> MarkdownWikiPage {
    let mut events: Vec<&EventRecord> = ordered_spaces
        .iter()
        .flat_map(|sp| sp.events.iter())
        .collect();
    events.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.event_id.cmp(&b.event_id)));

    let mut body = String::new();
    let _ = writeln!(body, "---");
    let _ = writeln!(body, "title: \"Norma Append-Only Ledger Log\"");
    let _ = writeln!(body, "head_seq: {max_head_seq}");
    let _ = writeln!(body, "event_count: {}", events.len());
    let _ = writeln!(body, "projection_mode: \"one-way-read-only\"");
    let _ = writeln!(body, "---\n");

    let _ = writeln!(body, "# Append-Only Chronological Ledger\n");
    let _ = writeln!(body, "Navigation: [[index]]\n");

    if events.is_empty() {
        let mut atoms: Vec<&Atom> = ordered_spaces
            .iter()
            .flat_map(|sp| sp.atoms.iter())
            .collect();
        atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        for atom in atoms {
            let _ = writeln!(
                body,
                "- seq=`{}` space=`{}` atom=`{}` status=`{}` tier=`{}` | {}",
                atom.origin_seq,
                escape_inline(&atom.space_id),
                atom.atom_id,
                atom.status.as_str(),
                atom.tier.as_str(),
                escape_inline(&format_atom_clause(atom))
            );
        }
    } else {
        for ev in events {
            let mut hash_prefix = String::with_capacity(12);
            for b in ev.event_hash.iter().take(6) {
                let _ = write!(hash_prefix, "{b:02x}");
            }
            let _ = writeln!(
                body,
                "- seq=`{}` event=`{}` space=`{}` type=`{}` atom=`{}` rev=`{}` witness=`{}` hash=`{hash_prefix}`",
                ev.seq,
                ev.event_id,
                escape_inline(&ev.space_id),
                ev.event_type.as_str(),
                ev.atom_id,
                ev.resulting_rev,
                ev.witness_kind.as_str()
            );
        }
    }
    body.push('\n');

    finalize_page(
        "log.md".to_string(),
        "Norma Append-Only Ledger Log".to_string(),
        "all".to_string(),
        None,
        body,
        max_head_seq,
    )
}

#[must_use]
pub fn render_markdown_wiki_bundle(
    space_filter: Option<&str>,
    spaces: &[WikiSpaceInput<'_>],
) -> MarkdownWikiBundle {
    let mut ordered_spaces: Vec<&WikiSpaceInput<'_>> = spaces.iter().collect();
    ordered_spaces.sort_by(|a, b| a.space_id.cmp(b.space_id));

    let space_names: Vec<String> = ordered_spaces
        .iter()
        .map(|s| s.space_id.to_string())
        .collect();
    let space_slugs = assign_unique_slugs(&space_names);

    let mut max_head_seq = 0u64;
    let mut total_atoms = 0usize;
    let mut total_contested = 0usize;
    let mut subject_pages = Vec::new();
    let mut subject_index: BTreeMap<String, Vec<(String, String, usize, usize)>> = BTreeMap::new();

    for sp in &ordered_spaces {
        max_head_seq = max_head_seq.max(sp.head_seq);
        total_atoms = total_atoms.saturating_add(sp.atoms.len());
        let sslug = space_slugs.get(sp.space_id).map_or("space", String::as_str);

        let mut by_subject: BTreeMap<String, Vec<&Atom>> = BTreeMap::new();
        for atom in sp.atoms {
            if atom.status == LifecycleState::Contested {
                total_contested = total_contested.saturating_add(1);
            }
            by_subject
                .entry(primary_subject_for_atom(atom))
                .or_default()
                .push(atom);
        }

        let subj_keys: Vec<String> = by_subject.keys().cloned().collect();
        let subj_slugs = assign_unique_slugs(&subj_keys);
        let mut entries = Vec::with_capacity(by_subject.len());

        for (subj, atoms) in &by_subject {
            let sub_slug = subj_slugs.get(subj).map_or("subject", String::as_str);
            let contested = atoms
                .iter()
                .filter(|a| a.status == LifecycleState::Contested)
                .count();
            entries.push((subj.clone(), sub_slug.to_string(), atoms.len(), contested));
            subject_pages.push(render_subject_page(
                sp.space_id,
                sslug,
                sp.head_seq,
                subj,
                sub_slug,
                atoms,
                &subj_slugs,
            ));
        }
        subject_index.insert(sp.space_id.to_string(), entries);
    }

    let index_page = render_index_page(
        &ordered_spaces,
        &space_slugs,
        &subject_index,
        max_head_seq,
        total_atoms,
        total_contested,
    );
    let log_page = render_log_page(&ordered_spaces, max_head_seq);

    let mut pages = Vec::with_capacity(subject_pages.len().saturating_add(2));
    pages.push(index_page);
    pages.push(log_page);
    pages.extend(subject_pages);
    pages.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut bundle_hasher = blake3::Hasher::new();
    for p in &pages {
        bundle_hasher.update(p.rel_path.as_bytes());
        bundle_hasher.update(b":");
        bundle_hasher.update(p.blake3_hex.as_bytes());
        bundle_hasher.update(b"\n");
    }
    let bundle_blake3_hex = bundle_hasher.finalize().to_hex().to_string();

    MarkdownWikiBundle {
        space_filter: space_filter.map(ToOwned::to_owned),
        head_seq: max_head_seq,
        atom_count: total_atoms,
        contested_count: total_contested,
        pages,
        bundle_blake3_hex,
    }
}
