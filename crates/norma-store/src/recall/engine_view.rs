use std::collections::BTreeMap;
use std::sync::Arc;

use norma_core::decision_engine::DecisionEngineConfig;
use norma_core::{Atom, QueryIntent};
use norma_engine::SpaceRecallView;

use crate::NormaStore;
use crate::config::current_unix_ms;
use crate::derived_cache::{collect_doc_blob_refs_from_soa, populate_blob_doc_tile_index};
use crate::derived_cache_build::build_blob_token_cache_for_space;

use super::engine::rank_prepared_in_soa;
use super::engine_bridge::prepare_bridge_expansion_in_view;
use super::engine_diversity::collect_lemma_and_concept_queries;
use super::engine_fuzzy::{
    collect_alias_expansion_targets, find_typo_corrections_in_view, materialize_soa_docs,
    query_has_iso_date,
};
use super::engine_helpers::resolve_atom_blobs;
use super::engine_temporal::expand_query_temporal_with_months;
use super::entity_state_table::build_entity_state_table;
use super::helpers_anchors::collect_file_anchor_probes;
use super::multihop_subengine::MultiHopAppliedHints;
use super::score_table::{CandScore, PreparedRecall, RecallParams, with_parsed_query};
use super::types::{RecallHit, RecallRequest, RecallResponse, channel_names};
use crate::error::StoreError;

pub(super) type ViewRecallOut = (u64, usize, Vec<(Atom, String, CandScore, bool)>);

pub(super) fn empty_prepared_recall(
    intent: QueryIntent,
    total: usize,
    docs: Vec<(crate::derived_cache_types::DocId, CandScore)>,
    now_ms: i64,
    keep: usize,
) -> PreparedRecall {
    PreparedRecall {
        empty_result: Some((total, docs)),
        now_ms,
        intent,
        space_cnt: 0,
        is_rel_hop: false,
        is_mcq: false,
        is_user_q: false,
        live_n: 1.0,
        keep,
        blob_tiles: None,
        blob_tile_4mib_active: false,
        file_probes: BTreeMap::new(),
        bmp_scores_local: Vec::new(),
        has_bmp_word_or_cjk: false,
        alias_targets: Vec::new(),
        alias_bmp_hits: Vec::new(),
        typo_bmp_hits: Vec::new(),
        concept_bmp_hits: Vec::new(),
        temp_terms: Vec::new(),
        temp_bmp_hits: Vec::new(),
        bridge: None,
        subquery_plan: None,
        multihop: None,
        multihop_hints: MultiHopAppliedHints::default(),
        decision_engine: DecisionEngineConfig::disabled(),
        entity_state_table: None,
    }
}

#[inline]
pub(crate) fn blob_docs_sig(blob_docs: &[u32]) -> u64 {
    let mut h = (blob_docs.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for &d in blob_docs {
        h = (h ^ u64::from(d)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h
}

#[inline]
pub(super) fn recall_keep_budget(
    intent: QueryIntent,
    is_rel_hop: bool,
    is_mcq: bool,
    is_user_q: bool,
    limit: usize,
) -> usize {
    if matches!(
        intent,
        QueryIntent::MultiSessionEnumeration
            | QueryIntent::MultiHopRelational
            | QueryIntent::InContextClassification
    ) || is_rel_hop
    {
        limit.saturating_mul(8).max(256)
    } else if is_mcq {
        limit.saturating_mul(6).max(192)
    } else if is_user_q {
        limit.saturating_mul(3).max(48)
    } else {
        limit.saturating_mul(2).max(16)
    }
}

impl NormaStore {
    pub(super) fn run_empty_query_recall(
        &self,
        req: &RecallRequest,
        space_id: &str,
        params: &RecallParams<'_>,
        limit: usize,
    ) -> Result<RecallResponse, StoreError> {
        let stats = match self.db.space_soa_stats(space_id) {
            Ok(s) => s,
            Err(norma_engine::epistemic::EpistemicError::NotFound {
                entity: "space", ..
            }) => return self.finish_recall(req, space_id, 0, 0, Vec::new()),
            Err(e) => return Err(e.into()),
        };
        if stats.atom_count == 0 {
            return self.finish_recall(req, space_id, stats.head_seq, 0, Vec::new());
        }
        let now_ms = params.now_ms.unwrap_or_else(current_unix_ms);
        let (intent, total, docs) = self.recall_empty_query_docs(params, limit, now_ms)?;
        let mut empty_prep = PreparedRecall {
            empty_result: Some((total, docs)),
            now_ms,
            intent,
            space_cnt: 0,
            is_rel_hop: false,
            is_mcq: false,
            is_user_q: false,
            live_n: 1.0,
            keep: limit,
            blob_tiles: None,
            blob_tile_4mib_active: false,
            file_probes: BTreeMap::new(),
            bmp_scores_local: Vec::new(),
            has_bmp_word_or_cjk: false,
            alias_targets: Vec::new(),
            alias_bmp_hits: Vec::new(),
            typo_bmp_hits: Vec::new(),
            concept_bmp_hits: Vec::new(),
            temp_terms: Vec::new(),
            temp_bmp_hits: Vec::new(),
            bridge: None,
            subquery_plan: None,
            multihop: None,
            multihop_hints: MultiHopAppliedHints::default(),
            decision_engine: self.config.decision_engine,
            entity_state_table: None,
        };
        let (total_c, scored_docs, _) = self.db.with_space_soa(space_id, |soa, ep| {
            let (t, docs, mat) = rank_prepared_in_soa(
                soa,
                ep,
                params,
                &self.config.data_dir,
                &mut empty_prep,
                limit,
                false,
            );
            let mat_docs = if !mat.is_empty() {
                mat
            } else {
                materialize_soa_docs(soa, ep, &docs, limit)
            };
            (t, mat_docs, ())
        })?;
        let hits = self.build_recall_hits(scored_docs);
        self.finish_recall(req, space_id, stats.head_seq, total_c, hits)
    }

    pub(super) fn build_recall_hits(
        &self,
        raw_hits: Vec<(Atom, String, CandScore, bool)>,
    ) -> Vec<RecallHit> {
        let mut hits = Vec::with_capacity(raw_hits.len());
        for (atom, clause, sc, has_blobs) in raw_hits {
            let blobs = if has_blobs {
                resolve_atom_blobs(self, &atom)
            } else {
                Vec::new()
            };
            let score_milli = sc.total_score_milli_bonus(0);
            hits.push(RecallHit {
                atom,
                clause,
                score_milli,
                struct_score_milli: u64::from(sc.struct_milli),
                trig_score_milli: u64::from(sc.trig_milli),
                lex_score_milli: u64::from(sc.lex_milli),
                sem_score_milli: u64::from(sc.sem_milli),
                matched_channels: channel_names(sc.channels),
                blobs,
            });
        }
        hits
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_recall_in_view(
        &self,
        view: &SpaceRecallView<'_>,
        space_id: &str,
        params: &RecallParams<'_>,
        query: &str,
        limit: usize,
        question_date: Option<&str>,
        reference_timestamp_ms: Option<i64>,
        now_ms: i64,
        pre_derived: Option<&Arc<crate::derived_cache::SpaceRuntimeCache>>,
    ) -> PreparedRecall {
        let doc_count = view.doc_count();
        let head_seq = view.head_seq();
        let prefix_epoch = view.prefix_epoch();
        let data_dir = &self.config.data_dir;
        let blob_tiles = if !view.soa.meta.blob_docs.is_empty() {
            let owned_cache;
            let space_cache = match pre_derived {
                Some(d) => d.as_ref(),
                None => {
                    owned_cache = self.cache.get_or_sync_prefix_epoch(
                        &self.db,
                        space_id,
                        prefix_epoch,
                        head_seq,
                        doc_count,
                    );
                    owned_cache.as_ref()
                }
            };
            let bsig = blob_docs_sig(&view.soa.meta.blob_docs);
            let ns_cfg = self.narrative_slice_config();
            Some(space_cache.get_or_build_blob_tiles(bsig, || {
                let (blob_ids, per_doc) =
                    collect_doc_blob_refs_from_soa(view.soa, view.ep, &view.soa.meta.blob_docs);
                self.cache.warm_blob_metas_for_ids(&self.db, &blob_ids);
                let mut built = build_blob_token_cache_for_space(&self.db, &blob_ids);
                populate_blob_doc_tile_index(&mut built, &per_doc);
                crate::blob_tile_postings::attach_4mib_postings_cache(
                    &self.db,
                    &self.config.data_dir,
                    space_id,
                    self.shared.read_only,
                    ns_cfg,
                    &view.soa.meta.blob_docs,
                    &per_doc,
                    &mut built,
                );
                built
            }))
        } else {
            if pre_derived.is_none() {
                self.cache.mark_space_seen(space_id, head_seq, doc_count);
            }
            None
        };
        let file_probes = if params.check_file_anchors && view.soa.meta.has_file_anchors {
            collect_file_anchor_probes(view.soa, view.ep, params.workspace_dir, data_dir)
        } else {
            BTreeMap::new()
        };
        let mh_cfg = self.multihop.config();
        let maybe_complex_q = mh_cfg.enabled
            && query.len() >= 18
            && (query.contains('?')
                || query.contains(" and ")
                || query.contains("Current Date:")
                || query.bytes().filter(|&b| b == b' ').count() >= 3)
            && !norma_core::query_planner::has_narrative_mcq_cues(query);
        let subquery_plan = if maybe_complex_q {
            Some(self.multihop.plan_query(query, question_date))
        } else {
            None
        };
        let eff_query = subquery_plan
            .as_ref()
            .map(|p| p.clean_query.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(query);
        let eff_qdate = question_date.or_else(|| {
            subquery_plan
                .as_ref()
                .and_then(|p| p.embedded_date_iso.as_deref())
        });
        let sym_terms = if eff_query.is_empty() {
            Vec::new()
        } else {
            view.intern_terms(&[eff_query])
        };
        let active_syms: Vec<&str> = params.active_symbols.iter().map(String::as_str).collect();
        let has_bmp_word_or_cjk = !eff_query.is_ascii() || sym_terms.iter().any(|&(_, w)| w >= 256);

        let (
            intent,
            space_cnt,
            is_rel_hop,
            is_mcq,
            is_user_q,
            alias_targets,
            terms_len,
            has_exact_compound,
        ) = with_parsed_query(eff_query, |pq| {
            let has_aliases =
                !view.soa.meta.aliases.is_empty() || self.evolution.get(space_id).is_some();
            let aliases = if has_aliases {
                collect_alias_expansion_targets(
                    self,
                    space_id,
                    &view.soa.meta.aliases,
                    &pq.q_norm,
                    pq.tok.terms(),
                )
            } else {
                Vec::new()
            };
            let has_exact_cmp = pq.tok.terms().iter().any(|t| {
                t.kind == norma_core::TokenKind::ExactCompound
                    && t.text(pq.tok.arena())
                        .bytes()
                        .any(|b| matches!(b, b'/' | b':' | b'_' | b'=' | b'.' | b'-'))
            });
            (
                pq.intent,
                pq.space_cnt,
                pq.is_rel_hop,
                pq.is_mcq,
                pq.is_user_q,
                aliases,
                pq.tok.terms().len(),
                has_exact_cmp,
            )
        });

        let keep = recall_keep_budget(intent, is_rel_hop, is_mcq, is_user_q, limit);
        let bmp_top_k = if !file_probes.is_empty() {
            doc_count.min(2_048).max(keep)
        } else if doc_count <= 64 {
            doc_count.max(limit)
        } else if matches!(intent, QueryIntent::SingleFact) && !is_user_q && !is_mcq {
            if doc_count > 256 {
                limit.saturating_mul(2).clamp(32, 512)
            } else {
                limit.max(8)
            }
        } else {
            keep.clamp(32, 512)
        };
        let mut bmp_scores_local = Vec::with_capacity(bmp_top_k.min(64));
        if !sym_terms.is_empty() || !active_syms.is_empty() {
            view.score_doc_ids_with_opts(
                &sym_terms,
                &active_syms,
                bmp_top_k,
                has_exact_compound,
                &mut bmp_scores_local,
            );
        }
        let max_bmp = bmp_scores_local.iter().map(|&(_, s)| s).max().unwrap_or(0);
        let (concept_queries, temp_terms, typo_corr) = with_parsed_query(eff_query, |pq| {
            let cq = if alias_targets.is_empty() {
                collect_lemma_and_concept_queries(
                    eff_query,
                    pq.tok.terms(),
                    pq.tok.arena(),
                    bmp_scores_local.len(),
                    max_bmp,
                    |t| view.has_term(t),
                )
            } else {
                Vec::new()
            };
            let tt = if eff_qdate.is_some()
                || reference_timestamp_ms.is_some()
                || query_has_iso_date(eff_query)
            {
                expand_query_temporal_with_months(eff_query, eff_qdate, reference_timestamp_ms)
            } else {
                Vec::new()
            };
            let need_typo = terms_len > 0
                && alias_targets.is_empty()
                && !(has_exact_compound && !bmp_scores_local.is_empty() && max_bmp >= 150)
                && (!has_bmp_word_or_cjk
                    || bmp_scores_local.is_empty()
                    || (bmp_scores_local.len() < 4 && max_bmp < 300)
                    || max_bmp < 150);
            let tc = if need_typo {
                find_typo_corrections_in_view(
                    view,
                    pq.tok.terms(),
                    pq.tok.arena(),
                    bmp_scores_local.is_empty(),
                    max_bmp,
                )
            } else {
                Vec::new()
            };
            (cq, tt, tc)
        });

        let query_terms_bmp = |terms_vec: &[String], top_k: usize| -> Vec<(u32, u32)> {
            if terms_vec.is_empty() {
                return Vec::new();
            }
            let refs: Vec<&str> = terms_vec.iter().map(String::as_str).collect();
            let syms = view.intern_terms(&refs);
            if syms.is_empty() {
                Vec::new()
            } else {
                view.query_bmp(&syms, top_k, true)
            }
        };
        let alias_bmp_hits = query_terms_bmp(&alias_targets, 48);
        let typo_bmp_hits = if alias_bmp_hits.is_empty() {
            query_terms_bmp(&typo_corr, 48)
        } else {
            Vec::new()
        };
        let concept_bmp_hits = query_terms_bmp(&concept_queries, 64);
        let temp_bmp_hits = query_terms_bmp(&temp_terms, 64);
        let is_nl_q = eff_query.ends_with('?') || eff_query.ends_with('？') || space_cnt >= 3;
        let d2_cfg = self.config.decision_engine;
        let need_profile_table = view.soa.has_subject_docs()
            && ((mh_cfg.enabled
                && mh_cfg.enable_entity_state_table
                && subquery_plan
                    .as_ref()
                    .is_some_and(|p| p.is_open_consultation))
                || (d2_cfg.enabled
                    && d2_cfg.enable_intent_and_profile_gate
                    && eff_query.len() >= 9
                    && super::decision_eval::has_preference_cue_fast(eff_query)));
        let cached_profile_tbl = if need_profile_table {
            let owned_sc;
            let sc_ref = match pre_derived {
                Some(d) => d.as_ref(),
                None => {
                    owned_sc = self.cache.get_or_sync_prefix_epoch(
                        &self.db,
                        space_id,
                        prefix_epoch,
                        head_seq,
                        doc_count,
                    );
                    owned_sc.as_ref()
                }
            };
            Some(sc_ref.get_or_build_entity_state_table(head_seq, || {
                build_entity_state_table(view.soa, view.ep, head_seq)
            }))
        } else {
            None
        };
        let multihop = if mh_cfg.enabled
            && let Some(ref plan) = subquery_plan
        {
            self.multihop.execute_recall_with_profile_table(
                view,
                cached_profile_tbl.as_deref(),
                plan,
                intent,
                is_rel_hop,
                is_mcq,
                &bmp_scores_local,
            )
        } else {
            None
        };
        let bridge = prepare_bridge_expansion_in_view(
            view,
            eff_query,
            intent,
            is_rel_hop,
            is_mcq,
            is_nl_q,
            &bmp_scores_local,
        );

        PreparedRecall {
            empty_result: None,
            now_ms,
            intent,
            space_cnt,
            is_rel_hop,
            is_mcq,
            is_user_q,
            live_n: (doc_count as f32).max(1.0),
            keep,
            blob_tiles,
            blob_tile_4mib_active: self.narrative_slice_config().is_blob_tile_4mib_active(),
            file_probes,
            bmp_scores_local,
            has_bmp_word_or_cjk,
            alias_targets,
            alias_bmp_hits,
            typo_bmp_hits,
            concept_bmp_hits,
            temp_terms,
            temp_bmp_hits,
            bridge,
            subquery_plan,
            multihop,
            multihop_hints: MultiHopAppliedHints::default(),
            decision_engine: d2_cfg,
            entity_state_table: cached_profile_tbl,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_single_space_recall_in_view(
        &self,
        view: &SpaceRecallView<'_>,
        space_id: &str,
        params: &RecallParams<'_>,
        query: &str,
        limit: usize,
        question_date: Option<&str>,
        reference_timestamp_ms: Option<i64>,
    ) -> ViewRecallOut {
        let doc_count = view.doc_count();
        let head_seq = view.head_seq();
        if doc_count == 0 {
            return (head_seq, 0, Vec::new());
        }
        let now_ms = params.now_ms.unwrap_or_else(current_unix_ms);
        let mut prep = self.prepare_recall_in_view(
            view,
            space_id,
            params,
            query,
            limit,
            question_date,
            reference_timestamp_ms,
            now_ms,
            None,
        );
        let (total, scored, _) = rank_prepared_in_soa(
            view.soa,
            view.ep,
            params,
            &self.config.data_dir,
            &mut prep,
            limit,
            false,
        );
        let space_cache = self.cache.get_or_sync_prefix_epoch(
            &self.db,
            space_id,
            view.prefix_epoch(),
            head_seq,
            doc_count,
        );
        let flags_slice = view.soa.flags_slice();
        let mut mat = Vec::with_capacity(scored.len().min(limit));
        for &(doc_id, sc) in scored.iter().take(limit) {
            if let Some(atom) = view
                .soa
                .atom_id_at(doc_id)
                .and_then(|aid| view.ep.get_atom(aid))
            {
                let f = flags_slice.get(doc_id as usize).copied().unwrap_or(0);
                let cached = space_cache.get_or_format_egress_atom(doc_id, atom);
                mat.push((
                    cached.0.clone(),
                    cached.1.clause.clone(),
                    sc,
                    (f & crate::derived_cache_types::SOA_FLAG_HAS_BLOBS) != 0,
                ));
            }
        }
        (head_seq, total, mat)
    }
}
