use std::cmp::Ordering;

use crate::budget::{SubmodularItem, estimate_tokens, select_submodular_celfpp};
use crate::fxhash::{FxHashMap, FxHashSet};

use super::{
    EvidenceCandidate, MIN_TRUNCATION_BUDGET_TOKENS, PINNED_CANDIDATE_BONUS_MILLI,
    SelectedEvidence, matched_query_hashes,
};

pub(super) struct CelfPackState<'a, 'b> {
    pub(super) query_hashes: &'b FxHashSet<u64>,
    pub(super) candidates: &'a [EvidenceCandidate],
    pub(super) compact_texts: &'b [String],
    pub(super) cand_matches: &'b [Vec<u64>],
    pub(super) cand_session_idx: &'b [u32],
    pub(super) idf_weights: &'b FxHashMap<u64, u64>,
    pub(super) session_bonus: u64,
    pub(super) max_per_session: usize,
    pub(super) max_tokens: u32,
    pub(super) frozen_prefix: &'b str,
    pub(super) prefix_tokens: u32,
    pub(super) used: &'b mut [bool],
    pub(super) session_counts: &'b mut FxHashMap<&'a str, usize>,
    pub(super) covered_hashes: &'b mut FxHashSet<u64>,
    pub(super) selected: &'b mut Vec<SelectedEvidence>,
    pub(super) selected_lines: &'b mut Vec<String>,
    pub(super) selected_facet_sets: &'b mut Vec<Vec<u64>>,
    pub(super) dynamic_body: &'b mut String,
}

fn clip_at_clean_boundary(text: &str) -> &str {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return "";
    }
    let mut best_sent: Option<usize> = None;
    let mut best_clause: Option<usize> = None;
    for (idx, ch) in trimmed.char_indices() {
        let after = idx + ch.len_utf8();
        let next_ws_or_end = trimmed
            .get(after..)
            .and_then(|r| r.chars().next())
            .is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | ')'));
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
            && next_ws_or_end
            && after * 100 >= trimmed.len() * 40
            && after >= 20
        {
            best_sent = Some(after);
        } else if matches!(ch, ';' | ',' | ':' | '；' | '，' | '：')
            && next_ws_or_end
            && idx * 100 >= trimmed.len() * 50
            && idx >= 16
        {
            best_clause = Some(idx);
        }
    }
    if let Some(end) = best_sent {
        return trimmed.get(..end).unwrap_or(trimmed).trim_end();
    }
    let cut = if let Some(clause_end) = best_clause {
        clause_end
    } else {
        trimmed
            .rfind(char::is_whitespace)
            .filter(|&pos| pos * 100 >= trimmed.len() * 55)
            .unwrap_or(trimmed.len())
    };
    trimmed
        .get(..cut)
        .unwrap_or(trimmed)
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—' | '–' | '，' | '；' | '：')
        })
}

pub(super) fn fit_candidate_line(
    cand: &EvidenceCandidate,
    compact_text: &str,
    remaining_tokens: u32,
) -> Option<(String, u32, bool)> {
    let ts = cand.timestamp_iso.as_deref().unwrap_or("-");
    let header = format!("[{}|{}|{}] ", cand.id, cand.session_id, ts);
    let full_line = format!("{header}{compact_text}\n");
    let full_tokens = estimate_tokens(&full_line);
    if full_tokens <= remaining_tokens {
        return Some((full_line, full_tokens, false));
    }
    if remaining_tokens < MIN_TRUNCATION_BUDGET_TOKENS {
        return None;
    }

    let mut boundaries: Vec<usize> = compact_text.char_indices().map(|(i, _)| i).collect();
    boundaries.push(compact_text.len());

    let mut lo = 0_usize;
    let mut hi = boundaries.len().saturating_sub(1);
    let mut best_end: usize = 0;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let end_byte = boundaries[mid];
        if end_byte == 0 {
            lo = mid + 1;
            continue;
        }
        let slice = compact_text.get(..end_byte).unwrap_or("");
        let trimmed = slice.trim_end();
        if trimmed.is_empty() {
            lo = mid + 1;
            continue;
        }
        let line = format!("{header}{trimmed}\n");
        let toks = estimate_tokens(&line);
        if toks <= remaining_tokens {
            best_end = end_byte;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }

    if best_end == 0 {
        return None;
    }
    let head = compact_text.get(..best_end).unwrap_or("");
    let clipped = clip_at_clean_boundary(head);
    if !clipped.is_empty() {
        let line = format!("{header}{clipped}\n");
        let toks = estimate_tokens(&line);
        if toks <= remaining_tokens {
            return Some((line, toks, true));
        }
    }
    let fallback = head.trim_end();
    if fallback.is_empty() {
        return None;
    }
    let line = format!("{header}{fallback}\n");
    let toks = estimate_tokens(&line);
    (toks <= remaining_tokens).then_some((line, toks, true))
}

struct BestCelfPick {
    pos: usize,
    idx: usize,
    line: String,
    tokens: u32,
    gain: u64,
    density: u64,
    matches: Vec<u64>,
}

pub(super) fn run_celf_initial_pass(st: &mut CelfPackState<'_, '_>) {
    let initial_remaining = st.max_tokens.saturating_sub(st.prefix_tokens);
    if initial_remaining == 0 || st.candidates.is_empty() {
        return;
    }
    let mut prepared: Vec<Option<(String, u32, Vec<u64>)>> =
        Vec::with_capacity(st.candidates.len());
    let mut sub_items: Vec<SubmodularItem<'_>> = Vec::with_capacity(st.candidates.len());
    for (idx, cand) in st.candidates.iter().enumerate() {
        let fitted = fit_candidate_line(cand, &st.compact_texts[idx], initial_remaining);
        if let Some((line, cand_tokens, truncated)) = fitted {
            let effective_matches = if truncated {
                matched_query_hashes(&line, st.query_hashes)
            } else {
                st.cand_matches[idx].clone()
            };
            prepared.push(Some((line, cand_tokens, effective_matches)));
        } else {
            prepared.push(None);
        }
    }
    for (idx, cand) in st.candidates.iter().enumerate() {
        if let Some((_, cand_tokens, ref eff_matches)) = prepared[idx] {
            let pin_bonus = if cand.pinned {
                PINNED_CANDIDATE_BONUS_MILLI
            } else {
                0
            };
            sub_items.push(SubmodularItem {
                index: idx,
                base_gain_micro: cand.relevance_milli.saturating_add(pin_bonus),
                tokens: cand_tokens,
                session_idx: st.cand_session_idx[idx],
                facet_hashes: eff_matches.as_slice(),
                bridge_key: 0,
                mandatory: false,
            });
        }
    }

    let mut pending = select_submodular_celfpp(
        &sub_items,
        st.idf_weights,
        st.session_bonus,
        0,
        initial_remaining,
    );
    while !pending.is_empty() {
        let mut current_prompt =
            String::with_capacity(st.frozen_prefix.len() + st.dynamic_body.len());
        current_prompt.push_str(st.frozen_prefix);
        current_prompt.push_str(st.dynamic_body);
        let remaining = st
            .max_tokens
            .saturating_sub(estimate_tokens(&current_prompt));
        if remaining == 0 {
            break;
        }
        let mut best_pos: Option<BestCelfPick> = None;
        for (pos, &idx) in pending.iter().enumerate() {
            let cand = &st.candidates[idx];
            let s_count = st
                .session_counts
                .get(cand.session_id.as_str())
                .copied()
                .unwrap_or(0);
            if s_count >= st.max_per_session {
                continue;
            }
            let Some((line, cand_tokens, truncated)) =
                fit_candidate_line(cand, &st.compact_texts[idx], remaining)
            else {
                continue;
            };
            let effective_matches = if truncated {
                matched_query_hashes(&line, st.query_hashes)
            } else {
                st.cand_matches[idx].clone()
            };
            let mut uncovered_idf_sum = 0_u64;
            for &h in &effective_matches {
                if !st.covered_hashes.contains(&h) {
                    let w = st.idf_weights.get(&h).copied().unwrap_or(1_000);
                    uncovered_idf_sum = uncovered_idf_sum.saturating_add(w);
                }
            }
            let distinct_bonus = if s_count == 0 { st.session_bonus } else { 0 };
            let pin_bonus = if cand.pinned {
                PINNED_CANDIDATE_BONUS_MILLI
            } else {
                0
            };
            let marginal_gain = cand
                .relevance_milli
                .saturating_add(uncovered_idf_sum)
                .saturating_add(distinct_bonus)
                .saturating_add(pin_bonus);
            let density = marginal_gain.saturating_mul(1_000) / u64::from(cand_tokens.max(1));
            let is_better = match &best_pos {
                None => true,
                Some(b) => {
                    density
                        .cmp(&b.density)
                        .then_with(|| marginal_gain.cmp(&b.gain))
                        .then_with(|| b.tokens.cmp(&cand_tokens))
                        .then_with(|| st.candidates[b.idx].id.cmp(&cand.id))
                        == Ordering::Greater
                }
            };
            if is_better {
                best_pos = Some(BestCelfPick {
                    pos,
                    idx,
                    line,
                    tokens: cand_tokens,
                    gain: marginal_gain,
                    density,
                    matches: effective_matches,
                });
            }
        }
        let Some(picked) = best_pos else {
            break;
        };
        pending.swap_remove(picked.pos);
        let mut newly_covered = 0_usize;
        for &h in &picked.matches {
            if st.covered_hashes.insert(h) {
                newly_covered += 1;
            }
        }
        let cand = &st.candidates[picked.idx];
        st.used[picked.idx] = true;
        *st.session_counts
            .entry(cand.session_id.as_str())
            .or_insert(0) += 1;
        st.dynamic_body.push_str(&picked.line);
        st.selected_lines.push(picked.line);
        st.selected_facet_sets.push(picked.matches);
        st.selected.push(SelectedEvidence {
            id: cand.id.clone(),
            session_id: cand.session_id.clone(),
            tokens: picked.tokens,
            marginal_gain_milli: picked.gain,
            covered_facets: newly_covered,
        });
    }
}
