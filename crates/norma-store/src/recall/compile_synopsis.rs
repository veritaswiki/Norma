use std::sync::Arc;

use norma_core::fxhash::FxHashSet;
use norma_core::{Atom, AtomKind, build_hierarchical_synopsis, collect_atom_blob_refs};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::NormaStore;
use crate::derived_cache::SpaceRuntimeCache;
use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_HAS_BLOBS, atom_plain_text};
use crate::projection::engine_blob_id;

use super::compile_prefix::find_doctree_parent_skeleton;
use super::engine_tiles::{doctree_parent_subj, is_doctree_leaf_slot, is_doctree_skeleton_slot};
use super::score_table::CandScore;

const MAX_SYNOPSIS_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const SYNOPSIS_MIN_COMBINED_BYTES: usize = 2_000;
const SYNOPSIS_MIN_BUDGET_TOKENS: u32 = 260;
const SYNOPSIS_MAX_BUDGET_TOKENS: u32 = 2_400;
const SYNOPSIS_MULTI_TURN_MIN_BYTES: usize = 4_000;

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn append_capped(dst: &mut String, piece: &str, cap: usize) {
    let trimmed = piece.trim();
    if trimmed.is_empty() || dst.len() >= cap {
        return;
    }
    if !dst.is_empty() {
        if dst.len().saturating_add(1) >= cap {
            return;
        }
        dst.push('\n');
    }
    let rem = cap.saturating_sub(dst.len());
    if trimmed.len() <= rem {
        dst.push_str(trimmed);
    } else {
        let end = floor_char_boundary(trimmed, rem);
        if let Some(sl) = trimmed.get(..end) {
            dst.push_str(sl.trim_end());
        }
    }
}

fn slot_looks_like_auto_tile(atom: &Atom) -> bool {
    let AtomKind::State { slot, .. } = &atom.kind else {
        return false;
    };
    let Some((_, tail)) = slot.rsplit_once("_t") else {
        return false;
    };
    tail.len() >= 2 && tail.bytes().all(|b| b.is_ascii_digit())
}

fn atom_text_covered_by_blob(atom_text: Option<&str>, blob_text: &str) -> bool {
    let Some(t) = atom_text else {
        return true;
    };
    let trimmed = t.trim();
    if trimmed.is_empty() {
        return true;
    }
    if blob_text.len() < trimmed.len() {
        return false;
    }
    let probe_end = floor_char_boundary(trimmed, 64);
    trimmed
        .get(..probe_end)
        .is_some_and(|probe| !probe.is_empty() && blob_text.contains(probe))
}

fn fallback_aux_synopsis_lines(store: &NormaStore, space_id: &str) -> Vec<String> {
    let synopses = store.db.space_synopses(space_id).unwrap_or_default();
    let mut lines = Vec::new();
    for syn in synopses.iter().take(2) {
        for line in syn.rendered.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_owned());
            }
        }
    }
    lines
}

pub(super) fn collect_long_doc_synopsis_lines(
    store: &NormaStore,
    space_id: &str,
    derived: &SpaceRuntimeCache,
    delta_budget: u32,
) -> Vec<String> {
    let target_budget = (delta_budget.saturating_mul(96) / 100)
        .clamp(SYNOPSIS_MIN_BUDGET_TOKENS, SYNOPSIS_MAX_BUDGET_TOKENS)
        .min(delta_budget);
    if let Some(cached) = derived.get_cached_synopsis(target_budget) {
        return (*cached).clone();
    }

    let gathered = store.db.with_space_soa(space_id, |soa, ep| {
        let mut active: Vec<&Atom> = Vec::new();
        let mut has_long = false;
        let mut has_blobs = false;
        let mut total_literal_bytes = 0usize;
        for idx in 0..soa.len() {
            let f = soa.flag(idx);
            if (f & SOA_FLAG_ACTIVE) == 0 {
                continue;
            }
            if (f & SOA_FLAG_HAS_BLOBS) != 0 {
                has_blobs = true;
            }
            let cl_len = soa.clause_str(idx as u32).len();
            if cl_len >= 1_000 {
                has_long = true;
            }
            total_literal_bytes = total_literal_bytes.saturating_add(cl_len);
            if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid)) {
                active.push(atom);
            }
        }
        if !has_long
            && !has_blobs
            && !(total_literal_bytes >= SYNOPSIS_MULTI_TURN_MIN_BYTES && active.len() >= 2)
        {
            return None;
        }
        active.sort_unstable_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        let items: Vec<(Option<String>, bool, Vec<String>)> = active
            .into_iter()
            .map(|atom| {
                let text = atom_plain_text(atom);
                let is_tile = slot_looks_like_auto_tile(atom);
                let blobs = if atom.deref_blobs.is_empty() {
                    collect_atom_blob_refs(atom)
                } else {
                    let mut all = atom.deref_blobs.clone();
                    for b in collect_atom_blob_refs(atom) {
                        if !all.contains(&b) {
                            all.push(b);
                        }
                    }
                    all
                };
                (text, is_tile, blobs)
            })
            .collect();
        Some(items)
    });

    let Ok(Some(items)) = gathered else {
        return fallback_aux_synopsis_lines(store, space_id);
    };

    let mut combined = String::new();
    let mut seen_blobs: FxHashSet<String> = FxHashSet::default();
    let mut tiled_blobs: FxHashSet<String> = FxHashSet::default();

    for (atom_text, is_tile_slot, blob_refs) in &items {
        if combined.len() >= MAX_SYNOPSIS_SOURCE_BYTES {
            break;
        }
        let mut covered_by_blob = false;
        for bid in blob_refs {
            if combined.len() >= MAX_SYNOPSIS_SOURCE_BYTES {
                break;
            }
            let eng = engine_blob_id(bid);
            if eng.is_empty() {
                continue;
            }
            if seen_blobs.contains(eng) {
                if *is_tile_slot || tiled_blobs.contains(eng) {
                    covered_by_blob = true;
                }
                continue;
            }
            seen_blobs.insert(eng.to_owned());
            if !crate::blob_tile_postings::blob_owned_by_space(&store.db, space_id, bid) {
                continue;
            }
            let raw_opt = store.db.get_blob(Some(space_id), eng).ok().flatten();
            if let Some(bytes) = raw_opt
                && let Ok(blob_str) = std::str::from_utf8(&bytes)
            {
                let trimmed = blob_str.trim();
                if !trimmed.is_empty() {
                    append_capped(&mut combined, trimmed, MAX_SYNOPSIS_SOURCE_BYTES);
                    if *is_tile_slot || atom_text_covered_by_blob(atom_text.as_deref(), trimmed) {
                        tiled_blobs.insert(eng.to_owned());
                        covered_by_blob = true;
                    }
                }
            }
        }
        if !covered_by_blob && let Some(ref text) = *atom_text {
            append_capped(&mut combined, text, MAX_SYNOPSIS_SOURCE_BYTES);
        }
    }

    if combined.len() < SYNOPSIS_MIN_COMBINED_BYTES {
        return fallback_aux_synopsis_lines(store, space_id);
    }

    let cfg = store.narrative_slice_config();
    let rendered = if cfg.is_doctree_v3_active() {
        let primary_blob = seen_blobs.iter().next().cloned().unwrap_or_default();
        store
            .narrative_slice
            .build_doctree_v3_pyramid(space_id, &primary_blob, &combined, target_budget)
            .l3_synopsis
    } else {
        build_hierarchical_synopsis(space_id, &combined, target_budget).rendered
    };
    let lines: Vec<String> = rendered
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            if let Some(rest) = l.strip_prefix("KEY_ENTITIES:") {
                format!("[KEY_ENTITIES]:{}", rest)
            } else if let Some(rest) = l.strip_prefix("CHARACTER_ARCS:") {
                format!("[CHARACTER_ARCS]:{}", rest)
            } else {
                l.to_owned()
            }
        })
        .collect();
    if !lines.is_empty() {
        derived.insert_cached_synopsis(target_budget, Arc::new(lines.clone()));
    }
    lines
}

pub(super) fn prioritize_doctree_skeleton_and_leaves(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    scored_docs: &mut Vec<(DocId, CandScore)>,
    est_delta_budget: u32,
) {
    type SkelGroup = (DocId, CandScore, u64, Vec<(DocId, CandScore)>);
    let max_leaves = if est_delta_budget <= 1_400 { 2 } else { 3 };
    let mut groups: Vec<SkelGroup> = Vec::new();
    let (mut orphans, mut others, mut roots) = (Vec::new(), Vec::new(), Vec::new());

    for &(doc_id, sc) in scored_docs.iter() {
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            others.push((doc_id, sc));
            continue;
        };
        let AtomKind::State { slot, .. } = &atom.kind else {
            others.push((doc_id, sc));
            continue;
        };
        let tot = sc.total_score_milli_bonus(0);
        if slot == "doctree_root" {
            roots.push((doc_id, sc));
        } else if is_doctree_skeleton_slot(slot) {
            if let Some(g) = groups.iter_mut().find(|g| g.0 == doc_id) {
                g.1 = sc;
                g.2 = g.2.max(tot);
            } else {
                groups.push((doc_id, sc, tot, Vec::new()));
            }
        } else if is_doctree_leaf_slot(slot) {
            let pdoc =
                doctree_parent_subj(atom).and_then(|ps| find_doctree_parent_skeleton(soa, ep, ps));
            if let Some(pd) = pdoc {
                if let Some(g) = groups.iter_mut().find(|g| g.0 == pd) {
                    g.2 = g.2.max(tot);
                    if !g.3.iter().any(|(d, _)| *d == doc_id) {
                        g.3.push((doc_id, sc));
                    }
                } else {
                    groups.push((pd, sc, tot, vec![(doc_id, sc)]));
                }
            } else {
                orphans.push((doc_id, sc));
            }
        } else {
            others.push((doc_id, sc));
        }
    }
    if groups.is_empty() && orphans.is_empty() {
        return;
    }
    groups.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    let mut reordered = Vec::with_capacity(scored_docs.len() + groups.len());
    let mut seen: FxHashSet<DocId> = FxHashSet::default();
    for (sdoc, ssc, _, mut leaves) in
        groups
            .into_iter()
            .take(if est_delta_budget <= 1_400 { 4 } else { 8 })
    {
        if seen.insert(sdoc) {
            reordered.push((sdoc, ssc));
        }
        leaves.sort_unstable_by(|a, b| {
            b.1.total_score_milli_bonus(0)
                .cmp(&a.1.total_score_milli_bonus(0))
                .then_with(|| a.0.cmp(&b.0))
        });
        for (ldoc, lsc) in leaves.into_iter().take(max_leaves) {
            if seen.insert(ldoc) {
                reordered.push((ldoc, lsc));
            }
        }
    }
    for (d, sc) in orphans.into_iter().chain(others) {
        if seen.insert(d) {
            reordered.push((d, sc));
        }
    }
    if reordered.is_empty() {
        reordered.extend(roots);
    }
    *scored_docs = reordered;
}
