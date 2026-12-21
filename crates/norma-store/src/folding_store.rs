use norma_core::{
    Atom, AtomKind, AtomValue, BlobKind, Cardinality, DEFAULT_SYNOPSIS_MAX_TOKENS,
    LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS, MAX_ATOM_TOKENS, MICRO_ATOM_MAX_TOKENS,
    MICRO_ATOM_MIN_TOKENS, ScopeKey, StructuralFoldIndex, WitnessKind, bm25_search_tiles,
    build_hierarchical_synopsis, estimate_tokens, extract_subjects, fold_long_document,
    format_atom_clause, ingest_policy, render_fold_map_summary, render_fold_skeleton_line,
    slice_text_micro_atoms, tile_document_lossless,
};
use norma_ingest::extract::truncate_chars_boundary;
use norma_ingest::format_doctree::{
    doctree_doc_key, doctree_inline, doctree_node_subject, format_doctree_node_path,
    format_doctree_root_summary, format_doctree_skeleton_parts, format_doctree_span_suffix,
};
use norma_ingest::{DocFormat, DocNodeKind, DocTreeDocument, detect_doc_format, parse_document};

use crate::bulk::{BulkAtomInput, BulkIngestItem};
use crate::ops::{AssertRequest, MAX_DEREF_BYTES, PutBlobRequest};
use crate::projection::{engine_blob_id, mint_ulid, strip_handle_prefix};
use crate::{NormaStore, StoreError};

const DEFAULT_MAX_SECTION_BYTES: usize = 4_096;
const MAX_FOLDED_SECTIONS: usize = 64;
const MAX_SECTION_ENTITIES: usize = 4;
const SYNOPSIS_MIN_CHARS: usize = 2_000;
const MAX_DOCTREE_NODES_STORED: usize = 512;
const DOCTREE_TOKEN_MARGIN: u32 = 8;

#[derive(Clone, Debug)]
pub struct FoldedDocumentRequest {
    pub space_id: String,
    pub doc_id: String,
    pub scope: ScopeKey,
    pub content: String,
    pub max_section_bytes: usize,
    pub witness_kind: WitnessKind,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct FoldedDocumentResponse {
    pub blob_id: String,
    pub map_atom_id: String,
    pub section_atom_ids: Vec<String>,
    pub fold_index: StructuralFoldIndex,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NarrativeTileHit {
    pub tile_index: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    pub score: f32,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct LosslessMicroAtomRequest {
    pub space_id: String,
    pub subject: String,
    pub slot_prefix: String,
    pub scope: ScopeKey,
    pub content: String,
    pub witness_kind: WitnessKind,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LosslessMicroAtomResponse {
    pub blob_id: String,
    pub atom_ids: Vec<String>,
    pub slice_count: usize,
    pub total_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobWindowSlice {
    pub blob_id: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub total_bytes: u64,
    pub truncated: bool,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct DocTreeIngestRequest {
    pub space_id: String,
    pub doc_id: Option<String>,
    pub title: String,
    pub format: Option<DocFormat>,
    pub bytes: Vec<u8>,
    pub scope: ScopeKey,
    pub witness_kind: WitnessKind,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct DocTreeIngestResponse {
    pub doc: DocTreeDocument,
    pub blob_id: String,
    pub root_atom_id: String,
    pub skeleton_atom_ids: Vec<String>,
    pub leaf_atom_ids: Vec<String>,
    pub edge_count: usize,
}

pub(crate) fn probe_atom_tokens(
    space_id: &str,
    scope: &ScopeKey,
    kind: &AtomKind,
    witness: WitnessKind,
    deref_blobs: Vec<String>,
) -> u32 {
    let (tier, status, credit) = ingest_policy(witness);
    let probe = Atom {
        atom_id: "000000000000000000000000".into(),
        space_id: space_id.to_owned(),
        revision: 1,
        scope: scope.clone(),
        kind: kind.clone(),
        slot_key: None,
        subjects: extract_subjects(kind),
        body_hash: String::new(),
        tier,
        status,
        origin_seq: 1,
        verified_seq: None,
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit,
        token_len: 1,
        deref_blobs,
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    estimate_tokens(&format_atom_clause(&probe))
}

#[allow(clippy::too_many_arguments)]
fn build_budgeted_doctree_value(
    space_id: &str,
    scope: &ScopeKey,
    witness: WitnessKind,
    subject: &str,
    slot: &str,
    prefix: &str,
    body_text: &str,
    suffix: &str,
    parent_subj: &str,
    doc_key: &str,
    blob_id: &str,
) -> AtomValue {
    let make_val = |lit: String| {
        if parent_subj == doc_key {
            AtomValue::Tuple(vec![
                AtomValue::Literal(lit),
                AtomValue::Sym(parent_subj.to_owned()),
            ])
        } else {
            AtomValue::Tuple(vec![
                AtomValue::Literal(lit),
                AtomValue::Sym(parent_subj.to_owned()),
                AtomValue::Sym(doc_key.to_owned()),
            ])
        }
    };
    let fits = |val: &AtomValue| {
        let kind = AtomKind::State {
            subject: subject.to_owned(),
            slot: slot.to_owned(),
            cardinality: Cardinality::Single,
            value: val.clone(),
        };
        probe_atom_tokens(space_id, scope, &kind, witness, vec![blob_id.to_owned()])
            <= u32::from(MAX_ATOM_TOKENS)
    };
    let full_val = make_val(format!("{prefix}{body_text}{suffix}"));
    if fits(&full_val) {
        return full_val;
    }
    let (mut lo, mut hi) = (0usize, body_text.chars().count());
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let cand = make_val(format!(
            "{prefix}{}{suffix}",
            truncate_chars_boundary(body_text, mid)
        ));
        if fits(&cand) {
            lo = mid;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    let cand = make_val(format!(
        "{prefix}{}{suffix}",
        truncate_chars_boundary(body_text, lo)
    ));
    if fits(&cand) {
        cand
    } else {
        make_val(truncate_chars_boundary(&format!("{prefix}{suffix}"), 160).to_owned())
    }
}

fn build_section_value(
    space_id: &str,
    scope: &ScopeKey,
    witness: WitnessKind,
    subject: &str,
    slot: &str,
    skeleton: String,
    entities: &[String],
) -> AtomValue {
    let selected: Vec<&String> = entities.iter().take(MAX_SECTION_ENTITIES).collect();
    if selected.is_empty() {
        return AtomValue::Literal(skeleton);
    }
    let mut tuple_items = Vec::with_capacity(1 + selected.len());
    tuple_items.push(AtomValue::Literal(skeleton.clone()));
    for entity in selected {
        tuple_items.push(AtomValue::Sym(entity.clone()));
    }
    let tuple_val = AtomValue::Tuple(tuple_items);
    let candidate_kind = AtomKind::State {
        subject: subject.to_owned(),
        slot: slot.to_owned(),
        cardinality: Cardinality::Single,
        value: tuple_val.clone(),
    };
    if probe_atom_tokens(space_id, scope, &candidate_kind, witness, Vec::new())
        <= u32::from(MAX_ATOM_TOKENS)
    {
        tuple_val
    } else {
        AtomValue::Literal(skeleton)
    }
}

impl NormaStore {
    pub fn assert_folded_document(
        &self,
        req: FoldedDocumentRequest,
    ) -> Result<FoldedDocumentResponse, StoreError> {
        let space_id = req.space_id.trim();
        if space_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "space_id must be non-empty".into(),
            ));
        }
        let doc_id = req.doc_id.trim();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must be non-empty".into()));
        }
        let max_sec = if req.max_section_bytes == 0 {
            DEFAULT_MAX_SECTION_BYTES
        } else {
            req.max_section_bytes
        };

        let meta = self.put_blob(PutBlobRequest {
            space_id: space_id.to_owned(),
            kind: BlobKind::TextUtf8,
            hint: format!("folded:{doc_id}"),
            data: req.content.as_bytes().to_vec(),
            actor_harness: req.actor_harness.clone(),
            actor_agent: req.actor_agent.clone(),
            session_id: req.session_id.clone(),
            now_ms: req.now_ms,
        })?;

        if req.content.chars().count() >= SYNOPSIS_MIN_CHARS {
            let syn =
                build_hierarchical_synopsis(doc_id, &req.content, DEFAULT_SYNOPSIS_MAX_TOKENS);
            let _ = self.db.upsert_space_synopsis(space_id, syn);
        }

        let fold_index = fold_long_document(doc_id, &req.content, max_sec);
        let subject = format!("doc:{doc_id}");
        let evidence_ref = format!("blob:{}", meta.blob_id);

        let make_assert = |kind: AtomKind| {
            let mut a = AssertRequest::new(
                space_id.to_owned(),
                req.scope.clone(),
                kind,
                req.witness_kind,
            );
            a.session_id = req.session_id.clone();
            a.actor_harness = req.actor_harness.clone();
            a.actor_agent = req.actor_agent.clone();
            a.deref_blobs = vec![meta.blob_id.clone()];
            a.now_ms = req.now_ms;
            a.evidence_ref = evidence_ref.clone();
            a
        };
        let map_resp = self.assert_atom(make_assert(AtomKind::State {
            subject: subject.clone(),
            slot: "fold_map".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(render_fold_map_summary(&fold_index, &meta.blob_id)),
        }))?;

        let mut section_atom_ids =
            Vec::with_capacity(fold_index.sections.len().min(MAX_FOLDED_SECTIONS));
        for section in fold_index.sections.iter().take(MAX_FOLDED_SECTIONS) {
            let slot = format!("fold_sec_{:03}", section.section_index);
            let skeleton = render_fold_skeleton_line(section, &meta.blob_id);
            let value = build_section_value(
                space_id,
                &req.scope,
                req.witness_kind,
                &subject,
                &slot,
                skeleton,
                &section.entities,
            );
            let section_resp = self.assert_atom(make_assert(AtomKind::State {
                subject: subject.clone(),
                slot,
                cardinality: Cardinality::Single,
                value,
            }))?;
            section_atom_ids.push(section_resp.atom.atom_id);
        }

        Ok(FoldedDocumentResponse {
            blob_id: meta.blob_id,
            map_atom_id: map_resp.atom.atom_id,
            section_atom_ids,
            fold_index,
        })
    }

    pub fn search_folded_document_tiles(
        &self,
        _space_id: &str,
        blob_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<NarrativeTileHit>, StoreError> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let cleaned = strip_handle_prefix(blob_id, "@blob:");
        if cleaned.is_empty() {
            return Err(StoreError::InvalidInput("blob_id must be non-empty".into()));
        }
        let resolved = crate::derived_cache::resolve_blob_id_via_db(&self.db, cleaned);
        let eng = engine_blob_id(&resolved);
        let Some(raw_bytes) = self.db.get_blob(None, eng)? else {
            return Err(StoreError::NotFound {
                entity: "blob",
                id: resolved,
            });
        };
        let text = String::from_utf8_lossy(&raw_bytes);
        let tiles = tile_document_lossless(&text, LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS);
        let hits = bm25_search_tiles(&tiles, query, limit);
        Ok(hits
            .into_iter()
            .filter_map(|(tile_idx, score)| {
                let tile = tiles.get(tile_idx as usize)?;
                Some(NarrativeTileHit {
                    tile_index: tile.tile_index as usize,
                    byte_start: tile.byte_start,
                    byte_end: tile.byte_end,
                    score: score as f32,
                    text: text
                        .get(tile.byte_start..tile.byte_end)
                        .map(str::to_owned)
                        .unwrap_or_else(|| tile.excerpt.clone()),
                })
            })
            .collect())
    }

    pub fn assert_lossless_micro_atoms(
        &self,
        req: LosslessMicroAtomRequest,
    ) -> Result<LosslessMicroAtomResponse, StoreError> {
        let space_id = req.space_id.trim();
        let subject = req.subject.trim();
        let slot_prefix = req.slot_prefix.trim();
        if space_id.is_empty() || subject.is_empty() || slot_prefix.is_empty() {
            return Err(StoreError::InvalidInput(
                "space_id, subject, and slot_prefix must be non-empty".into(),
            ));
        }
        let meta = self.put_blob(PutBlobRequest {
            space_id: space_id.to_owned(),
            kind: BlobKind::TextUtf8,
            hint: format!("micro:{subject}.{slot_prefix}"),
            data: req.content.as_bytes().to_vec(),
            actor_harness: req.actor_harness.clone(),
            actor_agent: req.actor_agent.clone(),
            session_id: req.session_id.clone(),
            now_ms: req.now_ms,
        })?;
        if req.content.chars().count() >= SYNOPSIS_MIN_CHARS {
            let syn = build_hierarchical_synopsis(
                &format!("{subject}.{slot_prefix}"),
                &req.content,
                DEFAULT_SYNOPSIS_MAX_TOKENS,
            );
            let _ = self.db.upsert_space_synopsis(space_id, syn);
        }
        let probe_kind = AtomKind::State {
            subject: subject.to_owned(),
            slot: format!("{slot_prefix}_000"),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(String::new()),
        };
        let overhead = probe_atom_tokens(
            space_id,
            &req.scope,
            &probe_kind,
            req.witness_kind,
            vec![meta.blob_id.clone()],
        )
        .saturating_add(4);
        let max_slice_tok = u32::from(MICRO_ATOM_MAX_TOKENS)
            .saturating_sub(overhead)
            .max(32);
        let max_slice_u16 = u16::try_from(max_slice_tok).unwrap_or(MICRO_ATOM_MAX_TOKENS);
        let min_slice_u16 = MICRO_ATOM_MIN_TOKENS.min(max_slice_u16.saturating_sub(24).max(16));
        let slices = slice_text_micro_atoms(&req.content, min_slice_u16, max_slice_u16);
        if slices.is_empty() {
            let _ = self.sweep_unreferenced_blob(&meta.blob_id);
            return Err(StoreError::InvalidInput("content must be non-empty".into()));
        }

        let evidence_ref = format!("blob:{}", meta.blob_id);
        let mut atom_ids = Vec::with_capacity(slices.len());
        for slice in &slices {
            let slot = format!("{slot_prefix}_{:03}", slice.slice_index);
            let mut a_req = AssertRequest::new(
                space_id.to_owned(),
                req.scope.clone(),
                AtomKind::State {
                    subject: subject.to_owned(),
                    slot,
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(slice.text.clone()),
                },
                req.witness_kind,
            );
            a_req.session_id = req.session_id.clone();
            a_req.actor_harness = req.actor_harness.clone();
            a_req.actor_agent = req.actor_agent.clone();
            a_req.deref_blobs = vec![meta.blob_id.clone()];
            a_req.now_ms = req.now_ms;
            a_req.evidence_ref = evidence_ref.clone();
            match self.assert_atom(a_req) {
                Ok(resp) => atom_ids.push(resp.atom.atom_id),
                Err(err) => {
                    if atom_ids.is_empty() {
                        let _ = self.sweep_unreferenced_blob(&meta.blob_id);
                    }
                    return Err(err);
                }
            }
        }
        Ok(LosslessMicroAtomResponse {
            blob_id: meta.blob_id,
            slice_count: atom_ids.len(),
            atom_ids,
            total_bytes: req.content.len(),
        })
    }

    pub fn read_blob_window(
        &self,
        blob_id: &str,
        center_byte: usize,
        window_bytes: usize,
    ) -> Result<BlobWindowSlice, StoreError> {
        let cap = if window_bytes == 0 {
            4_096
        } else {
            window_bytes.min(MAX_DEREF_BYTES)
        };
        let start = center_byte.saturating_sub(cap / 2);
        let slice = self.get_blob_slice(blob_id, start, cap)?;
        let byte_end = slice.byte_offset.saturating_add(slice.byte_len);
        let text = slice
            .text_utf8
            .unwrap_or_else(|| String::from_utf8_lossy(&slice.data).into_owned());
        Ok(BlobWindowSlice {
            blob_id: slice.meta.blob_id,
            byte_start: slice.byte_offset,
            byte_end,
            total_bytes: slice.total_bytes,
            truncated: slice.truncated,
            text,
        })
    }

    pub fn ingest_doctree_document(
        &self,
        req: DocTreeIngestRequest,
    ) -> Result<DocTreeIngestResponse, StoreError> {
        let space_id = req.space_id.trim();
        if space_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "space_id must be non-empty".into(),
            ));
        }
        let format = req
            .format
            .unwrap_or_else(|| detect_doc_format(&req.title, &req.bytes));
        let doc = parse_document(req.doc_id.as_deref(), &req.title, format, &req.bytes)
            .map_err(|e| StoreError::InvalidInput(format!("doctree parse failed: {e}")))?;

        let blob_kind = match format {
            DocFormat::CodeRust | DocFormat::CodePython | DocFormat::CodeTypeScript => {
                BlobKind::CodeSlice
            }
            _ => BlobKind::TextUtf8,
        };
        let meta = self.put_blob(PutBlobRequest {
            space_id: space_id.to_owned(),
            kind: blob_kind,
            hint: format!("doctree:{}", doc.doc_id),
            data: req.bytes.clone(),
            actor_harness: req.actor_harness.clone(),
            actor_agent: req.actor_agent.clone(),
            session_id: req.session_id.clone(),
            now_ms: req.now_ms,
        })?;
        if let Ok(utf8_text) = std::str::from_utf8(&req.bytes)
            && utf8_text.chars().count() >= SYNOPSIS_MIN_CHARS
        {
            let syn =
                build_hierarchical_synopsis(&doc.doc_id, utf8_text, DEFAULT_SYNOPSIS_MAX_TOKENS);
            let _ = self.db.upsert_space_synopsis(space_id, syn);
        }

        let doc_key = doctree_doc_key(&doc.doc_id);
        let evidence_ref = format!("blob:{}", meta.blob_id);
        let make_item = |aid: String, kind: AtomKind| {
            let mut inp = BulkAtomInput::new(
                space_id.to_owned(),
                req.scope.clone(),
                kind,
                req.witness_kind,
            );
            inp.custom_atom_id = Some(aid);
            inp.evidence_ref = evidence_ref.clone();
            inp.actor_harness = req.actor_harness.clone();
            inp.actor_agent = req.actor_agent.clone();
            inp.session_id = req.session_id.clone();
            inp.deref_blobs = vec![meta.blob_id.clone()];
            inp.now_ms = req.now_ms;
            BulkIngestItem::Atom(Box::new(inp))
        };

        let mut items: Vec<BulkIngestItem> = Vec::with_capacity(doc.nodes.len() * 2);
        let root_atom_id = mint_ulid();
        items.push(make_item(
            root_atom_id.clone(),
            AtomKind::State {
                subject: doc_key.clone(),
                slot: "doctree_root".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format_doctree_root_summary(&doc, &meta.blob_id)),
            },
        ));

        let (mut skeleton_atom_ids, mut leaf_atom_ids, mut edge_count) =
            (Vec::new(), Vec::new(), 0usize);
        let mut push_state = |subject: String, slot: String, value: AtomValue| {
            let aid = mint_ulid();
            items.push(make_item(
                aid.clone(),
                AtomKind::State {
                    subject,
                    slot,
                    cardinality: Cardinality::Single,
                    value,
                },
            ));
            aid
        };

        let build_val =
            |subj: &str, slot: &str, prefix: &str, body: &str, suffix: &str, parent: &str| {
                build_budgeted_doctree_value(
                    space_id,
                    &req.scope,
                    req.witness_kind,
                    subj,
                    slot,
                    prefix,
                    body,
                    suffix,
                    parent,
                    &doc_key,
                    &meta.blob_id,
                )
            };

        for node in doc.nodes.iter().skip(1).take(MAX_DOCTREE_NODES_STORED) {
            let span_suffix = format_doctree_span_suffix(node, &meta.blob_id);
            let path_clean = format_doctree_node_path(&doc.title, node);
            let pid = node.parent_id.unwrap_or(0);
            let parent_subj = doctree_node_subject(&doc_key, pid);
            let is_skeleton = matches!(node.kind, DocNodeKind::Section | DocNodeKind::SubSection);
            if is_skeleton {
                let subj = doctree_node_subject(&doc_key, node.node_id);
                let (slot, prefix, syn_body, meta_tail) =
                    format_doctree_skeleton_parts(node, &path_clean, &span_suffix);
                let value = build_val(&subj, &slot, &prefix, &syn_body, &meta_tail, &parent_subj);
                skeleton_atom_ids.push(push_state(subj, slot, value));
                edge_count += 1;
            }

            let leaf_raw = if !node.body.trim().is_empty() {
                node.body.as_str()
            } else if !is_skeleton && !node.heading.trim().is_empty() {
                node.heading.as_str()
            } else {
                ""
            };
            if leaf_raw.is_empty() {
                continue;
            }
            let leaf_parent_id = if is_skeleton { node.node_id } else { pid };
            let leaf_parent_subj = doctree_node_subject(&doc_key, leaf_parent_id);
            let leaf_prefix = format!(
                "[DT:leaf#{} p=#{leaf_parent_id}] path=\"{path_clean}\" | ",
                node.node_id
            );
            let probe_subj = format!("{doc_key}#n{}:l00", node.node_id);
            let probe_slot = format!("dt_leaf_{:04}_p00", node.node_id);
            let probe_val = build_val(
                &probe_subj,
                &probe_slot,
                &leaf_prefix,
                "",
                &span_suffix,
                &leaf_parent_subj,
            );
            let overhead = probe_atom_tokens(
                space_id,
                &req.scope,
                &AtomKind::State {
                    subject: probe_subj,
                    slot: probe_slot,
                    cardinality: Cardinality::Single,
                    value: probe_val,
                },
                req.witness_kind,
                vec![meta.blob_id.clone()],
            )
            .saturating_add(DOCTREE_TOKEN_MARGIN);
            let max_u16 =
                u16::try_from(u32::from(MAX_ATOM_TOKENS).saturating_sub(overhead).max(32))
                    .unwrap_or(128);
            for (p_idx, slice) in slice_text_micro_atoms(leaf_raw, (max_u16 / 2).max(24), max_u16)
                .into_iter()
                .take(16)
                .enumerate()
            {
                let subj = format!("{doc_key}#n{}:l{p_idx:02}", node.node_id);
                let slot = format!("dt_leaf_{:04}_p{p_idx:02}", node.node_id);
                let value = build_val(
                    &subj,
                    &slot,
                    &leaf_prefix,
                    &doctree_inline(&slice.text),
                    &span_suffix,
                    &leaf_parent_subj,
                );
                leaf_atom_ids.push(push_state(subj, slot, value));
                edge_count += 1;
            }
        }

        self.ingest_batch(items)?;
        Ok(DocTreeIngestResponse {
            doc,
            blob_id: meta.blob_id,
            root_atom_id,
            skeleton_atom_ids,
            leaf_atom_ids,
            edge_count,
        })
    }
}
