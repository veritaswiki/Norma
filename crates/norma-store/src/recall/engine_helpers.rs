use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use norma_core::compiler::atom_session_anchor;
use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, BlobMeta, LifecycleState, QueryIntent, Redactor,
    collect_atom_blob_refs, hash_term_u64, normalize_entity_alias, utility_milli,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::graph_recall::RecallConfig;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::NormaStore;
use crate::derived_cache::build_empty_query_order;
use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_GLOBAL_SCOPE, SOA_FLAG_GUARD,
    SOA_FLAG_HAS_BLOBS, SOA_FLAG_HAS_FILE_ANCHOR, SOA_FLAG_HAS_LEASE, SOA_FLAG_OPERATOR,
    SOA_FLAG_QUARANTINE, clause_body_slice, default_blob_meta_from_engine,
};
use crate::error::StoreError;
use crate::projection::{egress_redact_atom, engine_blob_id, normalize_blob_id};

use super::helpers_anchors::{
    atom_files_drifted_from_batch, probe_file_anchors_batch, resolve_anchor_path,
};
use super::score_table::{CandScore, RecallParams};
use super::turn_role::atom_session_key;
use super::types::{
    CH_BM25, CH_EXACT, CH_SCOPE, DEFAULT_RECALL_LIMIT, MAX_RECALL_LIMIT, RecallHit, RecallRequest,
    RecallResponse, channel_names,
};

const TURN_NEIGHBOR_SCAN_SPAN: usize = 12;

pub(super) fn is_conv_turn_atom(atom: &Atom) -> bool {
    atom_session_anchor(atom).is_some()
        || matches!(
            &atom.kind,
            norma_core::AtomKind::State { subject, .. }
                if subject.starts_with("turn:")
                    || subject.starts_with("conv:")
                    || subject.starts_with("chat:")
                    || subject.starts_with("msg:")
                    || subject.starts_with("session:")
        )
}

fn push_matching_neighbors<I>(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    indices: I,
    seed_sess: &str,
    max_take: usize,
    out: &mut Vec<DocId>,
) -> usize
where
    I: Iterator<Item = usize>,
{
    let mut found = 0usize;
    for idx in indices {
        if found >= max_take {
            break;
        }
        let doc_id = idx as DocId;
        let f = soa.flag(idx);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0
            && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && atom_session_key(soa, doc_id, atom) == seed_sess
        {
            out.push(doc_id);
            found += 1;
        }
    }
    found
}

pub(super) fn collect_sibling_tile_docs(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    subject: &str,
    base_slot: &str,
    out: &mut Vec<(DocId, bool)>,
) {
    out.clear();
    let norm = normalize_entity_alias(subject);
    let key = if norm.is_empty() {
        subject.trim().to_ascii_lowercase()
    } else {
        norm
    };
    let sh = hash_term_u64(&key);
    soa.visit_subject_docs(sh, |doc_id| {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0
            && let Some(cand) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let AtomKind::State {
                subject: s2,
                slot: sl2,
                ..
            } = &cand.kind
            && s2 == subject
            && super::turn_role::strip_tile_suffix(sl2) == Some(base_slot)
        {
            out.push((doc_id, sl2.ends_with("_t000")));
        }
    });
}

pub(super) fn collect_soa_turn_neighbors(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    seed_doc: DocId,
    seed_atom: &Atom,
    window: usize,
    out: &mut Vec<DocId>,
) {
    out.clear();
    let seed_sess = atom_session_key(soa, seed_doc, seed_atom);
    if seed_sess == "default" {
        return;
    }
    let idx = seed_doc as usize;
    let lo = idx.saturating_sub(TURN_NEIGHBOR_SCAN_SPAN);
    let _ = push_matching_neighbors(soa, ep, (lo..idx).rev(), seed_sess, window, out);
    let hi = idx
        .saturating_add(TURN_NEIGHBOR_SCAN_SPAN + 1)
        .min(soa.len());
    let _ = push_matching_neighbors(soa, ep, (idx + 1)..hi, seed_sess, window, out);
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn is_doc_eligible(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    doc_id: DocId,
    req: &RecallParams<'_>,
    now_ms: i64,
    data_dir: &Path,
    file_probes: &BTreeMap<PathBuf, Option<blake3::Hash>>,
    has_non_global_scope: bool,
    has_leases: bool,
) -> bool {
    let f = soa.flag(doc_id as usize);
    if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
        if (f & SOA_FLAG_QUARANTINE) == 0 || !req.include_quarantine {
            return false;
        }
        if req.target_scope.session.is_none()
            && let Some(req_sess) = req.session_id
            && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let Some(atom_sess) = atom.scope.session.as_deref()
            && req_sess != atom_sess
        {
            return false;
        }
    }
    if (f & SOA_FLAG_GLOBAL_SCOPE) == 0 && has_non_global_scope {
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            return false;
        };
        if !atom.scope.subsumes(req.target_scope) {
            return false;
        }
    }
    if (f & SOA_FLAG_HAS_LEASE) != 0 && has_leases {
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            return false;
        };
        if atom
            .anchors
            .iter()
            .any(|a| matches!(a, Anchor::LeaseUntilMs { unix_ms } if *unix_ms <= now_ms))
        {
            return false;
        }
    }
    if req.check_file_anchors && (f & SOA_FLAG_HAS_FILE_ANCHOR) != 0 {
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            return false;
        };
        if atom_files_drifted_from_batch(atom, data_dir, file_probes) {
            return false;
        }
    }
    true
}

pub(super) fn resolve_atom_blobs(store: &NormaStore, atom: &Atom) -> Vec<BlobMeta> {
    let refs = collect_atom_blob_refs(atom);
    let mut out = Vec::with_capacity(refs.len());
    for bid in refs {
        if let Some(cached) = store.cache.get_cached_blob_meta(&store.db, &bid) {
            out.push(cached.meta.clone());
        } else {
            let norm = normalize_blob_id(&bid);
            let eng = engine_blob_id(&norm);
            if let Some(em) = store.db.blob_meta(eng) {
                out.push(default_blob_meta_from_engine(
                    norm,
                    em.raw_len,
                    em.created_at_ms,
                ));
            }
        }
    }
    out
}

impl NormaStore {
    pub fn recall_spaces(
        &self,
        space_ids: &[&str],
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, Vec<RecallHit>)>, StoreError> {
        let clean: Vec<&str> = space_ids
            .iter()
            .copied()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if clean.len() < 2 {
            let mut out = Vec::with_capacity(clean.len());
            for sp in clean {
                let mut req = RecallRequest::new(sp, query);
                req.limit = limit;
                let resp = self.recall(&req)?;
                out.push((sp.to_owned(), resp.hits));
            }
            return Ok(out);
        }
        let cfg = RecallConfig {
            top_k: if limit == 0 {
                DEFAULT_RECALL_LIMIT
            } else {
                limit.min(MAX_RECALL_LIMIT)
            },
            ..RecallConfig::default()
        };
        let redactor = Redactor::global();
        let raw = self.db.multi_space_recall_parallel(&clean, query, &cfg)?;
        let mut out = Vec::with_capacity(raw.len());
        for (sp, matches) in raw {
            let mut hits = Vec::with_capacity(matches.len());
            for m in matches {
                let atom = egress_redact_atom(&m.atom, redactor);
                let clause = norma_core::format_atom_clause(&atom);
                let blobs = if atom.deref_blobs.is_empty() {
                    Vec::new()
                } else {
                    resolve_atom_blobs(self, &atom)
                };
                hits.push(RecallHit {
                    atom,
                    clause,
                    score_milli: u64::from(m.score),
                    struct_score_milli: 0,
                    trig_score_milli: 0,
                    lex_score_milli: u64::from(m.score),
                    sem_score_milli: 0,
                    matched_channels: channel_names(CH_BM25),
                    blobs,
                });
            }
            out.push((sp, hits));
        }
        Ok(out)
    }

    pub(super) fn recall_multi_space_request(
        &self,
        req: &RecallRequest,
        raw_space: &str,
    ) -> Result<RecallResponse, StoreError> {
        let all_spaces: Vec<String>;
        let space_refs: Vec<&str> = if raw_space == "*" {
            all_spaces = self
                .db
                .list_spaces_summary()?
                .into_iter()
                .map(|s| s.space_id)
                .collect();
            all_spaces.iter().map(String::as_str).collect()
        } else {
            raw_space
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        };
        let limit = if req.limit == 0 {
            DEFAULT_RECALL_LIMIT
        } else {
            req.limit.min(MAX_RECALL_LIMIT)
        };
        if space_refs.len() < 2 {
            let Some(&first) = space_refs.first() else {
                return Ok(RecallResponse {
                    space_id: raw_space.to_owned(),
                    snapshot_seq: 0,
                    total_candidates: 0,
                    hits: Vec::new(),
                    explanation: None,
                });
            };
            let mut single = req.clone();
            single.space_id = first.to_owned();
            return self.recall(&single);
        }
        let per_space = self.recall_spaces(&space_refs, &req.query, limit)?;
        let mut combined: Vec<RecallHit> = per_space.into_iter().flat_map(|(_, h)| h).collect();
        combined.sort_unstable_by(|a, b| {
            b.score_milli
                .cmp(&a.score_milli)
                .then_with(|| a.atom.atom_id.cmp(&b.atom.atom_id))
        });
        let total = combined.len();
        combined.truncate(limit);
        Ok(RecallResponse {
            space_id: raw_space.to_owned(),
            snapshot_seq: 0,
            total_candidates: total,
            hits: combined,
            explanation: None,
        })
    }

    pub(super) fn recall_empty_query_docs(
        &self,
        req: &RecallParams<'_>,
        limit: usize,
        now_ms: i64,
    ) -> Result<super::engine::ScoredRecallOut, StoreError> {
        let space_id = req.space_id;
        let data_dir = &self.config.data_dir;
        let (has_non_global, has_leases, has_anchors, has_q, anchor_paths) =
            self.db.with_space_soa(space_id, |soa, ep| {
                let mut paths = BTreeSet::new();
                if req.check_file_anchors && soa.meta.has_file_anchors {
                    for idx in 0..soa.len() {
                        if (soa.flag(idx) & SOA_FLAG_HAS_FILE_ANCHOR) != 0
                            && let Some(atom) = soa
                                .atom_id_at(idx as DocId)
                                .and_then(|aid| ep.get_atom(aid))
                        {
                            for anc in &atom.anchors {
                                if let Anchor::FileDigest { path, .. } = anc {
                                    paths.insert(resolve_anchor_path(path, data_dir));
                                }
                            }
                        }
                    }
                }
                (
                    soa.meta.has_non_global_scope,
                    soa.meta.has_leases,
                    soa.meta.has_file_anchors,
                    !soa.meta.quarantine_docs.is_empty(),
                    paths,
                )
            })?;
        let needs_filter = has_non_global || has_leases || (req.check_file_anchors && has_anchors);
        let include_q = req.include_quarantine && has_q;
        let file_probes = if !anchor_paths.is_empty() {
            probe_file_anchors_batch(&anchor_paths)
        } else {
            BTreeMap::new()
        };
        let (total, docs) = self.db.with_space_soa(space_id, |soa, ep| {
            let order = build_empty_query_order(soa, ep);
            if !needs_filter && !include_q {
                let total = order.len();
                let docs = order
                    .iter()
                    .take(limit)
                    .map(|d| {
                        (
                            d.doc_id,
                            CandScore {
                                struct_milli: 1_000,
                                channels: CH_SCOPE,
                                ..CandScore::default()
                            },
                        )
                    })
                    .collect();
                return (total, docs);
            }
            if !include_q {
                let fast_reject = SOA_FLAG_HAS_LEASE
                    | if req.check_file_anchors {
                        SOA_FLAG_HAS_FILE_ANCHOR
                    } else {
                        0
                    };
                let mut total = 0usize;
                let mut docs = Vec::with_capacity(limit.min(order.len()));
                for d in order {
                    let clean_global =
                        (d.flags & SOA_FLAG_GLOBAL_SCOPE) != 0 && (d.flags & fast_reject) == 0;
                    let ok = clean_global
                        || is_doc_eligible(
                            soa,
                            ep,
                            d.doc_id,
                            req,
                            now_ms,
                            data_dir,
                            &file_probes,
                            has_non_global,
                            has_leases,
                        );
                    if ok {
                        total += 1;
                        if docs.len() < limit {
                            docs.push((
                                d.doc_id,
                                CandScore {
                                    struct_milli: 1_000,
                                    channels: CH_SCOPE,
                                    ..CandScore::default()
                                },
                            ));
                        }
                    }
                }
                return (total, docs);
            }
            let mut eligible: Vec<(DocId, bool, u64, u64, &str)> =
                Vec::with_capacity(order.len() + soa.meta.quarantine_docs.len());
            for d in order {
                if is_doc_eligible(
                    soa,
                    ep,
                    d.doc_id,
                    req,
                    now_ms,
                    data_dir,
                    &file_probes,
                    has_non_global,
                    has_leases,
                ) && let Some(aid) = soa.atom_id_at(d.doc_id)
                {
                    eligible.push((
                        d.doc_id,
                        (d.flags & SOA_FLAG_CONTESTED) != 0,
                        d.utility_milli,
                        d.origin_seq,
                        aid,
                    ));
                }
            }
            for &doc_id in &soa.meta.quarantine_docs {
                if is_doc_eligible(
                    soa,
                    ep,
                    doc_id,
                    req,
                    now_ms,
                    data_dir,
                    &file_probes,
                    has_non_global,
                    has_leases,
                ) && let Some(aid) = soa.atom_id_at(doc_id)
                {
                    let util = ep
                        .get_atom(aid)
                        .map_or(0, |a| norma_core::utility_milli(&a.credit, a.tier));
                    let oseq = soa.origin_seq(doc_id as usize);
                    eligible.push((doc_id, false, util, oseq, aid));
                }
            }
            eligible.sort_unstable_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| b.3.cmp(&a.3))
                    .then_with(|| a.4.cmp(b.4))
            });
            let total = eligible.len();
            let docs: Vec<(DocId, CandScore)> = eligible
                .into_iter()
                .take(limit)
                .map(|(doc_id, ..)| {
                    (
                        doc_id,
                        CandScore {
                            struct_milli: 1_000,
                            channels: CH_SCOPE,
                            ..CandScore::default()
                        },
                    )
                })
                .collect();
            (total, docs)
        })?;
        Ok((QueryIntent::SingleFact, total, docs))
    }

    pub(super) fn try_cold_small_shard_recall(
        &self,
        req: &RecallRequest,
        space_id: &str,
    ) -> Result<Option<RecallResponse>, StoreError> {
        if req.explain
            || req.check_file_anchors
            || req.include_quarantine
            || !req.external_semantic_seeds.is_empty()
            || !req.active_symbols.is_empty()
        {
            return Ok(None);
        }
        let q = req.query.trim();
        if q.len() < 6 || !q.is_ascii() || q.bytes().any(|b| b.is_ascii_whitespace()) {
            return Ok(None);
        }
        if self.evolution.get(space_id).is_some() {
            return Ok(None);
        }
        let Ok(stats) = self.db.space_soa_stats(space_id) else {
            return Ok(None);
        };
        if stats.atom_count == 0
            || stats.atom_count != stats.active_atom_count
            || stats.atom_count > 512
        {
            return Ok(None);
        }
        let limit = if req.limit == 0 {
            DEFAULT_RECALL_LIMIT
        } else {
            req.limit.min(MAX_RECALL_LIMIT)
        };
        let q_bytes = q.as_bytes();
        let q_norm_ent = normalize_entity_alias(q);
        let q_hash = hash_term_u64(if q_norm_ent.is_empty() {
            q
        } else {
            &q_norm_ent
        });
        let redactor = Redactor::global();
        let cold_res = self.db.with_space_soa(space_id, |soa, ep| {
            if soa.contains_subject(q_hash) {
                return None;
            }
            let mut matched: Vec<(u64, u64, String, Atom)> = Vec::new();
            for idx in 0..soa.len() {
                let f = soa.flag(idx);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE))
                    != SOA_FLAG_ACTIVE
                    || (f
                        & (SOA_FLAG_GUARD
                            | SOA_FLAG_OPERATOR
                            | SOA_FLAG_HAS_BLOBS
                            | SOA_FLAG_HAS_LEASE
                            | SOA_FLAG_HAS_FILE_ANCHOR))
                        != 0
                {
                    return None;
                }
                let doc_id = idx as DocId;
                let clause = soa.clause_str(doc_id);
                let body = clause_body_slice(clause);
                let val_part = if let Some((lhs, rhs)) = body.split_once(" = ") {
                    let slot = lhs.rsplit('.').next().unwrap_or("");
                    if (lhs.len() >= 6
                        && lhs
                            .get(..6)
                            .is_some_and(|p| p.eq_ignore_ascii_case("alias:")))
                        || is_alias_slot_ci(slot)
                    {
                        return None;
                    }
                    rhs
                } else {
                    body
                };
                let vb = val_part.as_bytes();
                if vb.contains(&b'@')
                    || vb.contains(&b'>')
                    || vb.contains(&b'<')
                    || val_part.contains(" = ")
                    || val_part.contains('\u{2194}')
                    || val_part.contains('\u{2192}')
                    || vb.windows(5).any(|w| w.eq_ignore_ascii_case(b" aka "))
                    || vb.windows(7).any(|w| w.eq_ignore_ascii_case(b" alias "))
                {
                    return None;
                }
                if !contains_bounded_cold_icase(clause, q_bytes) {
                    continue;
                }
                let atom = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))?;
                if atom.status != LifecycleState::Active || !atom.deref_blobs.is_empty() {
                    return None;
                }
                if (f & SOA_FLAG_GLOBAL_SCOPE) == 0 && !atom.scope.subsumes(&req.target_scope) {
                    continue;
                }
                let AtomKind::State {
                    subject,
                    value: AtomValue::Literal(_) | AtomValue::Sym(_) | AtomValue::Int(_),
                    ..
                } = &atom.kind
                else {
                    return None;
                };
                if soa.has_subject_docs() {
                    let subj_norm = normalize_entity_alias(subject);
                    for tok in
                        val_part.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                    {
                        if tok.len() >= 3 {
                            let tn = normalize_entity_alias(tok);
                            if !tn.is_empty()
                                && tn != subj_norm
                                && soa.contains_subject(hash_term_u64(&tn))
                            {
                                return None;
                            }
                        }
                    }
                }
                let util = utility_milli(&atom.credit, atom.tier);
                let oseq = soa.origin_seq(idx);
                matched.push((
                    util,
                    oseq,
                    clause.to_owned(),
                    egress_redact_atom(atom, redactor),
                ));
            }
            matched.sort_unstable_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.3.atom_id.cmp(&b.3.atom_id))
            });
            let total = matched.len();
            let hits: Vec<RecallHit> = matched
                .into_iter()
                .take(limit)
                .map(|(_, _, clause, atom)| RecallHit {
                    atom,
                    clause,
                    score_milli: 5_600,
                    struct_score_milli: 0,
                    trig_score_milli: 0,
                    lex_score_milli: 2_800,
                    sem_score_milli: 0,
                    matched_channels: channel_names(CH_BM25 | CH_EXACT),
                    blobs: Vec::new(),
                })
                .collect();
            Some((total, hits))
        })?;
        Ok(cold_res.map(|(total_candidates, hits)| RecallResponse {
            space_id: space_id.to_owned(),
            snapshot_seq: stats.head_seq,
            total_candidates,
            hits,
            explanation: None,
        }))
    }
}

#[inline]
fn is_alias_slot_ci(slot: &str) -> bool {
    slot.eq_ignore_ascii_case("alias")
        || slot.eq_ignore_ascii_case("aliases")
        || slot.eq_ignore_ascii_case("aka")
        || slot.eq_ignore_ascii_case("same_as")
        || slot.eq_ignore_ascii_case("canonical")
        || slot.eq_ignore_ascii_case("canonical_name")
        || slot.eq_ignore_ascii_case("synonym")
        || slot.eq_ignore_ascii_case("synonyms")
}

#[inline]
fn contains_bounded_cold_icase(hay: &str, needle: &[u8]) -> bool {
    let hb = hay.as_bytes();
    if needle.is_empty() || needle.len() > hb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + needle.len() <= hb.len() {
        if let Some(win) = hb.get(i..i + needle.len())
            && win.eq_ignore_ascii_case(needle)
        {
            let left_ok = i == 0 || !hb[i - 1].is_ascii_alphanumeric();
            let right_ok =
                i + needle.len() == hb.len() || !hb[i + needle.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}
