use std::collections::{BTreeMap, BTreeSet};

use norma_core::{
    ArithmeticHeaderSnapshot, Atom, ClaimAssertion, ConceptFacet, JsonValue, MAX_COMPILE_BYTES,
    ToJson, VerificationReport, detect_concept_facets, estimate_tokens, facet_expansion_terms,
    verify_claims_against_evidence,
};
use norma_store::{
    CompileRequest, CompileResponse, NormaStore, StoreError, project_chronological_timeline,
    project_deduplicated_set_enumeration,
};

use crate::blob_bridge::{EvidenceSufficiencyReport, build_evidence_sufficiency_report};

pub const MAX_ITERATIVE_COMPILE_ROUNDS: u8 = 3;
const MAX_FACET_EXPANSION_TERMS: usize = 3;
const MAX_GAP_BRIDGE_TERMS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IterativePlanTrace {
    pub rounds_executed: u8,
    pub followup_queries_run: Vec<String>,
    pub facets_expanded: Vec<String>,
    pub extra_atoms_discovered: usize,
    pub extra_blobs_discovered: usize,
}

impl ToJson for IterativePlanTrace {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("rounds_executed".into(), self.rounds_executed.to_json());
        m.insert(
            "followup_queries_run".into(),
            self.followup_queries_run.to_json(),
        );
        m.insert("facets_expanded".into(), self.facets_expanded.to_json());
        m.insert(
            "extra_atoms_discovered".into(),
            self.extra_atoms_discovered.to_json(),
        );
        m.insert(
            "extra_blobs_discovered".into(),
            self.extra_blobs_discovered.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl IterativePlanTrace {
    fn single_round() -> Self {
        Self {
            rounds_executed: 1,
            followup_queries_run: Vec::new(),
            facets_expanded: Vec::new(),
            extra_atoms_discovered: 0,
            extra_blobs_discovered: 0,
        }
    }
}

fn tokenize_lower(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn facet_label(facet: ConceptFacet) -> String {
    format!("{facet:?}")
}

fn expand_concept_facets_query(original_query: &str) -> Option<(String, Vec<String>)> {
    let orig_trimmed = original_query.trim();
    if orig_trimmed.is_empty() {
        return None;
    }
    let facets = detect_concept_facets(orig_trimmed);
    if facets.is_empty() {
        return None;
    }
    let orig_tokens = tokenize_lower(orig_trimmed);
    let mut chosen_terms: Vec<String> = Vec::with_capacity(MAX_FACET_EXPANSION_TERMS);
    let mut chosen_lower: BTreeSet<String> = BTreeSet::new();
    let mut expanded_facets: Vec<String> = Vec::new();

    for facet in facets {
        let mut facet_used = false;
        for &term in facet_expansion_terms(facet) {
            if chosen_terms.len() >= MAX_FACET_EXPANSION_TERMS {
                break;
            }
            let cleaned = term.trim();
            if cleaned.is_empty() {
                continue;
            }
            let lower = cleaned.to_ascii_lowercase();
            if orig_tokens.contains(&lower) || !chosen_lower.insert(lower) {
                continue;
            }
            chosen_terms.push(cleaned.to_owned());
            facet_used = true;
        }
        if facet_used {
            let label = facet_label(facet);
            if !expanded_facets.iter().any(|existing| existing == &label) {
                expanded_facets.push(label);
            }
        }
        if chosen_terms.len() >= MAX_FACET_EXPANSION_TERMS {
            break;
        }
    }

    if chosen_terms.is_empty() {
        return None;
    }
    Some((
        format!("{orig_trimmed} {}", chosen_terms.join(" ")),
        expanded_facets,
    ))
}

fn rebuild_delta_from_lines(lines: &[String], wrapped: bool) -> String {
    if !wrapped {
        return lines.join("\n");
    }
    let mut out = String::from("[SCOPED_DELTA]\n");
    for l in lines {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str("[/SCOPED_DELTA]");
    out
}

fn extract_round1_content_terms(query: &str) -> Vec<String> {
    const STOP_3PLUS: &[&str] = &[
        "the", "and", "for", "are", "was", "were", "has", "have", "had", "you", "your", "did",
        "does", "can", "could", "would", "should", "will", "with", "from", "into", "that", "this",
        "these", "those", "what", "when", "where", "which", "who", "whom", "whose", "why", "how",
        "all", "any", "not", "but", "about", "after", "before", "between", "during", "since",
        "until", "while", "please", "tell", "many", "much", "some", "there", "their", "they",
        "them",
    ];
    let mut out = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let low = raw.trim().to_ascii_lowercase();
        let min_len = if low.is_ascii() { 3 } else { 2 };
        if low.chars().count() < min_len || STOP_3PLUS.contains(&low.as_str()) {
            continue;
        }
        if seen.insert(low.clone()) {
            out.push(low);
        }
    }
    out
}

fn find_zero_overlap_round1_evict_idx(lines: &[String], q_terms: &[String]) -> Option<usize> {
    if lines.len() <= 1 || q_terms.is_empty() {
        return None;
    }
    lines.iter().rposition(|line| {
        if line.trim_start().starts_with("[!") {
            return false;
        }
        let low = line.to_ascii_lowercase();
        !q_terms.iter().any(|t| low.contains(t.as_str()))
    })
}

fn append_unique_lines_budgeted(
    delta_block: &mut String,
    full_text: &mut String,
    addition: &str,
    query: &str,
    budget_tokens: u32,
) {
    if addition.trim().is_empty() || budget_tokens == 0 {
        return;
    }
    let wrapped = delta_block.contains("[SCOPED_DELTA]") && delta_block.contains("[/SCOPED_DELTA]");
    let mut round1_lines: Vec<String> = delta_block
        .lines()
        .map(str::trim_end)
        .filter(|line| {
            let t = line.trim();
            !t.is_empty() && t != "[SCOPED_DELTA]" && t != "[/SCOPED_DELTA]"
        })
        .map(ToOwned::to_owned)
        .collect();
    let mut existing: BTreeSet<String> = round1_lines.iter().map(|l| l.trim().to_owned()).collect();
    let q_terms = extract_round1_content_terms(query);
    let max_evict = if round1_lines.len() <= 4 {
        round1_lines.len().saturating_sub(1).min(1)
    } else {
        round1_lines.len().saturating_sub(4).min(2)
    };
    let mut evicted = 0usize;
    let mut added_lines: Vec<String> = Vec::new();

    for raw_line in addition.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty()
            || trimmed == "[SCOPED_DELTA]"
            || trimmed == "[/SCOPED_DELTA]"
            || !existing.insert(trimmed.to_owned())
        {
            continue;
        }
        let mut trial_r1 = round1_lines.clone();
        let mut trial_evicted = evicted;
        let mut trial_added = added_lines.clone();
        trial_added.push(raw_line.to_owned());

        let mut accepted: Option<(String, String)> = None;
        loop {
            let mut combined = trial_r1.clone();
            combined.extend(trial_added.iter().cloned());
            let cand_delta = rebuild_delta_from_lines(&combined, wrapped);
            let cand_full = if !delta_block.is_empty() && full_text.contains(delta_block.as_str()) {
                full_text.replacen(delta_block.as_str(), &cand_delta, 1)
            } else {
                let mut f = full_text.clone();
                if !f.is_empty() && !f.ends_with('\n') {
                    f.push('\n');
                }
                f.push_str(&cand_delta);
                f
            };
            if cand_full.len() <= MAX_COMPILE_BYTES && estimate_tokens(&cand_full) <= budget_tokens
            {
                accepted = Some((cand_delta, cand_full));
                break;
            }
            if trial_evicted < max_evict
                && let Some(ev_idx) = find_zero_overlap_round1_evict_idx(&trial_r1, &q_terms)
            {
                trial_r1.remove(ev_idx);
                trial_evicted = trial_evicted.saturating_add(1);
                continue;
            }
            break;
        }

        if let Some((cand_delta, cand_full)) = accepted {
            round1_lines = trial_r1;
            evicted = trial_evicted;
            added_lines = trial_added;
            *delta_block = cand_delta;
            *full_text = cand_full;
        } else {
            break;
        }
    }
}

fn merge_followup_response(
    initial_resp: &mut CompileResponse,
    followup_resp: &CompileResponse,
    query: &str,
    budget_tokens: u32,
) -> (usize, usize) {
    let before_delta = initial_resp.delta_block.clone();
    append_unique_lines_budgeted(
        &mut initial_resp.delta_block,
        &mut initial_resp.full_text,
        &followup_resp.delta_block,
        query,
        budget_tokens,
    );
    if initial_resp.delta_block != before_delta {
        initial_resp.tokens_used = estimate_tokens(&initial_resp.full_text);
    }

    let mut extra_atoms = 0usize;
    for atom_id in &followup_resp.delta_exposed {
        if initial_resp.delta_block.contains(atom_id.0.as_str())
            && !initial_resp.delta_exposed.iter().any(|id| id == atom_id)
            && !initial_resp.pinned_prefix.iter().any(|id| id == atom_id)
        {
            initial_resp.delta_exposed.push(atom_id.clone());
            extra_atoms = extra_atoms.saturating_add(1);
        }
    }

    let mut extra_blobs = 0usize;
    for blob_id in &followup_resp.emitted_blobs {
        if initial_resp.delta_block.contains(blob_id.as_str())
            && !initial_resp.emitted_blobs.iter().any(|id| id == blob_id)
        {
            initial_resp.emitted_blobs.push(blob_id.clone());
            extra_blobs = extra_blobs.saturating_add(1);
        }
    }

    if initial_resp.tier0_direct_answer.is_none() && followup_resp.tier0_direct_answer.is_some() {
        initial_resp.tier0_direct_answer = followup_resp.tier0_direct_answer.clone();
    }

    (extra_atoms, extra_blobs)
}

pub(crate) fn build_arithmetic_headers(exposed_atoms: &[Atom]) -> ArithmeticHeaderSnapshot {
    let set_enum = project_deduplicated_set_enumeration(exposed_atoms);
    let timeline = project_chronological_timeline(exposed_atoms, None);
    let mut timeline_dates_iso = Vec::with_capacity(timeline.entries.len());
    for ev in &timeline.entries {
        let date = ev.iso_date.trim();
        if !date.is_empty() && !timeline_dates_iso.iter().any(|existing| existing == date) {
            timeline_dates_iso.push(date.to_owned());
        }
    }
    ArithmeticHeaderSnapshot {
        active_set_count: Some(set_enum.total_matched),
        timeline_event_count: Some(timeline.entries.len()),
        timeline_span_days: timeline.span_days,
        timeline_dates_iso,
    }
}

pub(crate) fn plan_followup_query(
    original_query: &str,
    report: &EvidenceSufficiencyReport,
    round: u8,
) -> Option<(String, Vec<String>)> {
    if report.sufficient {
        return None;
    }
    let orig_trimmed = original_query.trim();
    if orig_trimmed.is_empty() {
        return None;
    }

    match round {
        2 => {
            if let Some(suggested) = report
                .suggested_followup_queries
                .iter()
                .map(|q| q.trim())
                .find(|q| !q.is_empty() && !q.eq_ignore_ascii_case(orig_trimmed))
            {
                return Some((suggested.to_owned(), Vec::new()));
            }
            let orig_tokens = tokenize_lower(orig_trimmed);
            let mut extra_terms: Vec<String> = Vec::with_capacity(MAX_GAP_BRIDGE_TERMS);
            let mut seen_lower: BTreeSet<String> = BTreeSet::new();
            for raw in report
                .coverage_gaps
                .iter()
                .chain(report.bridge_candidates.iter())
            {
                if extra_terms.len() >= MAX_GAP_BRIDGE_TERMS {
                    break;
                }
                let cleaned = raw.trim();
                if cleaned.is_empty() {
                    continue;
                }
                let lower = cleaned.to_ascii_lowercase();
                if orig_tokens.contains(&lower) || !seen_lower.insert(lower) {
                    continue;
                }
                extra_terms.push(cleaned.to_owned());
            }
            if extra_terms.is_empty() {
                return None;
            }
            Some((
                format!("{orig_trimmed} {}", extra_terms.join(" ")),
                Vec::new(),
            ))
        }
        3 => expand_concept_facets_query(orig_trimmed),
        _ => None,
    }
}

pub(crate) fn run_bounded_iterative_compile(
    store: &NormaStore,
    base_req: &CompileRequest,
    initial_resp: &mut CompileResponse,
    max_rounds: u8,
) -> Result<IterativePlanTrace, StoreError> {
    let clamped_max = max_rounds.clamp(1, MAX_ITERATIVE_COMPILE_ROUNDS);
    let mut trace = IterativePlanTrace::single_round();
    if clamped_max <= 1
        || base_req.query.trim().is_empty()
        || initial_resp.tier0_direct_answer.is_some()
        || initial_resp.delta_block.contains("[CLASSIFICATION_TASK]")
        || initial_resp.delta_block.contains("[SYNOPSIS ")
    {
        return Ok(trace);
    }

    let mut seen_queries: BTreeSet<String> = BTreeSet::new();
    seen_queries.insert(base_req.query.trim().to_ascii_lowercase());

    for round in 2..=clamped_max {
        let mut report =
            build_evidence_sufficiency_report(&base_req.query, initial_resp, None, false, None);
        if round == 2 {
            crate::drilldown_s2::analyze_subquery_coverage_s2(
                store,
                &base_req.query,
                initial_resp,
                &mut report,
            );
        }
        let mut ran_followup = false;
        if !report.sufficient
            && let Some((followup_query, facets)) =
                plan_followup_query(&base_req.query, &report, round)
        {
            let normalized_key = followup_query.trim().to_ascii_lowercase();
            if !normalized_key.is_empty() && seen_queries.insert(normalized_key) {
                let mut followup_req = base_req.clone();
                followup_req.query = followup_query.clone();
                if !initial_resp.prefix_hash.is_empty() {
                    followup_req.known_prefix_hash = Some(initial_resp.prefix_hash.clone());
                }

                let followup_resp = store.compile_for_service(followup_req)?;
                let (extra_atoms, extra_blobs) = merge_followup_response(
                    initial_resp,
                    &followup_resp,
                    &base_req.query,
                    base_req.budget_tokens,
                );

                trace.rounds_executed = trace.rounds_executed.saturating_add(1);
                trace.followup_queries_run.push(followup_query);
                for facet in facets {
                    if !trace
                        .facets_expanded
                        .iter()
                        .any(|existing| existing == &facet)
                    {
                        trace.facets_expanded.push(facet);
                    }
                }
                trace.extra_atoms_discovered =
                    trace.extra_atoms_discovered.saturating_add(extra_atoms);
                trace.extra_blobs_discovered =
                    trace.extra_blobs_discovered.saturating_add(extra_blobs);
                ran_followup = true;
            }
        }
        if round == 2 {
            let s2_did_work = crate::drilldown_s2::run_s2_closed_loop_drilldown(
                store,
                base_req,
                initial_resp,
                &report,
                &mut trace,
            )?;
            if s2_did_work && !ran_followup {
                trace.rounds_executed = trace.rounds_executed.saturating_add(1);
            }
        }
        if report.sufficient {
            break;
        }
    }

    Ok(trace)
}

pub(crate) fn run_evidence_verifier_gate(
    claims: Option<&[ClaimAssertion]>,
    exposed_atoms: &[Atom],
) -> (ArithmeticHeaderSnapshot, VerificationReport) {
    let arith = build_arithmetic_headers(exposed_atoms);
    let report = match claims {
        Some(explicit_claims) => {
            verify_claims_against_evidence(explicit_claims, exposed_atoms, Some(&arith))
        }
        None => {
            let auto_claims = if exposed_atoms.is_empty() {
                Vec::new()
            } else {
                vec![ClaimAssertion {
                    claim_id: "compiled_evidence_summary".into(),
                    cited_atom_ids: exposed_atoms.iter().map(|a| a.atom_id.clone()).collect(),
                    claimed_count: arith.active_set_count,
                    claimed_date_iso: None,
                    claimed_span_days: None,
                }]
            };
            verify_claims_against_evidence(&auto_claims, exposed_atoms, Some(&arith))
        }
    };
    (arith, report)
}
