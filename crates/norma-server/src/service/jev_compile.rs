use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use norma_core::{
    JevSemanticFacetMask, Redactor, detect_query_implied_facets, estimate_tokens,
    extract_compact_evidence_snippet,
};
use norma_store::{CompileRequest, CompileResponse, NormaStore, RecallHit, RecallRequest};

use crate::drilldown_s2_text::extract_query_content_terms;
#[path = "jev_budget.rs"]
mod budget;
use crate::jev_rerank::{
    EpochVerdictCache, JEV_RERANK_MAX_CANDIDATES, JEV_RERANK_SNIPPET_MAX_CHARS, JevRerankCandidate,
    JevRerankRequest, JevRerankSource, JevWidePoolReranker,
};
use crate::systemone_client::{JevRuntimeMode, SystemOneClient, SystemOneClientConfig};
use budget::apply_jev_verdict_to_response;

const JEV_PROMOTE_MIN_SCORE_MILLI: u16 = 660;
const JEV_HIGH_CONF_EVICT_SCORE_MILLI: u16 = 710;
const JEV_FORCE_ANSWER_SAFE_MILLI: u16 = 780;
const JEV_FORCE_ABSTAIN_POLAR_MAX_MILLI: u16 = 170;
const JEV_MAX_INJECTED_CLAUSES: usize = 3;
const JEV_PROMPT_SNIPPET_MAX_TOKENS: u32 = 165;
const JEV_STATE_SNIPPET_MAX_TOKENS: u32 = 210;

static GLOBAL_EPOCH_CACHE: OnceLock<Arc<EpochVerdictCache>> = OnceLock::new();

fn global_epoch_cache() -> Arc<EpochVerdictCache> {
    Arc::clone(GLOBAL_EPOCH_CACHE.get_or_init(|| Arc::new(EpochVerdictCache::default())))
}

pub(super) fn maybe_refine_compile_l2(
    store: &NormaStore,
    base_req: &CompileRequest,
    resp: &mut CompileResponse,
) {
    let q_trimmed = base_req.query.trim();
    if q_trimmed.is_empty() || base_req.budget_tokens == 0 {
        return;
    }
    let cfg = SystemOneClientConfig::from_env();
    if !cfg.is_enabled() {
        return;
    }
    let implied_mask = detect_query_implied_facets(q_trimmed);
    if cfg.runtime_mode == JevRuntimeMode::Auto
        && !should_trigger_adaptive_l2(q_trimmed, implied_mask, resp)
    {
        return;
    }

    let (candidates, clauses_by_id) = collect_wide_candidate_pool(store, base_req, implied_mask);
    if candidates.is_empty() {
        return;
    }

    let client = Arc::new(SystemOneClient::new(cfg));
    let reranker = JevWidePoolReranker::new(client, global_epoch_cache());
    let rerank_req = JevRerankRequest {
        space_id: base_req.space_id.clone(),
        space_head_seq: resp.snapshot_seq,
        query: q_trimmed.to_string(),
        question_date: base_req.question_date.clone(),
        max_tokens: base_req.budget_tokens,
        candidates,
        category_options: Vec::new(),
    };
    let verdict = reranker.rerank(&rerank_req);
    if verdict.source == JevRerankSource::DeterministicFallback {
        return;
    }

    apply_jev_verdict_to_response(
        q_trimmed,
        base_req.budget_tokens,
        resp,
        &verdict,
        &clauses_by_id,
    );
}

fn should_trigger_adaptive_l2(
    query: &str,
    implied_mask: JevSemanticFacetMask,
    resp: &CompileResponse,
) -> bool {
    let sparse_base = resp.delta_exposed.len() <= 2 && resp.pinned_prefix.is_empty();
    if sparse_base {
        return true;
    }
    let q = query.to_ascii_lowercase();
    if (q.contains("how many") || q.contains("difference in ") || q.contains("first "))
        && !is_open_consultation_query(&q)
    {
        return false;
    }
    if !implied_mask.is_empty() {
        return true;
    }
    const L2_CUES: &str = "recommend|suggest|might|prefer|favorite|reason|why |underlying|famous for|originally|associated with|what country|which country|in what country|what kind of|what items|career path|decide whether|what do you think|thinking about|feeling like|previous chat|previous conversation|script you|did |not (|certainly not|推荐|建议|为什么|偏好";
    L2_CUES.split('|').any(|cue| q.contains(cue))
}

fn is_open_consultation_query(q_lower: &str) -> bool {
    const OPEN_CUES: &str = "recommend|suggest|any ideas|what do you think|decide whether|thinking about|feeling like|could there be a reason|推荐|建议";
    OPEN_CUES.split('|').any(|c| q_lower.contains(c))
}

fn is_strict_polar_existence_query(query: &str) -> bool {
    let q = query.trim_start().to_ascii_lowercase();
    !is_open_consultation_query(&q)
        && [
            "did ", "does ", "has ", "have ", "was ", "were ", "is ", "are ",
        ]
        .iter()
        .any(|p| q.starts_with(p))
}

fn is_assistant_recall_query(query: &str) -> bool {
    let q = query.to_ascii_lowercase();
    const ASST_CUES: &str = "you wrote|you recommended|you suggested|you mentioned|previous chat|previous conversation|our previous|script you";
    ASST_CUES.split('|').any(|c| q.contains(c))
}

fn extract_capitalized_entities(query: &str) -> Vec<String> {
    const SKIP: &str = "|What|When|Where|Which|Who|Why|How|Can|Did|Does|Could|Would|Should|Current|Date|Now|Answer|Question|These|Based|For|";
    let mut out = Vec::new();
    for word in query.split(|c: char| !c.is_ascii_alphanumeric()) {
        if word.len() >= 3
            && word.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            && !SKIP.contains(&format!("|{word}|"))
            && !out.iter().any(|w| w == word)
        {
            out.push(word.to_string());
        }
    }
    out
}

fn build_facet_expansion_query(query: &str, mask: JevSemanticFacetMask) -> String {
    let mut terms = extract_capitalized_entities(query);
    for ct in extract_query_content_terms(query).into_iter().take(6) {
        if !terms.iter().any(|t| t.eq_ignore_ascii_case(&ct)) {
            terms.push(ct);
        }
    }
    for facet in mask.iter_facets() {
        terms.push(facet.index_token());
        for trig in facet.spec().trigger_terms().take(12) {
            if trig.is_ascii() {
                terms.push(trig.to_string());
            }
        }
    }
    terms.join(" ")
}

fn build_profile_channel_query(query: &str) -> String {
    let mut terms = extract_capitalized_entities(query);
    if is_assistant_recall_query(query) {
        for cue in [
            "recommend",
            "recommended",
            "script",
            "trail",
            "bottle",
            "wearing",
        ] {
            terms.push(cue.to_string());
        }
    } else {
        for cue in [
            "prefer", "favorite", "love", "enjoy", "usually", "started", "bought", "allergy",
            "degree", "commute", "podcast", "language", "sugar", "milk", "class", "storage",
        ] {
            terms.push(cue.to_string());
        }
    }
    terms.join(" ")
}

fn build_snippet_focus_query(query: &str, mask: JevSemanticFacetMask) -> String {
    let mut parts = vec![query.trim().to_string()];
    for facet in mask.iter_facets() {
        for trig in facet.spec().trigger_terms().take(10) {
            parts.push(trig.to_string());
        }
    }
    parts.join(" ")
}

fn split_session_clause_parts(clause: &str) -> (String, String) {
    let unwrapped = if let Some((prefix, rest)) = clause.split_once(" += \"")
        && prefix.starts_with("session:")
    {
        rest.strip_suffix('"').unwrap_or(rest)
    } else {
        clause
    };
    let trimmed = unwrapped.trim();
    if let Some(after_open) = trimmed.strip_prefix('[')
        && let Some((bracket_meta, body_rest)) = after_open.split_once("] ")
    {
        let meta_parts: Vec<&str> = bracket_meta.split(" | ").map(str::trim).collect();
        let compact_header = match meta_parts.as_slice() {
            [ts, _sid, role] => format!("[{ts} | {role}]"),
            [sid, role] => format!("[{sid} | {role}]"),
            _ => format!("[{bracket_meta}]"),
        };
        return (compact_header, body_rest.trim().to_string());
    }
    (String::new(), trimmed.to_string())
}

fn format_windowed_clause(clause: &str, focus_query: &str, max_body_tokens: u32) -> String {
    let (header, body) = split_session_clause_parts(clause);
    if body.is_empty() {
        return clause.trim().to_string();
    }
    let clean_body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let snippet = if estimate_tokens(&clean_body) <= max_body_tokens {
        clean_body
    } else {
        let extracted = extract_compact_evidence_snippet(&clean_body, focus_query, max_body_tokens);
        let t = extracted.trim();
        if t.is_empty() {
            clean_body
        } else {
            t.split_whitespace().collect::<Vec<_>>().join(" ")
        }
    };
    if header.is_empty() {
        snippet
    } else {
        format!("{header} {snippet}")
    }
}

fn is_assistant_turn_hit(hit: &RecallHit) -> bool {
    hit.clause.contains(":assistant.") || hit.clause.contains("| assistant]")
}

struct CandidateCollector {
    focus_query: String,
    seen: BTreeSet<String>,
    candidates: Vec<JevRerankCandidate>,
    clauses_by_id: BTreeMap<String, (u64, String)>,
}

impl CandidateCollector {
    fn new(focus_query: String) -> Self {
        Self {
            focus_query,
            seen: BTreeSet::new(),
            candidates: Vec::with_capacity(JEV_RERANK_MAX_CANDIDATES),
            clauses_by_id: BTreeMap::new(),
        }
    }

    fn ingest_hits(
        &mut self,
        hits: Vec<RecallHit>,
        denom_num: u64,
        denom_div: u64,
        role_filter: Option<bool>,
    ) {
        let top_raw = hits.first().map_or(1_000u64, |h| h.score_milli.max(1));
        let norm_denom = top_raw.saturating_mul(denom_num) / denom_div.max(1);
        let ordered: Vec<RecallHit> = if let Some(want_assistant) = role_filter {
            let (pref, sec): (Vec<_>, Vec<_>) = hits
                .into_iter()
                .partition(|h| is_assistant_turn_hit(h) == want_assistant);
            pref.into_iter().chain(sec).collect()
        } else {
            hits
        };
        for hit in ordered {
            if self.candidates.len() >= JEV_RERANK_MAX_CANDIDATES {
                break;
            }
            let id = hit.atom.atom_id;
            let redacted = Redactor::global().redact_cow(hit.clause.trim());
            let raw_clause = redacted.as_ref();
            if id.is_empty() || raw_clause.is_empty() || !self.seen.insert(id.clone()) {
                continue;
            }
            let scaled = ((hit.score_milli.saturating_mul(900)) / norm_denom.max(1)).clamp(50, 950);
            let prior_score_milli = u16::try_from(scaled).unwrap_or(500);
            let state_snippet =
                format_windowed_clause(raw_clause, &self.focus_query, JEV_STATE_SNIPPET_MAX_TOKENS);
            let text: String = state_snippet
                .chars()
                .take(JEV_RERANK_SNIPPET_MAX_CHARS)
                .collect();
            let prompt_snippet = format_windowed_clause(
                raw_clause,
                &self.focus_query,
                JEV_PROMPT_SNIPPET_MAX_TOKENS,
            );
            self.clauses_by_id
                .insert(id.clone(), (hit.atom.revision, prompt_snippet));
            self.candidates.push(JevRerankCandidate {
                id,
                text,
                timestamp_iso: None,
                prior_score_milli,
            });
        }
    }
}

fn collect_wide_candidate_pool(
    store: &NormaStore,
    base_req: &CompileRequest,
    implied_mask: JevSemanticFacetMask,
) -> (Vec<JevRerankCandidate>, BTreeMap<String, (u64, String)>) {
    let mut col = CandidateCollector::new(build_snippet_focus_query(&base_req.query, implied_mask));
    let assistant_target = is_assistant_recall_query(&base_req.query);

    let mut lex_req = RecallRequest::new(base_req.space_id.clone(), base_req.query.clone());
    lex_req.target_scope = base_req.target_scope.clone();
    lex_req.active_symbols = base_req.active_symbols.clone();
    lex_req.limit = 20;
    lex_req.include_quarantine = base_req.include_quarantine;
    lex_req.question_date = base_req.question_date.clone();
    lex_req.reference_timestamp_ms = base_req.reference_timestamp_ms;
    if let Ok(resp) = store.recall(&lex_req) {
        col.ingest_hits(resp.hits, 1, 1, None);
    }

    let facet_query = build_facet_expansion_query(&base_req.query, implied_mask);
    if !facet_query.is_empty() && col.candidates.len() < JEV_RERANK_MAX_CANDIDATES {
        let mut req = RecallRequest::new(base_req.space_id.clone(), facet_query);
        req.target_scope = base_req.target_scope.clone();
        req.limit = 16;
        if let Ok(resp) = store.recall(&req) {
            col.ingest_hits(resp.hits, 3, 2, None);
        }
    }

    let profile_query = build_profile_channel_query(&base_req.query);
    if !profile_query.is_empty() && col.candidates.len() < JEV_RERANK_MAX_CANDIDATES {
        let mut req = RecallRequest::new(base_req.space_id.clone(), profile_query);
        req.target_scope = base_req.target_scope.clone();
        req.limit = 16;
        if let Ok(resp) = store.recall(&req) {
            col.ingest_hits(resp.hits, 7, 4, Some(assistant_target));
        }
    }

    if col.candidates.len() < JEV_RERANK_MAX_CANDIDATES {
        let mut req = RecallRequest::new(base_req.space_id.clone(), "");
        req.target_scope = base_req.target_scope.clone();
        req.limit = 32;
        if let Ok(resp) = store.recall(&req) {
            col.ingest_hits(resp.hits, 2, 1, Some(assistant_target));
        }
    }

    (col.candidates, col.clauses_by_id)
}

#[cfg(test)]
pub(crate) fn apply_jev_verdict_for_test(
    budget_tokens: u32,
    resp: &mut CompileResponse,
    verdict: &crate::jev_rerank::JevRerankResult,
    clauses_by_id: &BTreeMap<String, (u64, String)>,
) {
    apply_jev_verdict_to_response("", budget_tokens, resp, verdict, clauses_by_id);
}

#[cfg(test)]
pub(crate) fn apply_jev_verdict_with_query_for_test(
    query: &str,
    budget_tokens: u32,
    resp: &mut CompileResponse,
    verdict: &crate::jev_rerank::JevRerankResult,
    clauses_by_id: &BTreeMap<String, (u64, String)>,
) {
    apply_jev_verdict_to_response(query, budget_tokens, resp, verdict, clauses_by_id);
}
