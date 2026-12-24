use std::fmt::Write as _;

use norma_core::compiler::{parse_iso_date, weekday_name};
use norma_core::decision_engine::DecisionEngineConfig;
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, QueryIntent,
    QueryTokenScratch, SubqueryPlan, TokenCounter, annotate_inline_temporal_dates,
    collect_atom_blob_refs, estimate_tokens, extract_compact_evidence_snippet, hash_term_u64,
    lemmatize_english_token, tokenize_query_into,
};
use norma_engine::NativeDb;
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{
    BlobTokenCache, DocId, SOA_FLAG_HARD_PIN, SOA_FLAG_HAS_BLOBS, extract_atom_anchor_iso,
    token_bloom_mask,
};
use crate::projection::normalize_blob_id;

use super::compile_delta_rewrite::{extract_resolved_date_tags, month_part_cue};
use super::decision_eval::has_preference_cue_fast;
use super::engine_tiles::find_lead_tile_header;
use super::multihop_blob::{apply_consultation_header, apply_multihop_clause_excerpt};
use super::score_table::CandScore;
use super::turn_role::{TurnRole, query_targets_assistant, resolve_atom_role, strip_tile_suffix};

const BLOB_EXCERPT_TARGET_TOKENS: u32 = 120;
const MAX_LEADING_META_HDR_BYTES: usize = 96;

pub(super) struct PreparedClause {
    pub(super) clause: String,
    pub(super) counter: TokenCounter,
}

fn push_escaped_inner(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
}

pub(super) fn escape_single_line_inner(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_escaped_inner(&mut out, s);
    out
}

pub(super) fn format_state_clause_with_literal(
    atom: &Atom,
    subject: &str,
    slot: &str,
    cardinality: Cardinality,
    literal: &str,
) -> String {
    let op = if cardinality == Cardinality::Single {
        "="
    } else {
        "+="
    };
    let mut out = String::with_capacity(literal.len().saturating_add(48));
    let _ = write!(
        out,
        "[{} {}] {subject}.{slot} {op} ",
        atom.short_id(),
        atom.tier.short_tag()
    );
    out.push('"');
    push_escaped_inner(&mut out, literal);
    out.push('"');
    out
}

fn strip_redundant_session_role_tag(subject: &str, text: &str) -> Option<String> {
    if !subject.starts_with("session:") || !text.starts_with('[') {
        return None;
    }
    let (sess, role) = subject.strip_prefix("session:")?.rsplit_once(':')?;
    let close = text.find(']')?;
    let ts = text
        .get(1..close)?
        .strip_suffix(role)?
        .strip_suffix(" | ")?
        .strip_suffix(sess)?
        .strip_suffix(" | ")?;
    Some(format!("[{ts}]{}", text.get(close + 1..)?))
}

fn split_leading_meta_header(text: &str) -> (&str, &str) {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('[') {
        return ("", trimmed);
    }
    let Some(close_pos) = trimmed.find(']') else {
        return ("", trimmed);
    };
    if close_pos == 0 || close_pos >= MAX_LEADING_META_HDR_BYTES {
        return ("", trimmed);
    }
    let split_at = close_pos.saturating_add(1);
    let hdr = trimmed.get(..split_at).unwrap_or("");
    let rest = trimmed.get(split_at..).unwrap_or("").trim_start();
    (hdr, rest)
}

#[inline]
pub(super) fn compact_policy_for_entry(
    intent: QueryIntent,
    is_assistant: bool,
    delta_budget: u32,
    pref_evolution_gate: bool,
) -> Option<(u32, u32, u32)> {
    match intent {
        QueryIntent::SingleFact | QueryIntent::TemporalReasoning | QueryIntent::AbstentionCheck => {
            if is_assistant {
                Some((115, (delta_budget / 8).clamp(85, 100), 55))
            } else if intent == QueryIntent::SingleFact && pref_evolution_gate {
                Some((360, (delta_budget / 4).clamp(240, 320), 180))
            } else {
                Some((240, (delta_budget / 5).clamp(165, 210), 120))
            }
        }
        QueryIntent::MultiSessionEnumeration => Some((90, (delta_budget / 10).clamp(68, 92), 48)),
        QueryIntent::MultiHopRelational => Some((140, (delta_budget / 8).clamp(100, 140), 75)),
        QueryIntent::InContextClassification | QueryIntent::LongDocumentSummary => None,
    }
}

fn build_query_hashes_and_bloom(query: &str) -> (Vec<u64>, u64) {
    let mut scratch = QueryTokenScratch::default();
    tokenize_query_into(query, &mut scratch);
    let arena = scratch.arena();
    let mut hashes = Vec::with_capacity(scratch.terms().len().saturating_mul(2));
    for qt in scratch.terms() {
        hashes.push(qt.hash);
        let txt = qt.text(arena);
        if txt.len() >= 4 && txt.is_ascii() {
            let lemma = lemmatize_english_token(txt);
            if lemma.len() >= 3 && lemma != txt {
                hashes.push(hash_term_u64(&lemma));
            }
        }
    }
    hashes.sort_unstable();
    hashes.dedup();
    let mut bloom = 0u64;
    for &h in &hashes {
        bloom |= token_bloom_mask(h);
    }
    (hashes, bloom)
}

#[allow(clippy::too_many_arguments)]
fn best_matching_blob_excerpt(
    db: &NativeDb,
    space_id: &str,
    blob_tiles: &BlobTokenCache,
    blob_tile_4mib_active: bool,
    decision_cfg: DecisionEngineConfig,
    flags: u16,
    atom: &Atom,
    is_blob_ref: bool,
    raw_len: usize,
    query: &str,
    q_hashes: &[u64],
    q_bloom: u64,
) -> Option<String> {
    if q_hashes.is_empty() || (flags & SOA_FLAG_HAS_BLOBS) == 0 {
        return None;
    }
    let refs = collect_atom_blob_refs(atom);
    if blob_tile_4mib_active
        && blob_tiles.postings_4mib.is_some()
        && let Some(excerpt) = crate::blob_tile_postings::best_matching_blob_excerpt_v3(
            db, space_id, blob_tiles, &refs, raw_len, query, q_hashes,
        )
    {
        return Some(excerpt);
    }
    let mut top_tiles: Vec<(usize, &str)> = Vec::new();
    for bid in &refs {
        let Some(entry) = blob_tiles.get(&normalize_blob_id(bid)) else {
            continue;
        };
        if entry.byte_len <= raw_len {
            continue;
        }
        for tile in entry.tiles.iter() {
            if (tile.bloom & q_bloom) == 0 {
                continue;
            }
            let sc = q_hashes
                .iter()
                .filter(|h| tile.hashes.binary_search(h).is_ok())
                .count();
            if sc > 0 {
                top_tiles.push((sc, tile.text.as_ref()));
            }
        }
    }
    if top_tiles.is_empty() && (is_blob_ref || raw_len >= 4_096) {
        for bid in &refs {
            let norm = normalize_blob_id(bid);
            let Some(entry) = blob_tiles.get(norm.as_str()) else {
                continue;
            };
            if entry.byte_len <= raw_len
                || entry.byte_len > 16_384
                || !crate::blob_tile_postings::blob_owned_by_space(db, space_id, &norm)
            {
                continue;
            }
            if let Ok(Some(bytes)) =
                db.get_blob(Some(space_id), crate::projection::engine_blob_id(&norm))
                && let Ok(blob_text) = std::str::from_utf8(&bytes)
            {
                let snippet =
                    extract_compact_evidence_snippet(blob_text, query, BLOB_EXCERPT_TARGET_TOKENS);
                if !snippet.trim().is_empty() {
                    return Some(snippet);
                }
            }
        }
        return None;
    }
    if top_tiles.is_empty() {
        return None;
    }
    top_tiles.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
    top_tiles.truncate(4);
    let tile = if decision_cfg.enabled
        && decision_cfg.enable_tile_rubric_scoring
        && top_tiles.len() >= 2
    {
        let cands: Vec<super::decision_eval::TileRubricCandidate<'_>> = top_tiles
            .iter()
            .enumerate()
            .map(
                |(i, &(sc, txt))| super::decision_eval::TileRubricCandidate {
                    item_id: i as u32,
                    bm25_score_milli: (sc as u32).saturating_mul(250),
                    matched_terms: u16::try_from(sc).unwrap_or(u16::MAX),
                    text: txt,
                    is_assistant_turn: txt.contains("Assistant:")
                        || txt.contains("[role:assistant]"),
                },
            )
            .collect();
        let verdicts =
            super::decision_eval::score_blob_tile_candidates_decision2(decision_cfg, query, &cands);
        let best_idx = verdicts
            .iter()
            .max_by_key(|v| {
                let base = top_tiles
                    .get(v.item_id as usize)
                    .map_or(0, |&(s, _)| s as u32)
                    * 200;
                base + v.rubric_bonus_milli + if v.answers_query { 400 } else { 0 }
            })
            .map_or(0, |v| v.item_id as usize);
        top_tiles.get(best_idx).map_or(top_tiles[0].1, |&(_, t)| t)
    } else {
        top_tiles[0].1
    };
    let snippet = extract_compact_evidence_snippet(tile, query, BLOB_EXCERPT_TARGET_TOKENS);
    (!snippet.trim().is_empty()).then_some(snippet)
}

#[allow(clippy::too_many_arguments)]
fn compact_conversational_literal(
    atom: &Atom,
    subject: &str,
    slot: &str,
    cardinality: Cardinality,
    text: &str,
    query: &str,
    target_clause_tok: u32,
    min_body_tok: u32,
) -> Option<String> {
    let prefix_probe = format_state_clause_with_literal(atom, subject, slot, cardinality, "");
    let prefix_tok = estimate_tokens(&prefix_probe);
    let (body_no_tags, resolved_tags) = extract_resolved_date_tags(text);
    let (meta_hdr, core_body) = split_leading_meta_header(&body_no_tags);
    let hdr_tok = if !meta_hdr.is_empty() {
        estimate_tokens(meta_hdr).saturating_add(1)
    } else {
        0
    };
    let tags_tok = if !resolved_tags.is_empty() {
        estimate_tokens(&resolved_tags).saturating_add(1)
    } else {
        0
    };
    let body_budget = target_clause_tok
        .saturating_sub(prefix_tok.saturating_add(hdr_tok).saturating_add(tags_tok))
        .max(min_body_tok);
    let snippet = extract_compact_evidence_snippet(core_body, query, body_budget);
    if snippet.trim().is_empty() {
        return None;
    }
    let mut assembled =
        String::with_capacity(meta_hdr.len() + snippet.len() + resolved_tags.len() + 4);
    if !meta_hdr.is_empty() {
        assembled.push_str(meta_hdr);
        assembled.push(' ');
    }
    assembled.push_str(snippet.trim());
    if !resolved_tags.is_empty() && !assembled.contains("[RESOLVED_DATE:") {
        assembled.push(' ');
        assembled.push_str(&resolved_tags);
    }
    Some(assembled)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_candidate_clauses(
    db: &NativeDb,
    space_id: &str,
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    blob_tiles: &BlobTokenCache,
    blob_tile_4mib_active: bool,
    decision_cfg: DecisionEngineConfig,
    scored_docs: &[(DocId, CandScore)],
    query: &str,
    intent: QueryIntent,
    annotate_temporal: bool,
    delta_budget: u32,
    subquery_plan: Option<&SubqueryPlan>,
    is_open_consultation: bool,
) -> Vec<Option<PreparedClause>> {
    let q = query.trim();
    let pref_evolution_gate = intent == QueryIntent::SingleFact && has_preference_cue_fast(q);
    let min_trigger = match intent {
        QueryIntent::SingleFact | QueryIntent::TemporalReasoning | QueryIntent::AbstentionCheck => {
            Some(115u32)
        }
        QueryIntent::MultiSessionEnumeration => Some(90u32),
        QueryIntent::MultiHopRelational => Some(140u32),
        QueryIntent::InContextClassification | QueryIntent::LongDocumentSummary => None,
    };
    let allow_compact = !q.is_empty()
        && scored_docs.len() >= 4
        && min_trigger.is_some_and(|floor_trigger| {
            let min_doc_len = (floor_trigger / 2) as u16;
            scored_docs.iter().any(|&(d, _)| {
                let flags = soa.flag(d as usize);
                if (flags & SOA_FLAG_HARD_PIN) != 0 || soa.doc_len(d as usize) <= min_doc_len {
                    return false;
                }
                soa.atom_id_at(d)
                    .and_then(|aid| ep.get_atom(aid))
                    .is_some_and(|atom| {
                        if atom.status != LifecycleState::Active
                            || atom.tier == EpistemicTier::E3Axiom
                            || !matches!(
                                atom.kind,
                                AtomKind::State {
                                    value: AtomValue::Literal(_),
                                    ..
                                }
                            )
                        {
                            return false;
                        }
                        let tok = estimate_tokens(soa.clause_str(d));
                        if tok <= floor_trigger {
                            return false;
                        }
                        let is_asst = !query_targets_assistant(q)
                            && resolve_atom_role(soa, ep, atom) == TurnRole::Assistant;
                        compact_policy_for_entry(intent, is_asst, delta_budget, pref_evolution_gate)
                            .is_some_and(|(trigger, _, _)| tok > trigger)
                    })
            })
        });
    let has_any_blobs = !q.is_empty()
        && !blob_tiles.by_blob.is_empty()
        && scored_docs.iter().take(6).any(|&(d, _)| {
            let flags = soa.flag(d as usize);
            if (flags & SOA_FLAG_HAS_BLOBS) == 0 {
                return false;
            }
            soa.atom_id_at(d)
                .and_then(|aid| ep.get_atom(aid))
                .is_some_and(|atom| {
                    collect_atom_blob_refs(atom).iter().any(|bid| {
                        let norm = normalize_blob_id(bid);
                        blob_tiles
                            .get(norm.as_str())
                            .is_some_and(|e| e.byte_len > 0)
                    })
                })
        });
    let has_any_tiles = scored_docs.iter().any(|&(d, _)| {
        let c = soa.clause_str(d);
        let h = c.get(..c.floor_char_boundary(160)).unwrap_or(c);
        h.contains("_t0") && !h.contains("_t000 ") && !h.contains("_t000.")
    });
    let has_session_tags = soa.has_subject_docs()
        && scored_docs.iter().take(24).any(|&(d, _)| {
            soa.clause_str(d)
                .get(..32)
                .is_some_and(|h| h.contains("] session:"))
        });
    if !annotate_temporal
        && !allow_compact
        && !has_any_blobs
        && !has_any_tiles
        && !is_open_consultation
        && !has_session_tags
    {
        return Vec::new();
    }

    let eff_q = subquery_plan
        .map(|p| p.clean_query.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(q);
    let (eff_q_hashes, eff_q_bloom) = if has_any_blobs {
        build_query_hashes_and_bloom(eff_q)
    } else {
        (Vec::new(), 0)
    };
    let min_doc_len_floor = min_trigger.map_or(u16::MAX, |t| (t / 2) as u16);
    let q_targets_asst = allow_compact && query_targets_assistant(q);
    let mut out = Vec::with_capacity(scored_docs.len());

    for (rank, &(doc_id, _)) in scored_docs.iter().enumerate() {
        let flags = soa.flag(doc_id as usize);
        let may_blob = has_any_blobs && rank < 6 && (flags & SOA_FLAG_HAS_BLOBS) != 0;
        let may_compact = allow_compact
            && (flags & SOA_FLAG_HARD_PIN) == 0
            && soa.doc_len(doc_id as usize) > min_doc_len_floor;
        let may_tile_hdr = has_any_tiles && {
            let clause_s = soa.clause_str(doc_id);
            let head = clause_s
                .get(..clause_s.floor_char_boundary(160))
                .unwrap_or(clause_s);
            head.contains("_t0") && !head.contains("_t000 ") && !head.contains("_t000.")
        };
        let may_consult_hdr = is_open_consultation && rank == 0;
        let may_strip_sess = has_session_tags
            && soa
                .clause_str(doc_id)
                .get(..32)
                .is_some_and(|h| h.contains("] session:"));
        if !annotate_temporal
            && !may_blob
            && !may_compact
            && !may_tile_hdr
            && !may_consult_hdr
            && !may_strip_sess
        {
            out.push(None);
            continue;
        }
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            out.push(None);
            continue;
        };
        if atom.status != LifecycleState::Active {
            out.push(None);
            continue;
        }
        let AtomKind::State {
            subject,
            slot,
            cardinality,
            value,
        } = &atom.kind
        else {
            out.push(None);
            continue;
        };
        let (orig_text, is_blob_ref) = match value {
            AtomValue::Literal(s) => (s.as_str(), false),
            AtomValue::BlobRef(bid) => (bid.as_str(), true),
            _ => {
                out.push(None);
                continue;
            }
        };

        let mut working = String::new();
        let mut modified = false;
        let mut blob_excerpt_attached = false;

        if !is_blob_ref && let Some(stripped) = strip_redundant_session_role_tag(subject, orig_text)
        {
            working = stripped;
            modified = true;
        }

        if !is_blob_ref
            && let Some(base_slot) = strip_tile_suffix(slot)
            && !slot.ends_with("_t000")
            && let Some(lead_hdr) = find_lead_tile_header(soa, ep, subject, base_slot)
        {
            let (_, cur_body) = split_leading_meta_header(orig_text);
            let tail = if cur_body.is_empty() {
                orig_text
            } else {
                cur_body
            };
            if !tail.starts_with(&lead_hdr) {
                working = format!("{lead_hdr} | {tail}");
                modified = true;
            }
        }

        if annotate_temporal
            && !is_blob_ref
            && let Some(anchor) = extract_atom_anchor_iso(atom)
        {
            let src = if modified {
                working.as_str()
            } else {
                orig_text
            };
            let ann = annotate_inline_temporal_dates(src, &anchor);
            if ann != src {
                working = ann;
                modified = true;
            } else if !src.contains(&anchor)
                && let Some((y, m, d)) = parse_iso_date(&anchor)
            {
                working = format!(
                    "{src} [RESOLVED_DATE: {anchor} ({})] [date:{anchor} ({})]",
                    weekday_name(y, m, d),
                    month_part_cue(y, m, d)
                );
                modified = true;
            }
        }

        let may_blob_item =
            has_any_blobs && rank < 6 && ((flags & SOA_FLAG_HAS_BLOBS) != 0 || is_blob_ref);
        if may_blob_item {
            blob_excerpt_attached = crate::blob_tile_postings::apply_large_blob_excerpt_v3(
                db,
                space_id,
                blob_tiles,
                blob_tile_4mib_active,
                atom,
                orig_text,
                is_blob_ref,
                eff_q,
                &eff_q_hashes,
                &mut working,
                &mut modified,
            );
        }
        if !blob_excerpt_attached
            && may_blob_item
            && let Some(plan) = subquery_plan
        {
            let hdr_owned = split_leading_meta_header(if modified {
                working.as_str()
            } else {
                orig_text
            })
            .0
            .to_owned();
            blob_excerpt_attached = apply_multihop_clause_excerpt(
                blob_tiles,
                flags,
                atom,
                orig_text,
                is_blob_ref,
                plan,
                delta_budget,
                &mut working,
                &mut modified,
                &hdr_owned,
            );
        }
        if !blob_excerpt_attached
            && may_blob_item
            && let Some(excerpt) = best_matching_blob_excerpt(
                db,
                space_id,
                blob_tiles,
                blob_tile_4mib_active,
                decision_cfg,
                flags,
                atom,
                is_blob_ref,
                if is_blob_ref { 0 } else { orig_text.len() },
                eff_q,
                &eff_q_hashes,
                eff_q_bloom,
            )
        {
            let cur = if modified {
                working.as_str()
            } else {
                orig_text
            };
            if !cur.contains(&excerpt) {
                working = if is_blob_ref {
                    format!("{orig_text} | {excerpt}")
                } else {
                    format!("{cur} | {excerpt}")
                };
                modified = true;
                blob_excerpt_attached = true;
            }
        }
        apply_consultation_header(
            may_consult_hdr && !is_blob_ref,
            orig_text,
            &mut working,
            &mut modified,
        );

        let eligible_compact = allow_compact
            && !is_blob_ref
            && !blob_excerpt_attached
            && slot != "verbatim_entity"
            && atom.tier != EpistemicTier::E3Axiom
            && (flags & SOA_FLAG_HARD_PIN) == 0;
        let is_asst_compact =
            !q_targets_asst && resolve_atom_role(soa, ep, atom) == TurnRole::Assistant;
        if eligible_compact
            && let Some((trigger_tok, target_clause_tok, min_body_tok)) =
                compact_policy_for_entry(intent, is_asst_compact, delta_budget, pref_evolution_gate)
        {
            let cur_tokens = if modified {
                estimate_tokens(&working).saturating_add(12)
            } else {
                estimate_tokens(soa.clause_str(doc_id))
            };
            let short_user_enum = !is_asst_compact
                && delta_budget >= 400
                && matches!(
                    intent,
                    QueryIntent::MultiSessionEnumeration | QueryIntent::TemporalReasoning
                )
                && estimate_tokens(split_leading_meta_header(orig_text).1) <= 145;
            if cur_tokens > trigger_tok && !short_user_enum {
                let src = if modified {
                    working.as_str()
                } else {
                    orig_text
                };
                if let Some(compacted) = compact_conversational_literal(
                    atom,
                    subject,
                    slot,
                    *cardinality,
                    src,
                    q,
                    target_clause_tok,
                    min_body_tok,
                ) {
                    let candidate_clause = format_state_clause_with_literal(
                        atom,
                        subject,
                        slot,
                        *cardinality,
                        &compacted,
                    );
                    let cand_ctr = TokenCounter::of(&candidate_clause);
                    if cand_ctr.tokens() < cur_tokens {
                        out.push(Some(PreparedClause {
                            clause: candidate_clause,
                            counter: cand_ctr,
                        }));
                        continue;
                    }
                }
            }
        }

        if modified {
            let clause =
                format_state_clause_with_literal(atom, subject, slot, *cardinality, &working);
            let counter = TokenCounter::of(&clause);
            out.push(Some(PreparedClause { clause, counter }));
        } else {
            out.push(None);
        }
    }

    out
}
