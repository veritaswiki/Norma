use norma_core::bitemporal_engine::{
    BitemporalAblationConfig, BitemporalFactEngine, DefaultBitemporalEngine,
};
use norma_core::compiler::{extract_all_dates_with_anchor, iso_to_epoch_day};
use norma_core::coref_stack::SalienceStack;
use norma_core::eav_extract::compute_eav_slot_key;
use norma_core::fxhash::FxHashMap;
use norma_core::{Anchor, AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_ingest::{SessionFormat, canonicalize_session_turns, parse_sessions};

use crate::NormaStore;
use crate::error::StoreError;

use super::types::{BulkAtomInput, BulkIngestItem, BulkIngestReport};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionIngestReport {
    pub turns_ingested: usize,
    pub eav_atoms_derived: usize,
    pub exemplars_mounted: usize,
    pub bulk_report: BulkIngestReport,
}

fn make_shadow_eav_atom(
    space_id: &str,
    scope: &ScopeKey,
    canonical_subject: &str,
    slot: &str,
    value: &str,
    session_id: &str,
    evidence_ref: &str,
) -> BulkAtomInput {
    let slot_key = compute_eav_slot_key(space_id, scope, canonical_subject, slot);
    let mut inp = BulkAtomInput::new(
        space_id,
        scope.clone(),
        AtomKind::State {
            subject: format!("eav:{canonical_subject}"),
            slot: slot.to_owned(),
            value: AtomValue::Literal(value.to_owned()),
            cardinality: Cardinality::Single,
        },
        WitnessKind::ToolReceipt,
    );
    inp.session_id = session_id.to_owned();
    inp.evidence_ref = format!("{evidence_ref}#{slot_key}");
    inp
}

fn make_exemplar_atom(
    space_id: &str,
    scope: &ScopeKey,
    idx: usize,
    input_text: &str,
    label: &str,
    session_id: &str,
) -> BulkAtomInput {
    let mut inp = BulkAtomInput::new(
        space_id,
        scope.clone(),
        AtomKind::State {
            subject: "exemplar:bank".to_owned(),
            slot: format!("pair_{idx}"),
            value: AtomValue::Literal(format!("Input: {input_text}\nLabel: {label}")),
            cardinality: Cardinality::Set,
        },
        WitnessKind::ToolReceipt,
    );
    inp.session_id = session_id.to_owned();
    inp.evidence_ref = format!("exemplar:{idx}");
    inp
}

#[must_use]
pub fn canonicalize_bulk_dialogue_items(
    items: Vec<BulkIngestItem>,
    cfg: &BitemporalAblationConfig,
) -> (Vec<BulkIngestItem>, usize, usize) {
    if !cfg.enabled {
        return (items, 0, 0);
    }
    let engine = DefaultBitemporalEngine::new(*cfg);
    let mut stacks: FxHashMap<(String, String), (SalienceStack, u32)> = FxHashMap::default();
    let mut out = Vec::with_capacity(items.len().saturating_mul(2));
    let mut eav_count = 0usize;
    let mut exemplar_count = 0usize;

    for item in items {
        let derived_extras: Vec<BulkIngestItem> = match &item {
            BulkIngestItem::Atom(inp) => {
                let mut extras = Vec::new();
                if let AtomKind::State {
                    subject,
                    value: AtomValue::Literal(raw_val),
                    ..
                } = &inp.kind
                    && !subject.starts_with("eav:")
                    && !subject.starts_with("exemplar:")
                {
                    let item_space = inp.space_id.as_str();
                    if cfg.coref_stack && raw_val.len() >= 8 {
                        let (stack, turn_idx) = stacks
                            .entry((inp.space_id.clone(), inp.session_id.clone()))
                            .or_insert_with(|| (SalienceStack::new(), 0));
                        let _ = engine.resolve_coref(stack, *turn_idx, raw_val);
                        *turn_idx = turn_idx.saturating_add(1);
                    }
                    let anchor_day = extract_all_dates_with_anchor(raw_val, None)
                        .into_iter()
                        .next()
                        .and_then(|iso| iso_to_epoch_day(&iso));
                    let role = if subject.ends_with(":assistant") {
                        "assistant"
                    } else {
                        "user"
                    };
                    for fact in engine.extract_eav(raw_val, role, anchor_day) {
                        if !fact.is_user_background {
                            let mut derived = make_shadow_eav_atom(
                                item_space,
                                &inp.scope,
                                &fact.canonical_subject,
                                &fact.slot,
                                &fact.value,
                                &inp.session_id,
                                &inp.evidence_ref,
                            );
                            derived.actor_harness = inp.actor_harness.clone();
                            derived.actor_agent = inp.actor_agent.clone();
                            derived.now_ms = inp.now_ms;
                            extras.push(BulkIngestItem::Atom(Box::new(derived)));
                            eav_count += 1;
                        }
                    }
                    for (ex_in, ex_lbl) in engine.extract_exemplars(raw_val) {
                        exemplar_count += 1;
                        let mut derived = make_exemplar_atom(
                            item_space,
                            &inp.scope,
                            exemplar_count,
                            &ex_in,
                            &ex_lbl,
                            &inp.session_id,
                        );
                        derived.actor_harness = inp.actor_harness.clone();
                        derived.actor_agent = inp.actor_agent.clone();
                        derived.now_ms = inp.now_ms;
                        extras.push(BulkIngestItem::Atom(Box::new(derived)));
                    }
                }
                extras
            }
            _ => Vec::new(),
        };
        out.push(item);
        out.extend(derived_extras);
    }
    (out, eav_count, exemplar_count)
}

impl NormaStore {
    pub fn ingest_sessions(
        &self,
        space_id: &str,
        format: SessionFormat,
        input: &str,
        cfg: &BitemporalAblationConfig,
    ) -> Result<SessionIngestReport, StoreError> {
        let raw_turns = parse_sessions(format, input)
            .map_err(|e| StoreError::Core(norma_core::CoreError::InvalidInput(e)))?;
        let canonicalized = canonicalize_session_turns(&raw_turns, cfg);
        let turns_ingested = canonicalized.len();

        let mut items = Vec::with_capacity(canonicalized.len().saturating_mul(2));
        let mut eav_atoms_derived = 0usize;
        let mut exemplars_mounted = 0usize;
        let scope = ScopeKey::default();

        for ct in canonicalized {
            let mut turn_atom = BulkAtomInput::new(
                space_id,
                scope.clone(),
                AtomKind::State {
                    subject: format!("session:{}:{}", ct.session_id, ct.role),
                    slot: format!("turn_{}", ct.turn_idx.saturating_add(1)),
                    value: AtomValue::Literal(ct.raw_text),
                    cardinality: Cardinality::Set,
                },
                WitnessKind::ToolReceipt,
            );
            turn_atom.session_id = ct.session_id.clone();
            turn_atom.evidence_ref = format!("{}#{}", ct.session_id, ct.turn_idx.saturating_add(1));
            if let Some(att) = ct.attachment_meta {
                let hash = blake3::hash(att.as_bytes()).to_hex().to_string();
                turn_atom.anchors.push(Anchor::ProbeHash {
                    probe_key: format!("att:{att}"),
                    expected_blake3_hex: hash,
                });
            }
            items.push(BulkIngestItem::Atom(Box::new(turn_atom)));

            for fact in ct.derived_eav {
                if !fact.is_user_background {
                    items.push(BulkIngestItem::Atom(Box::new(make_shadow_eav_atom(
                        space_id,
                        &scope,
                        &fact.canonical_subject,
                        &fact.slot,
                        &fact.value,
                        &ct.session_id,
                        &format!("{}#{}", ct.session_id, ct.turn_idx.saturating_add(1)),
                    ))));
                    eav_atoms_derived += 1;
                }
            }

            for (ex_in, ex_lbl) in ct.exemplar_pairs {
                exemplars_mounted += 1;
                items.push(BulkIngestItem::Atom(Box::new(make_exemplar_atom(
                    space_id,
                    &scope,
                    exemplars_mounted,
                    &ex_in,
                    &ex_lbl,
                    &ct.session_id,
                ))));
            }
        }

        let bulk_report = self.assert_batch(items)?;
        Ok(SessionIngestReport {
            turns_ingested,
            eav_atoms_derived,
            exemplars_mounted,
            bulk_report,
        })
    }
}
