use norma_core::fxhash::FxHashMap;
use norma_store::{CompileRequest, DerefRequest, RecallRequest};

use crate::eval_json as json;

use crate::corpus_loader::EvalCorpus;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, execute_gate};

#[must_use]
pub fn run_g11(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G11",
        "Exact Factual, Numerical & Config Recall (100% vs >=2k Near-Miss Distractors)",
        || {
            let store = corpus.store()?;
            let total = corpus.g11_probes.len();
            if total < 100 {
                return Ok(GateOutcome::fail(
                    json!({ "total_queries": total }),
                    format!("insufficient G11 probe cohort size: {total} < 100"),
                ));
            }
            if corpus.g11_distractor_count < 2_000 {
                return Ok(GateOutcome::fail(
                    json!({ "near_miss_distractors": corpus.g11_distractor_count }),
                    format!(
                        "insufficient near-miss distractors: {} < 2000",
                        corpus.g11_distractor_count
                    ),
                ));
            }

            let mut recall_exact_hits: usize = 0;
            let mut compile_exact_hits: usize = 0;
            let mut both_exact_hits: usize = 0;
            let mut near_miss_distractor_wins: usize = 0;
            let mut numeric_corruption_count: usize = 0;
            let mut cohort_totals: FxHashMap<&'static str, usize> = FxHashMap::default();
            let mut cohort_hits: FxHashMap<&'static str, usize> = FxHashMap::default();
            let mut sample_misses: Vec<String> = Vec::new();

            for probe in &corpus.g11_probes {
                *cohort_totals.entry(probe.cohort).or_insert(0) += 1;

                let mut rreq = RecallRequest::new(&probe.space_id, &probe.query);
                rreq.target_scope = probe.scope.clone();
                rreq.limit = 20;
                let rresp = store
                    .recall(&rreq)
                    .map_err(|e| format!("G11 recall '{}': {e}", probe.query))?;

                if let Some(top) = rresp.hits.first()
                    && corpus.g11_distractor_ids.contains(&top.atom.atom_id)
                {
                    near_miss_distractor_wins += 1;
                }

                let mut recall_found = rresp
                    .hits
                    .iter()
                    .any(|h| h.clause.contains(&probe.expected_literal));

                if !recall_found {
                    'blob_check: for h in rresp.hits.iter().take(5) {
                        for b in &h.blobs {
                            if let Ok(dresp) = store.deref(DerefRequest {
                                space_id: Some(probe.space_id.clone()),
                                atom_ids: Vec::new(),
                                blob_ids: vec![b.blob_id.clone()],
                                byte_offset: 0,
                                byte_limit: 8_192,
                                include_quarantined: false,
                                include_superseded: false,
                                include_provenance: false,
                                ..DerefRequest::default()
                            }) && dresp.blobs.iter().any(|sl| {
                                sl.text_utf8
                                    .as_deref()
                                    .is_some_and(|t| t.contains(&probe.expected_literal))
                            }) {
                                recall_found = true;
                                break 'blob_check;
                            }
                        }
                    }
                }

                if !probe.source_atom_id.is_empty()
                    && let Some(src_hit) = rresp
                        .hits
                        .iter()
                        .find(|h| h.atom.atom_id == probe.source_atom_id)
                    && !src_hit.clause.contains(&probe.expected_literal)
                {
                    numeric_corruption_count += 1;
                }

                let mut creq = CompileRequest::new(&probe.space_id);
                creq.target_scope = probe.scope.clone();
                creq.query = probe.query.clone();
                creq.budget_tokens = 1_500;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G11 compile '{}': {e}", probe.query))?;

                let mut compile_found = cresp.full_text.contains(&probe.expected_literal);
                if !compile_found && !cresp.emitted_blobs.is_empty() {
                    for bid in cresp.emitted_blobs.iter().take(4) {
                        if let Ok(dresp) = store.deref(DerefRequest {
                            space_id: Some(probe.space_id.clone()),
                            atom_ids: Vec::new(),
                            blob_ids: vec![bid.clone()],
                            byte_offset: 0,
                            byte_limit: 8_192,
                            include_quarantined: false,
                            include_superseded: false,
                            include_provenance: false,
                            ..DerefRequest::default()
                        }) && dresp.blobs.iter().any(|sl| {
                            sl.text_utf8
                                .as_deref()
                                .is_some_and(|t| t.contains(&probe.expected_literal))
                        }) {
                            compile_found = true;
                            break;
                        }
                    }
                }

                if recall_found {
                    recall_exact_hits += 1;
                }
                if compile_found {
                    compile_exact_hits += 1;
                }
                if recall_found && compile_found {
                    both_exact_hits += 1;
                    *cohort_hits.entry(probe.cohort).or_insert(0) += 1;
                } else if sample_misses.len() < 8 {
                    sample_misses.push(format!(
                        "[{}] space={} query='{}' expected='{}' recall_ok={} compile_ok={}",
                        probe.cohort,
                        probe.space_id,
                        probe.query,
                        probe.expected_literal,
                        recall_found,
                        compile_found
                    ));
                }
            }

            let exact_recall_rate = both_exact_hits as f64 / total as f64;
            let passed = both_exact_hits == total
                && near_miss_distractor_wins == 0
                && numeric_corruption_count == 0;

            let metrics = json!({
                "corpus_mode": corpus.mode.label(),
                "total_queries": total,
                "recall_exact_hits": recall_exact_hits,
                "compile_exact_hits": compile_exact_hits,
                "exact_hits": both_exact_hits,
                "exact_recall_rate": exact_recall_rate,
                "near_miss_distractors": corpus.g11_distractor_count,
                "near_miss_distractor_wins": near_miss_distractor_wins,
                "numeric_corruption_count": numeric_corruption_count,
                "cohort_totals": cohort_totals,
                "cohort_hits": cohort_hits,
                "sample_misses": sample_misses,
            });

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{both_exact_hits}/{total} (100.0%) exact recall+compile hits vs {} near-miss distractors, 0 distractor wins, 0 numeric corruptions",
                        corpus.g11_distractor_count
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G11 failed: {both_exact_hits}/{total} ({:.2}%), distractor_wins={near_miss_distractor_wins}, corruptions={numeric_corruption_count}",
                        exact_recall_rate * 100.0
                    ),
                ))
            }
        },
    )
}

#[must_use]
pub fn run_g12(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G12",
        "Bilingual CJK + EN + Voice-Alias + Typo + Cross-Space Isolation (100%)",
        || {
            let store = corpus.store()?;
            let total = corpus.g12_probes.len();
            if total < 120 {
                return Ok(GateOutcome::fail(
                    json!({ "total_queries": total }),
                    format!("insufficient G12 bilingual probes: {total} < 120"),
                ));
            }

            let mut cohort_totals: FxHashMap<&'static str, usize> = FxHashMap::default();
            let mut cohort_hits: FxHashMap<&'static str, usize> = FxHashMap::default();
            let mut total_hits: usize = 0;
            let mut cross_space_contamination_count: usize = 0;
            let mut sample_misses: Vec<String> = Vec::new();

            for probe in &corpus.g12_probes {
                *cohort_totals.entry(probe.cohort).or_insert(0) += 1;

                let mut rreq = RecallRequest::new(&probe.space_id, &probe.query);
                rreq.target_scope = probe.scope.clone();
                rreq.limit = 20;
                let rresp = store
                    .recall(&rreq)
                    .map_err(|e| format!("G12 recall '{}': {e}", probe.query))?;

                for h in &rresp.hits {
                    if h.atom.space_id != probe.space_id {
                        cross_space_contamination_count += 1;
                    }
                }

                let recall_matched = rresp.hits.iter().any(|h| {
                    let atom_id_ok = probe
                        .expected_atom_id
                        .as_deref()
                        .is_none_or(|exp| h.atom.atom_id == exp);
                    let channel_ok = probe
                        .expect_channel
                        .is_none_or(|ch| h.matched_channels.iter().any(|m| m == ch));
                    let text_ok = clause_matches_all(&h.clause, &probe.expected_substrings);
                    atom_id_ok && channel_ok && text_ok
                });

                let mut creq = CompileRequest::new(&probe.space_id);
                creq.target_scope = probe.scope.clone();
                creq.query = probe.query.clone();
                creq.budget_tokens = 1_500;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G12 compile '{}': {e}", probe.query))?;
                let compile_matched =
                    clause_matches_all(&cresp.full_text, &probe.expected_substrings);

                if recall_matched && compile_matched {
                    total_hits += 1;
                    *cohort_hits.entry(probe.cohort).or_insert(0) += 1;
                } else if sample_misses.len() < 10 {
                    sample_misses.push(format!(
                        "[{}] space={} q='{}' exp={:?} recall_ok={} compile_ok={} top_clause={:?}",
                        probe.cohort,
                        probe.space_id,
                        probe.query,
                        probe.expected_substrings,
                        recall_matched,
                        compile_matched,
                        rresp.hits.first().map(|h| h.clause.as_str())
                    ));
                }
            }

            let mut rng = DeterministicRng::new(corpus.config.seed ^ 0x1212_0000_0001);
            let mut nonce_checked: usize = 0;
            let mut nonce_hits: usize = 0;
            for probe in corpus.g12_probes.iter().step_by(5).take(24) {
                nonce_checked += 1;
                let perturbed_q = format!("{} [{}]", probe.query, rng.hex(8));
                let mut rreq = RecallRequest::new(&probe.space_id, &perturbed_q);
                rreq.target_scope = probe.scope.clone();
                rreq.limit = 20;
                let rresp = store
                    .recall(&rreq)
                    .map_err(|e| format!("G12 nonce recall '{}': {e}", perturbed_q))?;
                if rresp
                    .hits
                    .iter()
                    .any(|h| clause_matches_all(&h.clause, &probe.expected_substrings))
                {
                    nonce_hits += 1;
                }
            }

            for iso in &corpus.g12_isolation_probes {
                let rresp = store
                    .recall(&RecallRequest::new(&iso.queried_space, &iso.query))
                    .map_err(|e| format!("G12 isolation recall '{}': {e}", iso.query))?;
                if rresp.hits.iter().any(|h| {
                    h.clause.contains(&iso.forbidden_marker) || h.atom.space_id == iso.owner_space
                }) {
                    cross_space_contamination_count += 1;
                }
                let mut creq = CompileRequest::new(&iso.queried_space);
                creq.query = iso.query.clone();
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G12 isolation compile '{}': {e}", iso.query))?;
                if cresp.full_text.contains(&iso.forbidden_marker) {
                    cross_space_contamination_count += 1;
                }
            }

            let all_cohorts_min_30 = [
                "pure_cjk",
                "mixed_cjk_ascii",
                "voice_alias",
                "typo_and_perturbation",
            ]
            .iter()
            .all(|c| cohort_totals.get(c).copied().unwrap_or(0) >= 30);

            let bilingual_recall_rate = total_hits as f64 / total as f64;
            let passed = total_hits == total
                && all_cohorts_min_30
                && nonce_checked > 0
                && nonce_hits == nonce_checked
                && cross_space_contamination_count == 0;

            let metrics = json!({
                "total_queries": total,
                "hits": total_hits,
                "bilingual_recall_rate": bilingual_recall_rate,
                "cohort_totals": cohort_totals,
                "cohort_hits": cohort_hits,
                "nonce_perturbation_checked": nonce_checked,
                "nonce_perturbation_hits": nonce_hits,
                "isolation_probes": corpus.g12_isolation_probes.len(),
                "cross_space_contamination_count": cross_space_contamination_count,
                "sample_misses": sample_misses,
            });

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{total_hits}/{total} (100.0%) bilingual+alias+typo recall across 4 cohorts, {nonce_hits}/{nonce_checked} nonce-invariant, 0 cross-space leaks"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G12 failed: {total_hits}/{total} ({:.2}%), nonce={nonce_hits}/{nonce_checked}, cross_space_leaks={cross_space_contamination_count}",
                        bilingual_recall_rate * 100.0
                    ),
                ))
            }
        },
    )
}

fn clause_matches_all(haystack: &str, needles: &[String]) -> bool {
    if needles.is_empty() {
        return false;
    }
    let hay_low = haystack.to_lowercase();
    needles.iter().all(|n| hay_low.contains(&n.to_lowercase()))
}
