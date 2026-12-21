use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use norma_core::distill_contract::{
    canonicalize_distill_slot, cap_draft_value_to_atom_budget, is_preference_draft,
    is_single_valued_canonical_slot, normalize_preference_draft,
};
use norma_core::{
    Atom, AtomKind, AtomValue, BlobKind, Cardinality, DISTILL_ACTOR_HARNESS, DistillCandidateInput,
    DistilledAtomDraft, EpistemicTier, EventRecord, EventType, FromJson, JsonValue, LifecycleState,
    NoiseGateDecision, Redactor, ScopeKey, WitnessKind, draft_to_atom_kind, evaluate_noise_gate,
    normalize_value_iso_dates, parse_json, unix_ms_to_iso_date,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::folding_store::DocTreeIngestRequest;
use norma_store::importers::distill::{
    LONG_DOC_FOLD_MIN_BYTES, extract_deterministic_consolidations,
    fold_long_document_chapters_with_blob,
};
use norma_store::{AssertRequest, MAX_DEREF_BYTES, NormaStore, RecallRequest};

use super::{DEFAULT_ACTIVE_CONFIDENCE_MILLI, DistillTickReport};

const STORE_INSPECT_WINDOW: usize = 2_048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistillEventPage {
    pub head_seq: u64,
    pub events: Vec<EventRecord>,
}

pub trait EventCursorSource: Send + Sync {
    fn fetch_after(&self, since_seq: u64, limit: usize) -> Result<DistillEventPage, String>;
}

pub struct StoreEventCursor {
    store: Arc<NormaStore>,
}

impl StoreEventCursor {
    #[must_use]
    pub fn new(store: Arc<NormaStore>) -> Self {
        Self { store }
    }
}

impl EventCursorSource for StoreEventCursor {
    fn fetch_after(&self, since_seq: u64, limit: usize) -> Result<DistillEventPage, String> {
        let cap = limit.clamp(1, 256);
        let all = self
            .store
            .inspect_events(None, None, STORE_INSPECT_WINDOW)
            .map_err(|e| e.to_string())?;
        let head_seq = all
            .iter()
            .map(|ev| ev.seq)
            .max()
            .unwrap_or(since_seq)
            .max(since_seq);
        let mut events: Vec<EventRecord> =
            all.into_iter().filter(|ev| ev.seq > since_seq).collect();
        events.sort_by_key(|ev| ev.seq);
        events.truncate(cap);
        Ok(DistillEventPage { head_seq, events })
    }
}

pub fn parse_sync_delta_page(raw_json: &str) -> Result<DistillEventPage, String> {
    let val = parse_json(raw_json.trim()).map_err(|e| format!("invalid sync delta json: {e}"))?;
    let head_seq = val
        .get("head_seq")
        .and_then(JsonValue::as_u64)
        .unwrap_or_default();
    let arr = val
        .get("events")
        .or_else(|| val.get("items"))
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "sync delta json missing events/items array".to_string())?;
    let mut events = Vec::with_capacity(arr.len());
    for item in arr {
        if let Ok(ev) = EventRecord::from_json(item) {
            events.push(ev);
        }
    }
    events.sort_by_key(|ev| ev.seq);
    let max_seq = events
        .iter()
        .map(|ev| ev.seq)
        .max()
        .unwrap_or(head_seq)
        .max(head_seq);
    Ok(DistillEventPage {
        head_seq: max_seq,
        events,
    })
}

#[derive(Clone, Debug)]
pub(super) struct ExistingSlotCollision {
    pub(super) atom: Atom,
    pub(super) cardinality: Cardinality,
    pub(super) value_text: String,
}

fn atom_value_to_text(val: &AtomValue) -> Option<String> {
    match val {
        AtomValue::Literal(s) | AtomValue::Sym(s) => Some(s.clone()),
        AtomValue::Int(n) => Some(n.to_string()),
        AtomValue::Bool(b) => Some(b.to_string()),
        AtomValue::Tuple(items) => {
            let parts: Vec<String> = items.iter().filter_map(atom_value_to_text).collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        AtomValue::BlobRef(_) => None,
    }
}

pub(super) fn find_slot_collision_sync(
    store: &NormaStore,
    space_id: &str,
    subject: &str,
    slot: &str,
) -> Option<ExistingSlotCollision> {
    let target_canon = canonicalize_distill_slot(slot);
    for query in [format!("{subject} {slot}"), subject.to_string()] {
        let mut req = RecallRequest::new(space_id, query);
        req.active_symbols = vec![subject.to_string()];
        req.limit = 64;
        let Ok(resp) = store.recall(&req) else {
            continue;
        };
        for hit in resp.hits {
            let atom = hit.atom;
            if atom.status != LifecycleState::Active
                || atom.tier == EpistemicTier::E3Axiom
                || atom.tier == EpistemicTier::E0Hypothesis
            {
                continue;
            }
            let AtomKind::State {
                subject: ref s,
                slot: ref sl,
                cardinality,
                ref value,
            } = atom.kind
            else {
                continue;
            };
            if matches!(value, AtomValue::BlobRef(_)) {
                continue;
            }
            let slot_matches = sl.eq_ignore_ascii_case(slot)
                || (!target_canon.is_empty() && canonicalize_distill_slot(sl) == target_canon);
            if s.eq_ignore_ascii_case(subject) && slot_matches {
                let value_text = atom_value_to_text(value)?;
                return Some(ExistingSlotCollision {
                    atom,
                    cardinality,
                    value_text,
                });
            }
        }
    }
    None
}

fn primary_blob_from_atom(atom: &Atom) -> Option<String> {
    if let Some(first) = atom.deref_blobs.first() {
        return Some(first.clone());
    }
    if let AtomKind::State {
        value: AtomValue::BlobRef(bid),
        ..
    } = &atom.kind
    {
        return Some(bid.clone());
    }
    None
}

fn format_atom_text(atom: &Atom) -> String {
    match &atom.kind {
        AtomKind::State {
            subject,
            slot,
            value,
            ..
        } => {
            let v = atom_value_to_text(value).unwrap_or_default();
            format!("{subject}.{slot}: {v}")
        }
        AtomKind::Guard {
            target,
            rule,
            redirect,
            ..
        } => match redirect {
            Some(r) => format!("{target}: {rule} => {r}"),
            None => format!("{target}: {rule}"),
        },
        AtomKind::Operator {
            domain,
            postcondition,
            ..
        } => format!("{domain}: {postcondition}"),
    }
}

pub(super) fn extract_candidates_from_events(
    store: &NormaStore,
    events: &[EventRecord],
) -> Vec<DistillCandidateInput> {
    let mut out = Vec::new();
    let mut seen_blobs: BTreeSet<String> = BTreeSet::new();
    for ev in events {
        let anchor_iso_date = unix_ms_to_iso_date(ev.created_at_ms);
        match ev.event_type {
            EventType::BlobPut => {
                if !seen_blobs.insert(ev.atom_id.clone()) {
                    continue;
                }
                let Ok(slice) = store.get_blob_slice(&ev.atom_id, 0, MAX_DEREF_BYTES) else {
                    continue;
                };
                let text = slice.text_utf8.unwrap_or_default();
                out.push(DistillCandidateInput {
                    event_seq: ev.seq,
                    space_id: ev.space_id.clone(),
                    scope: ScopeKey::global(),
                    blob_id: Some(slice.meta.blob_id),
                    blob_kind: Some(slice.meta.kind),
                    source_atom_id: None,
                    actor_harness: ev.actor_harness.clone(),
                    session_id: ev.actor_session.clone(),
                    anchor_iso_date,
                    text,
                });
            }
            EventType::Assert => {
                let Ok(Some(atom)) = store.get_atom(&ev.atom_id) else {
                    continue;
                };
                if atom.status.is_absorbing()
                    || atom.status == LifecycleState::Quarantine
                    || atom.tier == EpistemicTier::E0Hypothesis
                {
                    continue;
                }
                if let AtomKind::State {
                    ref subject,
                    ref slot,
                    ..
                } = atom.kind
                {
                    if subject.starts_with("doctree:")
                        || subject.starts_with("doc:")
                        || subject.ends_with(":narrative")
                        || slot.starts_with("dt_")
                    {
                        continue;
                    }
                    if let Some((_, tail)) = slot.rsplit_once("_t")
                        && tail.len() >= 2
                        && tail.bytes().all(|b| b.is_ascii_digit())
                        && tail != "000"
                    {
                        continue;
                    }
                }
                let blob_id = primary_blob_from_atom(&atom);
                let (blob_kind, text) = if let Some(ref bid) = blob_id {
                    if !seen_blobs.insert(bid.clone()) {
                        (None, format_atom_text(&atom))
                    } else {
                        match store.get_blob_slice(bid, 0, MAX_DEREF_BYTES) {
                            Ok(slice) => (
                                Some(slice.meta.kind),
                                slice.text_utf8.unwrap_or_else(|| format_atom_text(&atom)),
                            ),
                            Err(_) => (None, format_atom_text(&atom)),
                        }
                    }
                } else {
                    (None, format_atom_text(&atom))
                };
                out.push(DistillCandidateInput {
                    event_seq: ev.seq,
                    space_id: ev.space_id.clone(),
                    scope: atom.scope,
                    blob_id,
                    blob_kind,
                    source_atom_id: Some(atom.atom_id),
                    actor_harness: ev.actor_harness.clone(),
                    session_id: ev.actor_session.clone(),
                    anchor_iso_date,
                    text,
                });
            }
            _ => {}
        }
    }
    out
}

pub(super) fn resolve_draft_source<'a>(
    draft: &DistilledAtomDraft,
    batch: &'a [DistillCandidateInput],
    by_seq: &BTreeMap<u64, &'a DistillCandidateInput>,
    by_blob: &BTreeMap<&'a str, &'a DistillCandidateInput>,
) -> Option<&'a DistillCandidateInput> {
    if let Some(seq) = draft.source_event_seq
        && let Some(&cand) = by_seq.get(&seq)
    {
        return Some(cand);
    }
    if let Some(ref bid) = draft.source_blob_id
        && let Some(&cand) = by_blob.get(bid.as_str())
    {
        return Some(cand);
    }
    batch.first()
}

pub(super) fn build_derived_assert_request(
    source: &DistillCandidateInput,
    draft: &DistilledAtomDraft,
    cardinality: Cardinality,
    supersede_target: Option<&Atom>,
    head_seq: u64,
    active_confidence_milli: u16,
) -> AssertRequest {
    let is_e0_quarantine =
        draft.confidence_milli < active_confidence_milli && supersede_target.is_none();
    let witness_kind = if is_e0_quarantine {
        WitnessKind::ModelAssertion
    } else {
        WitnessKind::Corroboration
    };
    let mut safe_draft = draft.clone();
    safe_draft.value = cap_draft_value_to_atom_budget(&draft.subject, &draft.slot, &draft.value);
    let kind = draft_to_atom_kind(&safe_draft, cardinality);
    let mut scope = source.scope.clone();
    if is_preference_draft(&safe_draft.subject, &safe_draft.slot, &safe_draft.value) {
        scope.session = None;
    }
    let mut req = AssertRequest::new(&source.space_id, scope, kind, witness_kind);
    req.actor_harness = DISTILL_ACTOR_HARNESS.to_string();
    req.actor_agent = "write-time-compiler".to_string();
    req.session_id = source.session_id.clone();
    req.read_cut_seq = head_seq;
    req.causal_parents = vec![source.event_seq];

    let mut deref_blobs = Vec::new();
    if let Some(ref bid) = source.blob_id {
        deref_blobs.push(bid.clone());
    }
    if let Some(ref bid) = draft.source_blob_id
        && !deref_blobs.contains(bid)
    {
        deref_blobs.push(bid.clone());
    }
    req.deref_blobs = deref_blobs;

    if !is_e0_quarantine && let Some(old) = supersede_target {
        req.supersedes_id = Some(old.atom_id.clone());
        req.expected_rev = Some(old.revision);
    }
    if let Some(ref aid) = source.source_atom_id {
        req.evidence_ref = format!("distill:seq={}:atom={aid}", source.event_seq);
    } else if let Some(ref bid) = source.blob_id {
        req.evidence_ref = format!("distill:seq={}:blob={bid}", source.event_seq);
    } else {
        req.evidence_ref = format!("distill:seq={}", source.event_seq);
    }
    req
}

pub(super) fn mount_long_document_to_doctree(
    store: &NormaStore,
    cand: &DistillCandidateInput,
    _head_seq: u64,
) -> Result<usize, String> {
    if cand.text.len() < LONG_DOC_FOLD_MIN_BYTES
        || cand.blob_kind == Some(BlobKind::DiagnosticLog)
        || cand
            .actor_harness
            .eq_ignore_ascii_case(DISTILL_ACTOR_HARNESS)
    {
        return Ok(0);
    }
    let redacted = Redactor::global().redact_cow(&cand.text);
    let doc_id = cand
        .blob_id
        .as_deref()
        .or(cand.source_atom_id.as_deref())
        .map(|s| format!("consolidate_{s}"))
        .unwrap_or_else(|| format!("consolidate_seq_{}", cand.event_seq));
    let title = redacted
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .unwrap_or(&doc_id)
        .chars()
        .take(80)
        .collect::<String>();

    let doctree_resp = store
        .ingest_doctree_document(DocTreeIngestRequest {
            space_id: cand.space_id.clone(),
            doc_id: Some(doc_id.clone()),
            title: title.clone(),
            format: None,
            bytes: redacted.as_bytes().to_vec(),
            scope: cand.scope.clone(),
            witness_kind: WitnessKind::Corroboration,
            actor_harness: DISTILL_ACTOR_HARNESS.to_string(),
            actor_agent: "consolidator-doctree".to_string(),
            session_id: cand.session_id.clone(),
            now_ms: None,
        })
        .map_err(|e| e.to_string())?;

    let chapters = fold_long_document_chapters_with_blob(
        &doc_id,
        &title,
        redacted.as_ref(),
        &cand.anchor_iso_date,
        Some(doctree_resp.blob_id.as_str()),
    );
    let doctree_root_subj = if doc_id.starts_with("doc:") {
        doc_id.clone()
    } else {
        format!("doc:{doc_id}")
    };
    let mut written = 0usize;
    let mut batch_items = Vec::with_capacity(chapters.len());
    for node in chapters {
        let top_slot = format!("dt_arc_{:02}", node.chapter_index);
        let mut inp = BulkAtomInput::new(
            &cand.space_id,
            cand.scope.clone(),
            AtomKind::State {
                subject: doctree_root_subj.clone(),
                slot: top_slot,
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(node.summary),
            },
            WitnessKind::Corroboration,
        );
        inp.actor_harness = DISTILL_ACTOR_HARNESS.to_string();
        inp.actor_agent = "consolidator-doctree".to_string();
        inp.session_id = cand.session_id.clone();
        inp.deref_blobs = vec![doctree_resp.blob_id.clone()];
        inp.evidence_ref = format!(
            "doctree:arc:root={}:span={}..{}",
            doctree_resp.root_atom_id, node.byte_start, node.byte_end
        );
        batch_items.push(BulkIngestItem::Atom(Box::new(inp)));
    }
    if !batch_items.is_empty()
        && let Ok(rep) = store.assert_batch(batch_items)
    {
        written = usize::try_from(rep.atoms_inserted).unwrap_or(0);
    }
    Ok(written)
}

fn load_space_slot_index(
    store: &NormaStore,
    space_id: &str,
) -> BTreeMap<(String, String), ExistingSlotCollision> {
    let mut index = BTreeMap::new();
    let Ok(atoms) = store.list_all_atoms_in_space(space_id) else {
        return index;
    };
    for atom in atoms {
        if atom.status != LifecycleState::Active
            || atom.tier == EpistemicTier::E3Axiom
            || atom.tier == EpistemicTier::E0Hypothesis
        {
            continue;
        }
        let AtomKind::State {
            ref subject,
            ref slot,
            cardinality,
            ref value,
        } = atom.kind
        else {
            continue;
        };
        let Some(value_text) = atom_value_to_text(value) else {
            continue;
        };
        let canon = canonicalize_distill_slot(slot);
        let key_slot = if canon.is_empty() {
            slot.to_ascii_lowercase()
        } else {
            canon
        };
        let key = (subject.to_ascii_lowercase(), key_slot);
        let replace = index
            .get(&key)
            .is_none_or(|cur: &ExistingSlotCollision| atom.origin_seq >= cur.atom.origin_seq);
        if replace {
            index.insert(
                key,
                ExistingSlotCollision {
                    atom,
                    cardinality,
                    value_text,
                },
            );
        }
    }
    index
}

#[must_use]
pub fn consolidate_store_events_deterministic(
    store: &NormaStore,
    since_seq: u64,
    limit: usize,
) -> DistillTickReport {
    consolidate_space_events_deterministic(store, None, since_seq, limit)
}

#[must_use]
pub fn consolidate_space_events_deterministic(
    store: &NormaStore,
    space_id: Option<&str>,
    since_seq: u64,
    limit: usize,
) -> DistillTickReport {
    let mut report = DistillTickReport {
        start_seq: since_seq,
        end_seq: since_seq,
        ..DistillTickReport::default()
    };
    let Ok(all) = store.inspect_events(space_id, None, STORE_INSPECT_WINDOW) else {
        report.errors += 1;
        return report;
    };
    let head_seq = all
        .iter()
        .map(|ev| ev.seq)
        .max()
        .unwrap_or(since_seq)
        .max(since_seq);
    let mut events: Vec<_> = all.into_iter().filter(|ev| ev.seq > since_seq).collect();
    events.sort_by_key(|ev| ev.seq);
    events.truncate(limit.clamp(1, STORE_INSPECT_WINDOW));
    if events.is_empty() {
        return report;
    }
    report.scanned_events = events.len();
    let max_seq = events.iter().map(|ev| ev.seq).max().unwrap_or(since_seq);
    let mut space_slot_cache: BTreeMap<String, BTreeMap<(String, String), ExistingSlotCollision>> =
        BTreeMap::new();
    let mut mounted_spaces: BTreeSet<String> = BTreeSet::new();
    let mut pending_batch: Vec<BulkIngestItem> = Vec::new();

    for cand in extract_candidates_from_events(store, &events) {
        if cand.text.len() >= LONG_DOC_FOLD_MIN_BYTES
            && mounted_spaces.insert(cand.space_id.clone())
            && let Ok(n) = mount_long_document_to_doctree(store, &cand, head_seq)
        {
            report.folded_narrative_nodes = report.folded_narrative_nodes.saturating_add(n);
        }
        if matches!(evaluate_noise_gate(&cand), NoiseGateDecision::Skip { .. }) {
            report.skipped_noise += 1;
            continue;
        }
        report.compiled_candidates += 1;
        let slot_index = space_slot_cache
            .entry(cand.space_id.clone())
            .or_insert_with(|| load_space_slot_index(store, &cand.space_id));
        for mut draft in extract_deterministic_consolidations(&cand) {
            draft.value = normalize_value_iso_dates(&draft.value, &cand.anchor_iso_date);
            normalize_preference_draft(&mut draft);
            let canon = canonicalize_distill_slot(&draft.slot);
            let key_slot = if canon.is_empty() {
                draft.slot.to_ascii_lowercase()
            } else {
                canon
            };
            let key = (draft.subject.to_ascii_lowercase(), key_slot);
            let collision = slot_index.get(&key).cloned();
            if let Some(ref existing) = collision
                && existing
                    .value_text
                    .trim()
                    .eq_ignore_ascii_case(draft.value.trim())
            {
                report.skipped_duplicate += 1;
                continue;
            }
            let (card, target) = match collision {
                Some(ref existing)
                    if draft.cardinality == Cardinality::Single
                        && (existing.cardinality == Cardinality::Single
                            || is_single_valued_canonical_slot(&draft.slot)) =>
                {
                    (Cardinality::Single, Some(existing.atom.clone()))
                }
                Some(_) => (Cardinality::Set, None),
                None => (draft.cardinality, None),
            };
            let is_pref = is_preference_draft(&draft.subject, &draft.slot, &draft.value);
            if target.is_some() {
                let req = build_derived_assert_request(
                    &cand,
                    &draft,
                    card,
                    target.as_ref(),
                    head_seq,
                    DEFAULT_ACTIVE_CONFIDENCE_MILLI,
                );
                match store.assert_atom(req) {
                    Ok(resp) => {
                        report.written_atoms += 1;
                        if is_pref {
                            report.preference_atoms += 1;
                        }
                        report.superseded_atoms += resp.superseded_ids.len();
                        let val_text = match &resp.atom.kind {
                            AtomKind::State { value, .. } => atom_value_to_text(value),
                            _ => None,
                        }
                        .unwrap_or_else(|| draft.value.clone());
                        slot_index.insert(
                            key,
                            ExistingSlotCollision {
                                atom: resp.atom,
                                cardinality: card,
                                value_text: val_text,
                            },
                        );
                    }
                    Err(_) => report.errors += 1,
                }
            } else {
                let mut safe_draft = draft.clone();
                safe_draft.value =
                    cap_draft_value_to_atom_budget(&draft.subject, &draft.slot, &draft.value);
                let kind = draft_to_atom_kind(&safe_draft, card);
                let mut scope = cand.scope.clone();
                if is_pref {
                    scope.session = None;
                }
                let mut inp =
                    BulkAtomInput::new(&cand.space_id, scope, kind, WitnessKind::Corroboration);
                inp.actor_harness = DISTILL_ACTOR_HARNESS.to_string();
                inp.actor_agent = "write-time-compiler".to_string();
                inp.session_id = cand.session_id.clone();
                if let Some(ref bid) = cand.blob_id {
                    inp.deref_blobs.push(bid.clone());
                }
                if let Some(ref bid) = draft.source_blob_id
                    && !inp.deref_blobs.contains(bid)
                {
                    inp.deref_blobs.push(bid.clone());
                }
                inp.evidence_ref = format!("distill:seq={}", cand.event_seq);
                pending_batch.push(BulkIngestItem::Atom(Box::new(inp)));
                report.written_atoms += 1;
                if is_pref {
                    report.preference_atoms += 1;
                }
            }
        }
    }
    if !pending_batch.is_empty()
        && let Err(_) = store.assert_batch(pending_batch)
    {
        report.errors += 1;
    }
    report.end_seq = max_seq;
    report
}
