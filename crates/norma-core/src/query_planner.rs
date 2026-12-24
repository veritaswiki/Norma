use crate::fxhash::FxHashSet;

use crate::budget::estimate_tokens;
use crate::g26_budget::{
    EqualBudgetConfig, EqualBudgetPack, EvidenceCandidate, G26_DEFAULT_STATIC_HEADER, G26QueryMode,
    distill_equal_budget_pack,
};
use crate::tokenize::{tokenize_document, tokenize_query};

#[path = "query_planner_cues.rs"]
mod cues;
#[path = "query_planner_preference_cues.rs"]
mod preference_cues;
#[cfg(test)]
#[path = "query_planner_test.rs"]
mod tests;
#[path = "query_planner_text_guards.rs"]
mod text_guards;

use cues::truncate_to_token_budget;
pub use cues::{
    extract_mcq_option_facets, has_narrative_mcq_cues, has_relational_hop_cues,
    strip_few_shot_wrapper,
};
pub use preference_cues::{
    has_evolution_reason_cues, has_open_preference_advisory_cues, has_preference_query_cues,
};
pub use text_guards::{looks_like_code_or_legal_text, strip_quoted_segments};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryIntent {
    SingleFact,
    MultiSessionEnumeration,
    MultiHopRelational,
    TemporalReasoning,
    LongDocumentSummary,
    InContextClassification,
    AbstentionCheck,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidencePackingPlan {
    pub intent: QueryIntent,
    pub g26_mode: G26QueryMode,
    pub prefix_ratio_milli: u32,
    pub delta_ratio_milli: u32,
    pub max_per_session: usize,
    pub target_snippet_tokens: u32,
    pub max_distinct_items: usize,
}

pub(super) fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

#[must_use]
pub fn classify_query_intent(query: &str) -> QueryIntent {
    let clean = strip_few_shot_wrapper(query);
    let q = clean.as_ref();
    let lower = q.to_ascii_lowercase();

    if contains_any(
        &lower,
        &[
            "did i ever mention",
            "is there any mention",
            "have i told you",
            "have i mentioned",
            "whether or not",
            "if not mentioned",
            "if mentioned",
            "did we discuss",
            "did you record",
        ],
    ) || contains_any(
        q,
        &[
            "有没有提到",
            "是否提到",
            "有没有说过",
            "是否记录",
            "有没有讨论",
        ],
    ) {
        return QueryIntent::AbstentionCheck;
    }

    if contains_any(
        &lower,
        &[
            "classify",
            "categorize",
            "which category",
            "what category",
            "which class",
            "what class",
            "which label",
            "what label",
            "predict the label",
            "assign a label",
            "sentiment of",
            "intent of",
        ],
    ) || contains_any(
        q,
        &[
            "分类",
            "归类",
            "属于哪一类",
            "标签是什么",
            "判断类别",
            "情感倾向",
        ],
    ) {
        return QueryIntent::InContextClassification;
    }

    let is_mcq = has_narrative_mcq_cues(q);
    if !is_mcq
        && (contains_any(
            &lower,
            &[
                "summarize",
                "summarise",
                "write a summary",
                "give a summary",
                "provide a summary",
                "brief summary",
                "detailed summary",
                "full summary",
                "overall summary",
                "chronological summary",
                "write an overview",
                "give an overview",
                "summary of",
                "summary about",
                "plot summary",
                "plot and characters",
                "main characters",
                "character arc",
                "plot points",
                "overview of",
                "main plot",
                "key plot",
                "storyline",
                "describe the plot",
                "outline the plot",
                "narrative arc",
                "major events",
                "key events",
                "key themes",
                "main events",
                "synopsis",
                "recap the",
                "overall arc",
                "whole story",
                "entire document",
                "chronological order",
            ],
        ) || contains_any(
            q,
            &[
                "总结",
                "概括",
                "摘要",
                "主要情节",
                "全文大意",
                "梳理全篇",
                "整体脉络",
            ],
        ))
    {
        return QueryIntent::LongDocumentSummary;
    }

    if contains_any(
        &lower,
        &[
            "how many days",
            "how many weeks",
            "how many months",
            "how many years",
            "how long ago",
            "when did",
            "what date",
            "which date",
            "what day",
            "before or after",
            "chronological",
            "earliest",
            "most recent date",
            "first time",
            "last time",
        ],
    ) || contains_any(
        q,
        &[
            "什么时候",
            "哪一天",
            "几月几日",
            "几天",
            "几周",
            "几个月",
            "几年",
            "多久",
            "相差多少天",
            "先后顺序",
        ],
    ) {
        return QueryIntent::TemporalReasoning;
    }

    if lower.starts_with("list ")
        || contains_any(
            &lower,
            &[
                "how many",
                "how much total",
                "total amount",
                "in total",
                "altogether",
                "combined total",
                "list all",
                "list every",
                "list the ",
                "list out",
                "can you list",
                "please list",
                "give me a list",
                "make a list",
                "what are all",
                "name all",
                "all the ",
                "all of the ",
                "total number",
                "count of",
                "which items",
                "which hobbies",
                "which activities",
                "which projects",
                "which kits",
                "what items",
                "what hobbies",
                "what activities",
                "what projects",
                "what kits",
                "what books",
                "what movies",
                "what places",
                "what sports",
                "what foods",
                "what instruments",
                "what games",
                "what languages",
                "what skills",
                "what pets",
                "what clubs",
                "what classes",
                "what courses",
                "what trips",
                "what cities",
                "what countries",
                "which ones",
                "partake in",
                "participate in",
                "take part in",
                "every ",
            ],
        )
        || contains_any(
            q,
            &[
                "列出所有",
                "列举",
                "有哪些",
                "一共有多少",
                "总共多少",
                "多少个",
                "全部",
            ],
        )
    {
        return QueryIntent::MultiSessionEnumeration;
    }

    let has_possessive_chain = lower.contains("'s ")
        && contains_any(
            &lower,
            &[
                "born",
                "educated",
                "located",
                "country",
                "continent",
                "city",
                "capital",
                "spouse",
                "mother",
                "father",
                "founder",
                "author",
                "director",
                "mentor",
                "employer",
                "works at",
                "live",
            ],
        );
    let has_nested_of = lower.matches(" of ").count() >= 2;
    let has_cjk_multihop =
        q.matches('的').count() >= 2 || contains_any(q, &["谁的", "所在的", "出生于", "毕业于"]);
    if has_possessive_chain || has_nested_of || has_cjk_multihop {
        return QueryIntent::MultiHopRelational;
    }

    QueryIntent::SingleFact
}

fn clamp_snippet_budget(
    budget_tokens: u32,
    delta_ratio_milli: u32,
    divisor: u64,
    lo: u32,
    hi: u32,
) -> u32 {
    let delta_budget = (u64::from(budget_tokens) * u64::from(delta_ratio_milli)) / 1_000;
    let per_item = delta_budget / divisor.max(1);
    u32::try_from(per_item).unwrap_or(hi).clamp(lo, hi)
}

#[must_use]
pub fn plan_evidence_packing(query: &str, budget_tokens: u32) -> EvidencePackingPlan {
    let intent = classify_query_intent(query);
    let (g26_mode, prefix_ratio_milli, max_per_session, target_snippet_tokens, max_distinct_items) =
        match intent {
            QueryIntent::MultiSessionEnumeration => (
                G26QueryMode::Aggregation,
                150,
                1,
                clamp_snippet_budget(budget_tokens, 850, 14, 48, 68),
                16,
            ),
            QueryIntent::LongDocumentSummary => (
                G26QueryMode::MultiSession,
                150,
                4,
                clamp_snippet_budget(budget_tokens, 850, 6, 80, 160),
                8,
            ),
            QueryIntent::InContextClassification => (
                G26QueryMode::SingleFact,
                200,
                2,
                clamp_snippet_budget(budget_tokens, 800, 10, 48, 96),
                12,
            ),
            QueryIntent::SingleFact => (
                G26QueryMode::SingleFact,
                300,
                2,
                clamp_snippet_budget(budget_tokens, 700, 6, 64, 140),
                8,
            ),
            QueryIntent::TemporalReasoning => (
                G26QueryMode::Temporal,
                250,
                2,
                clamp_snippet_budget(budget_tokens, 750, 8, 64, 128),
                10,
            ),
            QueryIntent::MultiHopRelational | QueryIntent::AbstentionCheck => (
                G26QueryMode::SingleFact,
                250,
                2,
                clamp_snippet_budget(budget_tokens, 750, 8, 64, 128),
                10,
            ),
        };
    EvidencePackingPlan {
        intent,
        g26_mode,
        prefix_ratio_milli,
        delta_ratio_milli: 1_000_u32.saturating_sub(prefix_ratio_milli),
        max_per_session,
        target_snippet_tokens,
        max_distinct_items,
    }
}

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    for (idx, ch) in text.char_indices() {
        let is_break = matches!(ch, '.' | '!' | '?' | '\n' | '。' | '！' | '？');
        if is_break {
            let end = idx + ch.len_utf8();
            let boundary_ok = ch != '.'
                || end >= bytes.len()
                || text
                    .get(end..)
                    .and_then(|r| r.chars().next())
                    .is_none_or(char::is_whitespace);
            if boundary_ok {
                if let Some(seg) = text.get(start..end).map(str::trim)
                    && !seg.is_empty()
                {
                    out.push(seg);
                }
                start = end;
            }
        }
    }
    if let Some(tail) = text.get(start..).map(str::trim)
        && !tail.is_empty()
    {
        out.push(tail);
    }
    out
}

#[must_use]
pub fn extract_compact_evidence_snippet(text: &str, query: &str, max_tokens: u32) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_tokens == 0 {
        return String::new();
    }
    if estimate_tokens(trimmed) <= max_tokens {
        return trimmed.to_string();
    }
    let clean_query = strip_few_shot_wrapper(query);
    let query_hashes: FxHashSet<u64> = tokenize_query(clean_query.as_ref())
        .into_iter()
        .map(|t| t.hash)
        .collect();
    let sentences = split_sentences(trimmed);
    if sentences.is_empty() {
        return truncate_to_token_budget(trimmed, max_tokens);
    }
    let mut scored: Vec<(usize, u64, &str)> = sentences
        .iter()
        .enumerate()
        .map(|(idx, &sent)| {
            let mut matched: FxHashSet<u64> = FxHashSet::default();
            for tok in tokenize_document(sent) {
                if query_hashes.contains(&tok.hash) {
                    matched.insert(tok.hash);
                }
            }
            let mut score = (matched.len() as u64).saturating_mul(1_000);
            if sent.contains("[RESOLVED_DATE:") || sent.contains("[date:") {
                score = score.saturating_add(600);
            }
            if sent.bytes().any(|b| b.is_ascii_digit()) {
                score = score.saturating_add(250);
            }
            let title_words = sent
                .split_whitespace()
                .filter(|w| w.bytes().next().is_some_and(|b| b.is_ascii_uppercase()))
                .count();
            score = score.saturating_add((title_words.min(4) as u64).saturating_mul(100));
            if idx == 0 {
                score = score.saturating_add(150);
            }
            (idx, score, sent)
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut chosen: Vec<(usize, &str)> = Vec::new();
    let mut used_tokens = 0u32;
    for (idx, _, sent) in scored {
        let tok = estimate_tokens(sent);
        if used_tokens.saturating_add(tok) <= max_tokens {
            chosen.push((idx, sent));
            used_tokens = used_tokens.saturating_add(tok);
        } else if chosen.is_empty() {
            return truncate_to_token_budget(sent, max_tokens);
        }
    }
    chosen.sort_by_key(|&(idx, _)| idx);
    let joined = chosen
        .into_iter()
        .map(|(_, s)| s)
        .collect::<Vec<_>>()
        .join(" ");
    truncate_to_token_budget(&joined, max_tokens)
}

#[must_use]
pub fn pack_planned_evidence(
    query: &str,
    candidates: &[EvidenceCandidate],
    pinned_facts: &[String],
    max_tokens: u32,
    group_id: &str,
    prev_prefix_hash: Option<&str>,
) -> EqualBudgetPack {
    let plan = plan_evidence_packing(query, max_tokens);
    let compact_cands: Vec<EvidenceCandidate> = candidates
        .iter()
        .map(|c| {
            let needs_compact = plan.intent == QueryIntent::MultiSessionEnumeration
                || estimate_tokens(&c.text) > plan.target_snippet_tokens;
            let text = if needs_compact {
                extract_compact_evidence_snippet(&c.text, query, plan.target_snippet_tokens)
            } else {
                c.text.clone()
            };
            EvidenceCandidate {
                id: c.id.clone(),
                session_id: c.session_id.clone(),
                timestamp_iso: c.timestamp_iso.clone(),
                text,
                relevance_milli: c.relevance_milli,
                pinned: c.pinned,
            }
        })
        .collect();
    let cfg = EqualBudgetConfig {
        max_tokens,
        query_mode: plan.g26_mode,
        max_per_session: plan.max_per_session,
        static_header: G26_DEFAULT_STATIC_HEADER.to_owned(),
        group_id: group_id.to_owned(),
    };
    distill_equal_budget_pack(query, &compact_cands, pinned_facts, &cfg, prev_prefix_hash)
}

#[cfg(test)]
mod m4_tests {
    use super::*;

    #[test]
    fn strip_few_shot_wrapper_and_extract_mcq_facets() {
        let wrapped = "\nFor example:\nFakeEntity Alpha went to FakeTown.\nQuestion: What did FakeEntity Alpha do?\nOutput: A. Sleep\n\nNow, answer the following question:\nQuestion: Where did RealPerson travel?\nA. Lisbon\nB. Madrid\nC. Porto\nD. Seville";
        let stripped = strip_few_shot_wrapper(wrapped);
        assert!(!stripped.contains("FakeEntity"));
        assert!(stripped.contains("Where did RealPerson travel?"));
        assert_eq!(classify_query_intent(wrapped), QueryIntent::SingleFact);

        let wrapped_q = "For example:\n[example story with Sir Placeholder]\n\nQuestion: What did TargetHero find?\nA. Silver key\nB. Brass compass\nC. Iron ring\nD. Wooden box";
        let stripped_q = strip_few_shot_wrapper(wrapped_q);
        assert!(!stripped_q.contains("Placeholder"));
        assert!(stripped_q.starts_with("Question: What did TargetHero find?"));

        let opts = extract_mcq_option_facets(wrapped);
        assert_eq!(opts, vec!["Lisbon", "Madrid", "Porto", "Seville"]);

        let sum_q = "For example:\n...\nAnswer the Question:\nWrite an overview of the main characters and plot points in chronological order.";
        assert_eq!(
            classify_query_intent(sum_q),
            QueryIntent::LongDocumentSummary
        );
    }
}
