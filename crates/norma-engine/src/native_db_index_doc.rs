use norma_core::bitemporal_engine::{
    BitemporalAblationConfig, BitemporalFactEngine, DefaultBitemporalEngine,
};
use norma_core::compiler::{
    expand_interval_to_iso_tokens, extract_all_dates_with_anchor, iso_to_epoch_day,
};
use norma_core::coref_stack::SalienceStack;
use norma_core::fxhash::FxHashMap;
use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, EpistemicTier, LifecycleState, format_atom_clause,
};

use crate::bitemporal::{BitemporalBounds, EavAssertionInput};
use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::graph_recall::{
    FIELD_ATTACHMENT_META, FIELD_BODY, FIELD_ENTITY, FIELD_INHERITED_ENTITY, FIELD_NUMBER_UNIT,
    FIELD_SLOT_CANONICAL, FIELD_TEMPORAL_ISO, FIELD_TITLE, NativeGraphRecall,
};
use crate::hyperedge::{EDGE_FLAG_LIVE, HyperEdgeRecord};
use crate::relation_state::LatestRelationValue;
use crate::sym_table::SymId;

const MAX_ENTITY_NEIGHBORS: usize = 16;
const DEFAULT_ENTITY_EDGE_WEIGHT_Q16: u16 = 52_428;

pub(super) struct IndexScratch {
    pub(super) title: String,
    pub(super) scope_text: String,
    pub(super) entity_blob: String,
    pub(super) inherited_blob: String,
    pub(super) temporal_blob: String,
    pub(super) slot_blob: String,
    pub(super) attachment_blob: String,
    pub(super) number_blob: String,
    pub(super) fmt_buf: String,
    pub(super) entities: Vec<String>,
    pub(super) salience: SalienceStack,
    pub(super) last_session: String,
    pub(super) session_turn_idx: u32,
}

impl IndexScratch {
    pub(super) fn new() -> Self {
        Self {
            title: String::with_capacity(64),
            scope_text: String::with_capacity(64),
            entity_blob: String::with_capacity(128),
            inherited_blob: String::with_capacity(64),
            temporal_blob: String::with_capacity(64),
            slot_blob: String::with_capacity(64),
            attachment_blob: String::with_capacity(64),
            number_blob: String::with_capacity(32),
            fmt_buf: String::with_capacity(64),
            entities: Vec::with_capacity(8),
            salience: SalienceStack::new(),
            last_session: String::new(),
            session_turn_idx: 0,
        }
    }
}

fn push_spaced(buf: &mut String, piece: &str) {
    let t = piece.trim();
    if t.is_empty() {
        return;
    }
    if !buf.is_empty() {
        buf.push(' ');
    }
    buf.push_str(t);
}

fn extract_numbers_into(text: &str, out: &mut String) {
    for raw in text.split_whitespace() {
        if !(raw.starts_with('$') || raw.starts_with('€') || raw.starts_with('£')) {
            continue;
        }
        let cleaned =
            raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ',' && c != '.');
        let digits = cleaned.replace(',', "");
        if !digits.is_empty() && digits.len() <= 12 && digits.bytes().any(|b| b.is_ascii_digit()) {
            push_spaced(out, &digits);
        }
    }
}

struct V3IndexCtx<'a> {
    doc_id: u32,
    atom: &'a Atom,
    session_id: &'a str,
    tx_seq: u64,
    is_active: bool,
    cfg: BitemporalAblationConfig,
}

fn strip_wire_header(clause: &str) -> &str {
    if clause.starts_with('[')
        && let Some(pos) = clause.find("] ")
        && pos <= 48
    {
        return clause.get(pos + 2..).unwrap_or(clause);
    }
    clause
}

fn body_len_without_header(raw_val: &str) -> usize {
    let trimmed = raw_val.trim_start();
    if trimmed.starts_with('[')
        && let Some(end) = trimmed.find(']')
        && end < 160
    {
        return trimmed.get(end + 1..).unwrap_or("").trim().len();
    }
    trimmed.len()
}

fn populate_v3_fields_and_bitemporal(
    ctx: &V3IndexCtx<'_>,
    recall: &mut NativeGraphRecall,
    sc: &mut IndexScratch,
) {
    sc.inherited_blob.clear();
    sc.temporal_blob.clear();
    sc.slot_blob.clear();
    sc.attachment_blob.clear();
    sc.number_blob.clear();

    for a in &ctx.atom.anchors {
        if let Anchor::ProbeHash { probe_key, .. } = a
            && let Some(rest) = probe_key.trim().strip_prefix("att:")
        {
            push_spaced(&mut sc.attachment_blob, rest);
        }
    }
    for s in &ctx.atom.subjects {
        let trimmed = s.trim();
        if let Some(rest) = trimmed.strip_prefix("inh:") {
            push_spaced(&mut sc.inherited_blob, rest);
        } else if let Some(rest) = trimmed.strip_prefix("att:") {
            push_spaced(&mut sc.attachment_blob, rest);
        } else if let Some(rest) = trimmed.strip_prefix("tiso:") {
            push_spaced(&mut sc.temporal_blob, rest);
        } else if let Some(rest) = trimmed.strip_prefix("eav:") {
            push_spaced(&mut sc.slot_blob, rest);
        }
    }

    let cfg = ctx.cfg;
    if !cfg.enabled {
        return;
    }
    let engine = DefaultBitemporalEngine::new(cfg);

    if let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = &ctx.atom.kind
    {
        if subject.starts_with("eav:") || slot.starts_with("eav:") {
            push_spaced(&mut sc.slot_blob, subject);
            push_spaced(&mut sc.slot_blob, slot);
        }
        if let Some(raw_val) = extract_value_string(value) {
            extract_numbers_into(&raw_val, &mut sc.number_blob);
            if !raw_val.contains(' ') && raw_val.is_ascii() {
                return;
            }

            if cfg.coref_stack && ctx.is_active && raw_val.len() >= 8 {
                if sc.last_session != ctx.session_id {
                    sc.last_session.clear();
                    sc.last_session.push_str(ctx.session_id);
                    sc.salience = SalienceStack::new();
                    sc.session_turn_idx = 0;
                }
                let inherited =
                    engine.resolve_coref(&mut sc.salience, sc.session_turn_idx, &raw_val);
                sc.session_turn_idx = sc.session_turn_idx.saturating_add(1);
                if raw_val.len() <= 320 {
                    for ent in inherited.into_iter().take(2) {
                        push_spaced(&mut sc.inherited_blob, &ent);
                    }
                }
            }

            let header_iso = extract_all_dates_with_anchor(&raw_val, None)
                .into_iter()
                .next();
            let header_day = header_iso
                .as_deref()
                .and_then(iso_to_epoch_day)
                .unwrap_or_else(|| i32::try_from(ctx.atom.updated_at_ms / 86_400_000).unwrap_or(0));

            if cfg.temporal_fsm {
                let intervals = engine.compile_temporal_intervals(&raw_val, header_iso.as_deref());
                let mut min_day = header_day;
                let mut max_end = header_day.saturating_add(1);
                for iv in &intervals {
                    min_day = min_day.min(iv.start_epoch_day);
                    max_end = max_end.max(iv.end_epoch_day);
                    if iv.anchor_day != header_day {
                        for tok in expand_interval_to_iso_tokens(iv).into_iter().take(2) {
                            push_spaced(&mut sc.temporal_blob, &tok);
                        }
                    }
                }
                if cfg.bitemporal_tree {
                    if ctx.is_active {
                        if intervals.is_empty() {
                            recall.bitemporal.insert_or_update(BitemporalBounds::active(
                                ctx.doc_id, header_day, ctx.tx_seq,
                            ));
                        } else {
                            recall.bitemporal.insert_or_update(BitemporalBounds::event(
                                ctx.doc_id,
                                min_day,
                                max_end.max(min_day.saturating_add(1)),
                                ctx.tx_seq,
                            ));
                        }
                    } else {
                        recall
                            .bitemporal
                            .supersede_doc(ctx.doc_id, header_day, ctx.tx_seq);
                    }
                }
            }

            if cfg.eav_supersession && ctx.is_active && raw_val.len() >= 12 {
                let role = if subject.ends_with(":assistant") {
                    "assistant"
                } else {
                    "user"
                };
                let body_len = body_len_without_header(&raw_val);
                for fact in engine.extract_eav(&raw_val, role, Some(header_day)) {
                    let span_len =
                        usize::from(fact.byte_end).saturating_sub(usize::from(fact.byte_start));
                    let full_turn_span = span_len.saturating_add(4) >= body_len;
                    recall.bitemporal.record_eav_assertion(EavAssertionInput {
                        canonical_subject: fact.canonical_subject,
                        canonical_slot: fact.slot,
                        scope: ctx.atom.scope.clone(),
                        value: fact.value,
                        source_turn_doc_id: ctx.doc_id,
                        byte_start: fact.byte_start,
                        byte_end: fact.byte_end,
                        full_turn_span,
                        valid_from_day: fact.valid_from_day.unwrap_or(header_day),
                        tx_seq: ctx.tx_seq,
                        is_user_background: fact.is_user_background,
                    });
                }
            }
        }
    } else if !ctx.is_active && cfg.bitemporal_tree {
        let day = i32::try_from(ctx.atom.updated_at_ms / 86_400_000).unwrap_or(0);
        recall.bitemporal.supersede_doc(ctx.doc_id, day, ctx.tx_seq);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn index_atom_into(
    atom: &Atom,
    session_id: &str,
    tx_seq: u64,
    bitemporal_cfg: BitemporalAblationConfig,
    recall: &mut NativeGraphRecall,
    atom_to_doc: &mut FxHashMap<String, u32>,
    doc_to_atom: &mut Vec<String>,
    entity_to_docs: &mut FxHashMap<String, Vec<u32>>,
    pending_edges: &mut Vec<HyperEdgeRecord>,
    sc: &mut IndexScratch,
    index_graph_edges: bool,
) -> EpistemicResult<()> {
    let doc_id = if let Some(&id) = atom_to_doc.get(&atom.atom_id) {
        id
    } else {
        let id = u32::try_from(doc_to_atom.len())
            .map_err(|_| EngineError::CapacityOverflow("doc_id"))?;
        doc_to_atom.push(atom.atom_id.clone());
        atom_to_doc.insert(atom.atom_id.clone(), id);
        id
    };
    let is_active = atom.status == LifecycleState::Active;
    recall.set_doc_active(doc_id, is_active);

    let clause = format_atom_clause(atom);
    let body_clause = strip_wire_header(&clause);
    sc.title.clear();
    sc.entities.clear();
    let mut rel_label = "co_entity";
    match &atom.kind {
        AtomKind::State {
            subject,
            slot,
            value,
            ..
        } => {
            sc.title.push_str(subject);
            sc.title.push(' ');
            sc.title.push_str(slot);
            sc.entities.push(subject.trim().to_owned());
            rel_label = slot.as_str();
            if let Some(obj) = extract_value_string(value) {
                if index_graph_edges && is_active {
                    upsert_relation_into(
                        recall,
                        subject,
                        slot,
                        &obj,
                        doc_id,
                        tx_seq,
                        atom,
                        &mut sc.fmt_buf,
                    )?;
                }
                sc.entities.push(obj);
            }
        }
        AtomKind::Operator {
            domain,
            match_terms,
            ..
        } => {
            sc.title.push_str(domain);
            sc.entities.push(domain.trim().to_owned());
            for t in match_terms {
                sc.entities.push(t.trim().to_owned());
            }
        }
        AtomKind::Guard { target, .. } => {
            sc.title.push_str(target);
            sc.entities.push(target.trim().to_owned());
        }
    }
    for s in &atom.subjects {
        sc.entities.push(s.trim().to_owned());
    }
    sc.scope_text.clear();
    for part in [
        atom.scope.workspace.as_deref(),
        atom.scope.repo.as_deref(),
        atom.scope.task.as_deref(),
        atom.scope.session.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !sc.scope_text.is_empty() {
            sc.scope_text.push(' ');
        }
        sc.scope_text.push_str(part);
    }
    sc.entity_blob.clear();
    for (i, e) in sc.entities.iter().enumerate() {
        if i > 0 {
            sc.entity_blob.push(' ');
        }
        sc.entity_blob.push_str(e);
    }
    populate_v3_fields_and_bitemporal(
        &V3IndexCtx {
            doc_id,
            atom,
            session_id,
            tx_seq,
            is_active,
            cfg: bitemporal_cfg,
        },
        recall,
        sc,
    );
    let fields = [
        (sc.title.as_str(), FIELD_TITLE),
        (sc.entity_blob.as_str(), FIELD_ENTITY),
        (sc.scope_text.as_str(), FIELD_ENTITY),
        (body_clause, FIELD_BODY),
        (sc.inherited_blob.as_str(), FIELD_INHERITED_ENTITY),
        (sc.temporal_blob.as_str(), FIELD_TEMPORAL_ISO),
        (sc.number_blob.as_str(), FIELD_NUMBER_UNIT),
        (sc.slot_blob.as_str(), FIELD_SLOT_CANONICAL),
        (sc.attachment_blob.as_str(), FIELD_ATTACHMENT_META),
    ];
    recall.index_doc_fields(doc_id, &fields)?;

    if index_graph_edges {
        index_graph_edges_for_doc(
            doc_id,
            atom,
            session_id,
            rel_label,
            recall,
            entity_to_docs,
            pending_edges,
            sc,
        )?;
    }
    Ok(())
}

pub(super) fn index_atom_delta_into(
    atom: &Atom,
    bitemporal_cfg: BitemporalAblationConfig,
    recall: &mut NativeGraphRecall,
    atom_to_doc: &mut FxHashMap<String, u32>,
    doc_to_atom: &mut Vec<String>,
    sc: &mut IndexScratch,
) -> EpistemicResult<()> {
    let doc_id = if let Some(&id) = atom_to_doc.get(&atom.atom_id) {
        id
    } else {
        let id = u32::try_from(doc_to_atom.len())
            .map_err(|_| EngineError::CapacityOverflow("doc_id"))?;
        doc_to_atom.push(atom.atom_id.clone());
        atom_to_doc.insert(atom.atom_id.clone(), id);
        id
    };
    let is_active = atom.status == LifecycleState::Active;
    recall.set_doc_active(doc_id, is_active);
    if !is_active {
        if bitemporal_cfg.enabled && bitemporal_cfg.bitemporal_tree {
            let day = i32::try_from(atom.updated_at_ms / 86_400_000).unwrap_or(0);
            let tx_seq = atom.verified_seq.unwrap_or(atom.origin_seq);
            recall.bitemporal.supersede_doc(doc_id, day, tx_seq);
        }
        return Ok(());
    }
    let clause = format_atom_clause(atom);
    let body_clause = strip_wire_header(&clause);
    sc.title.clear();
    sc.entities.clear();
    match &atom.kind {
        AtomKind::State {
            subject,
            slot,
            value,
            ..
        } => {
            sc.title.push_str(subject);
            sc.title.push(' ');
            sc.title.push_str(slot);
            sc.entities.push(subject.trim().to_owned());
            if let Some(obj) = extract_value_string(value) {
                sc.entities.push(obj);
            }
        }
        AtomKind::Operator {
            domain,
            match_terms,
            ..
        } => {
            sc.title.push_str(domain);
            sc.entities.push(domain.trim().to_owned());
            for t in match_terms {
                sc.entities.push(t.trim().to_owned());
            }
        }
        AtomKind::Guard { target, .. } => {
            sc.title.push_str(target);
            sc.entities.push(target.trim().to_owned());
        }
    }
    for s in &atom.subjects {
        sc.entities.push(s.trim().to_owned());
    }
    sc.scope_text.clear();
    for part in [
        atom.scope.workspace.as_deref(),
        atom.scope.repo.as_deref(),
        atom.scope.task.as_deref(),
        atom.scope.session.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !sc.scope_text.is_empty() {
            sc.scope_text.push(' ');
        }
        sc.scope_text.push_str(part);
    }
    sc.entity_blob.clear();
    for (i, e) in sc.entities.iter().enumerate() {
        if i > 0 {
            sc.entity_blob.push(' ');
        }
        sc.entity_blob.push_str(e);
    }
    populate_v3_fields_and_bitemporal(
        &V3IndexCtx {
            doc_id,
            atom,
            session_id: atom.scope.session.as_deref().unwrap_or(""),
            tx_seq: atom.origin_seq,
            is_active,
            cfg: bitemporal_cfg,
        },
        recall,
        sc,
    );
    let fields = [
        (sc.title.as_str(), FIELD_TITLE),
        (sc.entity_blob.as_str(), FIELD_ENTITY),
        (sc.scope_text.as_str(), FIELD_ENTITY),
        (body_clause, FIELD_BODY),
        (sc.inherited_blob.as_str(), FIELD_INHERITED_ENTITY),
        (sc.temporal_blob.as_str(), FIELD_TEMPORAL_ISO),
        (sc.number_blob.as_str(), FIELD_NUMBER_UNIT),
        (sc.slot_blob.as_str(), FIELD_SLOT_CANONICAL),
        (sc.attachment_blob.as_str(), FIELD_ATTACHMENT_META),
    ];
    recall.index_doc_fields_delta(doc_id, &fields)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn index_graph_edges_for_doc(
    doc_id: u32,
    atom: &Atom,
    session_id: &str,
    rel_label: &str,
    recall: &mut NativeGraphRecall,
    entity_to_docs: &mut FxHashMap<String, Vec<u32>>,
    pending_edges: &mut Vec<HyperEdgeRecord>,
    sc: &mut IndexScratch,
) -> EpistemicResult<()> {
    sc.fmt_buf.clear();
    sc.fmt_buf.push_str("sess:");
    sc.fmt_buf.push_str(session_id);
    let sess_sym = recall.sym.intern(&sc.fmt_buf)?;
    let turn_order = u32::try_from(atom.origin_seq).unwrap_or(u32::MAX);
    recall.turn_chain.insert(sess_sym, turn_order, doc_id)?;
    let exch_rel = recall.sym.intern("rel:turn_exchange")?;
    let mut neighbors = Vec::new();
    recall.turn_chain.neighbors_into(doc_id, 1, &mut neighbors);
    for nb_doc in neighbors {
        if nb_doc != doc_id {
            pending_edges.push(HyperEdgeRecord::new(
                nb_doc,
                exch_rel.0,
                doc_id,
                DEFAULT_ENTITY_EDGE_WEIGHT_Q16,
                EDGE_FLAG_LIVE,
            ));
            pending_edges.push(HyperEdgeRecord::new(
                doc_id,
                exch_rel.0,
                nb_doc,
                DEFAULT_ENTITY_EDGE_WEIGHT_Q16,
                EDGE_FLAG_LIVE,
            ));
        }
    }

    sc.fmt_buf.clear();
    sc.fmt_buf.push_str("rel:");
    sc.fmt_buf.push_str(rel_label.trim());
    let rel_sym = recall.sym.intern(&sc.fmt_buf)?;
    link_entity_neighbors(doc_id, rel_sym, &sc.entities, entity_to_docs, pending_edges);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn upsert_relation_into(
    recall: &mut NativeGraphRecall,
    subject: &str,
    slot: &str,
    object: &str,
    doc_id: u32,
    tx_seq: u64,
    atom: &Atom,
    fmt_buf: &mut String,
) -> EpistemicResult<()> {
    fmt_buf.clear();
    fmt_buf.push_str("ent:");
    fmt_buf.push_str(subject.trim());
    let subj_sym = recall.sym.intern(fmt_buf)?;
    fmt_buf.clear();
    fmt_buf.push_str("rel:");
    fmt_buf.push_str(slot.trim());
    let rel_sym = recall.sym.intern(fmt_buf)?;
    fmt_buf.clear();
    fmt_buf.push_str("ent:");
    fmt_buf.push_str(object.trim());
    let obj_sym = recall.sym.intern(fmt_buf)?;
    let valid_ts_day = i32::try_from(atom.updated_at_ms / 86_400_000).unwrap_or(0);
    recall.relation_state.upsert(
        subj_sym,
        rel_sym,
        LatestRelationValue {
            obj_sym,
            atom_idx: doc_id,
            tx_seq,
            tier: tier_as_u8(atom.tier),
            valid_ts_day,
        },
    );
    Ok(())
}

fn link_entity_neighbors(
    doc_id: u32,
    rel_sym: SymId,
    entities: &[String],
    entity_to_docs: &mut FxHashMap<String, Vec<u32>>,
    pending_edges: &mut Vec<HyperEdgeRecord>,
) {
    for raw in entities {
        let key = raw.trim().to_lowercase();
        if key.len() < 2 {
            continue;
        }
        let bucket = entity_to_docs.entry(key).or_default();
        if bucket.contains(&doc_id) {
            continue;
        }
        for &peer in bucket.iter().take(MAX_ENTITY_NEIGHBORS) {
            let w = DEFAULT_ENTITY_EDGE_WEIGHT_Q16;
            pending_edges.push(HyperEdgeRecord::new(
                peer,
                rel_sym.0,
                doc_id,
                w,
                EDGE_FLAG_LIVE,
            ));
            pending_edges.push(HyperEdgeRecord::new(
                doc_id,
                rel_sym.0,
                peer,
                w,
                EDGE_FLAG_LIVE,
            ));
        }
        if bucket.len() < MAX_ENTITY_NEIGHBORS {
            bucket.push(doc_id);
        }
    }
}

pub(super) fn extract_value_string(value: &AtomValue) -> Option<String> {
    match value {
        AtomValue::Sym(s) | AtomValue::Literal(s) | AtomValue::BlobRef(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        AtomValue::Int(n) => Some(n.to_string()),
        AtomValue::Bool(b) => Some(b.to_string()),
        AtomValue::Tuple(_) => None,
    }
}

const fn tier_as_u8(tier: EpistemicTier) -> u8 {
    match tier {
        EpistemicTier::E0Hypothesis => 0,
        EpistemicTier::E1Corroborated => 1,
        EpistemicTier::E2Verified => 2,
        EpistemicTier::E3Axiom => 3,
    }
}
