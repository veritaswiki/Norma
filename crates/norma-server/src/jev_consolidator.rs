use std::collections::BTreeMap;
use std::sync::Arc;

use norma_core::{
    AtomKind, AtomValue, Cardinality, JevEntityEvent, JevLifecycleOp, JevSemanticFacetMask,
    JevVerifiedLedger, Redactor, ScopeKey, SystemOneAnswer, SystemOneQuestionSpec, WitnessKind,
    build_facet_probe_questions, detect_jev_semantic_facets, fold_verified_entity_ledger,
};
use norma_store::{AssertRequest, NormaStore, StoreError};

use crate::systemone_client::SystemOneClient;

pub const JEV_CONSOLIDATOR_ACTOR: &str = "norma-jev-consolidator";
pub const JEV_FACET_MIN_PROB_MILLI: u16 = 650;
pub const JEV_LEDGER_MIN_CONF_MILLI: u16 = 550;
pub const JEV_PLOT_PIVOT_MIN_SCORE_MILLI: u16 = 680;
const JEV_SESSION_STATE_MAX_CHARS: usize = 20_000;
const JEV_ACT_MAX_CHARS: usize = 22_000;
const JEV_TILE_MAX_CHARS: usize = 1_400;
const JEV_MAX_TILES_PER_ACT: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevConsolidationSummary {
    pub session_id: String,
    pub detected_mask: JevSemanticFacetMask,
    pub atom_id: Option<String>,
    pub used_live_systemone: bool,
}

pub struct JevSessionConsolidator {
    client: Arc<SystemOneClient>,
}

impl JevSessionConsolidator {
    #[must_use]
    pub fn new(client: Arc<SystemOneClient>) -> Self {
        Self { client }
    }

    #[must_use]
    pub fn client(&self) -> &Arc<SystemOneClient> {
        &self.client
    }

    pub fn consolidate_session_facets(
        &self,
        store: &NormaStore,
        space_id: &str,
        session_id: &str,
        session_text: &str,
        reference_date: Option<&str>,
    ) -> Result<JevConsolidationSummary, StoreError> {
        let trimmed = session_text.trim();
        let sess = session_id.trim();
        if trimmed.is_empty() || sess.is_empty() {
            return Ok(JevConsolidationSummary {
                session_id: sess.to_string(),
                detected_mask: JevSemanticFacetMask::EMPTY,
                atom_id: None,
                used_live_systemone: false,
            });
        }
        let mut mask = detect_jev_semantic_facets(trimmed);
        let mut used_live = false;

        if self.client.is_enabled() {
            let clipped = clip_chars(trimmed, JEV_SESSION_STATE_MAX_CHARS);
            let questions = build_facet_probe_questions(JevSemanticFacetMask::all_catalog());
            if let Some(outcome) = self.client.evaluate_batch_or_fallback(&clipped, &questions) {
                used_live = true;
                for facet in JevSemanticFacetMask::all_catalog().iter_facets() {
                    let key = format!("facet_{}", facet.slug());
                    if let Some(prob) = outcome
                        .response
                        .answers
                        .get(&key)
                        .and_then(SystemOneAnswer::noul_milli)
                        && prob >= JEV_FACET_MIN_PROB_MILLI
                    {
                        mask.insert(facet);
                    }
                }
            }
        }

        if mask.is_empty() {
            return Ok(JevConsolidationSummary {
                session_id: sess.to_string(),
                detected_mask: mask,
                atom_id: None,
                used_live_systemone: used_live,
            });
        }

        let tokens = mask.to_index_tokens().join(" ");
        let excerpt = compact_whitespace_clip(trimmed, 360);
        let date_tag = reference_date
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(String::new, |d| format!(" date={d}"));
        let literal = Redactor::global()
            .redact_cow(&format!(
                "[!JEV_SESSION_FACETS session={sess}{date_tag} tokens={tokens}] {excerpt}"
            ))
            .into_owned();

        let kind = AtomKind::State {
            subject: format!("session:{sess}"),
            slot: format!("jev_facets_{sess}"),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(literal),
        };
        let mut req =
            AssertRequest::new(space_id, ScopeKey::global(), kind, WitnessKind::ToolReceipt);
        req.actor_harness = JEV_CONSOLIDATOR_ACTOR.to_string();
        req.actor_agent = JEV_CONSOLIDATOR_ACTOR.to_string();
        req.session_id = sess.to_string();
        req.evidence_ref = format!("jev:facets:{sess}");
        let resp = store.assert_atom(req)?;

        Ok(JevConsolidationSummary {
            session_id: sess.to_string(),
            detected_mask: mask,
            atom_id: Some(resp.atom.atom_id),
            used_live_systemone: used_live,
        })
    }

    pub fn consolidate_entity_lifecycle(
        &self,
        store: &NormaStore,
        space_id: &str,
        domain_label: &str,
        events: &[JevEntityEvent],
    ) -> Result<Option<(JevVerifiedLedger, String)>, StoreError> {
        if events.is_empty() {
            return Ok(None);
        }
        let mut resolved_events = events.to_vec();
        if self.client.is_enabled() && resolved_events.len() <= 200 {
            self.refine_lifecycle_ops_via_systemone(domain_label, &mut resolved_events);
        }
        let ledger =
            fold_verified_entity_ledger(domain_label, &resolved_events, JEV_LEDGER_MIN_CONF_MILLI);
        if ledger.anchor_line.trim().is_empty() {
            return Ok(None);
        }
        let slug = sanitize_slug(domain_label);
        let facet_tokens = detect_jev_semantic_facets(&ledger.anchor_line)
            .to_index_tokens()
            .join(" ");
        let payload = if facet_tokens.is_empty() {
            ledger.anchor_line.clone()
        } else {
            format!("{} {facet_tokens}", ledger.anchor_line)
        };
        let kind = AtomKind::State {
            subject: format!("ledger:{slug}"),
            slot: format!("jev_verified_ledger_{slug}"),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(Redactor::global().redact_cow(&payload).into_owned()),
        };
        let mut req =
            AssertRequest::new(space_id, ScopeKey::global(), kind, WitnessKind::ToolReceipt);
        req.actor_harness = JEV_CONSOLIDATOR_ACTOR.to_string();
        req.actor_agent = JEV_CONSOLIDATOR_ACTOR.to_string();
        req.evidence_ref = format!("jev:ledger:{slug}");
        let resp = store.assert_atom(req)?;
        Ok(Some((ledger, resp.atom.atom_id)))
    }

    pub fn consolidate_long_document_tournament(
        &self,
        store: &NormaStore,
        space_id: &str,
        doc_label: &str,
        full_text: &str,
    ) -> Result<Vec<String>, StoreError> {
        let trimmed = full_text.trim();
        if trimmed.len() < 2_400 || !self.client.is_enabled() {
            return Ok(Vec::new());
        }
        let acts = split_char_chunks(trimmed, JEV_ACT_MAX_CHARS);
        let doc_slug = sanitize_slug(doc_label);
        let mut rubric = BTreeMap::new();
        rubric.insert(
            "1".into(),
            "Atmospheric filler or minor dialogue without plot impact.".into(),
        );
        rubric.insert("2".into(), "Background setting description.".into());
        rubric.insert("3".into(), "Moderate scene development.".into());
        rubric.insert(
            "4".into(),
            "Important character conflict, clue, or relationship shift.".into(),
        );
        rubric.insert(
            "5".into(),
            "Core plot turning point, character fate, or decisive causal event.".into(),
        );

        let mut minted_ids = Vec::new();
        for (act_idx, act_text) in acts.iter().enumerate() {
            let tiles = split_char_chunks(act_text, JEV_TILE_MAX_CHARS);
            let capped_len = tiles.len().min(JEV_MAX_TILES_PER_ACT);
            let slice = tiles.get(..capped_len).unwrap_or_default();
            if slice.is_empty() {
                continue;
            }
            let mut state = format!("document={doc_slug} act={act_idx}\n");
            let mut specs = Vec::with_capacity(slice.len());
            for (t_idx, tile) in slice.iter().enumerate() {
                let compact = compact_whitespace_clip(tile, JEV_TILE_MAX_CHARS);
                state.push_str(&format!("[T{t_idx}] {compact}\n"));
                specs.push(SystemOneQuestionSpec::score(
                    format!("t_{t_idx}"),
                    format!("Rate narrative plot backbone and character-fate salience of tile [T{t_idx}]."),
                    1,
                    5,
                    rubric.clone(),
                ));
            }
            let Some(outcome) = self.client.evaluate_batch_or_fallback(&state, &specs) else {
                continue;
            };
            let mut scored: Vec<(u16, usize)> = slice
                .iter()
                .enumerate()
                .filter_map(|(t_idx, _)| {
                    let key = format!("t_{t_idx}");
                    match outcome.response.answers.get(&key) {
                        Some(SystemOneAnswer::Score { score_milli, .. })
                            if *score_milli >= JEV_PLOT_PIVOT_MIN_SCORE_MILLI =>
                        {
                            Some((*score_milli, t_idx))
                        }
                        _ => None,
                    }
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            for (rank, (score_milli, t_idx)) in scored.into_iter().take(3).enumerate() {
                let Some(tile_body) = slice.get(t_idx) else {
                    continue;
                };
                let snippet = compact_whitespace_clip(tile_body, 520);
                let kind = AtomKind::State {
                    subject: format!("doc:{doc_slug}"),
                    slot: format!("jev_plot_pivot_a{act_idx}_r{rank}"),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(
                        Redactor::global()
                            .redact_cow(&format!(
                                "[!JEV_PLOT_PIVOT doc={doc_slug} act={act_idx} tile={t_idx} salience_milli={score_milli}] {snippet}"
                            ))
                            .into_owned(),
                    ),
                };
                let mut req = AssertRequest::new(
                    space_id,
                    ScopeKey::global(),
                    kind,
                    WitnessKind::ToolReceipt,
                );
                req.actor_harness = JEV_CONSOLIDATOR_ACTOR.to_string();
                req.actor_agent = JEV_CONSOLIDATOR_ACTOR.to_string();
                req.evidence_ref = format!("jev:tournament:{doc_slug}:{act_idx}:{t_idx}");
                let resp = store.assert_atom(req)?;
                minted_ids.push(resp.atom.atom_id);
            }
        }
        Ok(minted_ids)
    }

    fn refine_lifecycle_ops_via_systemone(
        &self,
        domain_label: &str,
        events: &mut [JevEntityEvent],
    ) {
        let mut state = format!("domain={}\ntimeline:\n", domain_label.trim());
        let opts = vec![
            JevLifecycleOp::ActiveAdd.as_str().to_string(),
            JevLifecycleOp::RetractCancel.as_str().to_string(),
            JevLifecycleOp::SupersedeSingle.as_str().to_string(),
            JevLifecycleOp::CounterfactualOverride.as_str().to_string(),
            JevLifecycleOp::EpisodicHistory.as_str().to_string(),
        ];
        let mut specs = Vec::with_capacity(events.len());
        for (idx, ev) in events.iter().enumerate() {
            state.push_str(&format!(
                "[E{idx}] seq={} date={} entity={} slot={} value={}\n",
                ev.event_seq,
                ev.timestamp_iso.trim(),
                ev.entity_key.trim(),
                ev.slot.trim(),
                compact_whitespace_clip(&ev.value, 240)
            ));
            specs.push(SystemOneQuestionSpec::choice(
                format!("e_{idx}"),
                format!(
                    "Classify memory lifecycle transition of timeline event [E{idx}] relative to prior events."
                ),
                opts.clone(),
            ));
        }
        let Some(outcome) = self.client.evaluate_batch_or_fallback(&state, &specs) else {
            return;
        };
        for (idx, ev) in events.iter_mut().enumerate() {
            let key = format!("e_{idx}");
            if let Some(SystemOneAnswer::Choice {
                choice,
                confidence_milli,
                ..
            }) = outcome.response.answers.get(&key)
                && *confidence_milli >= JEV_LEDGER_MIN_CONF_MILLI
                && let Some(parsed_op) = parse_lifecycle_op(choice)
            {
                ev.op = parsed_op;
                ev.confidence_milli = *confidence_milli;
            }
        }
    }
}

fn parse_lifecycle_op(raw: &str) -> Option<JevLifecycleOp> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active_add" => Some(JevLifecycleOp::ActiveAdd),
        "retract_cancel" => Some(JevLifecycleOp::RetractCancel),
        "supersede_single" => Some(JevLifecycleOp::SupersedeSingle),
        "counterfactual_override" => Some(JevLifecycleOp::CounterfactualOverride),
        "episodic_history" => Some(JevLifecycleOp::EpisodicHistory),
        _ => None,
    }
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    for ch in raw.chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "entity".to_string()
    } else {
        trimmed.to_string()
    }
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn compact_whitespace_clip(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_chars(&joined, max_chars)
}

fn split_char_chunks(text: &str, max_chars: usize) -> Vec<String> {
    if text.is_empty() || max_chars == 0 {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut buf = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        buf.push(ch);
        count += 1;
        if count >= max_chars {
            chunks.push(std::mem::take(&mut buf));
            count = 0;
        }
    }
    if !buf.is_empty() {
        chunks.push(buf);
    }
    chunks
}

#[cfg(test)]
#[path = "jev_consolidator_test.rs"]
mod tests;
