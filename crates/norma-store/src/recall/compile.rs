use std::borrow::Cow;
use std::sync::Arc;

use norma_core::compiler::{expand_query_temporal_terms, prefix_budget_tokens, validate_budget};
use norma_core::fxhash::FxHashSet;
use norma_core::{
    Atom, CompiledContext, EpistemicProjectionSignal, Frame, PrecompiledPrefixRef,
    PreformattedAtomRef, PreformattedBlobRef, PreformattedCandidate, PreformattedCompileInput,
    QueryIntent, QueryTokenScratch, compile_context_preformatted,
    compute_epistemic_projection_signal, tokenize_query_into,
};

use crate::NormaStore;
use crate::config::current_unix_ms;
use crate::derived_cache_build::{build_classifier_from_soa, build_declarative_triples_from_soa};
use crate::derived_cache_types::{BlobTokenCache, DocId, PrefixCacheKey};
use crate::error::StoreError;
use crate::projection::mint_ulid;

use super::bitemporal_compile::{
    BitemporalPassCtx, apply_bitemporal_delta_rewrites, apply_bitemporal_recall_pass,
    apply_counterfactual_masks,
};
use super::channels_sem_intent::detect_query_intents_full;
use super::compile_evidence::prepare_candidate_clauses;
use super::compile_prefix::{
    build_cached_frame, collect_contested_peers, fallback_prefix_budget_tokens,
    frame_record_to_core, run_cached_prefix_preformatted,
};
use super::compile_synopsis::{
    collect_long_doc_synopsis_lines, prioritize_doctree_skeleton_and_leaves,
};
use super::compile_uncached::{
    apply_tier0_boost_atoms, compile_uncached_prefix, is_sc_cache_eligible, maybe_store_cached_sc,
};
use super::decision_eval::evaluate_compile_decision2_anchors;
use super::engine::rank_prepared_in_soa;
use super::score_table::{CandScore, RecallParams, with_parsed_query};
use super::state_slot_filter::filter_single_state_slot_precision;
use super::tier0::{Tier0Preloaded, looks_like_classification_prompt, resolve_tier0_and_enrich};
use super::tier0_active_facts::parse_compositional_query_normalized;
use super::types::{CompileRequest, CompileResponse, DEFAULT_FRAME_TTL_MS, MAX_RECALL_LIMIT};

#[must_use]
pub fn derive_epistemic_signal_for_query(
    query: &str,
    atoms: &[&Atom],
) -> EpistemicProjectionSignal {
    let mut tok_scratch = QueryTokenScratch::default();
    tokenize_query_into(query.trim(), &mut tok_scratch);
    let intents = detect_query_intents_full(query, tok_scratch.terms(), tok_scratch.arena());
    compute_epistemic_projection_signal(atoms, intents.pref, intents.rule)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_preformatted(
    req: &CompileRequest,
    space_id: &str,
    head_seq: u64,
    prefix_ratio_milli: u32,
    prev_frame: Option<&Frame>,
    prefix_eligible: &[PreformattedAtomRef<'_>],
    precompiled_prefix: Option<PrecompiledPrefixRef<'_>>,
    candidates: &[PreformattedCandidate<'_>],
    referenced_blobs: &[PreformattedBlobRef<'_>],
) -> Result<CompiledContext, StoreError> {
    Ok(compile_context_preformatted(&PreformattedCompileInput {
        space_id,
        session_id: &req.session_id,
        target_scope: &req.target_scope,
        head_seq,
        budget_tokens: req.budget_tokens,
        prefix_ratio_milli,
        prev_frame,
        known_prefix_hash: req.known_prefix_hash.as_deref(),
        include_quarantine: req.include_quarantine,
        prefix_eligible,
        precompiled_prefix,
        candidates,
        referenced_blobs,
    })?)
}

impl NormaStore {
    pub fn compile(&self, req: CompileRequest) -> Result<CompileResponse, StoreError> {
        self.compile_inner(req, false)
    }

    pub fn compile_for_service(&self, req: CompileRequest) -> Result<CompileResponse, StoreError> {
        self.compile_inner(req, true)
    }

    fn compile_inner(
        &self,
        mut req: CompileRequest,
        value_free_conflicts: bool,
    ) -> Result<CompileResponse, StoreError> {
        let known_prefix_hash = req.known_prefix_hash.take();
        let space_id = req.space_id.trim();
        if space_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "space_id must not be empty".into(),
            ));
        }
        validate_budget(req.budget_tokens)?;
        super::helpers_anchors::validate_workspace_dir(req.workspace_dir.as_deref())?;
        let now_ms = req.now_ms.unwrap_or_else(current_unix_ms);

        let prev_frame = match req.prev_frame_id.as_deref().map(str::trim) {
            Some(fid) if !fid.is_empty() => self
                .cache
                .get_cached_frame(fid)
                .filter(|f| f.space_id.as_ref() == space_id)
                .map(|f| f.to_core())
                .or_else(|| {
                    self.db
                        .get_frame(fid)
                        .ok()
                        .flatten()
                        .filter(|f| f.space_id == space_id)
                        .map(|f| frame_record_to_core(&f))
                }),
            _ => None,
        };

        let q_trimmed = req.query.trim();
        let clean_q_cow = norma_core::query_planner::strip_few_shot_wrapper(q_trimmed);
        let clean_q = clean_q_cow.as_ref();
        let (fast_intent, is_deep_query, is_nl_question, space_cnt) =
            with_parsed_query(clean_q, |pq| {
                (pq.intent, pq.is_deep_query, pq.is_nl_question, pq.space_cnt)
            });
        let recall_limit = if req.budget_tokens <= 1_600 {
            if is_deep_query || matches!(fast_intent, QueryIntent::TemporalReasoning) {
                MAX_RECALL_LIMIT.min(64)
            } else if is_nl_question {
                48
            } else {
                16
            }
        } else {
            MAX_RECALL_LIMIT.min(64)
        };
        let recall_params = RecallParams {
            space_id,
            target_scope: &req.target_scope,
            query: q_trimmed,
            active_symbols: &req.active_symbols,
            include_quarantine: req.include_quarantine,
            session_id: Some(req.session_id.as_str()),
            check_file_anchors: req.check_file_anchors,
            workspace_dir: req.workspace_dir.as_deref(),
            now_ms: Some(now_ms),
            external_semantic_seeds: &[],
        };
        let is_empty_q = clean_q.is_empty() && req.active_symbols.is_empty();
        let mut empty_q_docs = if is_empty_q {
            match self.recall_empty_query_docs(&recall_params, recall_limit, now_ms) {
                Ok(v) => Some(v),
                Err(StoreError::NotFound { .. }) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };

        let need_triples_hint = matches!(
            fast_intent,
            QueryIntent::MultiHopRelational | QueryIntent::TemporalReasoning
        ) || (matches!(
            fast_intent,
            QueryIntent::SingleFact | QueryIntent::AbstentionCheck
        ) && (q_trimmed.contains("'s")
            || space_cnt >= 2
            || q_trimmed.contains('的')
            || q_trimmed.contains('在')));
        let mut pre_synopsis_lines = if matches!(fast_intent, QueryIntent::LongDocumentSummary) {
            let derived_syn = self.cache.get_or_sync(&self.db, space_id)?;
            let (h_seq, has_pe) = self
                .db
                .with_space_soa(space_id, |soa, _| {
                    (
                        soa.header.head_seq,
                        !soa.meta.prefix_eligible_docs.is_empty(),
                    )
                })
                .unwrap_or((derived_syn.head_seq, false));
            let est_pre = if has_pe {
                prefix_budget_tokens(h_seq, req.budget_tokens, req.prefix_ratio_milli)
            } else {
                24
            };
            let est_delta = req.budget_tokens.saturating_sub(est_pre).saturating_sub(36);
            collect_long_doc_synopsis_lines(self, space_id, &derived_syn, est_delta)
        } else {
            Vec::new()
        };

        let expanded_temp = if req.question_date.is_some() || req.reference_timestamp_ms.is_some() {
            expand_query_temporal_terms(
                q_trimmed,
                req.question_date.as_deref(),
                req.reference_timestamp_ms,
            )
        } else {
            Vec::new()
        };
        let snippet_query: Cow<'_, str> = if expanded_temp.is_empty() {
            Cow::Borrowed(req.query.as_str())
        } else {
            Cow::Owned(format!("{q_trimmed} {}", expanded_temp.join(" ")))
        };

        let mut pre_chain_loaded = None;
        let data_dir = &self.config.data_dir;
        let cache = &self.cache;

        let view_out = loop {
            let mut deferred_chain: Option<(String, Vec<String>)> = None;
            let step = self.db.with_space_recall_view(space_id, |view| {
                let head_seq = view.head_seq();
                let doc_count = view.doc_count();
                let prefix_epoch = view.prefix_epoch();
                let derived = cache.get_or_sync_prefix_epoch(
                    &self.db,
                    space_id,
                    prefix_epoch,
                    head_seq,
                    doc_count,
                );
                if doc_count == 0 {
                    let compiled = run_preformatted(
                        &req,
                        space_id,
                        head_seq,
                        req.prefix_ratio_milli,
                        prev_frame.as_ref(),
                        &[],
                        None,
                        &[],
                        &[],
                    )?;
                    return Ok(Some((derived, None, compiled, None)));
                }

                let pre_budget =
                    prefix_budget_tokens(head_seq, req.budget_tokens, req.prefix_ratio_milli);
                let cached_prefix = if req.prefix_ratio_milli > 0 && !req.check_file_anchors {
                    derived
                        .get_cached_prefix_ref(
                            &req.target_scope,
                            pre_budget,
                            req.prefix_ratio_milli,
                        )
                        .filter(|cp| {
                            cp.min_lease_ms.is_none_or(|m| m > now_ms)
                                && cp.synthetic_head_seq.is_none_or(|s| s == head_seq)
                                && prev_frame.as_ref().is_none_or(|pf| {
                                    pf.prefix_hash.as_str() == cp.prefix_hash.as_ref()
                                })
                        })
                } else {
                    None
                };

                let sc_cache_eligible =
                    is_sc_cache_eligible(&req, prev_frame.is_some(), view.soa.meta.has_leases)
                        && (!value_free_conflicts || view.soa.meta.contested_docs.is_empty());
                if sc_cache_eligible
                    && let Some(ref cp) = cached_prefix
                    && let Some(hit) = derived.get_cached_sc(
                        head_seq,
                        prefix_epoch,
                        cp.prefix_hash.as_ref(),
                        q_trimmed,
                        &req.target_scope,
                        req.budget_tokens,
                        req.prefix_ratio_milli,
                        req.include_quarantine,
                    )
                {
                    let direct = hit.1.tier0_direct_answer.clone();
                    return Ok(Some((derived, cached_prefix, hit.1.clone(), direct)));
                }

                let parsed_comp = if need_triples_hint {
                    parse_compositional_query_normalized(q_trimmed)
                } else {
                    None
                };
                let need_triples = matches!(
                    fast_intent,
                    QueryIntent::MultiHopRelational | QueryIntent::TemporalReasoning
                ) || (matches!(
                    fast_intent,
                    QueryIntent::SingleFact | QueryIntent::AbstentionCheck
                ) && parsed_comp.is_some());
                let pre_chain = if let Some(loaded) = pre_chain_loaded.take() {
                    loaded
                } else if need_triples
                    && let Some(parsed) = parsed_comp
                    && !parsed.relations.is_empty()
                {
                    if view.relation_state_ready() {
                        let rel_refs: Vec<&str> =
                            parsed.relations.iter().map(String::as_str).collect();
                        view.resolve_relation_chain(&parsed.start_subject, &rel_refs)
                    } else {
                        deferred_chain = Some((parsed.start_subject, parsed.relations));
                        return Ok(None);
                    }
                } else {
                    None
                };

                let mut recall_prep = if let Some((empty_intent, total, docs)) = empty_q_docs.take()
                {
                    super::engine_view::empty_prepared_recall(
                        empty_intent,
                        total,
                        docs,
                        now_ms,
                        recall_limit,
                    )
                } else {
                    self.prepare_recall_in_view(
                        view,
                        space_id,
                        &recall_params,
                        clean_q,
                        recall_limit,
                        req.question_date.as_deref(),
                        req.reference_timestamp_ms,
                        now_ms,
                        Some(&derived),
                    )
                };
                let intent = recall_prep.intent();

                let soa = view.soa;
                let ep = view.ep;
                let meta = &soa.meta;
                let has_prefix_eligible = !meta.prefix_eligible_docs.is_empty();
                let est_prefix_tok = if let Some(ref cp) = cached_prefix {
                    cp.prefix_counter.tokens()
                } else if req.prefix_ratio_milli == 0 {
                    0
                } else if has_prefix_eligible {
                    pre_budget
                } else {
                    fallback_prefix_budget_tokens(
                        head_seq,
                        req.budget_tokens,
                        req.prefix_ratio_milli,
                    )
                };
                let est_delta_budget = req
                    .budget_tokens
                    .saturating_sub(est_prefix_tok)
                    .saturating_sub(48);

                let classifier_opt = if meta.is_exemplar_bank
                    || (meta.has_potential_exemplars
                        && (matches!(intent, QueryIntent::InContextClassification)
                            || (matches!(intent, QueryIntent::SingleFact)
                                && looks_like_classification_prompt(q_trimmed))))
                {
                    build_classifier_from_soa(soa, ep)
                } else {
                    None
                };
                let triples_opt = if need_triples {
                    Some(build_declarative_triples_from_soa(soa, ep))
                } else {
                    None
                };
                let (_, mut scored_docs, _) = rank_prepared_in_soa(
                    soa,
                    ep,
                    &recall_params,
                    data_dir,
                    &mut recall_prep,
                    recall_limit,
                    false,
                );
                filter_single_state_slot_precision(
                    soa,
                    ep,
                    &req,
                    clean_q,
                    intent,
                    now_ms,
                    &mut scored_docs,
                );
                let mut seen_docs = FxHashSet::default();
                if !meta.contested_docs.is_empty() {
                    seen_docs.extend(scored_docs.iter().map(|&(d, _)| d));
                    collect_contested_peers(
                        soa,
                        ep,
                        &req.target_scope,
                        clean_q,
                        &req.active_symbols,
                        now_ms,
                        &mut seen_docs,
                        &mut scored_docs,
                    );
                }

                let tier0 = resolve_tier0_and_enrich(
                    soa,
                    ep,
                    Tier0Preloaded {
                        meta,
                        classifier: classifier_opt.as_ref(),
                        triples: triples_opt.as_deref(),
                        pre_chain: pre_chain.as_ref(),
                        synopsis_lines: std::mem::take(&mut pre_synopsis_lines),
                        decision_cfg: self.config.decision_engine,
                    },
                    recall_prep
                        .subquery_plan
                        .as_ref()
                        .map(|p| p.clean_query.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(req.query.as_str()),
                    intent,
                    &scored_docs,
                    req.question_date.as_deref().or_else(|| {
                        recall_prep
                            .subquery_plan
                            .as_ref()
                            .and_then(|p| p.embedded_date_iso.as_deref())
                    }),
                    req.reference_timestamp_ms,
                );

                apply_tier0_boost_atoms(
                    soa,
                    ep,
                    &req.target_scope,
                    &tier0.boost_atom_ids,
                    &mut seen_docs,
                    &mut scored_docs,
                );

                let primary_delta_replace =
                    matches!(tier0.intent, QueryIntent::LongDocumentSummary)
                        && meta.contested_docs.is_empty()
                        && !meta.prefix_eligible_docs.iter().any(|&d| {
                            soa.flag(d as usize) & crate::derived_cache_types::SOA_FLAG_HARD_PIN
                                != 0
                        })
                        && !tier0.extra_delta_lines.is_empty();
                let bitemp_query = recall_prep
                    .subquery_plan
                    .as_ref()
                    .map(|p| p.clean_query.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(q_trimmed);
                let bitemp_qdate = req.question_date.as_deref().or_else(|| {
                    recall_prep
                        .subquery_plan
                        .as_ref()
                        .and_then(|p| p.embedded_date_iso.as_deref())
                });
                let mut bitemp_outcome = apply_bitemporal_recall_pass(
                    &BitemporalPassCtx {
                        view,
                        soa,
                        ep,
                        query: bitemp_query,
                        question_date: bitemp_qdate,
                        req: &req,
                        cfg: self.config.bitemporal,
                        decision_cfg: self.config.decision_engine,
                        primary_delta_replace,
                    },
                    &mut scored_docs,
                );
                if !primary_delta_replace
                    && scored_docs
                        .iter()
                        .any(|&(d, _)| soa.clause_str(d).contains("[DT:"))
                {
                    prioritize_doctree_skeleton_and_leaves(
                        soa,
                        ep,
                        &mut scored_docs,
                        est_delta_budget,
                    );
                }
                let active_scored: &[(DocId, CandScore)] = if primary_delta_replace {
                    &[]
                } else {
                    &scored_docs
                };
                let empty_blob_tiles = BlobTokenCache::default();
                let blob_tiles_ref = recall_prep.blob_tiles_ref().unwrap_or(&empty_blob_tiles);
                let mut prepared_clauses = if primary_delta_replace {
                    Vec::new()
                } else {
                    prepare_candidate_clauses(
                        &self.db,
                        space_id,
                        soa,
                        ep,
                        blob_tiles_ref,
                        recall_prep.blob_tile_4mib_active,
                        self.config.decision_engine,
                        active_scored,
                        snippet_query.as_ref(),
                        tier0.intent,
                        tier0.annotate_temporal,
                        est_delta_budget,
                        recall_prep.subquery_plan.as_ref(),
                        recall_prep.multihop_hints.is_open_consultation,
                    )
                };
                if !primary_delta_replace && !bitemp_outcome.masks.is_empty() {
                    apply_counterfactual_masks(
                        soa,
                        ep,
                        active_scored,
                        &bitemp_outcome.masks,
                        self.config.bitemporal,
                        &mut prepared_clauses,
                    );
                }

                let mut compiled = if let Some(ref cp) = cached_prefix {
                    run_cached_prefix_preformatted(
                        cache,
                        &derived,
                        soa,
                        ep,
                        &req,
                        space_id,
                        head_seq,
                        prev_frame.as_ref(),
                        cp,
                        active_scored,
                        &prepared_clauses,
                        &mut seen_docs,
                        primary_delta_replace,
                        &recall_prep.multihop_hints,
                        value_free_conflicts,
                    )?
                } else {
                    let cache_key = PrefixCacheKey {
                        scope_key: req.target_scope.clone(),
                        prefix_budget: pre_budget,
                        prefix_ratio_milli: req.prefix_ratio_milli,
                    };
                    compile_uncached_prefix(
                        data_dir,
                        cache,
                        &derived,
                        soa,
                        ep,
                        &req,
                        space_id,
                        head_seq,
                        now_ms,
                        prev_frame.as_ref(),
                        active_scored,
                        &prepared_clauses,
                        cache_key,
                        &recall_prep.multihop_hints,
                        value_free_conflicts,
                    )?
                };

                let d2_anchors = evaluate_compile_decision2_anchors(
                    self.config.decision_engine,
                    soa,
                    ep,
                    &req.target_scope,
                    bitemp_query,
                    tier0.intent,
                    active_scored,
                    &prepared_clauses,
                    recall_prep.subquery_plan.as_ref(),
                    &recall_prep.multihop_hints,
                    recall_prep.entity_state_table.as_deref(),
                    &compiled.prefix_block,
                    &compiled.delta_block,
                    &bitemp_outcome.delta_header_lines,
                    primary_delta_replace,
                );
                if d2_anchors.profile_lines_injected > 0 || !d2_anchors.header_lines.is_empty() {
                    bitemp_outcome
                        .delta_header_lines
                        .extend(d2_anchors.header_lines);
                }
                bitemp_outcome
                    .authoritative_tail_lines
                    .extend(d2_anchors.tail_lines);

                apply_bitemporal_delta_rewrites(
                    &mut compiled,
                    &tier0.extra_delta_lines,
                    bitemp_outcome,
                    primary_delta_replace,
                    req.budget_tokens,
                );
                if sc_cache_eligible && let Some(ref cp) = cached_prefix {
                    maybe_store_cached_sc(
                        &derived,
                        cp,
                        head_seq,
                        prefix_epoch,
                        q_trimmed,
                        &req,
                        &compiled,
                        tier0.direct_answer.as_deref(),
                    );
                }
                Ok::<_, StoreError>(Some((
                    derived,
                    cached_prefix,
                    compiled,
                    tier0.direct_answer,
                )))
            })?;
            if let Some((subj, rels)) = deferred_chain {
                let rel_refs: Vec<&str> = rels.iter().map(String::as_str).collect();
                let resolved = self
                    .db
                    .resolve_relation_chain(space_id, &subj, &rel_refs)
                    .ok()
                    .flatten();
                pre_chain_loaded = Some(resolved);
                continue;
            }
            match step {
                Some(res) => break res?,
                None => break None,
            }
        };

        let (derived, cached_prefix, mut compiled, tier0_direct_answer) = match view_out {
            Some(out) => out,
            None => {
                let derived = Arc::new(crate::derived_cache::SpaceRuntimeCache::new(
                    space_id, 0, 0, 0,
                ));
                let compiled = run_preformatted(
                    &req,
                    space_id,
                    0,
                    req.prefix_ratio_milli,
                    prev_frame.as_ref(),
                    &[],
                    None,
                    &[],
                    &[],
                )?;
                (derived, None, compiled, None)
            }
        };

        compiled.tier0_direct_answer = tier0_direct_answer;

        let frame_id = mint_ulid();
        let ttl_ms = req.frame_ttl_ms.unwrap_or(DEFAULT_FRAME_TTL_MS).max(1_000);
        let frame_rec = build_cached_frame(
            &frame_id,
            Arc::clone(&derived.space_id),
            req.session_id,
            cached_prefix.as_ref(),
            &compiled,
            now_ms,
            ttl_ms,
        );
        self.cache.cache_frame(frame_rec);
        if !self.shared.read_only
            && !derived.is_prefix_state_synced(compiled.epoch_num, &compiled.prefix_hash)
        {
            let need_prefix_update = self
                .db
                .space_prefix_state(space_id)?
                .is_none_or(|(ep, h)| ep != compiled.epoch_num || h != compiled.prefix_hash);
            if need_prefix_update {
                self.db.update_space_prefix_state(
                    space_id,
                    compiled.epoch_num,
                    &compiled.prefix_hash,
                )?;
            }
            derived.mark_prefix_state_synced(compiled.epoch_num, &compiled.prefix_hash);
        }

        let mut response = CompileResponse::from_compiled(frame_id, compiled);
        response.omit_known_prefix(known_prefix_hash.as_deref());
        Ok(response)
    }
}
