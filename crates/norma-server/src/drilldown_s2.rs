use std::collections::BTreeSet;

use norma_core::{
    DefaultNarrativeSlicingEngine, DocTreeOutlineEntry, MAX_COMPILE_BYTES,
    NarrativeSlicingSubEngine, RecommendedDeref, SubqueryLegCoverage, estimate_tokens,
    extract_compact_evidence_snippet,
};
use norma_store::{CompileRequest, CompileResponse, NormaStore, StoreError};

use crate::blob_bridge::EvidenceSufficiencyReport;
use crate::drilldown_s2_text::{
    CAUSAL_ANSWER_CUES, MAX_INJECTED_CLAUSE_TOKENS, build_candidate_full_text, build_scoped_delta,
    compact_injected_clause, extract_auto_tile_base_prefix, extract_clause_atom_id,
    extract_clause_subject_prefix, extract_query_content_terms, strip_scoped_delta_lines,
};
use crate::iterative_planner::IterativePlanTrace;

pub(crate) const MAX_RECOMMENDED_DEREFS: usize = 3;
const MAX_OUTLINE_ENTRIES: usize = 16;
const MAX_BLOB_DRILL_SNIPPET_TOKENS: u32 = 140;
const MAX_NEIGHBOR_CLAUSES_ROUND2: usize = 6;
const MAX_NEIGHBOR_SEED_ATOMS: usize = 2;

struct InjectedItem {
    line: String,
    atom_id: Option<String>,
    blob_id: Option<String>,
    allow_evict: bool,
}

fn find_evict_idx(lines: &[String], q_terms: &[String]) -> Option<usize> {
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

fn append_s2_injected_lines(
    resp: &mut CompileResponse,
    existing_lines: &[String],
    injected: Vec<InjectedItem>,
    query: &str,
    q_terms: &[String],
    budget_tokens: u32,
) -> (usize, usize, usize) {
    if injected.is_empty() || budget_tokens == 0 {
        return (0, 0, 0);
    }
    let orig_full = resp.full_text.clone();
    let orig_delta = resp.delta_block.clone();
    let mut working_existing: Vec<String> = existing_lines.to_vec();
    let max_evict = if existing_lines.len() <= 4 {
        existing_lines.len().saturating_sub(1).min(1)
    } else {
        existing_lines.len().saturating_sub(4).min(2)
    };
    let mut evicted = 0usize;
    let mut kept_lines: Vec<String> = Vec::new();
    let mut kept_meta: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut best_pair: Option<(String, String)> = None;

    for item in injected {
        let mut cur_line = item.line.clone();
        let mut trial_existing = working_existing.clone();
        let mut trial_evicted = evicted;
        let mut compacted_for_headroom = false;
        let mut accepted: Option<(String, String, String)> = None;

        loop {
            let mut trial_added = kept_lines.clone();
            trial_added.push(cur_line.clone());
            let cand_delta = build_scoped_delta(&trial_existing, &trial_added);
            let cand_full = build_candidate_full_text(&orig_full, &orig_delta, &cand_delta);
            if cand_full.len() <= MAX_COMPILE_BYTES && estimate_tokens(&cand_full) <= budget_tokens
            {
                accepted = Some((cand_delta, cand_full, cur_line));
                break;
            }
            if !compacted_for_headroom {
                compacted_for_headroom = true;
                let base_delta = build_scoped_delta(&trial_existing, &kept_lines);
                let base_full = build_candidate_full_text(&orig_full, &orig_delta, &base_delta);
                let rem_tok = budget_tokens.saturating_sub(estimate_tokens(&base_full));
                if rem_tok >= 28 {
                    let shrunk =
                        compact_injected_clause(&cur_line, query, rem_tok.saturating_sub(2));
                    if shrunk != cur_line {
                        cur_line = shrunk;
                        continue;
                    }
                }
            }
            if item.allow_evict
                && trial_evicted < max_evict
                && let Some(ev_idx) = find_evict_idx(&trial_existing, q_terms)
            {
                trial_existing.remove(ev_idx);
                trial_evicted = trial_evicted.saturating_add(1);
                continue;
            }
            break;
        }

        if let Some((cand_delta, cand_full, final_line)) = accepted {
            working_existing = trial_existing;
            evicted = trial_evicted;
            kept_lines.push(final_line);
            kept_meta.push((item.atom_id, item.blob_id));
            best_pair = Some((cand_delta, cand_full));
        }
    }

    let Some((final_delta, final_full)) = best_pair else {
        return (0, 0, 0);
    };
    resp.delta_block = final_delta;
    resp.full_text = final_full;
    resp.tokens_used = estimate_tokens(&resp.full_text);
    let mut extra_atoms = 0usize;
    let mut extra_blobs = 0usize;
    for (aid_opt, bid_opt) in kept_meta {
        if let Some(aid) = aid_opt
            && !resp.delta_exposed.iter().any(|(id, _)| id == &aid)
        {
            resp.delta_exposed.push((aid, 1));
            extra_atoms = extra_atoms.saturating_add(1);
        }
        if let Some(bid) = bid_opt {
            if !resp.emitted_blobs.iter().any(|b| b == &bid) {
                resp.emitted_blobs.push(bid);
            }
            extra_blobs = extra_blobs.saturating_add(1);
        }
    }
    (kept_lines.len(), extra_atoms, extra_blobs)
}

fn extract_session_prefix(clause: &str) -> Option<&str> {
    let after_meta = clause.split_once("] ").map_or(clause, |(_, r)| r);
    let head = after_meta.split_whitespace().next()?;
    let subj = head.rsplit_once('.').map(|(s, _)| s)?;
    let rest = subj.strip_prefix("session:")?;
    let (sess, _) = rest.rsplit_once(':')?;
    subj.get(..("session:".len() + sess.len() + 1))
}

fn score_neighbor_clause_for_query(
    clause: &str,
    q_terms: &[String],
    gap_terms: &[String],
    seed_tile_bases: &[String],
    seed_subjects: &[String],
    seed_sessions: &[String],
    seed_is_question: bool,
) -> u32 {
    let low = clause.to_ascii_lowercase();
    let mut score = 0u32;
    let same_tile = extract_auto_tile_base_prefix(clause)
        .is_some_and(|base| seed_tile_bases.iter().any(|b| b == base));
    let same_subject = extract_clause_subject_prefix(clause)
        .is_some_and(|subj| seed_subjects.iter().any(|s| s == subj));
    let same_session =
        extract_session_prefix(clause).is_some_and(|sess| seed_sessions.iter().any(|s| s == sess));
    let mut gap_hits = 0usize;
    for gap in gap_terms {
        if !gap.is_empty() && low.contains(gap.as_str()) {
            gap_hits = gap_hits.saturating_add(1);
            score = score.saturating_add(450);
        }
    }
    let mut q_hits = 0usize;
    for tok in q_terms {
        if low.contains(tok.as_str()) {
            q_hits = q_hits.saturating_add(1);
            score = score.saturating_add(180);
        }
    }
    let has_causal = CAUSAL_ANSWER_CUES
        .iter()
        .any(|&cue| low.contains(cue) || clause.contains(cue));
    if same_tile {
        if gap_hits > 0 || q_hits > 0 {
            score = score.saturating_add(240);
        }
    } else if (same_subject || same_session)
        && (gap_hits > 0 || (has_causal && (q_hits > 0 || seed_is_question)))
    {
        score = score.saturating_add(340);
    } else if same_session && seed_is_question {
        score = score.saturating_add(280);
    }
    score
}

pub(crate) fn analyze_subquery_coverage_s2(
    store: &NormaStore,
    query: &str,
    resp: &CompileResponse,
    report: &mut EvidenceSufficiencyReport,
) {
    let cfg = store.narrative_slice_config();
    if !cfg.is_drilldown_s2_active() {
        return;
    }
    let engine = DefaultNarrativeSlicingEngine::new(cfg);
    let full_lower = resp.full_text.to_ascii_lowercase();
    report.subquery_coverage = engine.analyze_subquery_coverage(query, &full_lower);
}

pub(crate) fn enrich_evidence_report_s2(
    store: &NormaStore,
    space_id: &str,
    raw_query: &str,
    resp: &CompileResponse,
    report: &mut EvidenceSufficiencyReport,
) {
    let cfg = store.narrative_slice_config();
    if !cfg.is_drilldown_s2_active() {
        return;
    }
    let (clean_q, _) = norma_core::strip_prompt_metadata_wrapper(raw_query);
    let query = clean_q.as_ref();
    let engine = DefaultNarrativeSlicingEngine::new(cfg);
    let full_lower = resp.full_text.to_ascii_lowercase();

    let subquery_coverage: Vec<SubqueryLegCoverage> =
        engine.analyze_subquery_coverage(query, &full_lower);
    let doctree_outline: Vec<DocTreeOutlineEntry> =
        store.collect_space_doctree_outline(space_id, MAX_OUTLINE_ENTRIES);

    let mut recommended: Vec<RecommendedDeref> = Vec::with_capacity(MAX_RECOMMENDED_DEREFS);

    if cfg.is_blob_tile_4mib_active() {
        let tile_hits = store.search_blob_tiles_4mib(space_id, query, 2);
        for hit in tile_hits {
            if recommended.len() >= MAX_RECOMMENDED_DEREFS {
                break;
            }
            let span = hit
                .byte_end
                .saturating_sub(hit.byte_start)
                .clamp(512, 4_096);
            recommended.push(RecommendedDeref {
                kind: "blob_tile".into(),
                target_id: format!("@blob:{}", hit.blob_id),
                byte_offset: hit.byte_start,
                byte_limit: span,
                neighbor_turn_radius: 0,
                section_id: None,
                score_milli: hit.score_milli,
                reason: format!(
                    "blob_tile_{}_matched_{}_terms",
                    hit.tile_idx, hit.matched_terms
                ),
            });
        }
    }

    let has_uncovered_leg = subquery_coverage.iter().any(|l| !l.covered);
    if recommended.len() < MAX_RECOMMENDED_DEREFS
        && (!report.coverage_gaps.is_empty() || has_uncovered_leg)
        && let Some((top_atom_id, _)) = resp.delta_exposed.first()
    {
        recommended.push(RecommendedDeref {
            kind: "neighbor_turns".into(),
            target_id: format!("@atom:{top_atom_id}"),
            byte_offset: 0,
            byte_limit: 0,
            neighbor_turn_radius: 1,
            section_id: None,
            score_milli: 800,
            reason: "expand_adjacent_conversational_window".into(),
        });
    }

    if recommended.len() < MAX_RECOMMENDED_DEREFS && !doctree_outline.is_empty() {
        recommended.push(RecommendedDeref {
            kind: "doctree_section".into(),
            target_id: space_id.to_owned(),
            byte_offset: 0,
            byte_limit: 14_336,
            neighbor_turn_radius: 0,
            section_id: Some("all_arcs".into()),
            score_milli: 700,
            reason: "load_l3_plus_l2_doctree_arcs_within_16kib".into(),
        });
    }

    report.subquery_coverage = subquery_coverage;
    report.doctree_outline = doctree_outline;
    report.recommended_derefs = recommended;
}

pub(crate) fn run_s2_closed_loop_drilldown(
    store: &NormaStore,
    base_req: &CompileRequest,
    initial_resp: &mut CompileResponse,
    report: &EvidenceSufficiencyReport,
    trace: &mut IterativePlanTrace,
) -> Result<bool, StoreError> {
    let cfg = store.narrative_slice_config();
    if !cfg.is_drilldown_s2_active() {
        return Ok(false);
    }
    let (clean_q, _) = norma_core::strip_prompt_metadata_wrapper(base_req.query.trim());
    let query = clean_q.as_ref();
    if query.is_empty()
        || initial_resp.tier0_direct_answer.is_some()
        || initial_resp.delta_block.contains("[CLASSIFICATION_TASK]")
        || initial_resp.delta_block.contains("[SYNOPSIS ")
    {
        return Ok(false);
    }

    let delta_lines = strip_scoped_delta_lines(&initial_resp.delta_block);
    let mut existing_lines: BTreeSet<String> = delta_lines.iter().cloned().collect();
    let mut existing_ids: BTreeSet<String> = delta_lines
        .iter()
        .filter_map(|l| extract_clause_atom_id(l).map(ToOwned::to_owned))
        .collect();
    let existing_delta_low = initial_resp.delta_block.to_ascii_lowercase();
    let q_terms = extract_query_content_terms(query);
    let mut gap_terms: Vec<String> = report.coverage_gaps.clone();
    for leg in &report.subquery_coverage {
        if !leg.covered {
            for m in &leg.missing_terms {
                if !gap_terms.iter().any(|g| g == m) {
                    gap_terms.push(m.clone());
                }
            }
        }
    }

    let mut injected: Vec<InjectedItem> = Vec::new();

    let max_snip_tok = base_req
        .budget_tokens
        .saturating_div(3)
        .clamp(36, MAX_BLOB_DRILL_SNIPPET_TOKENS);
    if cfg.is_blob_tile_4mib_active() {
        let min_terms: u16 = if q_terms.len() >= 2 { 2 } else { 1 };
        let min_score: u32 = if q_terms.len() >= 2 { 400 } else { 650 };
        let hits = store.search_blob_tiles_4mib(&base_req.space_id, query, 2);
        for hit in hits {
            if hit.score_milli < min_score || hit.matched_terms < min_terms {
                continue;
            }
            let span_tag = format!(
                "@blob:{}[{}..{}]",
                hit.blob_id, hit.byte_start, hit.byte_end
            );
            if initial_resp.delta_block.contains(&span_tag) {
                continue;
            }
            let span = hit
                .byte_end
                .saturating_sub(hit.byte_start)
                .clamp(512, 4_096) as usize;
            if let Ok(Some(text)) = store.read_blob_tile_slice(
                &base_req.space_id,
                &hit.blob_id,
                hit.byte_start as usize,
                span,
            ) {
                let snippet = extract_compact_evidence_snippet(&text, query, max_snip_tok);
                let trimmed = snippet.trim();
                let probe_low = trimmed
                    .get(..trimmed.len().min(48))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !trimmed.is_empty()
                    && (probe_low.len() < 16 || !existing_delta_low.contains(&probe_low))
                {
                    let line = format!(
                        "[BLOB_TILE {span_tag}] \"{}\"",
                        trimmed.replace('"', "'").replace('\n', " ")
                    );
                    if existing_lines.insert(line.clone()) {
                        injected.push(InjectedItem {
                            line,
                            atom_id: None,
                            blob_id: Some(hit.blob_id),
                            allow_evict: true,
                        });
                    }
                }
            }
        }
    }

    let mut small_blob_candidates: Vec<String> = initial_resp.emitted_blobs.clone();
    for line in &delta_lines {
        let mut rest = line.as_str();
        while let Some(pos) = rest.find("@blob:") {
            let after = rest.get(pos + 6..).unwrap_or("");
            let tok_end = after
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != ':')
                .unwrap_or(after.len());
            if let Some(bid) = after.get(..tok_end)
                && !bid.is_empty()
                && !small_blob_candidates.iter().any(|b| b == bid)
            {
                small_blob_candidates.push(bid.to_owned());
            }
            rest = after.get(tok_end..).unwrap_or("");
        }
    }
    for bid in small_blob_candidates.into_iter().take(3) {
        let marker = format!("@blob:{bid}");
        if injected
            .iter()
            .any(|it| it.blob_id.as_deref() == Some(bid.as_str()))
        {
            continue;
        }
        if let Ok(Some(text)) = store.read_blob_tile_slice(&base_req.space_id, &bid, 0, 16_384) {
            let text_low = text.to_ascii_lowercase();
            let has_match =
                q_terms.is_empty() || q_terms.iter().any(|t| text_low.contains(t.as_str()));
            if !has_match {
                continue;
            }
            let snippet = extract_compact_evidence_snippet(&text, query, max_snip_tok);
            let trimmed = snippet.trim();
            let probe_low = trimmed
                .get(..trimmed.len().min(48))
                .unwrap_or("")
                .to_ascii_lowercase();
            if !trimmed.is_empty()
                && (probe_low.len() < 12 || !existing_delta_low.contains(&probe_low))
            {
                let line = format!(
                    "[BLOB_EXCERPT {marker}] \"{}\"",
                    trimmed.replace('"', "'").replace('\n', " ")
                );
                if existing_lines.insert(line.clone()) {
                    injected.push(InjectedItem {
                        line,
                        atom_id: None,
                        blob_id: Some(bid),
                        allow_evict: true,
                    });
                }
            }
        }
    }

    if report.subquery_coverage.len() >= 2 {
        for leg in report
            .subquery_coverage
            .iter()
            .filter(|l| !l.covered && !l.missing_terms.is_empty())
            .take(2)
        {
            let mut sub_req = base_req.clone();
            sub_req.query = leg.leg_query.clone();
            sub_req.budget_tokens = base_req.budget_tokens.min(360);
            if !initial_resp.prefix_hash.is_empty() {
                sub_req.known_prefix_hash = Some(initial_resp.prefix_hash.clone());
            }
            if let Ok(sub_resp) = store.compile_for_service(sub_req) {
                for line in strip_scoped_delta_lines(&sub_resp.delta_block)
                    .into_iter()
                    .take(2)
                {
                    let low = line.to_ascii_lowercase();
                    if !leg.missing_terms.iter().any(|m| low.contains(m.as_str())) {
                        continue;
                    }
                    let cid_opt = extract_clause_atom_id(&line).map(ToOwned::to_owned);
                    if let Some(ref cid) = cid_opt
                        && !existing_ids.insert(cid.clone())
                    {
                        continue;
                    }
                    let compact =
                        compact_injected_clause(&line, &leg.leg_query, MAX_INJECTED_CLAUSE_TOKENS);
                    if existing_lines.insert(compact.clone()) {
                        injected.push(InjectedItem {
                            line: compact,
                            atom_id: cid_opt,
                            blob_id: None,
                            allow_evict: true,
                        });
                    }
                }
                trace.followup_queries_run.push(leg.leg_query.clone());
            }
        }
    }

    let top_seed_is_question_or_tile = delta_lines
        .iter()
        .take(2)
        .any(|l| l.contains('?') || l.contains('？') || extract_auto_tile_base_prefix(l).is_some());
    let has_gap = !report.sufficient
        || !gap_terms.is_empty()
        || report.subquery_coverage.iter().any(|l| !l.covered)
        || top_seed_is_question_or_tile;
    if has_gap && !delta_lines.is_empty() {
        let min_seed_hits = if q_terms.len() >= 2 { 2usize } else { 1usize };
        let mut seed_scored: Vec<(usize, String, String)> = Vec::new();
        for line in &delta_lines {
            let Some(cid) = extract_clause_atom_id(line) else {
                continue;
            };
            let low = line.to_ascii_lowercase();
            let hits = q_terms.iter().filter(|t| low.contains(t.as_str())).count();
            if hits >= min_seed_hits {
                seed_scored.push((hits, cid.to_owned(), line.clone()));
            }
        }
        seed_scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        seed_scored.truncate(MAX_NEIGHBOR_SEED_ATOMS);

        if !seed_scored.is_empty() {
            let seed_ids: Vec<String> = seed_scored.iter().map(|(_, id, _)| id.clone()).collect();
            let mut seed_tile_bases: Vec<String> = Vec::new();
            let mut seed_subjects: Vec<String> = Vec::new();
            let mut seed_sessions: Vec<String> = Vec::new();
            let mut seed_is_question = false;
            for (_, _, line) in &seed_scored {
                if line.contains('?') || line.contains('？') {
                    seed_is_question = true;
                }
                if let Some(base) = extract_auto_tile_base_prefix(line)
                    && !seed_tile_bases.iter().any(|b| b == base)
                {
                    seed_tile_bases.push(base.to_owned());
                }
                if let Some(subj) = extract_clause_subject_prefix(line)
                    && !seed_subjects.iter().any(|s| s == subj)
                {
                    seed_subjects.push(subj.to_owned());
                }
                if let Some(sess) = extract_session_prefix(line)
                    && !seed_sessions.iter().any(|s| s == sess)
                {
                    seed_sessions.push(sess.to_owned());
                }
            }
            let neighbors = store.collect_neighbor_turn_clauses(
                &base_req.space_id,
                &seed_ids,
                1,
                MAX_NEIGHBOR_CLAUSES_ROUND2,
            );
            let mut ranked_nb: Vec<(u32, usize, String, String)> = neighbors
                .into_iter()
                .enumerate()
                .map(|(idx, (aid, clause))| {
                    let sc = score_neighbor_clause_for_query(
                        &clause,
                        &q_terms,
                        &gap_terms,
                        &seed_tile_bases,
                        &seed_subjects,
                        &seed_sessions,
                        seed_is_question,
                    );
                    (sc, idx, aid, clause)
                })
                .collect();
            ranked_nb.sort_by(|a, b| {
                b.0.cmp(&a.0).then_with(|| {
                    if seed_is_question {
                        b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2))
                    } else {
                        a.2.cmp(&b.2)
                    }
                })
            });

            for (sc, _, aid, clause) in ranked_nb.into_iter().take(2) {
                if sc < 280 {
                    continue;
                }
                if let Some(cid) = extract_clause_atom_id(&clause)
                    && !existing_ids.insert(cid.to_owned())
                {
                    continue;
                }
                let compact = compact_injected_clause(
                    &clause,
                    query,
                    base_req
                        .budget_tokens
                        .saturating_div(3)
                        .clamp(40, MAX_INJECTED_CLAUSE_TOKENS),
                );
                if existing_lines.insert(compact.clone()) {
                    let is_tile_nb = extract_auto_tile_base_prefix(&clause)
                        .is_some_and(|base| seed_tile_bases.iter().any(|b| b == base));
                    injected.push(InjectedItem {
                        line: compact,
                        atom_id: Some(aid),
                        blob_id: None,
                        allow_evict: is_tile_nb || sc >= 450 || (seed_is_question && sc >= 280),
                    });
                }
            }
        }
    }

    if injected.is_empty() {
        return Ok(false);
    }

    let d2_cfg = store.decision_engine_config();
    if d2_cfg.enabled
        && d2_cfg.enable_tile_rubric_scoring
        && injected.iter().any(|it| it.blob_id.is_some())
        && injected.len() >= 2
    {
        let mut cands = Vec::with_capacity(injected.len().min(32));
        for (idx, item) in injected.iter().take(32).enumerate() {
            let text = item.line.as_str();
            cands.push(norma_store::recall::TileRubricCandidate {
                item_id: idx as u32,
                bm25_score_milli: if item.blob_id.is_some() { 950 } else { 800 },
                matched_terms: u16::try_from(q_terms.len().min(4)).unwrap_or(1),
                text,
                is_assistant_turn: text.contains("assistant") || text.contains("Assistant"),
            });
        }
        let verdicts =
            norma_store::recall::score_blob_tile_candidates_decision2(d2_cfg, query, &cands);
        let mut order: Vec<(usize, bool, u32)> = injected
            .iter()
            .enumerate()
            .map(|(idx, _)| {
                let v = verdicts.iter().find(|v| v.item_id as usize == idx);
                (
                    idx,
                    v.is_some_and(|x| x.answers_query),
                    v.map_or(0, |x| x.rubric_bonus_milli),
                )
            })
            .collect();
        order.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut reordered = Vec::with_capacity(injected.len());
        let mut slots: Vec<Option<InjectedItem>> = injected.into_iter().map(Some).collect();
        for (idx, _, _) in order {
            if let Some(it) = slots.get_mut(idx).and_then(Option::take) {
                reordered.push(it);
            }
        }
        injected = reordered;
    }

    let (added_count, extra_atoms, extra_blobs) = append_s2_injected_lines(
        initial_resp,
        &delta_lines,
        injected,
        query,
        &q_terms,
        base_req.budget_tokens,
    );
    if added_count == 0 {
        return Ok(false);
    }
    trace.extra_atoms_discovered = trace.extra_atoms_discovered.saturating_add(extra_atoms);
    trace.extra_blobs_discovered = trace.extra_blobs_discovered.saturating_add(extra_blobs);
    Ok(true)
}
