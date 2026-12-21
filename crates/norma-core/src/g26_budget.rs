use std::cmp::Ordering;

use crate::budget::estimate_tokens;
use crate::canonical::format_atom_clause;
use crate::fxhash::{FxHashMap, FxHashSet};
use crate::tokenize::{tokenize_document, tokenize_query};
use crate::types::{Atom, EpistemicTier, LifecycleState};

#[path = "g26_budget_pack.rs"]
mod pack;

use pack::{CelfPackState, fit_candidate_line, run_celf_initial_pass};

pub use crate::query_planner::{
    EvidencePackingPlan, QueryIntent, classify_query_intent, extract_compact_evidence_snippet,
    pack_planned_evidence, plan_evidence_packing,
};

#[cfg(test)]
#[path = "g26_budget_test.rs"]
mod tests;

pub const G26_EQUAL_BUDGET_TOKENS: u32 = 1_200;

pub const G26_DEFAULT_STATIC_HEADER: &str = "[NORMA_G26_STATIC_PREFIX_V1]\nmode=equal_budget_1200\npolicy=distinct_session_max_snr\n[/NORMA_G26_STATIC_PREFIX_V1]\n";

const MIN_TRUNCATION_BUDGET_TOKENS: u32 = 32;
const PINNED_CANDIDATE_BONUS_MILLI: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum G26QueryMode {
    SingleFact,
    Aggregation,
    MultiSession,
    Comparison,
    Temporal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceCandidate {
    pub id: String,
    pub session_id: String,
    pub timestamp_iso: Option<String>,
    pub text: String,
    pub relevance_milli: u64,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EqualBudgetConfig {
    pub max_tokens: u32,
    pub query_mode: G26QueryMode,
    pub max_per_session: usize,
    pub static_header: String,
    pub group_id: String,
}

impl EqualBudgetConfig {
    #[must_use]
    pub fn default_for(group_id: impl Into<String>, query_mode: G26QueryMode) -> Self {
        let max_per_session = match query_mode {
            G26QueryMode::Aggregation | G26QueryMode::MultiSession | G26QueryMode::Comparison => 1,
            G26QueryMode::SingleFact | G26QueryMode::Temporal => 2,
        };
        Self {
            max_tokens: G26_EQUAL_BUDGET_TOKENS,
            query_mode,
            max_per_session,
            static_header: G26_DEFAULT_STATIC_HEADER.to_owned(),
            group_id: group_id.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedEvidence {
    pub id: String,
    pub session_id: String,
    pub tokens: u32,
    pub marginal_gain_milli: u64,
    pub covered_facets: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EqualBudgetTelemetry {
    pub total_tokens: u32,
    pub prefix_tokens: u32,
    pub dynamic_tokens: u32,
    pub distinct_sessions: usize,
    pub covered_query_facets: usize,
    pub total_query_facets: usize,
    pub snr_per_1k_tokens_milli: u64,
    pub prefix_hash_hex: String,
    pub prefix_unchanged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EqualBudgetPack {
    pub frozen_prefix: String,
    pub dynamic_body: String,
    pub full_prompt: String,
    pub selected: Vec<SelectedEvidence>,
    pub telemetry: EqualBudgetTelemetry,
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == needle)
}

#[must_use]
pub fn infer_g26_query_mode(query: &str) -> G26QueryMode {
    let lower = query.to_lowercase();
    if lower.contains("how many days")
        || lower.contains("timeline")
        || lower.contains("几天")
        || lower.contains("何时")
        || lower.contains("时间线")
        || contains_ascii_word(&lower, "when")
        || contains_ascii_word(&lower, "before")
        || contains_ascii_word(&lower, "after")
    {
        return G26QueryMode::Temporal;
    }
    if lower.contains("对比")
        || lower.contains("区别")
        || contains_ascii_word(&lower, "compare")
        || contains_ascii_word(&lower, "versus")
        || contains_ascii_word(&lower, "vs")
        || contains_ascii_word(&lower, "difference")
    {
        return G26QueryMode::Comparison;
    }
    if lower.contains("how many")
        || lower.contains("list all")
        || lower.contains("多少")
        || lower.contains("总计")
        || lower.contains("列出")
        || contains_ascii_word(&lower, "count")
        || contains_ascii_word(&lower, "total")
        || contains_ascii_word(&lower, "all")
    {
        return G26QueryMode::Aggregation;
    }
    if lower.contains("跨会话")
        || lower.contains("多次")
        || contains_ascii_word(&lower, "across")
        || contains_ascii_word(&lower, "sessions")
        || contains_ascii_word(&lower, "threads")
        || contains_ascii_word(&lower, "history")
    {
        return G26QueryMode::MultiSession;
    }
    G26QueryMode::SingleFact
}

#[must_use]
pub fn collect_deterministic_frozen_anchors(atoms: &[&Atom]) -> Vec<String> {
    let mut anchors: Vec<String> = atoms
        .iter()
        .filter(|a| {
            a.status == LifecycleState::Active
                && a.scope.session.is_none()
                && a.is_hard_pin()
                && a.tier >= EpistemicTier::E2Verified
        })
        .map(|a| format_atom_clause(a))
        .collect();
    anchors.sort_unstable();
    anchors.dedup();
    anchors
}

#[must_use]
pub fn build_frozen_prefix(
    group_id: &str,
    static_header: &str,
    pinned_facts: &[String],
) -> (String, String) {
    let mut facts: Vec<&str> = pinned_facts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    facts.sort_unstable();
    facts.dedup();

    let mut prefix = String::with_capacity(static_header.len() + group_id.len() + 64);
    prefix.push_str(static_header);
    if !prefix.is_empty() && !prefix.ends_with('\n') {
        prefix.push('\n');
    }
    prefix.push_str("group_id=");
    prefix.push_str(group_id.trim());
    prefix.push('\n');

    if !facts.is_empty() {
        prefix.push_str("[PINNED_FACTS]\n");
        for fact in facts {
            prefix.push_str("- ");
            prefix.push_str(fact);
            prefix.push('\n');
        }
        prefix.push_str("[/PINNED_FACTS]\n");
    }

    let hash_hex = blake3::hash(prefix.as_bytes()).to_hex().to_string();
    (prefix, hash_hex)
}

fn compact_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (idx, part) in text.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

fn matched_query_hashes(text: &str, query_hashes: &FxHashSet<u64>) -> Vec<u64> {
    if query_hashes.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let mut seen: FxHashSet<u64> = FxHashSet::default();
    let mut matched = Vec::new();
    for term in tokenize_document(text) {
        if query_hashes.contains(&term.hash) && seen.insert(term.hash) {
            matched.push(term.hash);
        }
    }
    matched
}

fn distinct_session_bonus_milli(mode: G26QueryMode) -> u64 {
    match mode {
        G26QueryMode::Aggregation | G26QueryMode::MultiSession | G26QueryMode::Comparison => 2_000,
        G26QueryMode::SingleFact | G26QueryMode::Temporal => 1_000,
    }
}

fn has_numeric_or_currency(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_digit() || b == b'$') || text.contains(['€', '£', '¥'])
}

#[allow(clippy::too_many_arguments)]
fn run_multi_session_pass1<'a>(
    candidates: &'a [EvidenceCandidate],
    compact_texts: &[String],
    cand_matches: &[Vec<u64>],
    idf_weights: &FxHashMap<u64, u64>,
    frozen_prefix: &str,
    max_tokens: u32,
    used: &mut [bool],
    session_counts: &mut FxHashMap<&'a str, usize>,
    covered_hashes: &mut FxHashSet<u64>,
    selected: &mut Vec<SelectedEvidence>,
    selected_lines: &mut Vec<String>,
    selected_facet_sets: &mut Vec<Vec<u64>>,
    dynamic_body: &mut String,
) {
    let mut idf_vals: Vec<u64> = idf_weights.values().copied().collect();
    idf_vals.sort_unstable();
    let high_idf_floor = if idf_vals.len() >= 2 {
        idf_vals[idf_vals.len() / 2]
    } else {
        idf_vals.first().copied().unwrap_or(1_000)
    };

    let mut per_session_best: FxHashMap<&'a str, (usize, u64)> = FxHashMap::default();
    for (idx, cand) in candidates.iter().enumerate() {
        let mut high_idf_hits = 0usize;
        let mut idf_sum = 0u64;
        for &h in &cand_matches[idx] {
            let w = idf_weights.get(&h).copied().unwrap_or(1_000);
            idf_sum = idf_sum.saturating_add(w);
            if w >= high_idf_floor {
                high_idf_hits += 1;
            }
        }
        if high_idf_hits == 0 && !idf_weights.is_empty() {
            continue;
        }
        let num_boost = if has_numeric_or_currency(&compact_texts[idx]) {
            600
        } else {
            0
        };
        let pin_boost = if cand.pinned {
            PINNED_CANDIDATE_BONUS_MILLI
        } else {
            0
        };
        let score = cand
            .relevance_milli
            .saturating_add(idf_sum)
            .saturating_add(num_boost)
            .saturating_add(pin_boost);
        per_session_best
            .entry(cand.session_id.as_str())
            .and_modify(|cur| {
                if score > cur.1 || (score == cur.1 && candidates[idx].id < candidates[cur.0].id) {
                    *cur = (idx, score);
                }
            })
            .or_insert((idx, score));
    }

    let mut reps: Vec<(usize, u64)> = per_session_best.into_values().collect();
    reps.sort_unstable_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| candidates[a.0].id.cmp(&candidates[b.0].id))
    });

    for (idx, score) in reps {
        let mut current_prompt = String::with_capacity(frozen_prefix.len() + dynamic_body.len());
        current_prompt.push_str(frozen_prefix);
        current_prompt.push_str(dynamic_body);
        let remaining = max_tokens.saturating_sub(estimate_tokens(&current_prompt));
        if remaining == 0 {
            break;
        }
        let cand = &candidates[idx];
        let Some((line, cand_tokens, truncated)) =
            fit_candidate_line(cand, &compact_texts[idx], remaining)
        else {
            continue;
        };
        let effective_matches = if truncated {
            matched_query_hashes(&line, &idf_weights.keys().copied().collect())
        } else {
            cand_matches[idx].clone()
        };
        let mut newly_covered = 0_usize;
        for &h in &effective_matches {
            if covered_hashes.insert(h) {
                newly_covered += 1;
            }
        }
        used[idx] = true;
        session_counts.insert(cand.session_id.as_str(), 1);
        dynamic_body.push_str(&line);
        selected_lines.push(line);
        selected_facet_sets.push(effective_matches);
        selected.push(SelectedEvidence {
            id: cand.id.clone(),
            session_id: cand.session_id.clone(),
            tokens: cand_tokens,
            marginal_gain_milli: score,
            covered_facets: newly_covered,
        });
    }
}

#[must_use]
pub fn distill_equal_budget_pack(
    query: &str,
    candidates: &[EvidenceCandidate],
    pinned_facts: &[String],
    config: &EqualBudgetConfig,
    prev_prefix_hash: Option<&str>,
) -> EqualBudgetPack {
    let (frozen_prefix, prefix_hash_hex) =
        build_frozen_prefix(&config.group_id, &config.static_header, pinned_facts);
    let prefix_unchanged = prev_prefix_hash.is_some_and(|h| h == prefix_hash_hex);
    let prefix_tokens = estimate_tokens(&frozen_prefix);

    let query_hashes: FxHashSet<u64> = tokenize_query(query).into_iter().map(|t| t.hash).collect();
    let total_query_facets = query_hashes.len();

    let compact_texts: Vec<String> = candidates
        .iter()
        .map(|c| compact_single_line(&c.text))
        .collect();
    let cand_matches: Vec<Vec<u64>> = compact_texts
        .iter()
        .map(|t| matched_query_hashes(t, &query_hashes))
        .collect();

    let mut doc_freq: FxHashMap<u64, usize> = FxHashMap::default();
    for hashes in &cand_matches {
        for &h in hashes {
            *doc_freq.entry(h).or_insert(0) += 1;
        }
    }

    let n_docs = candidates.len() as f64;
    let mut idf_weights: FxHashMap<u64, u64> = FxHashMap::default();
    for &h in &query_hashes {
        let df = doc_freq.get(&h).copied().unwrap_or(0) as f64;
        let ratio = (n_docs + 1.0) / (df + 1.0);
        let idf_extra = (ratio.ln().max(0.0) * 1_000.0)
            .round()
            .clamp(0.0, 100_000.0) as u64;
        idf_weights.insert(h, 1_000_u64.saturating_add(idf_extra));
    }

    let max_per_session = config.max_per_session.max(1);
    let session_bonus = distinct_session_bonus_milli(config.query_mode);

    let mut session_id_map: FxHashMap<&str, u32> = FxHashMap::default();
    let mut cand_session_idx: Vec<u32> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let next_id = u32::try_from(session_id_map.len()).unwrap_or(u32::MAX);
        let sid = *session_id_map
            .entry(cand.session_id.as_str())
            .or_insert(next_id);
        cand_session_idx.push(sid);
    }

    let mut used = vec![false; candidates.len()];
    let mut session_counts: FxHashMap<&str, usize> = FxHashMap::default();
    let mut covered_hashes: FxHashSet<u64> = FxHashSet::default();
    let mut selected: Vec<SelectedEvidence> = Vec::new();
    let mut selected_lines: Vec<String> = Vec::new();
    let mut selected_facet_sets: Vec<Vec<u64>> = Vec::new();
    let mut dynamic_body = String::new();

    let is_multi_or_agg = matches!(
        config.query_mode,
        G26QueryMode::MultiSession | G26QueryMode::Aggregation
    );
    if is_multi_or_agg {
        run_multi_session_pass1(
            candidates,
            &compact_texts,
            &cand_matches,
            &idf_weights,
            &frozen_prefix,
            config.max_tokens,
            &mut used,
            &mut session_counts,
            &mut covered_hashes,
            &mut selected,
            &mut selected_lines,
            &mut selected_facet_sets,
            &mut dynamic_body,
        );
    } else {
        run_celf_initial_pass(&mut CelfPackState {
            query_hashes: &query_hashes,
            candidates,
            compact_texts: &compact_texts,
            cand_matches: &cand_matches,
            cand_session_idx: &cand_session_idx,
            idf_weights: &idf_weights,
            session_bonus,
            max_per_session,
            max_tokens: config.max_tokens,
            frozen_prefix: &frozen_prefix,
            prefix_tokens,
            used: &mut used,
            session_counts: &mut session_counts,
            covered_hashes: &mut covered_hashes,
            selected: &mut selected,
            selected_lines: &mut selected_lines,
            selected_facet_sets: &mut selected_facet_sets,
            dynamic_body: &mut dynamic_body,
        });
    }

    loop {
        let mut current_prompt = String::with_capacity(frozen_prefix.len() + dynamic_body.len());
        current_prompt.push_str(&frozen_prefix);
        current_prompt.push_str(&dynamic_body);
        let current_tokens = estimate_tokens(&current_prompt);
        let remaining = config.max_tokens.saturating_sub(current_tokens);
        if remaining == 0 {
            break;
        }

        let mut best: Option<(usize, String, u32, u64, u64, Vec<u64>)> = None;

        for (idx, cand) in candidates.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let s_count = session_counts
                .get(cand.session_id.as_str())
                .copied()
                .unwrap_or(0);
            if s_count >= max_per_session {
                continue;
            }

            let Some((line, cand_tokens, truncated)) =
                fit_candidate_line(cand, &compact_texts[idx], remaining)
            else {
                continue;
            };

            let effective_matches = if truncated {
                matched_query_hashes(&line, &query_hashes)
            } else {
                cand_matches[idx].clone()
            };

            let mut uncovered_idf_sum = 0_u64;
            for &h in &effective_matches {
                if !covered_hashes.contains(&h) {
                    let w = idf_weights.get(&h).copied().unwrap_or(1_000);
                    uncovered_idf_sum = uncovered_idf_sum.saturating_add(w);
                }
            }

            let distinct_bonus = if s_count == 0 { session_bonus } else { 0 };
            let pin_bonus = if cand.pinned {
                PINNED_CANDIDATE_BONUS_MILLI
            } else {
                0
            };
            let num_bonus = if is_multi_or_agg && has_numeric_or_currency(&line) {
                600
            } else {
                0
            };
            let marginal_gain = cand
                .relevance_milli
                .saturating_add(uncovered_idf_sum)
                .saturating_add(distinct_bonus)
                .saturating_add(pin_bonus)
                .saturating_add(num_bonus);
            let density = marginal_gain.saturating_mul(1_000) / u64::from(cand_tokens.max(1));

            let is_better = match &best {
                None => true,
                Some((b_idx, _, b_toks, b_gain, b_density, _)) => {
                    density
                        .cmp(b_density)
                        .then_with(|| marginal_gain.cmp(b_gain))
                        .then_with(|| b_toks.cmp(&cand_tokens))
                        .then_with(|| candidates[*b_idx].id.cmp(&cand.id))
                        == Ordering::Greater
                }
            };

            if is_better {
                best = Some((
                    idx,
                    line,
                    cand_tokens,
                    marginal_gain,
                    density,
                    effective_matches,
                ));
            }
        }

        let Some((best_idx, best_line, best_toks, best_gain, _, best_matches)) = best else {
            break;
        };

        let mut newly_covered = 0_usize;
        for &h in &best_matches {
            if covered_hashes.insert(h) {
                newly_covered += 1;
            }
        }

        let cand = &candidates[best_idx];
        used[best_idx] = true;
        *session_counts.entry(cand.session_id.as_str()).or_insert(0) += 1;
        dynamic_body.push_str(&best_line);
        selected_lines.push(best_line);
        selected_facet_sets.push(best_matches);
        selected.push(SelectedEvidence {
            id: cand.id.clone(),
            session_id: cand.session_id.clone(),
            tokens: best_toks,
            marginal_gain_milli: best_gain,
            covered_facets: newly_covered,
        });
    }

    let mut full_prompt = String::with_capacity(frozen_prefix.len() + dynamic_body.len());
    full_prompt.push_str(&frozen_prefix);
    full_prompt.push_str(&dynamic_body);

    while !selected_lines.is_empty() && estimate_tokens(&full_prompt) > config.max_tokens {
        selected_lines.pop();
        selected.pop();
        selected_facet_sets.pop();
        dynamic_body.clear();
        for line in &selected_lines {
            dynamic_body.push_str(line);
        }
        full_prompt.clear();
        full_prompt.push_str(&frozen_prefix);
        full_prompt.push_str(&dynamic_body);
    }

    let total_tokens = estimate_tokens(&full_prompt);
    let dynamic_tokens = estimate_tokens(&dynamic_body);

    let mut final_sessions: FxHashSet<&str> = FxHashSet::default();
    for item in &selected {
        final_sessions.insert(item.session_id.as_str());
    }
    let distinct_sessions = final_sessions.len();

    let mut final_covered: FxHashSet<u64> = FxHashSet::default();
    for hashes in &selected_facet_sets {
        for &h in hashes {
            final_covered.insert(h);
        }
    }
    let covered_query_facets = final_covered.len();

    let mut candidate_sessions: FxHashSet<&str> = FxHashSet::default();
    for cand in candidates {
        candidate_sessions.insert(cand.session_id.as_str());
    }

    let facet_ratio_milli = if total_query_facets > 0 {
        (covered_query_facets as u64).saturating_mul(1_000) / (total_query_facets as u64)
    } else {
        0
    };
    let session_ratio_milli = if !candidate_sessions.is_empty() {
        (distinct_sessions as u64).saturating_mul(1_000) / (candidate_sessions.len() as u64)
    } else {
        0
    };
    let signal_milli = if total_query_facets > 0 {
        (facet_ratio_milli.saturating_mul(600) + session_ratio_milli.saturating_mul(400)) / 1_000
    } else {
        session_ratio_milli
    };
    let snr_per_1k_tokens_milli = if total_tokens == 0 {
        0
    } else {
        signal_milli.saturating_mul(1_000) / u64::from(total_tokens)
    };

    EqualBudgetPack {
        frozen_prefix,
        dynamic_body,
        full_prompt,
        selected,
        telemetry: EqualBudgetTelemetry {
            total_tokens,
            prefix_tokens,
            dynamic_tokens,
            distinct_sessions,
            covered_query_facets,
            total_query_facets,
            snr_per_1k_tokens_milli,
            prefix_hash_hex,
            prefix_unchanged,
        },
    }
}
