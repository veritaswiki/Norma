use std::collections::{BTreeMap, BTreeSet};

use norma_core::fxhash::FxHashSet;
use norma_core::{
    Atom, AtomKind, BlobKind, BlobMeta, DOCTREE_L3_PLUS_L2_MAX_BYTES, DocTreeOutlineEntry,
    DocTreeV3Pyramid, FromJson, JsonError, JsonValue, LifecycleState, MAX_INDEXED_BLOB_BYTES,
    MAX_NEIGHBOR_TURN_RADIUS, RedactMode, Redactor, ToJson, collect_atom_blob_refs,
    estimate_tokens, format_atom_clause,
};
use norma_engine::NativeDb;

use crate::NormaStore;
use crate::derived_cache_types::{SOA_FLAG_ACTIVE, SOA_FLAG_HAS_BLOBS, atom_plain_text};
use crate::error::StoreError;
use crate::ops::{BlobSlice, DerefRequest, MAX_DEREF_BYTES};
use crate::projection::{egress_redact_atom, engine_blob_id};
use crate::store_json::{as_obj, def_field, opt_field};

const MIN_LONG_DOC_BYTES: usize = 512;

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

struct CombinedBlobSpan {
    combined_start: usize,
    combined_end: usize,
    blob_id: String,
    blob_local_start: usize,
    blob_byte_len: usize,
}

fn append_capped_doc(dst: &mut String, piece: &str, cap: usize) -> Option<(usize, usize)> {
    let trimmed = piece.trim();
    if trimmed.is_empty() || dst.len() >= cap {
        return None;
    }
    if !dst.is_empty() {
        if dst.len().saturating_add(1) >= cap {
            return None;
        }
        dst.push('\n');
    }
    let start = dst.len();
    let rem = cap.saturating_sub(dst.len());
    if trimmed.len() <= rem {
        dst.push_str(trimmed);
    } else {
        let end = floor_char_boundary(trimmed, rem);
        if let Some(sl) = trimmed.get(..end) {
            dst.push_str(sl.trim_end());
        }
    }
    let end = dst.len();
    (end > start).then_some((start, end))
}

fn remap_pyramid_blob_spans(pyramid: &mut DocTreeV3Pyramid, spans: &[CombinedBlobSpan]) {
    for arc in &mut pyramid.l2_arcs {
        let a_start = arc.byte_start as usize;
        let a_end = arc.byte_end as usize;
        let mut best: Option<(usize, &CombinedBlobSpan)> = None;
        for seg in spans {
            let ov_s = a_start.max(seg.combined_start);
            let ov_e = a_end.min(seg.combined_end);
            let ov = ov_e.saturating_sub(ov_s);
            if ov > 0 && best.is_none_or(|(b, _)| ov > b) {
                best = Some((ov, seg));
            }
        }
        if let Some((_, seg)) = best {
            let ov_s = a_start.max(seg.combined_start);
            let ov_e = a_end.min(seg.combined_end);
            let local_s = seg
                .blob_local_start
                .saturating_add(ov_s.saturating_sub(seg.combined_start))
                .min(seg.blob_byte_len);
            let local_e = seg
                .blob_local_start
                .saturating_add(ov_e.saturating_sub(seg.combined_start))
                .min(seg.blob_byte_len)
                .max(local_s);
            arc.blob_id = seg.blob_id.clone();
            arc.byte_start = u32::try_from(local_s).unwrap_or(u32::MAX);
            arc.byte_end = u32::try_from(local_e).unwrap_or(u32::MAX);
        } else {
            arc.blob_id.clear();
        }
    }
}

fn atom_is_auto_tile(atom: &Atom) -> bool {
    let AtomKind::State { slot, .. } = &atom.kind else {
        return false;
    };
    let Some((_, tail)) = slot.rsplit_once("_t") else {
        return false;
    };
    tail.len() >= 2 && tail.bytes().all(|b| b.is_ascii_digit())
}

fn gather_space_long_document(
    store: &NormaStore,
    space_id: &str,
) -> Option<(String, String, Vec<CombinedBlobSpan>)> {
    let gathered = store.db.with_space_soa(space_id, |soa, ep| {
        let mut active: Vec<&Atom> = Vec::new();
        let mut has_long = false;
        let mut has_blobs = false;
        let mut total_bytes = 0usize;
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
            total_bytes = total_bytes.saturating_add(cl_len);
            if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid)) {
                active.push(atom);
            }
        }
        if !has_long && !has_blobs && !(total_bytes >= 512 && active.len() >= 2) {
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
                let is_tile = atom_is_auto_tile(atom);
                let mut blobs = atom.deref_blobs.clone();
                for b in collect_atom_blob_refs(atom) {
                    if !blobs.contains(&b) {
                        blobs.push(b);
                    }
                }
                (text, is_tile, blobs)
            })
            .collect();
        Some(items)
    });
    let Ok(Some(items)) = gathered else {
        return None;
    };

    let mut combined = String::new();
    let mut primary_blob = String::new();
    let mut blob_spans: Vec<CombinedBlobSpan> = Vec::new();
    let mut seen_blobs: FxHashSet<String> = FxHashSet::default();
    let mut tiled_blobs: FxHashSet<String> = FxHashSet::default();

    for (atom_text, is_tile, blob_refs) in &items {
        if combined.len() >= MAX_INDEXED_BLOB_BYTES {
            break;
        }
        let mut covered = false;
        for bid in blob_refs {
            if combined.len() >= MAX_INDEXED_BLOB_BYTES {
                break;
            }
            let eng = engine_blob_id(bid);
            if eng.is_empty() {
                continue;
            }
            if primary_blob.is_empty() {
                primary_blob = bid.clone();
            }
            if seen_blobs.contains(eng) {
                if *is_tile || tiled_blobs.contains(eng) {
                    covered = true;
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
                    let lead_ws = blob_str.len().saturating_sub(blob_str.trim_start().len());
                    if let Some((cs, ce)) =
                        append_capped_doc(&mut combined, trimmed, MAX_INDEXED_BLOB_BYTES)
                    {
                        blob_spans.push(CombinedBlobSpan {
                            combined_start: cs,
                            combined_end: ce,
                            blob_id: bid.clone(),
                            blob_local_start: lead_ws,
                            blob_byte_len: blob_str.len(),
                        });
                    }
                    let probe_hit = atom_text.as_deref().is_some_and(|t| {
                        let tr = t.trim();
                        let pe = floor_char_boundary(tr, 64);
                        tr.get(..pe)
                            .is_some_and(|p| !p.is_empty() && trimmed.contains(p))
                    });
                    if *is_tile || probe_hit {
                        tiled_blobs.insert(eng.to_owned());
                        covered = true;
                    }
                }
            }
        }
        if !covered && let Some(ref text) = *atom_text {
            let _ = append_capped_doc(&mut combined, text, MAX_INDEXED_BLOB_BYTES);
        }
    }

    (combined.len() >= MIN_LONG_DOC_BYTES).then_some((primary_blob, combined, blob_spans))
}

pub(crate) fn expand_neighbor_turn_atoms(
    db: &NativeDb,
    seed_atoms: &[Atom],
    radius: u8,
    include_quarantined: bool,
    include_superseded: bool,
    redactor: &Redactor,
) -> Result<Vec<Atom>, StoreError> {
    let rad = usize::from(radius.min(MAX_NEIGHBOR_TURN_RADIUS));
    if rad == 0 || seed_atoms.is_empty() {
        return Ok(Vec::new());
    }
    let mut existing: BTreeSet<String> = seed_atoms.iter().map(|a| a.atom_id.clone()).collect();
    let mut by_space: std::collections::BTreeMap<&str, Vec<&Atom>> =
        std::collections::BTreeMap::new();
    for a in seed_atoms {
        by_space.entry(a.space_id.as_str()).or_default().push(a);
    }

    let mut neighbors = Vec::new();
    for (sp, seeds) in by_space {
        let found = db.with_space_soa(sp, |soa, ep| {
            let mut ordered: Vec<&Atom> = Vec::with_capacity(soa.len());
            for idx in 0..soa.len() {
                let Some(aid) = soa.atom_id_at(idx as u32) else {
                    continue;
                };
                let Some(atom) = ep.get_atom(aid) else {
                    continue;
                };
                let drop_q = atom.status == LifecycleState::Quarantine && !include_quarantined;
                let drop_s = matches!(
                    atom.status,
                    LifecycleState::Superseded | LifecycleState::Tombstone
                ) && !include_superseded;
                if !drop_q && !drop_s {
                    ordered.push(atom);
                }
            }
            ordered.sort_unstable_by(|a, b| {
                a.origin_seq
                    .cmp(&b.origin_seq)
                    .then_with(|| a.atom_id.cmp(&b.atom_id))
            });
            let mut picked = Vec::new();
            for seed in &seeds {
                let Some(pos) = ordered.iter().position(|a| a.atom_id == seed.atom_id) else {
                    continue;
                };
                let lo = pos.saturating_sub(rad);
                let hi = pos.saturating_add(rad).min(ordered.len().saturating_sub(1));
                for cand in ordered.get(lo..=hi).unwrap_or(&[]) {
                    if cand.atom_id != seed.atom_id {
                        picked.push((*cand).clone());
                    }
                }
            }
            picked
        })?;
        for cand in found {
            if existing.insert(cand.atom_id.clone()) {
                neighbors.push(egress_redact_atom(&cand, redactor));
            }
        }
    }
    Ok(neighbors)
}

pub(crate) fn resolve_doctree_section_deref(
    store: &NormaStore,
    space_id: Option<&str>,
    section_id: &str,
    byte_offset: usize,
    byte_limit: usize,
    redactor: &Redactor,
) -> Result<Option<BlobSlice>, StoreError> {
    let sec = section_id.trim();
    if sec.is_empty() {
        return Ok(None);
    }
    let sp = space_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let cap = if byte_limit == 0 {
        DOCTREE_L3_PLUS_L2_MAX_BYTES
    } else {
        byte_limit.min(MAX_DEREF_BYTES)
    };
    let Some(pyramid) = store.build_space_doctree_v3_pyramid(sp, 1_000) else {
        return Ok(None);
    };
    let low = sec.to_ascii_lowercase();
    let rendered = if low == "all_arcs" || low == "all" || low == "pyramid" {
        store
            .narrative_slice
            .render_doctree_all_arcs(&pyramid, DOCTREE_L3_PLUS_L2_MAX_BYTES)
    } else if low == "l3" || low == "synopsis" || low == "root" {
        pyramid.l3_synopsis.clone()
    } else if let Some(arc) = pyramid.l2_arcs.iter().find(|a| {
        a.chapter_id.eq_ignore_ascii_case(sec)
            || sec.ends_with(&a.chapter_id)
            || a.heading.eq_ignore_ascii_case(sec)
    }) {
        format!(
            "[L2 {} A{} \"{}\" @blob:{}[{}..{}]] ent=[{}]\n{}",
            arc.chapter_id,
            arc.act,
            arc.heading,
            arc.blob_id,
            arc.byte_start,
            arc.byte_end,
            arc.key_entities.join(","),
            arc.arc_sentences.join(" ")
        )
    } else {
        return Ok(None);
    };

    let redacted = redactor
        .scan_and_redact("deref.section", &rendered, RedactMode::Redact)
        .map_or(rendered, |o| o.sanitized);
    let total_bytes = redacted.len() as u64;
    let start = byte_offset.min(redacted.len());
    let mut adj_start = start;
    while adj_start < redacted.len() && !redacted.is_char_boundary(adj_start) {
        adj_start += 1;
    }
    let max_end = adj_start.saturating_add(cap).min(redacted.len());
    let adj_end = floor_char_boundary(&redacted, max_end);
    let sliced = redacted.get(adj_start..adj_end).unwrap_or("").to_owned();
    let truncated = adj_end < redacted.len();
    let byte_len = sliced.len();
    let meta = BlobMeta {
        blob_id: format!("section:{sp}:{sec}"),
        kind: BlobKind::TextUtf8,
        byte_len: total_bytes,
        est_tokens: estimate_tokens(&sliced).max(1),
        ref_count: 1,
        created_seq: 0,
        hint: format!("doctree_v3:{sec}"),
        created_at_ms: 0,
    };
    Ok(Some(BlobSlice {
        meta,
        byte_offset: adj_start,
        byte_len,
        total_bytes,
        truncated,
        data: sliced.as_bytes().to_vec(),
        text_utf8: Some(sliced),
    }))
}

impl NormaStore {
    pub fn build_space_doctree_v3_pyramid(
        &self,
        space_id: &str,
        l3_budget_tokens: u32,
    ) -> Option<DocTreeV3Pyramid> {
        if !self.narrative_slice_config().is_doctree_v3_active() {
            return None;
        }
        let (blob_id, combined, blob_spans) = gather_space_long_document(self, space_id)?;
        let mut pyramid = self.narrative_slice.build_doctree_v3_pyramid(
            space_id,
            &blob_id,
            &combined,
            l3_budget_tokens,
        );
        if !blob_spans.is_empty() {
            remap_pyramid_blob_spans(&mut pyramid, &blob_spans);
            pyramid.l3_plus_l2_bytes = self
                .narrative_slice
                .render_doctree_all_arcs(&pyramid, DOCTREE_L3_PLUS_L2_MAX_BYTES)
                .len();
        }
        Some(pyramid)
    }

    pub fn collect_space_doctree_outline(
        &self,
        space_id: &str,
        max_entries: usize,
    ) -> Vec<DocTreeOutlineEntry> {
        if max_entries == 0 {
            return Vec::new();
        }
        let Some(pyramid) = self.build_space_doctree_v3_pyramid(space_id, 600) else {
            return Vec::new();
        };
        pyramid
            .l2_arcs
            .into_iter()
            .take(max_entries)
            .map(|a| DocTreeOutlineEntry {
                chapter_id: a.chapter_id,
                heading: a.heading,
                act: a.act,
                key_entities: a.key_entities,
                blob_id: a.blob_id,
                byte_start: a.byte_start,
                byte_end: a.byte_end,
            })
            .collect()
    }

    pub fn collect_neighbor_turn_clauses(
        &self,
        space_id: &str,
        seed_atom_ids: &[String],
        radius: u8,
        max_clauses: usize,
    ) -> Vec<(String, String)> {
        let rad = usize::from(radius.min(MAX_NEIGHBOR_TURN_RADIUS));
        if rad == 0 || seed_atom_ids.is_empty() || max_clauses == 0 {
            return Vec::new();
        }
        let redactor = Redactor::global();
        let found = self.db.with_space_soa(space_id, |soa, ep| {
            let mut ordered: Vec<&Atom> = Vec::with_capacity(soa.len());
            for idx in 0..soa.len() {
                if (soa.flag(idx) & SOA_FLAG_ACTIVE) == 0 {
                    continue;
                }
                if let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid)) {
                    ordered.push(atom);
                }
            }
            ordered.sort_unstable_by(|a, b| {
                a.origin_seq
                    .cmp(&b.origin_seq)
                    .then_with(|| a.atom_id.cmp(&b.atom_id))
            });
            let mut seed_positions: Vec<usize> = Vec::with_capacity(seed_atom_ids.len());
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for seed_id in seed_atom_ids {
                if let Some(pos) = ordered.iter().position(|a| {
                    a.atom_id == *seed_id
                        || (seed_id.len() >= 6 && a.atom_id.starts_with(seed_id.as_str()))
                }) && let Some(seed_atom) = ordered.get(pos)
                    && seen.insert(seed_atom.atom_id.clone())
                {
                    seed_positions.push(pos);
                }
            }
            let mut out: Vec<(String, String)> = Vec::new();
            for pos in seed_positions {
                if out.len() >= max_clauses {
                    break;
                }
                for dist in 1..=rad {
                    for cand_idx in [pos.checked_sub(dist), pos.checked_add(dist)]
                        .into_iter()
                        .flatten()
                    {
                        if out.len() >= max_clauses {
                            break;
                        }
                        if let Some(atom) = ordered.get(cand_idx)
                            && seen.insert(atom.atom_id.clone())
                        {
                            let clean = egress_redact_atom(atom, redactor);
                            let clause = format_atom_clause(&clean);
                            out.push((clean.atom_id, clause));
                        }
                    }
                }
            }
            out
        });
        found.unwrap_or_default()
    }
}

impl ToJson for DerefRequest {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("atom_ids".into(), self.atom_ids.to_json());
        m.insert("blob_ids".into(), self.blob_ids.to_json());
        m.insert("byte_offset".into(), self.byte_offset.to_json());
        m.insert("byte_limit".into(), self.byte_limit.to_json());
        m.insert(
            "include_quarantined".into(),
            self.include_quarantined.to_json(),
        );
        m.insert(
            "include_superseded".into(),
            self.include_superseded.to_json(),
        );
        m.insert(
            "include_provenance".into(),
            self.include_provenance.to_json(),
        );
        if self.neighbor_turn_radius > 0 {
            m.insert(
                "neighbor_turn_radius".into(),
                self.neighbor_turn_radius.to_json(),
            );
        }
        if let Some(ref sec) = self.section_id {
            m.insert("section_id".into(), sec.to_json());
        }
        JsonValue::Object(m)
    }
}

impl FromJson for DerefRequest {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "DerefRequest")?;
        Ok(Self {
            space_id: opt_field(m, "space_id", "DerefRequest")?,
            atom_ids: def_field(m, "atom_ids", "DerefRequest")?,
            blob_ids: def_field(m, "blob_ids", "DerefRequest")?,
            byte_offset: def_field(m, "byte_offset", "DerefRequest")?,
            byte_limit: def_field(m, "byte_limit", "DerefRequest")?,
            include_quarantined: def_field(m, "include_quarantined", "DerefRequest")?,
            include_superseded: def_field(m, "include_superseded", "DerefRequest")?,
            include_provenance: def_field(m, "include_provenance", "DerefRequest")?,
            neighbor_turn_radius: def_field(m, "neighbor_turn_radius", "DerefRequest")?,
            section_id: opt_field(m, "section_id", "DerefRequest")?,
        })
    }
}
