use std::collections::BTreeSet;
use std::sync::Arc;

use norma_core::compiler::{
    NORMA_WIRE_SCHEMA_LINE, format_aligned_frozen_prefix, pack_prefix_pool, prefix_budget_tokens,
    single_state_key,
};
use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::{
    Anchor, Atom, CompiledContext, Frame, LifecycleState, PinnedSingleState, PreformattedAtomMeta,
    PreformattedAtomRef, PreformattedBlobRef, PreformattedCandidate, ScopeKey, TokenCounter,
    collect_atom_blob_refs, utility_milli,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::frame_store::FrameRecord;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache::{SpaceRuntimeCache, StoreRuntimeCache};
use crate::derived_cache_types::{
    CachedBlobMeta, CachedFrame, CachedPrefix, DocId, SOA_FLAG_ACTIVE, SOA_FLAG_GUARD,
    SOA_FLAG_HAS_LEASE, SOA_FLAG_OPERATOR,
};
use crate::error::StoreError;

use super::compile_evidence::PreparedClause;
use super::multihop_apply::{build_cand_leg_hints, run_preformatted_with_hints};
use super::multihop_subengine::MultiHopAppliedHints;
use super::score_table::CandScore;
pub(super) use super::state_slot_filter::collect_contested_peers;
use super::types::CompileRequest;

pub(super) const FALLBACK_PREFIX_MAX_RATIO_MILLI: u32 = 120;
const FALLBACK_PREFIX_MIN_TOKENS: u32 = 24;
const FALLBACK_PREFIX_MAX_TOKENS: u32 = 120;
const MAX_FALLBACK_ANCHORS: usize = 8;

pub(super) fn fallback_prefix_budget_tokens(
    head_seq: u64,
    budget_tokens: u32,
    prefix_ratio_milli: u32,
) -> u32 {
    if prefix_ratio_milli == 0 {
        return 0;
    }
    let max_allowed = prefix_budget_tokens(head_seq, budget_tokens, prefix_ratio_milli);
    if max_allowed == 0 {
        return 0;
    }
    let cap_12pct = u32::try_from(
        (u64::from(budget_tokens) * u64::from(FALLBACK_PREFIX_MAX_RATIO_MILLI)) / 1_000,
    )
    .unwrap_or(FALLBACK_PREFIX_MAX_TOKENS);
    let target = cap_12pct.clamp(FALLBACK_PREFIX_MIN_TOKENS, FALLBACK_PREFIX_MAX_TOKENS);
    let bounded = if budget_tokens >= 200 {
        target.min(cap_12pct)
    } else {
        target
    };
    bounded.min(max_allowed)
}

pub(super) struct DeterministicFallbackPrefix {
    pub(super) prefix_block: String,
    pub(super) prefix_counter: TokenCounter,
    pub(super) prefix_hash: String,
    pub(super) pinned_prefix: Vec<(String, u64)>,
    pub(super) blob_ids: Vec<Box<str>>,
    pub(super) effective_prev_frame: Option<Frame>,
    pub(super) synthetic_head_seq: Option<u64>,
}

pub(super) struct FallbackEntry<'a> {
    pub(super) atom: &'a Atom,
    pub(super) meta: &'a PreformattedAtomMeta,
    pub(super) flags: u16,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_fallback_frozen_prefix(
    space_id: &str,
    head_seq: u64,
    budget_tokens: u32,
    prefix_ratio_milli: u32,
    target_scope: &ScopeKey,
    prev_frame: Option<&Frame>,
    has_active_atoms: bool,
    fallback_entries: &[FallbackEntry<'_>],
    blob_tokens: &FxHashMap<String, u32>,
) -> Option<DeterministicFallbackPrefix> {
    if prefix_ratio_milli == 0 || !has_active_atoms {
        return None;
    }
    let prefix_budget = fallback_prefix_budget_tokens(head_seq, budget_tokens, prefix_ratio_milli);
    if prefix_budget < 16 {
        return None;
    }

    let mut reuse_prev = false;
    let mut chosen: Vec<&FallbackEntry<'_>> = Vec::new();
    if let Some(pf) = prev_frame
        && !pf.pinned_prefix.is_empty()
    {
        let by_id: FxHashMap<&str, &FallbackEntry<'_>> = fallback_entries
            .iter()
            .map(|e| (e.atom.atom_id.as_str(), e))
            .collect();
        if pf.pinned_prefix.iter().all(|(id, rev)| {
            by_id.get(id.as_str()).is_some_and(|e| {
                e.atom.revision == *rev
                    && e.atom.status == LifecycleState::Active
                    && e.atom.scope.subsumes(target_scope)
            })
        }) {
            for (id, _) in &pf.pinned_prefix {
                if let Some(&e) = by_id.get(id.as_str()) {
                    chosen.push(e);
                }
            }
            reuse_prev = !chosen.is_empty();
        }
    }

    if !reuse_prev && !fallback_entries.is_empty() {
        let mut sorted: Vec<&FallbackEntry<'_>> = fallback_entries
            .iter()
            .filter(|e| {
                (e.flags & SOA_FLAG_ACTIVE) != 0
                    && (e.flags & (SOA_FLAG_GUARD | SOA_FLAG_OPERATOR)) != 0
                    && e.atom.scope.subsumes(target_scope)
            })
            .collect();
        sorted.sort_unstable_by(|a, b| {
            a.atom
                .scope
                .session
                .is_some()
                .cmp(&b.atom.scope.session.is_some())
                .then_with(|| a.atom.scope.specificity().cmp(&b.atom.scope.specificity()))
                .then_with(|| a.atom.origin_seq.cmp(&b.atom.origin_seq))
                .then_with(|| a.atom.atom_id.cmp(&b.atom.atom_id))
        });

        let mut seen_clauses: FxHashSet<&str> = FxHashSet::default();
        for entry in sorted {
            if chosen.len() >= MAX_FALLBACK_ANCHORS {
                break;
            }
            if seen_clauses.insert(entry.meta.clause.as_str()) {
                chosen.push(entry);
            }
        }
    }

    let max_allowed = prefix_budget_tokens(head_seq, budget_tokens, prefix_ratio_milli);
    let ep_base = prev_frame.map_or(head_seq, |pf| pf.epoch_base_seq);
    let mut reused_packed = None;
    if reuse_prev && !chosen.is_empty() {
        let mut bset = BTreeSet::new();
        let mut b_tok = 0_u32;
        for entry in &chosen {
            for b in collect_atom_blob_refs(entry.atom) {
                if bset.insert(b.to_owned().into_boxed_str()) {
                    b_tok = b_tok.saturating_add(blob_tokens.get(&b).copied().unwrap_or(0));
                }
            }
        }
        let aligned_cap = max_allowed.saturating_sub(b_tok);
        let formatted = format_aligned_frozen_prefix(
            space_id,
            ep_base,
            chosen.iter().map(|e| e.meta.clause.as_str()),
            aligned_cap,
        )
        .or_else(|| {
            let blk = norma_core::compiler::format_block_from_iter(
                "[FROZEN_PREFIX]",
                chosen.iter().map(|e| e.meta.clause.as_str()),
                "[/FROZEN_PREFIX]",
            );
            let ctr = TokenCounter::of(&blk);
            if ctr.tokens().saturating_add(b_tok) <= max_allowed
                && ctr.byte_len() <= norma_core::MAX_COMPILE_BYTES / 2
            {
                let hash = format!("b3:{}", blake3::hash(blk.as_bytes()).to_hex());
                Some((blk, ctr, hash))
            } else {
                None
            }
        });
        if let Some((blk, ctr, hash)) = formatted {
            let pins: Vec<(String, u64)> = chosen
                .iter()
                .map(|e| (e.atom.atom_id.clone(), e.atom.revision))
                .collect();
            let blob_ids: Vec<Box<str>> = bset.into_iter().collect();
            reused_packed = Some((blk, ctr, hash, pins, blob_ids, None));
        }
    }

    let build_anchor_prefix = |cap: u32| -> Option<(String, TokenCounter, String)> {
        format_aligned_frozen_prefix(space_id, ep_base, std::iter::empty(), cap).or_else(|| {
            let blk = format!(
                "[FROZEN_PREFIX]\nspace_anchor={space_id} base_seq={ep_base}\n[/FROZEN_PREFIX]"
            );
            let ctr = TokenCounter::of(&blk);
            if ctr.tokens() <= cap {
                let hash = format!("b3:{}", blake3::hash(blk.as_bytes()).to_hex());
                Some((blk, ctr, hash))
            } else {
                None
            }
        })
    };

    let (prefix_block, prefix_counter, prefix_hash, pinned_prefix, blob_ids, synthetic_head_seq) =
        if let Some(reused) = reused_packed {
            reused
        } else if !chosen.is_empty() {
            let pool: Vec<norma_core::compiler::PrefixItem<'_, '_, usize>> = chosen
                .iter()
                .enumerate()
                .map(|(idx, entry)| {
                    let util = utility_milli(&entry.atom.credit, entry.atom.tier);
                    norma_core::compiler::PrefixItem {
                        atom: entry.atom,
                        clause: entry.meta.clause.as_str(),
                        clause_counter: entry.meta.clause_counter,
                        utility_milli: util,
                        item: idx,
                    }
                })
                .collect();
            let header_overhead = TokenCounter::of(&format!(
                "{NORMA_WIRE_SCHEMA_LINE}\nspace_anchor={space_id} base_seq={ep_base}\n"
            ))
            .tokens();
            let pool_budget = prefix_budget.saturating_sub(header_overhead).max(16);
            let packed = pack_prefix_pool(
                pool,
                pool_budget,
                |bid| blob_tokens.get(bid).copied(),
                |_, atom, emit| {
                    for b in &atom.deref_blobs {
                        if !b.trim().is_empty() {
                            emit(b.as_str());
                        }
                    }
                },
            );
            if !packed.prefix_block.is_empty() && !packed.chosen.is_empty() {
                let mut pins = Vec::with_capacity(packed.chosen.len());
                let mut clauses = Vec::with_capacity(packed.chosen.len());
                let mut bset = BTreeSet::new();
                let mut b_tok = 0_u32;
                for idx in packed.chosen {
                    if let Some(&entry) = chosen.get(idx) {
                        pins.push((entry.atom.atom_id.clone(), entry.atom.revision));
                        clauses.push(entry.meta.clause.as_str());
                        for b in collect_atom_blob_refs(entry.atom) {
                            if bset.insert(b.clone().into_boxed_str()) {
                                b_tok =
                                    b_tok.saturating_add(blob_tokens.get(&b).copied().unwrap_or(0));
                            }
                        }
                    }
                }
                let aligned = format_aligned_frozen_prefix(
                    space_id,
                    ep_base,
                    clauses.into_iter(),
                    max_allowed.saturating_sub(b_tok),
                );
                let (blk, ctr, hash) = aligned.unwrap_or((
                    packed.prefix_block,
                    packed.prefix_counter,
                    packed.prefix_hash,
                ));
                (blk, ctr, hash, pins, bset.into_iter().collect(), None)
            } else {
                let (blk, ctr, hash) = build_anchor_prefix(max_allowed)?;
                (blk, ctr, hash, Vec::new(), Vec::new(), Some(ep_base))
            }
        } else {
            let (blk, ctr, hash) = build_anchor_prefix(max_allowed)?;
            (blk, ctr, hash, Vec::new(), Vec::new(), Some(ep_base))
        };

    let effective_prev_frame = prev_frame.map(|pf| {
        let mut next = pf.clone();
        if !reuse_prev && pf.prefix_hash != prefix_hash {
            next.epoch_num = pf.epoch_num.saturating_add(1);
            next.epoch_base_seq = head_seq;
        }
        next
    });

    Some(DeterministicFallbackPrefix {
        prefix_block,
        prefix_counter,
        prefix_hash,
        pinned_prefix,
        blob_ids,
        effective_prev_frame,
        synthetic_head_seq,
    })
}

pub(super) fn frame_record_to_core(rec: &FrameRecord) -> Frame {
    Frame {
        frame_id: rec.frame_id.clone(),
        space_id: rec.space_id.clone(),
        session_id: rec.session_id.clone(),
        target_scope: ScopeKey::global(),
        epoch_num: rec.epoch_num,
        epoch_base_seq: rec.epoch_base_seq,
        read_seq: rec.read_seq,
        prefix_hash: rec.prefix_hash.clone(),
        pinned_prefix: rec.pinned_atoms.clone(),
        delta_exposed: rec.delta_exposed.iter().map(|id| (id.clone(), 0)).collect(),
        used_tokens: rec.used_tokens,
        budget_tokens: rec.budget_tokens,
        created_at_ms: rec.created_at_ms,
        expires_at_ms: rec.expires_at_ms,
    }
}

pub(super) fn atom_min_lease_ms(flags: u16, atom: &Atom) -> Option<i64> {
    if (flags & SOA_FLAG_HAS_LEASE) == 0 {
        return None;
    }
    atom.anchors
        .iter()
        .filter_map(|a| match a {
            Anchor::LeaseUntilMs { unix_ms } => Some(*unix_ms),
            _ => None,
        })
        .min()
}

pub(super) enum ResolvedBlobHandle {
    Cached(Arc<CachedBlobMeta>),
    Owned(String, String, TokenCounter),
}

impl ResolvedBlobHandle {
    #[inline]
    pub(super) fn as_preformatted(&self) -> PreformattedBlobRef<'_> {
        match self {
            Self::Cached(c) => PreformattedBlobRef {
                blob_id: c.meta.blob_id.as_str(),
                handle_line: c.handle_line.as_ref(),
                handle_counter: c.handle_counter,
            },
            Self::Owned(bid, line, ctr) => PreformattedBlobRef {
                blob_id: bid.as_str(),
                handle_line: line.as_str(),
                handle_counter: *ctr,
            },
        }
    }
}

pub(super) fn collect_blob_lines<I, S>(
    cache: &StoreRuntimeCache,
    blob_refs: I,
    extra_blob_ids: &[Box<str>],
) -> Vec<ResolvedBlobHandle>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen: Vec<u64> = Vec::new();
    let mut out: Vec<ResolvedBlobHandle> = Vec::new();
    let mut add_id = |raw_id: &str| {
        if raw_id.is_empty() {
            return;
        }
        let h = norma_core::hash_term_u64(raw_id);
        if seen.contains(&h) {
            return;
        }
        seen.push(h);
        if let Some(cached) = cache.get_cached_blob_meta_only(raw_id) {
            if cached.meta.blob_id.as_str() == raw_id {
                out.push(ResolvedBlobHandle::Cached(cached));
            } else {
                out.push(ResolvedBlobHandle::Owned(
                    raw_id.to_owned(),
                    cached.handle_line.to_string(),
                    cached.handle_counter,
                ));
            }
        }
    };
    for bid in extra_blob_ids {
        add_id(bid.as_ref());
    }
    for bid in blob_refs {
        add_id(bid.as_ref());
    }
    out
}

pub(super) fn build_single_states_for_pins(
    ep: &EpistemicState,
    pinned: &[(String, u64)],
) -> Vec<PinnedSingleState> {
    let mut out = Vec::new();
    for (aid, _) in pinned {
        if let Some(atom) = ep.get_atom(aid)
            && let Some((subj, slot)) = single_state_key(&atom.kind)
        {
            out.push(PinnedSingleState {
                subject: subj.into(),
                slot: slot.into(),
                atom_id: atom.atom_id.clone().into_boxed_str(),
                scope: atom.scope.clone(),
                tier: atom.tier,
            });
        }
    }
    out
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_cached_prefix_preformatted(
    cache: &StoreRuntimeCache,
    derived: &SpaceRuntimeCache,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    req: &CompileRequest,
    space_id: &str,
    head_seq: u64,
    prev_frame: Option<&Frame>,
    cp: &CachedPrefix,
    active_scored: &[(DocId, CandScore)],
    prepared_clauses: &[Option<PreparedClause>],
    seen_docs: &mut FxHashSet<DocId>,
    primary_delta_replace: bool,
    multihop_hints: &MultiHopAppliedHints,
    value_free_conflicts: bool,
) -> Result<CompiledContext, StoreError> {
    let need_filler = !primary_delta_replace
        && !cp.unpinned_filler.is_empty()
        && (active_scored.is_empty()
            || (req.query.trim().is_empty() && req.active_symbols.is_empty()));
    let extra_cap = if primary_delta_replace {
        0
    } else {
        cp.unpinned_hard_pins.len()
            + if need_filler {
                cp.unpinned_filler.len()
            } else {
                0
            }
    };
    let mut extra_docs: Vec<DocId> = Vec::new();
    if extra_cap > 0 {
        let filler_slice: &[DocId] = if need_filler {
            &cp.unpinned_filler
        } else {
            &[]
        };
        if seen_docs.is_empty() && active_scored.len() <= 32 {
            for &doc_id in cp.unpinned_hard_pins.iter().chain(filler_slice.iter()) {
                let flags = soa.flag(doc_id as usize);
                if (flags & SOA_FLAG_ACTIVE) != 0
                    && !active_scored.iter().any(|&(d, _)| d == doc_id)
                    && !extra_docs.contains(&doc_id)
                {
                    extra_docs.push(doc_id);
                }
            }
        } else {
            if seen_docs.is_empty() {
                seen_docs.extend(active_scored.iter().map(|&(d, _)| d));
            }
            for &doc_id in cp.unpinned_hard_pins.iter().chain(filler_slice.iter()) {
                let flags = soa.flag(doc_id as usize);
                if (flags & SOA_FLAG_ACTIVE) != 0 && seen_docs.insert(doc_id) {
                    extra_docs.push(doc_id);
                }
            }
        }
    }
    type CandItem<'a> = (
        DocId,
        &'a Atom,
        Arc<(Atom, PreformattedAtomMeta)>,
        CandScore,
        Option<usize>,
        bool,
    );
    let flags_slice = soa.flags_slice();
    let mut cand_items: Vec<CandItem<'_>> =
        Vec::with_capacity(active_scored.len() + extra_docs.len());
    for (idx, &(doc_id, sc)) in active_scored.iter().enumerate() {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            let has_blobs = (flags_slice.get(doc_id as usize).copied().unwrap_or(0)
                & crate::derived_cache_types::SOA_FLAG_HAS_BLOBS)
                != 0;
            let cached = derived.get_or_format_egress_atom(doc_id, atom);
            cand_items.push((doc_id, atom, cached, sc, Some(idx), has_blobs));
        }
    }
    for &doc_id in &extra_docs {
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            let has_blobs = (flags_slice.get(doc_id as usize).copied().unwrap_or(0)
                & crate::derived_cache_types::SOA_FLAG_HAS_BLOBS)
                != 0;
            let cached = derived.get_or_format_egress_atom(doc_id, atom);
            cand_items.push((
                doc_id,
                atom,
                cached,
                CandScore {
                    struct_milli: 1_000,
                    ..CandScore::default()
                },
                None,
                has_blobs,
            ));
        }
    }
    let mut pre_cands: Vec<PreformattedCandidate<'_>> = Vec::with_capacity(cand_items.len());
    let mut cand_refs: Vec<(&Atom, DocId)> = Vec::with_capacity(cand_items.len());
    let mut all_blob_refs: Vec<String> = Vec::new();
    for &(doc_id, atom, ref cached, sc, opt_idx, has_blobs) in &cand_items {
        cand_refs.push((atom, doc_id));
        if has_blobs {
            all_blob_refs.extend(collect_atom_blob_refs(atom));
        }
        let mut view = PreformattedAtomRef::from_meta(atom, &cached.1);
        if let Some(idx) = opt_idx
            && let Some(Some(prep)) = prepared_clauses.get(idx)
        {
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
    let blob_lines = if !all_blob_refs.is_empty() || !cp.blob_ids.is_empty() {
        collect_blob_lines(cache, all_blob_refs, &cp.blob_ids)
    } else {
        Vec::new()
    };
    let pre_blobs: Vec<PreformattedBlobRef<'_>> = blob_lines
        .iter()
        .map(ResolvedBlobHandle::as_preformatted)
        .collect();
    let eff_ratio = if cp.is_fallback {
        req.prefix_ratio_milli.min(FALLBACK_PREFIX_MAX_RATIO_MILLI)
    } else {
        req.prefix_ratio_milli
    };
    let cand_hints = build_cand_leg_hints(soa, &cand_refs, multihop_hints);
    run_preformatted_with_hints(
        req,
        space_id,
        head_seq,
        eff_ratio,
        prev_frame,
        &[],
        Some(cp.as_precompiled_ref()),
        &pre_cands,
        &cand_hints,
        &pre_blobs,
        value_free_conflicts,
    )
}

pub(super) fn find_doctree_parent_skeleton(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    parent_subj: &str,
) -> Option<DocId> {
    if !parent_subj.contains("#n") {
        return None;
    }
    let mut found = None;
    if let Some(h) = super::engine_tiles::doctree_subject_hash(parent_subj) {
        soa.visit_subject_docs(h, |cand| {
            if found.is_none()
                && let Some(atom) = soa.atom_id_at(cand).and_then(|aid| ep.get_atom(aid))
                && let norma_core::AtomKind::State { subject, slot, .. } = &atom.kind
                && subject == parent_subj
                && super::engine_tiles::is_doctree_skeleton_slot(slot)
            {
                found = Some(cand);
            }
        });
    }
    found
}

pub(super) fn build_cached_frame(
    frame_id: &str,
    space_id: Arc<str>,
    session_id: String,
    cached_prefix: Option<&Arc<CachedPrefix>>,
    compiled: &CompiledContext,
    now_ms: i64,
    ttl_ms: i64,
) -> CachedFrame {
    let (p_hash_arc, pinned_arc) = match cached_prefix {
        Some(cp) if cp.prefix_hash.as_ref() == compiled.prefix_hash.as_str() => {
            (Arc::clone(&cp.prefix_hash), Arc::clone(&cp.pinned_prefix))
        }
        _ => (
            Arc::<str>::from(compiled.prefix_hash.as_str()),
            Arc::<[(String, u64)]>::from(compiled.pinned_prefix.as_slice()),
        ),
    };
    let delta_exposed_lines: Box<str> = if compiled.delta_exposed.is_empty() {
        Box::from("")
    } else {
        let cap: usize = compiled
            .delta_exposed
            .iter()
            .map(|(id, _)| id.len() + 1)
            .sum();
        let mut joined = String::with_capacity(cap);
        for (i, (id, _)) in compiled.delta_exposed.iter().enumerate() {
            if i > 0 {
                joined.push('\n');
            }
            joined.push_str(id);
        }
        joined.into_boxed_str()
    };
    CachedFrame {
        frame_id: Arc::<str>::from(frame_id),
        space_id,
        session_id: session_id.into_boxed_str(),
        epoch_num: compiled.epoch_num,
        epoch_base_seq: compiled.epoch_base_seq,
        read_seq: compiled.snapshot_seq,
        prefix_hash: p_hash_arc,
        pinned_atoms: pinned_arc,
        delta_exposed_lines,
        used_tokens: compiled.tokens_used,
        budget_tokens: compiled.tokens_budget,
        created_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(ttl_ms),
    }
}
