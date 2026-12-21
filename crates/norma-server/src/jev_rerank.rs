use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use norma_core::{
    JevSemanticFacetMask, Redactor, SystemOneAnswer, SystemOneQuestionSpec,
    detect_query_implied_facets,
};

use crate::systemone_client::{JevRuntimeMode, SystemOneClient};

pub const JEV_RERANK_MAX_CANDIDATES: usize = 48;
pub const JEV_RERANK_SNIPPET_MAX_CHARS: usize = 720;
pub const JEV_Q_ANSWERABLE: &str = "answerable_from_state";
pub const JEV_Q_CATEGORY: &str = "query_category";
pub const DEFAULT_FORCE_ANSWER_THRESHOLD_MILLI: u16 = 700;
pub const DEFAULT_FORCE_ABSTAIN_THRESHOLD_MILLI: u16 = 250;
pub const DEFAULT_EPOCH_CACHE_CAPACITY: usize = 1_024;
const EPOCH_CACHE_SHARDS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EpochCacheKey {
    pub space_id: String,
    pub space_head_seq: u64,
    pub query_norm_blake3: [u8; 32],
    pub max_tokens: u32,
}

impl EpochCacheKey {
    #[must_use]
    pub fn from_query(space_id: &str, space_head_seq: u64, query: &str, max_tokens: u32) -> Self {
        let normalized = normalize_cache_query(query);
        let hash = blake3::hash(normalized.as_bytes());
        Self {
            space_id: space_id.trim().to_string(),
            space_head_seq,
            query_norm_blake3: *hash.as_bytes(),
            max_tokens,
        }
    }

    fn shard_index(&self) -> usize {
        usize::from(self.query_norm_blake3[0]) & (EPOCH_CACHE_SHARDS - 1)
    }
}

fn normalize_cache_query(query: &str) -> String {
    query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbstentionVerdict {
    ForceAnswer,
    ForceAbstain,
    Neutral,
}

impl AbstentionVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForceAnswer => "force_answer",
            Self::ForceAbstain => "force_abstain",
            Self::Neutral => "neutral",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JevRerankSource {
    SystemOneLive,
    EpochCacheHit,
    DeterministicFallback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevRerankCandidate {
    pub id: String,
    pub text: String,
    pub timestamp_iso: Option<String>,
    pub prior_score_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevRerankRequest {
    pub space_id: String,
    pub space_head_seq: u64,
    pub query: String,
    pub question_date: Option<String>,
    pub max_tokens: u32,
    pub candidates: Vec<JevRerankCandidate>,
    pub category_options: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevRankedCandidate {
    pub id: String,
    pub rank_score_milli: u16,
    pub jev_score_milli: Option<u16>,
    pub confidence_milli: u16,
    pub prior_score_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevRerankResult {
    pub ranked: Vec<JevRankedCandidate>,
    pub abstention_verdict: AbstentionVerdict,
    pub answerable_probability_milli: Option<u16>,
    pub selected_category: Option<String>,
    pub category_confidence_milli: Option<u16>,
    pub detected_facets: JevSemanticFacetMask,
    pub compile_hints: Vec<String>,
    pub source: JevRerankSource,
    pub latency_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EpochCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
}

struct ShardBucket {
    entries: VecDeque<(EpochCacheKey, JevRerankResult)>,
}

impl ShardBucket {
    fn new(cap: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(cap),
        }
    }
}

pub struct EpochVerdictCache {
    shards: Vec<RwLock<ShardBucket>>,
    per_shard_cap: usize,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Default for EpochVerdictCache {
    fn default() -> Self {
        Self::new(DEFAULT_EPOCH_CACHE_CAPACITY)
    }
}

impl EpochVerdictCache {
    #[must_use]
    pub fn new(total_capacity: usize) -> Self {
        let per_shard_cap = total_capacity.div_ceil(EPOCH_CACHE_SHARDS).max(1);
        let mut shards = Vec::with_capacity(EPOCH_CACHE_SHARDS);
        for _ in 0..EPOCH_CACHE_SHARDS {
            shards.push(RwLock::new(ShardBucket::new(per_shard_cap)));
        }
        Self {
            shards,
            per_shard_cap,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    #[must_use]
    pub fn get(&self, key: &EpochCacheKey) -> Option<JevRerankResult> {
        let shard = self.shards.get(key.shard_index())?;
        let guard = shard
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (k, val) in guard.entries.iter().rev() {
            if k == key {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Some(val.clone());
            }
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    pub fn insert(&self, key: EpochCacheKey, value: JevRerankResult) {
        let Some(shard) = self.shards.get(key.shard_index()) else {
            return;
        };
        let mut guard = shard
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entries.retain(|(k, _)| {
            !(k.space_id == key.space_id
                && k.query_norm_blake3 == key.query_norm_blake3
                && k.max_tokens == key.max_tokens
                && k.space_head_seq <= key.space_head_seq)
        });
        while guard.entries.len() >= self.per_shard_cap {
            guard.entries.pop_front();
        }
        guard.entries.push_back((key, value));
    }

    pub fn invalidate_space(&self, space_id: &str) {
        let target = space_id.trim();
        for shard in &self.shards {
            let mut guard = shard
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.entries.retain(|(k, _)| k.space_id != target);
        }
    }

    #[must_use]
    pub fn stats(&self) -> EpochCacheStats {
        let mut entries = 0usize;
        for shard in &self.shards {
            let guard = shard
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            entries = entries.saturating_add(guard.entries.len());
        }
        EpochCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            entries,
        }
    }
}

pub struct JevWidePoolReranker {
    client: Arc<SystemOneClient>,
    cache: Arc<EpochVerdictCache>,
    force_answer_threshold_milli: u16,
    force_abstain_threshold_milli: u16,
}

impl JevWidePoolReranker {
    #[must_use]
    pub fn new(client: Arc<SystemOneClient>, cache: Arc<EpochVerdictCache>) -> Self {
        Self {
            client,
            cache,
            force_answer_threshold_milli: DEFAULT_FORCE_ANSWER_THRESHOLD_MILLI,
            force_abstain_threshold_milli: DEFAULT_FORCE_ABSTAIN_THRESHOLD_MILLI,
        }
    }

    #[must_use]
    pub fn with_thresholds(
        mut self,
        force_answer_threshold_milli: u16,
        force_abstain_threshold_milli: u16,
    ) -> Self {
        self.force_answer_threshold_milli = force_answer_threshold_milli.min(1_000);
        self.force_abstain_threshold_milli =
            force_abstain_threshold_milli.min(self.force_answer_threshold_milli);
        self
    }

    #[must_use]
    pub fn cache(&self) -> &Arc<EpochVerdictCache> {
        &self.cache
    }

    #[must_use]
    pub fn client(&self) -> &Arc<SystemOneClient> {
        &self.client
    }

    #[must_use]
    pub fn rerank(&self, req: &JevRerankRequest) -> JevRerankResult {
        let detected_facets = detect_query_implied_facets(&req.query);
        let pool_len = req.candidates.len().min(JEV_RERANK_MAX_CANDIDATES);
        let pool = req.candidates.get(..pool_len).unwrap_or_default();
        if pool.is_empty() {
            return build_fallback_result(pool, detected_facets);
        }

        let cache_key = EpochCacheKey::from_query(
            &req.space_id,
            req.space_head_seq,
            &req.query,
            req.max_tokens,
        );
        if let Some(mut cached) = self.cache.get(&cache_key) {
            cached.source = JevRerankSource::EpochCacheHit;
            cached.latency_ms = 0;
            return cached;
        }

        if !self.client.is_enabled() {
            return build_fallback_result(pool, detected_facets);
        }

        let state = build_rerank_state(req, pool, detected_facets);
        let questions = build_rerank_questions(req, pool);
        let Some(outcome) = self.client.evaluate_batch_or_fallback(&state, &questions) else {
            return build_fallback_result(pool, detected_facets);
        };

        let answerable_probability_milli = outcome
            .response
            .answers
            .get(JEV_Q_ANSWERABLE)
            .and_then(SystemOneAnswer::noul_milli);
        let abstention_verdict = calibrate_abstention(
            answerable_probability_milli,
            self.force_answer_threshold_milli,
            self.force_abstain_threshold_milli,
        );

        let (selected_category, category_confidence_milli) =
            match outcome.response.answers.get(JEV_Q_CATEGORY) {
                Some(SystemOneAnswer::Choice {
                    choice,
                    confidence_milli,
                    ..
                }) => (Some(choice.clone()), Some(*confidence_milli)),
                _ => (None, None),
            };

        if self.client.runtime_mode() == JevRuntimeMode::Shadow {
            let mut fallback = build_fallback_result(pool, detected_facets);
            fallback.answerable_probability_milli = answerable_probability_milli;
            fallback.selected_category = selected_category;
            fallback.category_confidence_milli = category_confidence_milli;
            fallback.latency_ms = outcome.latency_ms;
            return fallback;
        }

        let mut ranked = Vec::with_capacity(pool.len());
        for (idx, cand) in pool.iter().enumerate() {
            let q_id = candidate_question_id(idx);
            let prior = cand.prior_score_milli.min(1_000);
            let (jev_score_milli, confidence_milli, rank_score_milli) =
                match outcome.response.answers.get(&q_id) {
                    Some(SystemOneAnswer::Score {
                        score_milli,
                        confidence_milli,
                        ..
                    }) => {
                        let norm = *score_milli;
                        let blended = blend_jev_and_prior(norm, prior);
                        (Some(norm), *confidence_milli, blended)
                    }
                    _ => (None, 0, prior),
                };
            ranked.push(JevRankedCandidate {
                id: cand.id.clone(),
                rank_score_milli,
                jev_score_milli,
                confidence_milli,
                prior_score_milli: prior,
            });
        }
        sort_ranked_candidates(&mut ranked);

        let compile_hints = build_compile_hints(
            abstention_verdict,
            answerable_probability_milli,
            selected_category.as_deref(),
            category_confidence_milli,
            detected_facets,
            &ranked,
        );

        let result = JevRerankResult {
            ranked,
            abstention_verdict,
            answerable_probability_milli,
            selected_category,
            category_confidence_milli,
            detected_facets,
            compile_hints,
            source: JevRerankSource::SystemOneLive,
            latency_ms: outcome.latency_ms,
        };
        self.cache.insert(cache_key, result.clone());
        result
    }
}

fn candidate_question_id(idx: usize) -> String {
    format!("c_{idx}")
}

fn blend_jev_and_prior(jev_milli: u16, prior_milli: u16) -> u16 {
    let weighted = u32::from(jev_milli)
        .saturating_mul(85)
        .saturating_add(u32::from(prior_milli).saturating_mul(15))
        .saturating_add(50)
        / 100;
    u16::try_from(weighted.min(1_000)).unwrap_or(1_000)
}

fn calibrate_abstention(
    prob_milli: Option<u16>,
    force_answer_threshold: u16,
    force_abstain_threshold: u16,
) -> AbstentionVerdict {
    let Some(p) = prob_milli else {
        return AbstentionVerdict::Neutral;
    };
    if p >= force_answer_threshold {
        AbstentionVerdict::ForceAnswer
    } else if p <= force_abstain_threshold {
        AbstentionVerdict::ForceAbstain
    } else {
        AbstentionVerdict::Neutral
    }
}

fn sort_ranked_candidates(ranked: &mut [JevRankedCandidate]) {
    ranked.sort_by(|a, b| {
        b.rank_score_milli
            .cmp(&a.rank_score_milli)
            .then_with(|| b.jev_score_milli.cmp(&a.jev_score_milli))
            .then_with(|| b.prior_score_milli.cmp(&a.prior_score_milli))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn build_fallback_result(
    pool: &[JevRerankCandidate],
    detected_facets: JevSemanticFacetMask,
) -> JevRerankResult {
    let mut ranked: Vec<JevRankedCandidate> = pool
        .iter()
        .map(|cand| {
            let prior = cand.prior_score_milli.min(1_000);
            JevRankedCandidate {
                id: cand.id.clone(),
                rank_score_milli: prior,
                jev_score_milli: None,
                confidence_milli: 0,
                prior_score_milli: prior,
            }
        })
        .collect();
    sort_ranked_candidates(&mut ranked);
    JevRerankResult {
        ranked,
        abstention_verdict: AbstentionVerdict::Neutral,
        answerable_probability_milli: None,
        selected_category: None,
        category_confidence_milli: None,
        detected_facets,
        compile_hints: Vec::new(),
        source: JevRerankSource::DeterministicFallback,
        latency_ms: 0,
    }
}

fn strip_clause_outer_wrapper(text: &str) -> &str {
    if let Some((prefix, rest)) = text.split_once(" += \"")
        && prefix.starts_with("session:")
    {
        return rest.strip_suffix('"').unwrap_or(rest);
    }
    text
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn build_rerank_state(
    req: &JevRerankRequest,
    pool: &[JevRerankCandidate],
    detected_facets: JevSemanticFacetMask,
) -> String {
    let mut state = String::with_capacity(pool.len().saturating_mul(200).saturating_add(256));
    state.push_str("query=");
    state.push_str(req.query.trim());
    state.push('\n');
    if let Some(date) = req
        .question_date
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.push_str("question_date=");
        state.push_str(date);
        state.push('\n');
    }
    if !detected_facets.is_empty() {
        state.push_str("facets=");
        state.push_str(&detected_facets.to_index_tokens().join(","));
        state.push('\n');
    }
    state.push_str("candidates:\n");
    for (idx, cand) in pool.iter().enumerate() {
        state.push_str(&format!("[C{idx}] id={}", cand.id.trim()));
        if let Some(ts) = cand
            .timestamp_iso
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.push_str(" date=");
            state.push_str(ts);
        }
        state.push_str(" text=");
        let unwrapped = strip_clause_outer_wrapper(&cand.text);
        let compact = unwrapped.split_whitespace().collect::<Vec<_>>().join(" ");
        state.push_str(&truncate_chars(&compact, JEV_RERANK_SNIPPET_MAX_CHARS));
        state.push('\n');
    }
    state
}

fn build_rerank_questions(
    req: &JevRerankRequest,
    pool: &[JevRerankCandidate],
) -> Vec<SystemOneQuestionSpec> {
    let extra = usize::from(req.category_options.len() >= 2);
    let mut questions = Vec::with_capacity(pool.len().saturating_add(1 + extra));
    questions.push(SystemOneQuestionSpec::noul(
        JEV_Q_ANSWERABLE,
        "Can the query be answered accurately from the candidate memory snippets in state without guessing or fabricating missing facts?",
        "At least one candidate snippet directly provides or entails the factual answer required by the query.",
        "The candidate snippets do not contain the requested fact, target entity, or required evidence, so abstention is required.",
    ));
    if req.category_options.len() >= 2 {
        questions.push(SystemOneQuestionSpec::choice(
            JEV_Q_CATEGORY,
            "Classify the query intent into the single best matching category option.",
            req.category_options.clone(),
        ));
    }
    let mut rubric = BTreeMap::new();
    rubric.insert(
        "1".into(),
        "Irrelevant, off-topic, or superseded noise that does not help answer the query.".into(),
    );
    rubric.insert(
        "2".into(),
        "Weakly related topic or lexical distractor lacking causal or factual evidence.".into(),
    );
    rubric.insert(
        "3".into(),
        "Partially relevant background or related entity without the exact requested fact.".into(),
    );
    rubric.insert(
        "4".into(),
        "Strong supporting clue, personal preference, or causal state directly relevant to the query.".into(),
    );
    rubric.insert(
        "5".into(),
        "Directly answers the query with explicit, latest, high-precision factual or causal evidence.".into(),
    );
    for idx in 0..pool.len() {
        questions.push(SystemOneQuestionSpec::score(
            candidate_question_id(idx),
            format!(
                "Score how directly candidate [C{idx}] helps answer the query in state on a 1..5 rubric."
            ),
            1,
            5,
            rubric.clone(),
        ));
    }
    questions
}

fn build_compile_hints(
    verdict: AbstentionVerdict,
    answerable_milli: Option<u16>,
    selected_category: Option<&str>,
    category_confidence_milli: Option<u16>,
    detected_facets: JevSemanticFacetMask,
    ranked: &[JevRankedCandidate],
) -> Vec<String> {
    let mut hints = Vec::with_capacity(4);
    let abst_hint = match answerable_milli {
        Some(p) => format!(
            "[!JEV_VERIFIED_ABSTENTION verdict={} answerable_milli={p}]",
            verdict.as_str()
        ),
        None => format!("[!JEV_VERIFIED_ABSTENTION verdict={}]", verdict.as_str()),
    };
    hints.push(Redactor::global().redact_cow(&abst_hint).into_owned());

    if let Some(cat) = selected_category {
        let conf = category_confidence_milli.unwrap_or(0);
        let cat_hint = format!(
            "[!JEV_VERIFIED_CATEGORY category={} confidence_milli={conf}]",
            cat.trim()
        );
        hints.push(Redactor::global().redact_cow(&cat_hint).into_owned());
    }

    if !detected_facets.is_empty() {
        let toks = detected_facets.to_index_tokens().join(",");
        let facet_hint = format!("[!JEV_VERIFIED_FACETS tokens=[{toks}]]");
        hints.push(Redactor::global().redact_cow(&facet_hint).into_owned());
    }

    let top_parts: Vec<String> = ranked
        .iter()
        .take(5)
        .map(|item| format!("{}:{}", item.id.trim(), item.rank_score_milli))
        .collect();
    if !top_parts.is_empty() {
        let top_hint = format!("[!JEV_VERIFIED_TOP_EVIDENCE top=[{}]]", top_parts.join(","));
        hints.push(Redactor::global().redact_cow(&top_hint).into_owned());
    }
    hints
}

#[cfg(test)]
#[path = "jev_rerank_test.rs"]
mod tests;
