use norma_core::compiler::{parse_reference_date_iso, resolve_query_temporal_anchors};
use norma_core::decision_engine::{
    ChoiceOptionScore, DECISION2_MAX_OPTIONS, DecisionEngineConfig, score_ttl_exemplar_class,
};
use norma_core::geo_hierarchy::is_geo_or_causal_query;
use norma_core::query_planner::has_relational_hop_cues;
use norma_core::tier0_solver::compute_deduplicated_count;
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, LifecycleState, MultiScaleSymbolicClassifier,
    QueryIntent, SymbolicEnsembleDecision,
};

use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;
use norma_engine::native_db::soa_meta::SoaMetaIndex;
use norma_engine::native_db::space::ResolvedRelationChain;

use crate::derived_cache_types::DocId;

use super::score_table::CandScore;
use super::tier0_active_facts::parse_compositional_query_normalized;
use super::tier0_causal::solve_relational_tier0;
use super::tier0_temporal::{is_day_diff_query, solve_temporal_tier0};

const MIN_CLASSIFIER_FALLBACK_EXEMPLARS: usize = 6;
const MIN_DENSE_BANK_EXEMPLARS: usize = 24;
const MIN_DENSE_BANK_CLASSES: usize = 4;
const EXEMPLAR_BANK_MARGIN_MILLI: u32 = 220;

#[inline]
fn base_exemplar_atom_id(id: &str) -> &str {
    id.split('#').next().unwrap_or(id)
}

fn push_unique_boost_id(dst: &mut Vec<String>, raw_id: &str) {
    let base = base_exemplar_atom_id(raw_id);
    if !base.is_empty() && !dst.iter().any(|x| x == base) {
        dst.push(base.to_owned());
    }
}

pub(crate) struct Tier0Outcome {
    pub(crate) intent: QueryIntent,
    pub(crate) direct_answer: Option<String>,
    pub(crate) extra_delta_lines: Vec<String>,
    pub(crate) boost_atom_ids: Vec<String>,
    pub(crate) annotate_temporal: bool,
}

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    !nb.is_empty()
        && nb.len() <= hb.len()
        && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

#[inline]
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn contains_bounded_icase(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + nb.len() <= hb.len() {
        if let Some(win) = hb.get(i..i + nb.len())
            && win.eq_ignore_ascii_case(nb)
        {
            let left_ok = i == 0 || !hb[i - 1].is_ascii_alphanumeric();
            let right_ok = i + nb.len() == hb.len() || !hb[i + nb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

pub(super) fn looks_like_classification_prompt(q: &str) -> bool {
    let trimmed = q.trim();
    if trimmed.is_empty() {
        return false;
    }
    const SUFFIXES: [&str; 5] = ["label:", "category:", "answer:", "class:", "intent:"];
    if SUFFIXES.iter().any(|suf| {
        trimmed.len() >= suf.len()
            && trimmed
                .as_bytes()
                .get(trimmed.len() - suf.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suf.as_bytes()))
    }) {
        return true;
    }
    const KEYWORDS: [&str; 7] = [
        "label",
        "category",
        "class",
        "classify",
        "intent",
        "sentiment",
        "topic",
    ];
    KEYWORDS
        .iter()
        .any(|kw| contains_bounded_icase(trimmed, kw))
}

fn apply_classifier_decision(
    clf: &MultiScaleSymbolicClassifier,
    decision_cfg: DecisionEngineConfig,
    q: &str,
    k: usize,
    margin_milli: u32,
    outcome: &mut Tier0Outcome,
) -> bool {
    let Some(res) = clf.classify(q, k, margin_milli) else {
        return false;
    };
    let d2_ttl_verdict = if decision_cfg.enabled
        && decision_cfg.enable_ttl_choice_calibration
        && (2..=DECISION2_MAX_OPTIONS).contains(&res.class_votes.len())
    {
        let opts: Vec<ChoiceOptionScore> = res
            .class_votes
            .iter()
            .enumerate()
            .map(|(i, (lbl, vote))| ChoiceOptionScore {
                option_index: i as u8,
                label: lbl.clone(),
                raw_logit_milli: i32::try_from((*vote).min(1_000))
                    .unwrap_or(1_000)
                    .saturating_mul(6),
            })
            .collect();
        score_ttl_exemplar_class(&opts).ok()
    } else {
        None
    };

    match res.decision {
        SymbolicEnsembleDecision::DirectAnswer(ans) => {
            if !ans.answer.trim().is_empty() {
                outcome.direct_answer = Some(ans.answer);
            }
            for sid in ans.supporting_atom_ids {
                push_unique_boost_id(&mut outcome.boost_atom_ids, &sid);
            }
        }
        SymbolicEnsembleDecision::TieBreak {
            boundary_exemplars,
            formatted_hint,
        } => {
            let promoted = d2_ttl_verdict.as_ref().is_some_and(|v| {
                v.spread_confidence_milli >= 680
                    && v.margin_milli >= 180
                    && v.prob_milli >= 450
                    && res
                        .class_votes
                        .get(usize::from(v.winning_index))
                        .is_some_and(|(lbl, _)| lbl == &res.predicted_label)
            });
            for b in boundary_exemplars {
                push_unique_boost_id(&mut outcome.boost_atom_ids, &b.id);
            }
            if promoted {
                outcome.direct_answer = Some(res.predicted_label);
            } else {
                if let Some(ref v) = d2_ttl_verdict {
                    let top_lbl = res
                        .class_votes
                        .get(usize::from(v.winning_index))
                        .map_or(res.predicted_label.as_str(), |(l, _)| l.as_str());
                    outcome.extra_delta_lines.push(format!(
                        "[DECISION2_TTL_CHOICE top={top_lbl} prob={} spread_conf={} margin={}]",
                        v.prob_milli, v.spread_confidence_milli, v.margin_milli
                    ));
                }
                for line in formatted_hint.lines() {
                    let t = line.trim();
                    if !t.is_empty() {
                        outcome.extra_delta_lines.push(t.to_owned());
                    }
                }
            }
        }
    }
    true
}

fn run_exemplar_classifier(
    meta: &SoaMetaIndex,
    clf: Option<&MultiScaleSymbolicClassifier>,
    decision_cfg: DecisionEngineConfig,
    q: &str,
    min_exemplars: usize,
    outcome: &mut Tier0Outcome,
) -> bool {
    if !meta.has_potential_exemplars {
        return false;
    }
    let Some(clf) = clf else {
        return false;
    };
    if clf.len() < min_exemplars || (min_exemplars > 1 && clf.num_classes() < 2) {
        return false;
    }
    apply_classifier_decision(clf, decision_cfg, q, 7, 150, outcome)
}

fn is_speculative_query(query: &str) -> bool {
    const EN: [&str; 3] = ["what if ", "suppose ", "hypothetically "];
    EN.iter().any(|p| starts_with_ignore_ascii_case(query, p))
        || query.starts_with("如果")
        || query.starts_with("假设")
}

fn is_count_query(query: &str) -> bool {
    const EN: [&str; 3] = ["how many", "total number", "count"];
    const ZH: [&str; 3] = ["多少个", "几个", "总计"];
    EN.iter().any(|p| contains_ignore_ascii_case(query, p)) || ZH.iter().any(|p| query.contains(p))
}

#[inline]
fn might_trigger_single_fact_tier0(q: &str) -> bool {
    if !q.is_ascii() {
        return q.chars().any(|c| {
            matches!(
                c,
                '的' | '哪'
                    | '天'
                    | '在'
                    | '属'
                    | '位'
                    | '国'
                    | '省'
                    | '市'
                    | '洲'
                    | '类'
                    | '几'
                    | '多'
                    | '?'
                    | '？'
            )
        });
    }
    let b = q.as_bytes();
    let mut has_space = false;
    for &ch in b {
        if ch == b'?' || ch == b'\'' {
            return true;
        }
        if ch == b' ' {
            has_space = true;
        }
    }
    if !has_space {
        return contains_ignore_ascii_case(q, "category");
    }
    const SPACE_CUES: [&str; 15] = [
        "what ", "which ", "where ", "who ", "how ", " of ", " in ", " at ", " is ", " was ",
        " are ", " does ", " did ", " has ", " have ",
    ];
    if SPACE_CUES.iter().any(|c| contains_ignore_ascii_case(q, c)) {
        return true;
    }
    const WORD_PREFIX_CUES: [&str; 9] = [
        "live",
        "located",
        "headquartered",
        "work",
        "category",
        "day",
        "current",
        "latest",
        "now",
    ];
    let qb = q.as_bytes();
    WORD_PREFIX_CUES.iter().any(|c| {
        let nb = c.as_bytes();
        qb.len() >= nb.len()
            && (0..=qb.len() - nb.len()).any(|i| {
                (i == 0 || qb.get(i - 1).is_some_and(u8::is_ascii_whitespace))
                    && qb
                        .get(i..i + nb.len())
                        .is_some_and(|w| w.eq_ignore_ascii_case(nb))
            })
    })
}

fn collect_cand_atoms<'a>(
    soa: &SpaceSoaArena,
    ep: &'a EpistemicState,
    scored_docs: &[(DocId, CandScore)],
) -> Vec<&'a Atom> {
    scored_docs
        .iter()
        .filter_map(|&(d, _)| soa.atom_id_at(d).and_then(|aid| ep.get_atom(aid)))
        .collect()
}

fn is_conversational_subject(subject: &str) -> bool {
    subject.starts_with("turn:")
        || subject.starts_with("session:")
        || subject.starts_with("sess:")
        || subject.starts_with("conv:")
        || subject.starts_with("chat:")
        || subject.starts_with("msg:")
}

fn collect_concrete_set_dedup_items(cand_atoms: &[&Atom]) -> Vec<String> {
    let mut items = Vec::new();
    for atom in cand_atoms {
        if atom.status != LifecycleState::Active {
            continue;
        }
        if let AtomKind::State {
            subject,
            cardinality: Cardinality::Set,
            value: AtomValue::Literal(val) | AtomValue::Sym(val),
            ..
        } = &atom.kind
            && !is_conversational_subject(subject)
        {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed.len() <= 96 {
                items.push(trimmed.to_owned());
            }
        }
    }
    items
}

pub(crate) struct Tier0Preloaded<'a> {
    pub(crate) meta: &'a SoaMetaIndex,
    pub(crate) classifier: Option<&'a MultiScaleSymbolicClassifier>,
    pub(crate) triples: Option<&'a [norma_core::DeclarativeTriple]>,
    pub(crate) pre_chain: Option<&'a ResolvedRelationChain>,
    pub(crate) synopsis_lines: Vec<String>,
    pub(crate) decision_cfg: DecisionEngineConfig,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_tier0_and_enrich(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    pre: Tier0Preloaded<'_>,
    query: &str,
    intent: QueryIntent,
    scored_docs: &[(DocId, CandScore)],
    question_date: Option<&str>,
    reference_timestamp_ms: Option<i64>,
) -> Tier0Outcome {
    let q = query.trim();
    let q_anchors = if (question_date.is_some() || reference_timestamp_ms.is_some())
        && !matches!(
            intent,
            QueryIntent::LongDocumentSummary | QueryIntent::InContextClassification
        ) {
        resolve_query_temporal_anchors(q, question_date, reference_timestamp_ms)
    } else {
        Vec::new()
    };
    let mut outcome = Tier0Outcome {
        intent,
        direct_answer: None,
        extra_delta_lines: Vec::new(),
        boost_atom_ids: Vec::new(),
        annotate_temporal: matches!(intent, QueryIntent::TemporalReasoning)
            || !q_anchors.is_empty(),
    };
    if q.is_empty() {
        outcome.intent = QueryIntent::SingleFact;
        outcome.annotate_temporal = false;
        return outcome;
    }
    if let Some(clf) = pre.classifier
        && (pre.meta.is_exemplar_bank
            || (pre.meta.has_potential_exemplars
                && clf.len() >= MIN_DENSE_BANK_EXEMPLARS
                && clf.num_classes() >= MIN_DENSE_BANK_CLASSES))
    {
        outcome.intent = QueryIntent::InContextClassification;
        outcome.annotate_temporal = false;
        let _ = apply_classifier_decision(
            clf,
            pre.decision_cfg,
            q,
            9,
            EXEMPLAR_BANK_MARGIN_MILLI,
            &mut outcome,
        );
        return outcome;
    }
    if is_speculative_query(q) {
        return outcome;
    }

    match intent {
        QueryIntent::InContextClassification => {
            let _ = run_exemplar_classifier(
                pre.meta,
                pre.classifier,
                pre.decision_cfg,
                q,
                1,
                &mut outcome,
            );
        }
        QueryIntent::MultiHopRelational => {
            let cand_atoms = collect_cand_atoms(soa, ep, scored_docs);
            let res = solve_relational_tier0(pre.pre_chain, pre.triples, q, &cand_atoms, true);
            outcome.direct_answer = res.direct_answer;
            outcome.boost_atom_ids.extend(res.boost_atom_ids);
            outcome.extra_delta_lines.extend(res.active_fact_lines);
        }
        QueryIntent::TemporalReasoning => {
            let cand_atoms = collect_cand_atoms(soa, ep, scored_docs);
            let (ans, ids) = solve_temporal_tier0(q, &cand_atoms);
            outcome.direct_answer = ans;
            outcome.boost_atom_ids.extend(ids);
            if outcome.direct_answer.is_none() && has_relational_hop_cues(q) {
                let rel = solve_relational_tier0(pre.pre_chain, pre.triples, q, &cand_atoms, true);
                outcome.direct_answer = rel.direct_answer;
                outcome.boost_atom_ids.extend(rel.boost_atom_ids);
                outcome.extra_delta_lines.extend(rel.active_fact_lines);
            }
        }
        QueryIntent::LongDocumentSummary => {
            outcome.extra_delta_lines = pre.synopsis_lines;
        }
        QueryIntent::MultiSessionEnumeration => {
            if is_count_query(q) && scored_docs.len() >= 2 {
                let cand_atoms = collect_cand_atoms(soa, ep, scored_docs);
                let items = collect_concrete_set_dedup_items(&cand_atoms);
                if items.len() >= 2 {
                    let refs: Vec<&str> = items.iter().map(String::as_str).collect();
                    let dedup = compute_deduplicated_count(&refs);
                    if dedup.count > 0 && dedup.count < items.len() {
                        outcome.extra_delta_lines.push(format!(
                            "[ENUM_DEDUP_HINT] distinct_evidence_items={}",
                            dedup.count
                        ));
                    }
                }
            }
        }
        QueryIntent::SingleFact | QueryIntent::AbstentionCheck => {
            if matches!(intent, QueryIntent::SingleFact)
                && pre.meta.has_potential_exemplars
                && looks_like_classification_prompt(q)
                && run_exemplar_classifier(
                    pre.meta,
                    pre.classifier,
                    pre.decision_cfg,
                    q,
                    MIN_CLASSIFIER_FALLBACK_EXEMPLARS,
                    &mut outcome,
                )
            {
                return outcome;
            }
            let might_rel_hop = (q.contains('?')
                || q.contains('？')
                || !q.is_ascii()
                || q.contains("'s")
                || q.bytes().filter(|&b| b == b' ').count() >= 2)
                && has_relational_hop_cues(q);
            if !might_trigger_single_fact_tier0(q) && !might_rel_hop {
                if !q_anchors.is_empty()
                    && let Some(ref_iso) =
                        parse_reference_date_iso(question_date, reference_timestamp_ms)
                {
                    outcome.extra_delta_lines.push(format!(
                        "[QUERY_TEMPORAL_ANCHOR] reference_date={ref_iso} resolved_target={}",
                        q_anchors.join(", ")
                    ));
                }
                return outcome;
            }
            if is_day_diff_query(q) {
                outcome.annotate_temporal = true;
                let cand_atoms = collect_cand_atoms(soa, ep, scored_docs);
                let (ans, ids) = solve_temporal_tier0(q, &cand_atoms);
                outcome.direct_answer = ans;
                outcome.boost_atom_ids.extend(ids);
            } else {
                let is_compositional = parse_compositional_query_normalized(q).is_some();
                if is_compositional || is_geo_or_causal_query(q) || might_rel_hop {
                    let cand_atoms = collect_cand_atoms(soa, ep, scored_docs);
                    let res = solve_relational_tier0(
                        pre.pre_chain,
                        pre.triples,
                        q,
                        &cand_atoms,
                        is_compositional,
                    );
                    outcome.direct_answer = res.direct_answer;
                    outcome.boost_atom_ids.extend(res.boost_atom_ids);
                    if is_compositional {
                        outcome.extra_delta_lines.extend(res.active_fact_lines);
                    }
                }
            }
        }
    }

    if outcome.direct_answer.is_none()
        && !q_anchors.is_empty()
        && !matches!(
            outcome.intent,
            QueryIntent::LongDocumentSummary | QueryIntent::InContextClassification
        )
        && let Some(ref_iso) = parse_reference_date_iso(question_date, reference_timestamp_ms)
    {
        let line = format!(
            "[QUERY_TEMPORAL_ANCHOR] reference_date={ref_iso} resolved_target={}",
            q_anchors.join(", ")
        );
        if !outcome.extra_delta_lines.contains(&line) {
            outcome.extra_delta_lines.push(line);
        }
    }

    outcome
}
