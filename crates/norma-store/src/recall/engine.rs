use std::cell::RefCell;
use std::path::Path;

use norma_core::{Atom, QueryIntent};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::NormaStore;
use crate::derived_cache_types::{
    BlobTokenCache, DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_GLOBAL_SCOPE,
    SOA_FLAG_HAS_FILE_ANCHOR, base_score_bonus_from_soa,
};
use crate::error::StoreError;

use super::engine_bridge::apply_bridge_expansion;
use super::engine_channels::{score_symbols_triggers_and_ext, seed_bmp_and_refine_exact};
use super::engine_diversity::{
    apply_concept_bmp_hits, apply_role_entity_and_blob_tile_adjustments,
    boost_multi_session_numeric_turns, reorder_round_robin_soa, score_blob_docs_via_tiles,
};
use super::engine_fuzzy::{
    apply_alias_bmp_hits, apply_typo_bmp_hits, materialize_soa_docs, score_concept_and_partitions,
};
use super::engine_graph::{
    DedupScratch, GraphScratch, dedup_ranked, expand_turn_neighbors_soa,
    run_bounded_graph_diffusion,
};
use super::engine_helpers::is_doc_eligible;
use super::engine_temporal::apply_temporal_anchor_boosts;
use super::engine_tiles::propagate_sibling_tile_scores;
use super::multihop_apply::apply_multihop_prepared;
use super::score_table::{
    CandScore, PreparedRecall, RecallParams, ScoreTable, fast_meta_doc_eligible, score_redirects,
    with_parsed_query,
};
use super::turn_role::{apply_assistant_query_boosts, dedup_assistant_tiles};
use super::types::{DEFAULT_RECALL_LIMIT, MAX_RECALL_LIMIT, RecallRequest, RecallResponse};

struct RecallScratch {
    scores: ScoreTable,
    bmp_scores: Vec<(u32, u32)>,
    blob_overlaps: Vec<(DocId, usize)>,
    ranked_buf: Vec<(u64, u64, DocId, CandScore)>,
    gscratch: GraphScratch,
    dscratch: DedupScratch,
}

impl Default for RecallScratch {
    fn default() -> Self {
        Self {
            scores: ScoreTable::default(),
            bmp_scores: Vec::with_capacity(128),
            blob_overlaps: Vec::with_capacity(16),
            ranked_buf: Vec::with_capacity(128),
            gscratch: GraphScratch::default(),
            dscratch: DedupScratch::default(),
        }
    }
}

thread_local! {
    static RECALL_SCRATCH: RefCell<RecallScratch> = RefCell::new(RecallScratch::default());
}

pub(super) type ScoredRecallOut = (QueryIntent, usize, Vec<(DocId, CandScore)>);

impl NormaStore {
    pub fn recall(&self, req: &RecallRequest) -> Result<RecallResponse, StoreError> {
        let raw_space = req.space_id.trim();
        if raw_space.is_empty() {
            return Err(StoreError::InvalidInput(
                "space_id must not be empty".into(),
            ));
        }
        super::helpers_anchors::validate_workspace_dir(req.workspace_dir.as_deref())?;
        if raw_space == "*" || raw_space.contains(',') {
            return self.recall_multi_space_request(req, raw_space);
        }
        let space_id = raw_space;
        if self
            .cache
            .peek_space(space_id, self.db.xproc_reload_gen())
            .is_none()
            && let Some(resp) = self.try_cold_small_shard_recall(req, space_id)?
        {
            return Ok(resp);
        }
        let limit = if req.limit == 0 {
            DEFAULT_RECALL_LIMIT
        } else {
            req.limit.min(MAX_RECALL_LIMIT)
        };
        let params = RecallParams::from_request(req);
        let clean_q_cow = norma_core::query_planner::strip_few_shot_wrapper(params.query);
        let query = clean_q_cow.as_ref();
        if query.is_empty()
            && params.active_symbols.is_empty()
            && params.external_semantic_seeds.is_empty()
        {
            return self.run_empty_query_recall(req, space_id, &params, limit);
        }

        let Some((head_seq, total_candidates, raw_hits)) =
            self.db.with_space_recall_view(space_id, |view| {
                self.run_single_space_recall_in_view(
                    view,
                    space_id,
                    &params,
                    query,
                    limit,
                    req.question_date.as_deref(),
                    req.reference_timestamp_ms,
                )
            })?
        else {
            return self.finish_recall(req, space_id, 0, 0, Vec::new());
        };
        let hits = self.build_recall_hits(raw_hits);
        self.finish_recall(req, space_id, head_seq, total_candidates, hits)
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn rank_prepared_in_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    req: &RecallParams<'_>,
    data_dir: &Path,
    prep: &mut PreparedRecall,
    limit: usize,
    materialize: bool,
) -> (
    usize,
    Vec<(DocId, CandScore)>,
    Vec<(Atom, String, CandScore, bool)>,
) {
    if let Some((total, docs)) = prep.empty_result.take() {
        return (total, docs, Vec::new());
    }
    let clean_q_cow = norma_core::query_planner::strip_few_shot_wrapper(req.query);
    let query = prep
        .subquery_plan
        .as_ref()
        .map(|p| p.clean_query.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| clean_q_cow.as_ref());
    let empty_blob_tiles = BlobTokenCache::default();
    let blob_tiles_ref = prep.blob_tiles.as_deref().unwrap_or(&empty_blob_tiles);
    let meta = &soa.meta;
    let intent = prep.intent;
    let keep = prep.keep;
    let live_n = prep.live_n;
    let now_ms = prep.now_ms;
    let is_user_q = prep.is_user_q;
    let is_mcq = prep.is_mcq;
    let is_rel_hop = prep.is_rel_hop;
    let space_cnt = prep.space_cnt;
    let has_bmp_word_or_cjk = prep.has_bmp_word_or_cjk;
    let (raw_total, truncated, ranked, materialized) = with_parsed_query(query, |pq| {
        RECALL_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let RecallScratch {
                scores,
                bmp_scores,
                blob_overlaps,
                ranked_buf,
                gscratch,
                dscratch,
            } = &mut *scratch;
            scores.reset(soa.len());
            ranked_buf.clear();
            blob_overlaps.clear();
            std::mem::swap(bmp_scores, &mut prep.bmp_scores_local);
            let terms = pq.tok.terms();
            let arena = pq.tok.arena();
            let q_norm = pq.q_norm.as_str();

            let _redir_mask = score_redirects(soa, terms, live_n, scores);
            seed_bmp_and_refine_exact(
                soa,
                bmp_scores,
                query,
                q_norm,
                terms,
                arena,
                has_bmp_word_or_cjk,
                scores,
            );
            score_symbols_triggers_and_ext(soa, ep, req, q_norm, terms, scores);
            apply_alias_bmp_hits(soa, &prep.alias_targets, &prep.alias_bmp_hits, scores);
            apply_typo_bmp_hits(soa, &prep.typo_bmp_hits, scores);
            apply_concept_bmp_hits(soa, &prep.concept_bmp_hits, scores);
            score_concept_and_partitions(soa, ep, query, terms, arena, scores);
            if blob_tiles_ref.has_any_tiles || blob_tiles_ref.postings_4mib.is_some() {
                score_blob_docs_via_tiles(
                    soa,
                    blob_tiles_ref,
                    prep.blob_tile_4mib_active,
                    &pq.q_blob_hashes,
                    scores,
                    blob_overlaps,
                );
            }
            if !prep.temp_terms.is_empty() {
                apply_temporal_anchor_boosts(
                    soa,
                    &prep.temp_terms,
                    &prep.temp_bmp_hits,
                    terms,
                    arena,
                    scores,
                );
            }
            if let Some(ref br) = prep.bridge {
                apply_bridge_expansion(soa, ep, br, scores);
            }
            if let Some(ref mh) = prep.multihop {
                prep.multihop_hints = apply_multihop_prepared(soa, ep, mh, scores);
            }
            if matches!(intent, QueryIntent::MultiSessionEnumeration) {
                boost_multi_session_numeric_turns(soa, scores);
            }

            let run_graph = !scores.is_empty()
                && soa.has_subject_docs()
                && (soa.len() <= 64
                    || !matches!(intent, QueryIntent::SingleFact)
                    || is_rel_hop
                    || is_user_q
                    || space_cnt >= 3
                    || !req.external_semantic_seeds.is_empty()
                    || bmp_scores.is_empty());
            if run_graph {
                run_bounded_graph_diffusion(soa, ep, query, intent, 3, scores, gscratch);
            }
            expand_turn_neighbors_soa(
                soa,
                ep,
                query,
                intent,
                is_user_q,
                is_mcq,
                !pq.query_entities.is_empty(),
                scores,
            );

            apply_role_entity_and_blob_tile_adjustments(
                soa,
                ep,
                blob_overlaps,
                is_user_q,
                &pq.query_entities,
                scores,
            );
            apply_assistant_query_boosts(soa, ep, query, scores);
            let mut has_tile_or_dt = false;
            scores.for_each(|doc_id, _| {
                if !has_tile_or_dt {
                    let b = soa.clause_str(doc_id).as_bytes();
                    let lim = b.len().min(160);
                    let mut i = 0usize;
                    while i + 2 < lim {
                        if (b[i] == b'_' && b[i + 1] == b't' && b[i + 2].is_ascii_digit())
                            || (b[i] == b'd' && b[i + 1] == b't' && b[i + 2] == b'_')
                        {
                            has_tile_or_dt = true;
                            break;
                        }
                        i += 1;
                    }
                }
            });
            if has_tile_or_dt {
                propagate_sibling_tile_scores(soa, ep, query, terms, arena, scores);
            }

            let fast_flags_ok = SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED;
            let global_scope_req = req.target_scope.specificity() == 0;
            let inc_q = req.include_quarantine;
            let check_files = req.check_file_anchors && meta.has_file_anchors;
            let flags_slice = soa.flags_slice();
            scores.for_each(|doc_id, sc| {
                let idx = doc_id as usize;
                let f = flags_slice.get(idx).copied().unwrap_or(0);
                if (f & fast_flags_ok) == 0 && !inc_q {
                    return;
                }
                if (f & SOA_FLAG_GLOBAL_SCOPE) == 0 && global_scope_req {
                    return;
                }
                let tier = soa.tier(idx);
                let oseq = soa.origin_seq(idx);
                let eligible = if (f & fast_flags_ok) != 0
                    && (!check_files || (f & SOA_FLAG_HAS_FILE_ANCHOR) == 0)
                    && let Some(ok) =
                        fast_meta_doc_eligible(soa, doc_id, f, req.target_scope, now_ms)
                {
                    ok
                } else {
                    is_doc_eligible(
                        soa,
                        ep,
                        doc_id,
                        req,
                        now_ms,
                        data_dir,
                        &prep.file_probes,
                        meta.has_non_global_scope,
                        meta.has_leases,
                    )
                };
                if !eligible {
                    return;
                }
                let base = sc.total_score_milli_bonus(base_score_bonus_from_soa(f, tier));
                let total_sc = if meta.has_credit_feedback {
                    let delta = meta.credit_delta_of(doc_id);
                    base.saturating_add_signed(delta)
                } else {
                    base
                };
                ranked_buf.push((total_sc, oseq, doc_id, sc));
            });

            if !query.is_ascii() && ranked_buf.len() < 2 {
                let cjk_chunks: Vec<&str> = query
                    .split(|c: char| !norma_core::is_cjk_char(c))
                    .filter(|s| s.chars().count() >= 2)
                    .collect();
                if !cjk_chunks.is_empty() {
                    for idx in 0..soa.len() {
                        let doc_id = idx as DocId;
                        let f = flags_slice.get(idx).copied().unwrap_or(0);
                        if (f & fast_flags_ok) == 0 && !inc_q {
                            continue;
                        }
                        if (f & SOA_FLAG_GLOBAL_SCOPE) == 0 && global_scope_req {
                            continue;
                        }
                        let eligible = if (f & fast_flags_ok) != 0
                            && (!check_files || (f & SOA_FLAG_HAS_FILE_ANCHOR) == 0)
                            && let Some(ok) =
                                fast_meta_doc_eligible(soa, doc_id, f, req.target_scope, now_ms)
                        {
                            ok
                        } else {
                            is_doc_eligible(
                                soa,
                                ep,
                                doc_id,
                                req,
                                now_ms,
                                data_dir,
                                &prep.file_probes,
                                meta.has_non_global_scope,
                                meta.has_leases,
                            )
                        };
                        if !eligible {
                            continue;
                        }
                        let body =
                            crate::derived_cache_types::clause_body_slice(soa.clause_str(doc_id));
                        let mut boost = 0u32;
                        for run in &cjk_chunks {
                            if body.contains(run) {
                                boost = boost.saturating_add(1_800);
                            }
                        }
                        if boost > 0 {
                            let sc = CandScore {
                                lex_milli: boost,
                                channels: super::types::CH_BM25,
                                ..CandScore::default()
                            };
                            let tier = soa.tier(idx);
                            let oseq = soa.origin_seq(idx);
                            let base =
                                sc.total_score_milli_bonus(base_score_bonus_from_soa(f, tier));
                            ranked_buf.push((base, oseq, doc_id, sc));
                        }
                    }
                }
            }

            let fast_single = matches!(intent, QueryIntent::SingleFact) && !is_user_q && !is_mcq;
            let raw_total = ranked_buf.len();
            let pre_dedup_cap = if fast_single {
                limit.saturating_mul(2).max(16)
            } else {
                keep.saturating_mul(2).max(64)
            };
            let truncated = raw_total > pre_dedup_cap;
            if truncated {
                ranked_buf.select_nth_unstable_by(pre_dedup_cap, |a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| b.1.cmp(&a.1))
                        .then_with(|| a.2.cmp(&b.2))
                });
                ranked_buf.truncate(pre_dedup_cap);
            }
            ranked_buf.sort_unstable_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            if prep.decision_engine.enabled
                && prep.decision_engine.enable_candidate_rubric_rerank
                && !ranked_buf.is_empty()
            {
                let resort_len = super::decision_eval::apply_decision2_candidate_rerank(
                    prep.decision_engine,
                    soa,
                    ep,
                    query,
                    intent,
                    &pq.query_entities,
                    &prep.multihop_hints,
                    ranked_buf,
                );
                if resort_len > 1
                    && let Some(slice) = ranked_buf.get_mut(..resort_len)
                {
                    slice.sort_unstable_by(|a, b| {
                        b.0.cmp(&a.0)
                            .then_with(|| b.1.cmp(&a.1))
                            .then_with(|| a.2.cmp(&b.2))
                    });
                }
            }
            let dedup_max = if fast_single { limit } else { keep };
            let mut deduped = dedup_ranked(soa, ep, ranked_buf, intent, dedup_max, dscratch);
            if matches!(
                intent,
                QueryIntent::MultiSessionEnumeration
                    | QueryIntent::MultiHopRelational
                    | QueryIntent::TemporalReasoning
            ) || is_mcq
                || is_user_q
            {
                deduped = dedup_assistant_tiles(soa, ep, deduped, query);
            }
            if is_user_q
                || matches!(intent, QueryIntent::MultiSessionEnumeration)
                || prep.multihop_hints.max_per_session.is_some()
            {
                let default_per_sess = if matches!(intent, QueryIntent::MultiSessionEnumeration) {
                    2
                } else {
                    4
                };
                let max_per_sess = prep
                    .multihop_hints
                    .max_per_session
                    .unwrap_or(default_per_sess);
                deduped = reorder_round_robin_soa(
                    soa,
                    ep,
                    deduped,
                    max_per_sess,
                    keep,
                    is_user_q || prep.multihop_hints.is_open_consultation,
                );
            }
            deduped.truncate(keep);
            if materialize {
                let out = materialize_soa_docs(soa, ep, &deduped, limit);
                (raw_total, truncated, Vec::new(), out)
            } else {
                (raw_total, truncated, deduped, Vec::new())
            }
        })
    });

    let total = if truncated {
        raw_total
    } else if materialize {
        materialized.len().max(raw_total)
    } else {
        ranked.len().max(raw_total)
    };
    let mut docs = ranked;
    docs.truncate(limit);
    (total, docs, materialized)
}
