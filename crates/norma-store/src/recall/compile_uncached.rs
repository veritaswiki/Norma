use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use norma_core::compiler::{PinnedPartition, classify_pinned_partition, is_prefix_eligible_atom};
use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::{
    Anchor, Atom, CompiledContext, Frame, LifecycleState, PrecompiledPrefixRef,
    PreformattedAtomMeta, PreformattedAtomRef, PreformattedBlobRef, PreformattedCandidate,
    Redactor, TokenCounter, collect_atom_blob_refs, format_pre_redacted_atom, utility_milli,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache::{SpaceRuntimeCache, StoreRuntimeCache};
use crate::derived_cache_types::{
    CachedPrefix, DocId, PrefixCacheKey, SOA_FLAG_ACTIVE, SOA_FLAG_HARD_PIN,
    SOA_FLAG_HAS_FILE_ANCHOR,
};
use crate::error::StoreError;

use super::compile_evidence::PreparedClause;
use super::compile_prefix::{
    FALLBACK_PREFIX_MAX_RATIO_MILLI, FallbackEntry, ResolvedBlobHandle, atom_min_lease_ms,
    build_fallback_frozen_prefix, build_single_states_for_pins, collect_blob_lines,
};
use super::helpers_anchors::{
    atom_files_drifted_from_batch, probe_file_anchors_batch, resolve_anchor_path,
};
use super::multihop_apply::{build_cand_leg_hints, run_preformatted_with_hints};
use super::multihop_subengine::MultiHopAppliedHints;
use super::score_table::CandScore;
use super::types::CompileRequest;

const MAX_CACHED_UNPINNED_FILLER: usize = 12;

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_uncached_prefix(
    data_dir: &Path,
    cache: &StoreRuntimeCache,
    derived: &SpaceRuntimeCache,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    req: &CompileRequest,
    space_id: &str,
    head_seq: u64,
    now_ms: i64,
    prev_frame: Option<&Frame>,
    scored_docs: &[(DocId, CandScore)],
    prepared_clauses: &[Option<PreparedClause>],
    cache_key: PrefixCacheKey,
    multihop_hints: &MultiHopAppliedHints,
    value_free_conflicts: bool,
) -> Result<CompiledContext, StoreError> {
    let mut pfx_items: Vec<(DocId, u16, &Atom)> = Vec::new();
    let cand_docs: &[DocId] = &soa.meta.prefix_eligible_docs;
    for &doc_id in cand_docs {
        let f = soa.flag(doc_id as usize);
        if (f & SOA_FLAG_ACTIVE) != 0
            && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
        {
            pfx_items.push((doc_id, f, atom));
        }
    }
    if pfx_items.is_empty() {
        for idx in 0..soa.len() {
            let doc_id = idx as DocId;
            let f = soa.flag(idx);
            if (f & SOA_FLAG_ACTIVE) != 0
                && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            {
                pfx_items.push((doc_id, f, atom));
            }
        }
    }

    let ws_dir = req.workspace_dir.as_deref();
    let file_probes = if req.check_file_anchors {
        let paths: BTreeSet<_> = pfx_items
            .iter()
            .filter(|(_, f, _)| (f & SOA_FLAG_HAS_FILE_ANCHOR) != 0)
            .flat_map(|(_, _, a)| a.anchors.iter())
            .filter_map(|anc| match anc {
                Anchor::FileDigest { path, .. } => resolve_anchor_path(path, ws_dir, data_dir),
                _ => None,
            })
            .collect();
        probe_file_anchors_batch(&paths)
    } else {
        BTreeMap::new()
    };

    let mut fallback_raw: Vec<(u16, &Atom, PreformattedAtomMeta)> = Vec::new();
    let mut explicit_raw: Vec<(DocId, u16, &Atom, PreformattedAtomMeta)> = Vec::new();
    let mut min_lease_ms: Option<i64> = None;
    for (doc_id, f, atom) in pfx_items {
        if !atom.scope.subsumes(&req.target_scope) {
            continue;
        }
        if let Some(lm) = atom_min_lease_ms(f, atom) {
            if lm <= now_ms {
                continue;
            }
            min_lease_ms = Some(min_lease_ms.map_or(lm, |cur| cur.min(lm)));
        }
        if req.check_file_anchors
            && (f & SOA_FLAG_HAS_FILE_ANCHOR) != 0
            && atom_files_drifted_from_batch(atom, ws_dir, data_dir, &file_probes)
        {
            continue;
        }
        let pre = format_pre_redacted_atom(atom, Redactor::global());
        if is_prefix_eligible_atom(atom) {
            explicit_raw.push((doc_id, f, atom, pre.clone()));
        }
        fallback_raw.push((f, atom, pre));
    }

    let mut cand_items: Vec<(DocId, &Atom, PreformattedAtomMeta, CandScore, usize)> =
        Vec::with_capacity(scored_docs.len());
    for (idx, &(doc_id, sc)) in scored_docs.iter().enumerate() {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            let pre = format_pre_redacted_atom(atom, Redactor::global());
            cand_items.push((doc_id, atom, pre, sc, idx));
        }
    }
    let mut pre_cands: Vec<PreformattedCandidate<'_>> = Vec::with_capacity(cand_items.len());
    let mut cand_refs: Vec<(&Atom, DocId)> = Vec::with_capacity(cand_items.len());
    let mut all_blob_refs: Vec<String> = Vec::new();
    for (doc_id, atom, pre, sc, idx) in &cand_items {
        cand_refs.push((atom, *doc_id));
        all_blob_refs.extend(collect_atom_blob_refs(atom));
        let mut view = PreformattedAtomRef::from_meta(atom, pre);
        if let Some(Some(prep)) = prepared_clauses.get(*idx) {
            view.clause = prep.clause.as_str();
            view.clause_counter = prep.counter;
        }
        pre_cands.push(PreformattedCandidate {
            view,
            struct_score_milli: u64::from(sc.struct_milli),
            trig_score_milli: u64::from(sc.trig_milli),
            lex_score_milli: u64::from(sc.lex_milli),
            sem_score_milli: u64::from(sc.sem_milli),
        });
    }
    for (_, atom, _) in &fallback_raw {
        all_blob_refs.extend(collect_atom_blob_refs(atom));
    }

    let blob_lines = collect_blob_lines(cache, all_blob_refs, &[]);
    let pre_blobs: Vec<PreformattedBlobRef<'_>> = blob_lines
        .iter()
        .map(ResolvedBlobHandle::as_preformatted)
        .collect();

    if req.prefix_ratio_milli == 0 || !explicit_raw.is_empty() {
        let profile_only_prefix = !explicit_raw.is_empty()
            && explicit_raw.iter().all(|(_, f, atom, _)| {
                (*f & SOA_FLAG_HARD_PIN) == 0
                    && atom.tier != norma_core::EpistemicTier::E3Axiom
                    && classify_pinned_partition(atom) == PinnedPartition::UserProfilePreference
            });
        let eff_prefix_ratio = if profile_only_prefix {
            req.prefix_ratio_milli.min(150)
        } else {
            req.prefix_ratio_milli
        };
        let pre_eligible: Vec<PreformattedAtomRef<'_>> = explicit_raw
            .iter()
            .map(|(_, _, atom, pre)| PreformattedAtomRef::from_meta(atom, pre))
            .collect();
        let cand_hints = build_cand_leg_hints(soa, &cand_refs, multihop_hints);
        let compiled = run_preformatted_with_hints(
            req,
            space_id,
            head_seq,
            eff_prefix_ratio,
            prev_frame,
            &pre_eligible,
            None,
            &pre_cands,
            &cand_hints,
            &pre_blobs,
            value_free_conflicts,
        )?;
        if req.prefix_ratio_milli > 0 && !req.check_file_anchors && prev_frame.is_none() {
            let pin_set: FxHashSet<&str> = compiled
                .pinned_prefix
                .iter()
                .map(|(id, _)| id.as_str())
                .collect();
            let mut unpinned_ranked: Vec<(DocId, u16, &Atom)> = explicit_raw
                .iter()
                .filter(|(_, _, a, _)| !pin_set.contains(a.atom_id.as_str()))
                .map(|&(d, f, a, _)| (d, f, a))
                .collect();
            unpinned_ranked.sort_unstable_by(|(_, fa, a), (_, fb, b)| {
                ((fb & SOA_FLAG_HARD_PIN) != 0)
                    .cmp(&((fa & SOA_FLAG_HARD_PIN) != 0))
                    .then_with(|| {
                        utility_milli(&b.credit, b.tier).cmp(&utility_milli(&a.credit, a.tier))
                    })
                    .then_with(|| b.origin_seq.cmp(&a.origin_seq))
                    .then_with(|| a.atom_id.cmp(&b.atom_id))
            });
            let mut hard_pins: Vec<DocId> = Vec::new();
            let mut filler: Vec<DocId> = Vec::new();
            for (d, f, _) in unpinned_ranked {
                if (f & SOA_FLAG_HARD_PIN) != 0 {
                    hard_pins.push(d);
                } else if filler.len() < MAX_CACHED_UNPINNED_FILLER {
                    filler.push(d);
                }
            }
            let mut pfx_blobs: BTreeSet<Box<str>> = BTreeSet::new();
            for (aid, _) in &compiled.pinned_prefix {
                if let Some(a) = ep.get_atom(aid) {
                    for b in collect_atom_blob_refs(a) {
                        pfx_blobs.insert(b.into_boxed_str());
                    }
                }
            }
            derived.insert_cached_prefix(
                cache_key,
                Arc::new(CachedPrefix {
                    prefix_counter: TokenCounter::of(&compiled.prefix_block),
                    prefix_block: compiled.prefix_block.clone(),
                    prefix_hash: Arc::<str>::from(compiled.prefix_hash.as_str()),
                    pinned_prefix: Arc::<[(String, u64)]>::from(compiled.pinned_prefix.as_slice()),
                    blob_ids: pfx_blobs.into_iter().collect(),
                    single_states: build_single_states_for_pins(ep, &compiled.pinned_prefix),
                    unpinned_hard_pins: hard_pins.into_boxed_slice(),
                    unpinned_filler: filler.into_boxed_slice(),
                    min_lease_ms,
                    synthetic_head_seq: None,
                    is_fallback: false,
                }),
            );
        }
        return Ok(compiled);
    }

    let blob_tokens: FxHashMap<String, u32> = pre_blobs
        .iter()
        .map(|b| (b.blob_id.to_owned(), b.handle_counter.tokens()))
        .collect();
    let fallback_entries: Vec<FallbackEntry<'_>> = fallback_raw
        .iter()
        .map(|(f, atom, pre)| FallbackEntry {
            atom,
            meta: pre,
            flags: *f,
        })
        .collect();
    if let Some(fb) = build_fallback_frozen_prefix(
        space_id,
        head_seq,
        req.budget_tokens,
        req.prefix_ratio_milli,
        &req.target_scope,
        prev_frame,
        soa.header.active_count > 0,
        &fallback_entries,
        &blob_tokens,
    ) {
        let pp_ref = PrecompiledPrefixRef {
            prefix_block: &fb.prefix_block,
            prefix_counter: fb.prefix_counter,
            prefix_hash: &fb.prefix_hash,
            pinned_prefix: &fb.pinned_prefix,
            blob_ids: &fb.blob_ids,
            single_states: &[],
        };
        let cand_hints = build_cand_leg_hints(soa, &cand_refs, multihop_hints);
        let compiled = run_preformatted_with_hints(
            req,
            space_id,
            head_seq,
            req.prefix_ratio_milli.min(FALLBACK_PREFIX_MAX_RATIO_MILLI),
            fb.effective_prev_frame.as_ref(),
            &[],
            Some(pp_ref),
            &pre_cands,
            &cand_hints,
            &pre_blobs,
            value_free_conflicts,
        )?;
        if !req.check_file_anchors && prev_frame.is_none() {
            derived.insert_cached_prefix(
                cache_key,
                Arc::new(CachedPrefix {
                    prefix_block: fb.prefix_block,
                    prefix_counter: fb.prefix_counter,
                    prefix_hash: Arc::<str>::from(fb.prefix_hash.as_str()),
                    pinned_prefix: Arc::<[(String, u64)]>::from(fb.pinned_prefix.as_slice()),
                    blob_ids: fb.blob_ids.into_boxed_slice(),
                    single_states: Vec::new(),
                    unpinned_hard_pins: Box::new([]),
                    unpinned_filler: Box::new([]),
                    min_lease_ms,
                    synthetic_head_seq: fb.synthetic_head_seq,
                    is_fallback: true,
                }),
            );
        }
        return Ok(compiled);
    }

    let cand_hints = build_cand_leg_hints(soa, &cand_refs, multihop_hints);
    run_preformatted_with_hints(
        req,
        space_id,
        head_seq,
        req.prefix_ratio_milli,
        prev_frame,
        &[],
        None,
        &pre_cands,
        &cand_hints,
        &pre_blobs,
        value_free_conflicts,
    )
}

pub(super) fn sc_cache_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("NORMA_DISABLE_SC_CACHE").as_deref(),
            Ok("1" | "true" | "TRUE" | "yes")
        )
    })
}

pub(super) fn is_sc_cache_eligible(
    req: &CompileRequest,
    has_prev_frame: bool,
    has_leases: bool,
) -> bool {
    sc_cache_enabled()
        && !has_prev_frame
        && req.active_symbols.is_empty()
        && req.external_semantic_seeds.is_empty()
        && !req.check_file_anchors
        && req.question_date.is_none()
        && req.reference_timestamp_ms.is_none()
        && req.prefix_ratio_milli > 0
        && !has_leases
}

#[allow(clippy::too_many_arguments)]
pub(super) fn maybe_store_cached_sc(
    derived: &SpaceRuntimeCache,
    cp: &CachedPrefix,
    head_seq: u64,
    prefix_epoch: u64,
    q_trimmed: &str,
    req: &CompileRequest,
    compiled: &CompiledContext,
    direct_answer: Option<&str>,
) {
    if cp.prefix_hash.as_ref() != compiled.prefix_hash.as_str() {
        return;
    }
    let mut to_cache = compiled.clone();
    to_cache.tier0_direct_answer = direct_answer.map(str::to_owned);
    let key_hash = crate::derived_cache::hash_sc_compile_key(
        head_seq,
        prefix_epoch,
        cp.prefix_hash.as_ref(),
        q_trimmed,
        &req.target_scope,
        req.budget_tokens,
        req.prefix_ratio_milli,
        req.include_quarantine,
    );
    derived.insert_cached_sc(
        crate::derived_cache::ScCompileKey {
            hash: key_hash,
            head_seq,
            prefix_epoch,
            prefix_hash: Arc::clone(&cp.prefix_hash),
            query: Box::from(q_trimmed),
            scope_key: req.target_scope.clone(),
            budget_tokens: req.budget_tokens,
            prefix_ratio_milli: req.prefix_ratio_milli,
            include_quarantine: req.include_quarantine,
        },
        to_cache,
    );
}

pub(super) fn apply_tier0_boost_atoms(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &norma_core::ScopeKey,
    boost_atom_ids: &[String],
    seen_docs: &mut FxHashSet<DocId>,
    scored_docs: &mut Vec<(DocId, CandScore)>,
) {
    if boost_atom_ids.is_empty() {
        return;
    }
    if seen_docs.is_empty() {
        seen_docs.extend(scored_docs.iter().map(|&(d, _)| d));
    }
    let mut aid_to_doc: FxHashMap<&str, DocId> = FxHashMap::default();
    for boost_id in boost_atom_ids {
        if aid_to_doc.is_empty() {
            for idx in 0..soa.len() {
                let d = idx as DocId;
                if let Some(aid) = soa.atom_id_at(d) {
                    aid_to_doc.insert(aid, d);
                }
            }
        }
        if let Some(&doc_id) = aid_to_doc.get(boost_id.as_str()) {
            if seen_docs.insert(doc_id) {
                if let Some(atom) = ep.get_atom(boost_id)
                    && atom.status == LifecycleState::Active
                    && atom.scope.subsumes(target_scope)
                {
                    scored_docs.push((
                        doc_id,
                        CandScore {
                            struct_milli: 2_500,
                            trig_milli: 0,
                            lex_milli: 2_500,
                            sem_milli: 1_500,
                            channels: 0,
                        },
                    ));
                }
            } else if let Some((_, sc)) = scored_docs.iter_mut().find(|(d, _)| *d == doc_id) {
                sc.struct_milli = sc.struct_milli.max(2_500);
                sc.lex_milli = sc.lex_milli.max(2_500);
                sc.sem_milli = sc.sem_milli.max(1_500);
            }
        }
    }
}
