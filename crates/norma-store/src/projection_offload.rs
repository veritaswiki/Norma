use std::collections::BTreeSet;
use std::fmt::Write as _;

use norma_core::{
    Atom, AtomKind, AtomValue, LifecycleState, days_between_iso, extract_or_resolve_iso_date,
    format_atom_clause,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEntry {
    pub iso_date: String,
    pub offset_days_from_first: i64,
    pub offset_days_from_prev: i64,
    pub offset_days_from_anchor: Option<i64>,
    pub atom_id: String,
    pub clause: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChronologicalTimeline {
    pub anchor_iso: Option<String>,
    pub total_events: usize,
    pub span_days: Option<i64>,
    pub entries: Vec<TimelineEntry>,
    pub rendered: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetEnumerationItem {
    pub index: usize,
    pub atom_id: String,
    pub subject: String,
    pub slot: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetEnumeration {
    pub total_matched: usize,
    pub items: Vec<SetEnumerationItem>,
    pub rendered: String,
}

fn atom_text_for_date(atom: &Atom) -> Option<String> {
    match &atom.kind {
        AtomKind::State {
            subject,
            value: AtomValue::Literal(lit),
            ..
        } => Some(format!("{subject} {lit}")),
        AtomKind::State { subject, .. } => Some(subject.clone()),
        AtomKind::Guard { target, rule, .. } => Some(format!("{target} {rule}")),
        AtomKind::Operator {
            domain,
            postcondition,
            ..
        } => Some(format!("{domain} {postcondition}")),
    }
}

#[must_use]
pub fn project_chronological_timeline(
    atoms: &[Atom],
    anchor_iso: Option<&str>,
) -> ChronologicalTimeline {
    let mut dated: Vec<(String, u64, &Atom)> = Vec::new();
    for atom in atoms {
        if atom.status != LifecycleState::Active {
            continue;
        }
        let Some(text) = atom_text_for_date(atom) else {
            continue;
        };
        if let Some(iso) = extract_or_resolve_iso_date(&text, anchor_iso) {
            dated.push((iso, atom.origin_seq, atom));
        }
    }
    dated.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.atom_id.cmp(&b.2.atom_id))
    });

    let first_iso = dated.first().map(|(d, _, _)| d.as_str());
    let mut prev_iso: Option<&str> = None;
    let mut entries = Vec::with_capacity(dated.len());
    for (iso, _, atom) in &dated {
        let offset_days_from_first = first_iso
            .and_then(|f| days_between_iso(f, iso))
            .unwrap_or(0);
        let offset_days_from_prev = prev_iso.and_then(|p| days_between_iso(p, iso)).unwrap_or(0);
        let offset_days_from_anchor = anchor_iso.and_then(|a| days_between_iso(a, iso));
        entries.push(TimelineEntry {
            iso_date: iso.clone(),
            offset_days_from_first,
            offset_days_from_prev,
            offset_days_from_anchor,
            atom_id: atom.atom_id.clone(),
            clause: format_atom_clause(atom),
        });
        prev_iso = Some(iso.as_str());
    }

    let span_days = entries.last().map(|last| last.offset_days_from_first);
    let mut rendered = String::new();
    if !entries.is_empty() {
        rendered.push_str("[TIMELINE]");
        for (idx, e) in entries.iter().enumerate() {
            let _ = write!(
                &mut rendered,
                "\n[{}] {} (+{}d from start, +{}d from prev) {}",
                idx + 1,
                e.iso_date,
                e.offset_days_from_first,
                e.offset_days_from_prev,
                e.clause
            );
        }
        rendered.push_str("\n[/TIMELINE]");
    }

    ChronologicalTimeline {
        anchor_iso: anchor_iso.map(ToOwned::to_owned),
        total_events: entries.len(),
        span_days,
        entries,
        rendered,
    }
}

fn value_display(value: &AtomValue) -> String {
    match value {
        AtomValue::Literal(s) | AtomValue::Sym(s) | AtomValue::BlobRef(s) => s.clone(),
        AtomValue::Int(n) => n.to_string(),
        AtomValue::Bool(b) => b.to_string(),
        AtomValue::Tuple(items) => items
            .iter()
            .map(value_display)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

#[must_use]
pub fn project_deduplicated_set_enumeration(atoms: &[Atom]) -> SetEnumeration {
    let mut ordered: Vec<&Atom> = atoms
        .iter()
        .filter(|a| a.status == LifecycleState::Active)
        .collect();
    ordered.sort_by(|a, b| {
        a.origin_seq
            .cmp(&b.origin_seq)
            .then_with(|| a.atom_id.cmp(&b.atom_id))
    });

    let mut seen_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut seen_hashes: BTreeSet<&str> = BTreeSet::new();
    let mut items = Vec::new();
    for atom in ordered {
        if !atom.body_hash.is_empty() && !seen_hashes.insert(atom.body_hash.as_str()) {
            continue;
        }
        let (subject, slot, val) = match &atom.kind {
            AtomKind::State {
                subject,
                slot,
                value,
                ..
            } => (subject.clone(), slot.clone(), value_display(value)),
            AtomKind::Guard { target, rule, .. } => (target.clone(), "guard".into(), rule.clone()),
            AtomKind::Operator {
                domain,
                postcondition,
                ..
            } => (domain.clone(), "operator".into(), postcondition.clone()),
        };
        let norm_key = (
            subject.trim().to_ascii_lowercase(),
            slot.trim().to_ascii_lowercase(),
            val.trim().to_ascii_lowercase(),
        );
        if !seen_keys.insert(norm_key) {
            continue;
        }
        let index = items.len() + 1;
        items.push(SetEnumerationItem {
            index,
            atom_id: atom.atom_id.clone(),
            subject,
            slot,
            value: val,
        });
    }

    let total_matched = items.len();
    let mut rendered = String::new();
    if !items.is_empty() {
        let _ = write!(
            &mut rendered,
            "[SET_ENUMERATION total_matched={total_matched}]"
        );
        for item in &items {
            let _ = write!(
                &mut rendered,
                "\n[{}] {}.{} = {}",
                item.index, item.subject, item.slot, item.value
            );
        }
        rendered.push_str("\n[/SET_ENUMERATION]");
    }

    SetEnumeration {
        total_matched,
        items,
        rendered,
    }
}
