#[path = "bitemporal_compile_mask.rs"]
mod mask;

use norma_core::bitemporal_engine::{
    BitemporalAblationConfig, BitemporalFactEngine, CounterfactualDecision, DefaultBitemporalEngine,
};
use norma_core::compiler::{
    TemporalOrdinal, detect_temporal_ordinal, epoch_day_to_iso, parse_reference_date_iso,
};
use norma_core::decision_engine::{
    DecisionEngineConfig, DecisionFeatureRow, score_is_superseded_or_stale_fast,
};
use norma_core::eav_extract::{canonicalize_eav_key, detect_query_eav_focus};
use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::{AtomKind, AtomValue, LifecycleState, ScopeKey};
use norma_engine::SpaceRecallView;
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::DocId;

use super::score_table::CandScore;
use super::types::CompileRequest;
pub(super) use mask::{apply_bitemporal_delta_rewrites, apply_counterfactual_masks};

#[derive(Default)]
pub(super) struct BitemporalCompileOutcome {
    pub(super) masks: FxHashMap<DocId, Vec<(u16, u16)>>,
    pub(super) delta_header_lines: Vec<String>,
    pub(super) authoritative_tail_lines: Vec<String>,
}

pub(super) struct BitemporalPassCtx<'a> {
    pub(super) view: &'a SpaceRecallView<'a>,
    pub(super) soa: &'a SpaceSoaArena,
    pub(super) ep: &'a EpistemicState,
    pub(super) query: &'a str,
    pub(super) question_date: Option<&'a str>,
    pub(super) req: &'a CompileRequest,
    pub(super) cfg: BitemporalAblationConfig,
    pub(super) decision_cfg: DecisionEngineConfig,
    pub(super) primary_delta_replace: bool,
}

fn is_historical_as_of_query(query_lower: &str) -> bool {
    const MARKERS: [&str; 9] = [
        "previously",
        "used to",
        "before ",
        "originally",
        "back in ",
        "in 2020",
        "in 2021",
        "in 2022",
        "as of ",
    ];
    MARKERS.iter().any(|m| query_lower.contains(m))
}

fn is_open_recommendation_query_icase(query: &str) -> bool {
    const CUES: [&str; 12] = [
        "recommend",
        "suggestion",
        "suggest ",
        "what should i ",
        "watch tonight",
        "decide whether",
        "advice on",
        "tips for",
        "any ideas for",
        "why is my ",
        "what could i ",
        "help me choose",
    ];
    let qb = query.as_bytes();
    CUES.iter().any(|c| {
        let cb = c.as_bytes();
        cb.len() <= qb.len() && qb.windows(cb.len()).any(|w| w.eq_ignore_ascii_case(cb))
    })
}

fn resolve_scoped_soa_doc(
    view: &SpaceRecallView<'_>,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    recall_doc_id: u32,
    target_scope: &ScopeKey,
) -> Option<DocId> {
    let atom_id = view.recall_doc_to_atom(recall_doc_id)?;
    let atom = ep.get_atom(atom_id)?;
    if atom.status != LifecycleState::Active || !atom.scope.subsumes(target_scope) {
        return None;
    }
    soa.doc_id_of(atom_id)
}

fn boost_or_insert_doc(
    scored_docs: &mut Vec<(DocId, CandScore)>,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    doc_id: DocId,
    boost_milli: u32,
) {
    let Some(atom_id) = soa.atom_id_at(doc_id) else {
        return;
    };
    let eligible = ep
        .atoms()
        .get(atom_id)
        .is_some_and(|a| a.status == LifecycleState::Active && a.scope.subsumes(target_scope));
    if !eligible {
        return;
    }
    if let Some((_, sc)) = scored_docs.iter_mut().find(|(d, _)| *d == doc_id) {
        sc.struct_milli = sc.struct_milli.max(boost_milli);
        sc.lex_milli = sc.lex_milli.max(boost_milli);
    } else {
        scored_docs.push((
            doc_id,
            CandScore {
                struct_milli: boost_milli,
                trig_milli: 0,
                lex_milli: boost_milli,
                sem_milli: 1_200,
                channels: 0,
            },
        ));
    }
}

fn slot_matches_query(
    query_lower: &str,
    query_canon: &str,
    foci: &[(String, String)],
    subject: &str,
    slot: &str,
) -> bool {
    if foci.iter().any(|(fs, fp)| {
        fp == slot && (fs == subject || fs.contains(subject) || subject.contains(fs.as_str()))
    }) {
        return true;
    }
    if subject == "user:self" {
        return false;
    }
    let subj_long_enough = if subject.is_ascii() {
        subject.len() >= 4
    } else {
        subject.chars().count() >= 2
    };
    if subj_long_enough && query_canon.contains(subject) {
        let slot_cue = match slot {
            "famous_for" => {
                query_lower.contains("famous")
                    || query_lower.contains("known")
                    || query_lower.contains("闻名")
                    || query_lower.contains("著名")
            }
            "sport_associated" => query_lower.contains("sport") || query_lower.contains("play"),
            "associated_with" => {
                query_lower.contains("associated")
                    || query_lower.contains("sport")
                    || query_lower.contains("affiliated")
            }
            "origin_continent" => {
                query_lower.contains("continent")
                    || query_lower.contains("hail")
                    || query_lower.contains("origin")
            }
            "pages_read" => query_lower.contains("page"),
            "followers_count" => query_lower.contains("follower"),
            "residence" => {
                query_lower.contains("live")
                    || query_lower.contains("city")
                    || query_lower.contains("住")
                    || query_lower.contains("搬")
                    || query_lower.contains("哪")
            }
            "job_role" => query_lower.contains("job") || query_lower.contains("work"),
            "employer" => {
                query_lower.contains("work")
                    || query_lower.contains("company")
                    || query_lower.contains("工作")
                    || query_lower.contains("就职")
            }
            _ => false,
        };
        if slot_cue {
            return true;
        }
    }
    false
}

fn query_may_have_temporal_signal(query: &str) -> bool {
    let bytes = query.as_bytes();
    if bytes.windows(4).any(|w| {
        ((w[0] == b'1' && w[1] == b'9') || (w[0] == b'2' && w[1] == b'0'))
            && w[2].is_ascii_digit()
            && w[3].is_ascii_digit()
    }) {
        return true;
    }
    for kw in [
        "ago",
        "first",
        "latest",
        "earliest",
        "when",
        "week",
        "month",
        "year",
        "yesterday",
        "today",
        "tomorrow",
        "between",
        "as of",
        "previously",
        "before",
        "jan",
        "feb",
        "mar",
        "apr",
        "may",
        "jun",
        "jul",
        "aug",
        "sep",
        "oct",
        "nov",
        "dec",
        "几",
    ] {
        if bytes
            .windows(kw.len())
            .any(|w| w.eq_ignore_ascii_case(kw.as_bytes()))
        {
            return true;
        }
    }
    false
}

fn extract_non_temporal_query_terms(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| {
            let long = if w.is_ascii() {
                w.len() >= 3
            } else {
                w.chars().count() >= 2
            };
            long && !matches!(
                w.as_str(),
                "the"
                    | "and"
                    | "for"
                    | "was"
                    | "were"
                    | "did"
                    | "does"
                    | "what"
                    | "which"
                    | "when"
                    | "where"
                    | "who"
                    | "how"
                    | "ago"
                    | "week"
                    | "weeks"
                    | "month"
                    | "months"
                    | "year"
                    | "years"
                    | "day"
                    | "days"
                    | "last"
                    | "first"
                    | "earliest"
                    | "latest"
                    | "this"
                    | "that"
                    | "with"
                    | "from"
                    | "about"
                    | "around"
                    | "some"
                    | "you"
                    | "your"
                    | "previously"
                    | "originally"
                    | "before"
            )
        })
        .collect()
}

pub(super) fn apply_bitemporal_recall_pass(
    ctx: &BitemporalPassCtx<'_>,
    scored_docs: &mut Vec<(DocId, CandScore)>,
) -> BitemporalCompileOutcome {
    let mut outcome = BitemporalCompileOutcome::default();
    if ctx.primary_delta_replace || !ctx.cfg.enabled || ctx.query.trim().is_empty() {
        return outcome;
    }
    let view = ctx.view;
    let soa = ctx.soa;
    let ep = ctx.ep;
    let query = ctx.query;
    let req = ctx.req;
    let cfg = ctx.cfg;

    let bitemporal = view.bitemporal();
    let has_superseded =
        cfg.eav_supersession && cfg.counterfactual_suppress && bitemporal.has_superseded_slots();
    let has_entity_states = cfg.entity_state_delta && bitemporal.has_entity_states();
    let has_intervals =
        cfg.temporal_fsm && cfg.bitemporal_tree && bitemporal.has_explicit_intervals();
    if !has_superseded && !has_entity_states && !has_intervals {
        return outcome;
    }
    let is_open_rec = is_open_recommendation_query_icase(query);
    let need_temporal = has_intervals && query_may_have_temporal_signal(query) && !is_open_rec;
    if !has_superseded && !need_temporal && !(has_entity_states && is_open_rec) {
        return outcome;
    }
    let query_lower = query.to_lowercase();

    let target_scope = &req.target_scope;
    let engine = DefaultBitemporalEngine::new(cfg);
    let is_as_of = is_historical_as_of_query(&query_lower);

    if need_temporal {
        let anchor_iso = parse_reference_date_iso(ctx.question_date, req.reference_timestamp_ms);
        let q_intervals = engine.compile_temporal_intervals(query, anchor_iso.as_deref());
        let q_terms = extract_non_temporal_query_terms(query);
        let mut overlap_docs: Vec<u32> = Vec::new();
        if is_as_of && !q_intervals.is_empty() {
            for iv in &q_intervals {
                for d in bitemporal.query_as_of(iv.start_epoch_day) {
                    if !overlap_docs.contains(&d) {
                        overlap_docs.push(d);
                    }
                }
            }
        } else {
            let active_filter: Option<FxHashSet<u32>> = bitemporal
                .has_superseded_docs()
                .then(|| bitemporal.query_current_active().into_iter().collect());
            for iv in &q_intervals {
                for d in bitemporal.query_interval_overlap(iv.start_epoch_day, iv.end_epoch_day) {
                    if active_filter.as_ref().is_none_or(|af| af.contains(&d))
                        && !overlap_docs.contains(&d)
                    {
                        overlap_docs.push(d);
                    }
                }
            }
        }
        if !overlap_docs.is_empty() {
            let mut ranked_overlap: Vec<(usize, u32, DocId)> = Vec::new();
            for &rd in &overlap_docs {
                if let Some(soa_doc) = resolve_scoped_soa_doc(view, soa, ep, rd, target_scope) {
                    let clause_lower = soa.clause_str(soa_doc).to_lowercase();
                    let hits = q_terms
                        .iter()
                        .filter(|t| clause_lower.contains(t.as_str()))
                        .count();
                    if hits > 0 || q_terms.is_empty() {
                        ranked_overlap.push((hits, rd, soa_doc));
                    }
                }
            }
            ranked_overlap.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

            let mut turn_neighbors = Vec::new();
            let mut extra_neighbors = Vec::new();
            let mut boosted = 0usize;
            for &(hits, rd, soa_doc) in &ranked_overlap {
                let boost = if hits > 0 { 3_400 } else { 2_200 };
                boost_or_insert_doc(scored_docs, soa, ep, target_scope, soa_doc, boost);
                boosted += 1;
                if hits > 0 {
                    turn_neighbors.clear();
                    view.turn_chain().neighbors_into(rd, 1, &mut turn_neighbors);
                    for &nb in &turn_neighbors {
                        if !extra_neighbors.contains(&nb) {
                            extra_neighbors.push(nb);
                        }
                    }
                }
                if boosted >= 4 {
                    break;
                }
            }
            for &nb in extra_neighbors.iter().take(4) {
                if let Some(soa_doc) = resolve_scoped_soa_doc(view, soa, ep, nb, target_scope) {
                    boost_or_insert_doc(scored_docs, soa, ep, target_scope, soa_doc, 2_600);
                }
            }
        }

        if let Some(ordinal) = detect_temporal_ordinal(query) {
            let mut scored_recall: Vec<(usize, u32)> = Vec::new();
            for &(d, _) in scored_docs.iter().take(24) {
                let Some(aid) = soa.atom_id_at(d) else {
                    continue;
                };
                let Some(rd) = view.recall_doc_id_of(aid) else {
                    continue;
                };
                if resolve_scoped_soa_doc(view, soa, ep, rd, target_scope).is_none() {
                    continue;
                }
                let clause_lower = soa.clause_str(d).to_lowercase();
                let hits = q_terms
                    .iter()
                    .filter(|t| clause_lower.contains(t.as_str()))
                    .count();
                if hits > 0 || q_terms.is_empty() {
                    scored_recall.push((hits, rd));
                }
            }
            let max_hits = scored_recall.iter().map(|&(h, _)| h).max().unwrap_or(0);
            let recall_ids: Vec<u32> = if max_hits == 0 && !q_terms.is_empty() {
                Vec::new()
            } else {
                scored_recall
                    .into_iter()
                    .filter(|&(h, _)| h >= max_hits)
                    .map(|(_, rd)| rd)
                    .collect()
            };
            let chain = bitemporal.query_ordinal_chain(&recall_ids, ordinal);
            if !chain.is_empty() {
                for &(rd, _) in chain.iter().take(4) {
                    if let Some(soa_doc) = resolve_scoped_soa_doc(view, soa, ep, rd, target_scope) {
                        boost_or_insert_doc(scored_docs, soa, ep, target_scope, soa_doc, 3_600);
                    }
                }
                match ordinal {
                    TemporalOrdinal::First | TemporalOrdinal::Last | TemporalOrdinal::Nth(_) => {
                        if let (Some(&(_, first_d)), Some(&(_, last_d))) =
                            (chain.first(), chain.last())
                        {
                            outcome.delta_header_lines.push(format!(
                                "[TEMPORAL_ORDINAL_LEDGER] earliest={} latest={} matched_events={}",
                                epoch_day_to_iso(first_d),
                                epoch_day_to_iso(last_d),
                                chain.len()
                            ));
                        }
                    }
                    TemporalOrdinal::DurationWeeks | TemporalOrdinal::DurationDays => {
                        if chain.len() >= 2
                            && let (Some(&(_, first_d)), Some(&(_, last_d))) =
                                (chain.first(), chain.last())
                        {
                            let diff_days = last_d.saturating_sub(first_d).abs();
                            let diff_weeks = diff_days / 7;
                            outcome.delta_header_lines.push(format!(
                                "[TEMPORAL_DELTA_LEDGER] {} -> {}: {} days ({} weeks)",
                                epoch_day_to_iso(first_d),
                                epoch_day_to_iso(last_d),
                                diff_days,
                                diff_weeks
                            ));
                        }
                    }
                }
            }
        }
    }

    if has_superseded {
        let query_canon = canonicalize_eav_key(query);
        let foci = detect_query_eav_focus(query);
        let mut strip_set: FxHashSet<DocId> = FxHashSet::default();

        for entry in bitemporal.all_superseded_slots() {
            if !entry.scope.subsumes(target_scope) {
                continue;
            }
            if !slot_matches_query(
                &query_lower,
                &query_canon,
                &foci,
                &entry.canonical_subject,
                &entry.canonical_slot,
            ) {
                continue;
            }
            let Some(cur_soa) =
                resolve_scoped_soa_doc(view, soa, ep, entry.current_doc_id, target_scope)
            else {
                continue;
            };
            if !is_as_of {
                boost_or_insert_doc(scored_docs, soa, ep, target_scope, cur_soa, 4_500);
            }
            for &span in &entry.superseded_spans {
                if span.turn_doc_id == entry.current_doc_id {
                    continue;
                }
                let Some(old_soa) =
                    resolve_scoped_soa_doc(view, soa, ep, span.turn_doc_id, target_scope)
                else {
                    continue;
                };
                if is_as_of {
                    boost_or_insert_doc(scored_docs, soa, ep, target_scope, old_soa, 3_200);
                    continue;
                }
                let raw_literal = soa
                    .atom_id_at(old_soa)
                    .and_then(|aid| ep.get_atom(aid))
                    .and_then(|atom| match &atom.kind {
                        AtomKind::State {
                            value: AtomValue::Literal(s),
                            ..
                        } => Some(s.trim()),
                        _ => None,
                    });
                let Some(raw_val) = raw_literal else {
                    continue;
                };
                let dec = engine.evaluate_counterfactual(query, raw_val, span, is_as_of);
                match dec {
                    CounterfactualDecision::StripTurn => {
                        strip_set.insert(old_soa);
                    }
                    CounterfactualDecision::MaskSpan {
                        byte_start,
                        byte_end,
                    } => {
                        let list = outcome.masks.entry(old_soa).or_default();
                        if !list.contains(&(byte_start, byte_end)) {
                            list.push((byte_start, byte_end));
                        }
                    }
                    CounterfactualDecision::Keep => {
                        if ctx.decision_cfg.enabled
                            && ctx.decision_cfg.enable_candidate_rubric_rerank
                        {
                            let stale_v = score_is_superseded_or_stale_fast(&DecisionFeatureRow {
                                item_id: old_soa,
                                is_superseded_span: true,
                                is_active_latest_slot: false,
                                ..DecisionFeatureRow::default()
                            });
                            if stale_v.prob_milli >= 700 && stale_v.spread_confidence_milli >= 500 {
                                let list = outcome.masks.entry(old_soa).or_default();
                                if !list.contains(&(span.byte_start, span.byte_end)) {
                                    list.push((span.byte_start, span.byte_end));
                                }
                            }
                        }
                    }
                }
            }
            if !is_as_of {
                outcome
                    .authoritative_tail_lines
                    .push(engine.format_authoritative_update(
                        &entry.canonical_subject,
                        &entry.canonical_slot,
                        &entry.current_value,
                        entry.rev,
                        entry.rev.saturating_sub(1),
                    ));
            }
        }

        if !strip_set.is_empty() {
            scored_docs.retain(|(d, _)| !strip_set.contains(d));
        }
    }

    if has_entity_states && is_open_rec {
        let user_states = bitemporal.entity_states("user:self");
        let mut matched: Vec<&norma_engine::EntityStateEntry> = user_states
            .iter()
            .filter(|st| {
                st.scope.subsumes(target_scope)
                    && resolve_scoped_soa_doc(view, soa, ep, st.doc_id, target_scope).is_some()
            })
            .filter(|st| {
                let sl = st.slot.to_lowercase();
                let vl = st.value.to_lowercase();
                query_lower.split(|c: char| !c.is_alphanumeric()).any(|w| {
                    let ok_len = if w.is_ascii() {
                        w.len() >= 4
                    } else {
                        w.chars().count() >= 2
                    };
                    ok_len && (sl.contains(w) || vl.contains(w))
                })
            })
            .take(2)
            .collect();
        if !matched.is_empty() {
            matched.sort_by_key(|st| std::cmp::Reverse(st.valid_from_day));
            let mut summary = String::from("[USER_PROFILE_STATE]");
            for st in matched {
                summary.push(' ');
                summary.push_str(&st.slot);
                summary.push('=');
                summary.push_str(&st.value);
                summary.push(';');
            }
            outcome.delta_header_lines.push(summary);
        }
    }

    outcome
}
