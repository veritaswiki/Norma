use norma_core::compiler::{
    PinnedPartition, atom_temporal_anchor, classify_pinned_partition, extract_date_marker,
    is_prefix_eligible_atom, is_rule_schema_atom,
};
use norma_core::{
    Anchor, Atom, AtomKind, EpistemicTier, LifecycleState, ScopeKey, collect_atom_blob_refs,
    days_from_civil, format_atom_clause, hash_term_u64, normalize_entity_alias, parse_iso_date,
};

use super::soa::{
    SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_E0, SOA_FLAG_GLOBAL_SCOPE, SOA_FLAG_GUARD,
    SOA_FLAG_HARD_PIN, SOA_FLAG_HAS_BLOBS, SOA_FLAG_HAS_FILE_ANCHOR, SOA_FLAG_HAS_LEASE,
    SOA_FLAG_OPERATOR, SOA_FLAG_PREF_PARTITION, SOA_FLAG_PREFIX_ELIGIBLE, SOA_FLAG_QUARANTINE,
    SOA_FLAG_RULE_PARTITION,
};

#[must_use]
pub fn compute_scope_hash(scope: &ScopeKey) -> u64 {
    let mut h = blake3::Hasher::new();
    h.update(b"norma:scope:v1\0");
    for part in [&scope.workspace, &scope.repo, &scope.task, &scope.session] {
        match part {
            Some(s) => {
                h.update(&[1]);
                h.update(&(s.len() as u32).to_le_bytes());
                h.update(s.as_bytes());
            }
            None => {
                h.update(&[0]);
            }
        }
    }
    let out = h.finalize();
    let bytes = out.as_bytes();
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

pub(crate) fn compute_atom_flags(atom: &Atom) -> u16 {
    let mut f = 0u16;
    match atom.status {
        LifecycleState::Active => f |= SOA_FLAG_ACTIVE,
        LifecycleState::Contested => f |= SOA_FLAG_CONTESTED,
        LifecycleState::Quarantine => f |= SOA_FLAG_QUARANTINE,
        _ => {}
    }
    if atom.tier == EpistemicTier::E0Hypothesis {
        f |= SOA_FLAG_E0;
    }
    if atom.is_hard_pin() {
        f |= SOA_FLAG_HARD_PIN;
    }
    if matches!(atom.kind, AtomKind::Guard { .. }) {
        f |= SOA_FLAG_GUARD;
    }
    if matches!(atom.kind, AtomKind::Operator { .. }) {
        f |= SOA_FLAG_OPERATOR;
    }
    if is_prefix_eligible_atom(atom) {
        f |= SOA_FLAG_PREFIX_ELIGIBLE;
    }
    if !collect_atom_blob_refs(atom).is_empty() {
        f |= SOA_FLAG_HAS_BLOBS;
    }
    for anchor in &atom.anchors {
        match anchor {
            Anchor::LeaseUntilMs { .. } => f |= SOA_FLAG_HAS_LEASE,
            Anchor::FileDigest { .. } => f |= SOA_FLAG_HAS_FILE_ANCHOR,
            _ => {}
        }
    }
    if matches!(
        classify_pinned_partition(atom),
        PinnedPartition::UserProfilePreference
    ) {
        f |= SOA_FLAG_PREF_PARTITION;
    }
    if is_rule_schema_atom(atom) {
        f |= SOA_FLAG_RULE_PARTITION;
    }
    if atom.scope.workspace.is_none()
        && atom.scope.repo.is_none()
        && atom.scope.task.is_none()
        && atom.scope.session.is_none()
    {
        f |= SOA_FLAG_GLOBAL_SCOPE;
    }
    f
}

pub(crate) fn compute_doc_len(atom: &Atom, clause: &str) -> u16 {
    if atom.token_len > 0 {
        return atom.token_len;
    }
    let words = clause.split_whitespace().count();
    u16::try_from(words.max(1)).unwrap_or(u16::MAX)
}

pub(crate) fn primary_subject_text(atom: &Atom) -> &str {
    if let Some(first) = atom.subjects.first() {
        return first.as_str();
    }
    match &atom.kind {
        AtomKind::State { subject, .. } => subject.as_str(),
        AtomKind::Operator { domain, .. } => domain.as_str(),
        AtomKind::Guard { target, .. } => target.as_str(),
    }
}

pub(crate) fn collect_subject_hashes_into(atom: &Atom, out: &mut Vec<u64>) {
    out.clear();
    for s in &atom.subjects {
        push_subject_hash(out, s);
    }
    push_subject_hash(out, primary_subject_text(atom));
}

pub(crate) fn collect_subject_hashes(atom: &Atom) -> Vec<u64> {
    let mut hashes = Vec::with_capacity(atom.subjects.len().saturating_add(2));
    collect_subject_hashes_into(atom, &mut hashes);
    hashes
}

fn push_subject_hash(out: &mut Vec<u64>, raw: &str) {
    let norm = normalize_entity_alias(raw);
    let key = if norm.is_empty() { raw.trim() } else { &norm };
    if key.is_empty() {
        return;
    }
    let h = hash_term_u64(key);
    if !out.contains(&h) {
        out.push(h);
    }
}

pub(crate) fn extract_anchor_days(atom: &Atom) -> Option<i32> {
    if let Some(iso) = atom_temporal_anchor(atom)
        && let Some((y, m, d)) = parse_iso_date(iso)
    {
        return i32::try_from(days_from_civil(y, m, d)).ok();
    }
    let clause = format_atom_clause(atom);
    let iso = extract_date_marker(&clause)?;
    let (y, m, d) = parse_iso_date(iso)?;
    i32::try_from(days_from_civil(y, m, d)).ok()
}
