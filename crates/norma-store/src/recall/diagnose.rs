use std::collections::BTreeMap;
use std::time::Instant;

use norma_core::decision_engine::{
    DecisionContext, DecisionEngine, DecisionFeatureRow, DecisionQuestion, DecisionVerdict,
    QueryRoutingSignals,
};
use norma_core::{
    JsonValue, QueryIntent, ScopeKey, ToJson, ZERO_EMBEDDING_RUNTIME_ENFORCED,
    classify_query_intent, estimate_tokens, json_obj,
};

use crate::NormaStore;
use crate::error::StoreError;

use super::types::{CompileRequest, DEFAULT_BUDGET_TOKENS, RecallRequest};

#[derive(Clone, Debug)]
pub struct DiagnoseRequest {
    pub space_id: String,
    pub target_scope: ScopeKey,
    pub query: String,
    pub budget_tokens: u32,
}

impl DiagnoseRequest {
    #[must_use]
    pub fn new(space_id: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            space_id: space_id.into(),
            target_scope: ScopeKey::global(),
            query: query.into(),
            budget_tokens: DEFAULT_BUDGET_TOKENS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaterfallStage {
    pub stage_index: u8,
    pub stage_name: String,
    pub status: String,
    pub elapsed_us: u64,
    pub detail: String,
}

impl ToJson for WaterfallStage {
    fn to_json(&self) -> JsonValue {
        json_obj!({
            "stage_index": (u64::from(self.stage_index)),
            "stage_name": (self.stage_name.as_str()),
            "status": (self.status.as_str()),
            "elapsed_us": (self.elapsed_us),
            "detail": (self.detail.as_str()),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionVerdictSummary {
    pub question_key: String,
    pub question_kind: String,
    pub item_id: Option<u32>,
    pub winning_index: u8,
    pub prob_milli: u16,
    pub expected_score_milli: u32,
    pub entropy_milli: u16,
    pub spread_confidence_milli: u16,
    pub margin_milli: u16,
}

impl DecisionVerdictSummary {
    fn from_verdict(kind: &str, item_id: Option<u32>, v: &DecisionVerdict) -> Self {
        Self {
            question_key: v.question_key.clone(),
            question_kind: kind.to_owned(),
            item_id,
            winning_index: v.winning_index,
            prob_milli: v.prob_milli,
            expected_score_milli: v.expected_score_milli,
            entropy_milli: v.entropy_milli,
            spread_confidence_milli: v.spread_confidence_milli,
            margin_milli: v.margin_milli,
        }
    }
}

impl ToJson for DecisionVerdictSummary {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("question_key".into(), self.question_key.to_json());
        m.insert("question_kind".into(), self.question_kind.to_json());
        if let Some(id) = self.item_id {
            m.insert("item_id".into(), u64::from(id).to_json());
        }
        m.insert(
            "winning_index".into(),
            u64::from(self.winning_index).to_json(),
        );
        m.insert("prob_milli".into(), u64::from(self.prob_milli).to_json());
        m.insert(
            "expected_score_milli".into(),
            u64::from(self.expected_score_milli).to_json(),
        );
        m.insert(
            "entropy_milli".into(),
            u64::from(self.entropy_milli).to_json(),
        );
        m.insert(
            "spread_confidence_milli".into(),
            u64::from(self.spread_confidence_milli).to_json(),
        );
        m.insert(
            "margin_milli".into(),
            u64::from(self.margin_milli).to_json(),
        );
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenBudgetBreakdown {
    pub budget_tokens: u32,
    pub tokens_used: u32,
    pub prefix_tokens: u32,
    pub handles_tokens: u32,
    pub delta_tokens: u32,
    pub prefix_unchanged: bool,
    pub delta_exposed_count: usize,
}

impl ToJson for TokenBudgetBreakdown {
    fn to_json(&self) -> JsonValue {
        json_obj!({
            "budget_tokens": (u64::from(self.budget_tokens)),
            "tokens_used": (u64::from(self.tokens_used)),
            "prefix_tokens": (u64::from(self.prefix_tokens)),
            "handles_tokens": (u64::from(self.handles_tokens)),
            "delta_tokens": (u64::from(self.delta_tokens)),
            "prefix_unchanged": (self.prefix_unchanged),
            "delta_exposed_count": (self.delta_exposed_count as u64),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnoseReport {
    pub space_id: String,
    pub scope: String,
    pub query: String,
    pub intent: String,
    pub decision_engine_enabled: bool,
    pub zero_embedding_enforced: bool,
    pub vector_calls: u32,
    pub llm_calls: u32,
    pub total_elapsed_us: u64,
    pub recall_candidates: usize,
    pub waterfall: Vec<WaterfallStage>,
    pub decision_verdicts: Vec<DecisionVerdictSummary>,
    pub budget: TokenBudgetBreakdown,
}

impl ToJson for DiagnoseReport {
    fn to_json(&self) -> JsonValue {
        json_obj!({
            "space_id": (self.space_id.as_str()),
            "scope": (self.scope.as_str()),
            "query": (self.query.as_str()),
            "intent": (self.intent.as_str()),
            "decision_engine_enabled": (self.decision_engine_enabled),
            "zero_embedding_enforced": (self.zero_embedding_enforced),
            "vector_calls": (u64::from(self.vector_calls)),
            "llm_calls": (u64::from(self.llm_calls)),
            "total_elapsed_us": (self.total_elapsed_us),
            "recall_candidates": (self.recall_candidates as u64),
            "waterfall": (self.waterfall.to_json()),
            "decision_verdicts": (self.decision_verdicts.to_json()),
            "budget": (self.budget.to_json()),
        })
    }
}

fn wh_labels() -> Vec<String> {
    [
        "person",
        "place",
        "country",
        "time",
        "count",
        "organization",
        "object",
        "reason",
        "other",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn intent_name(intent: QueryIntent) -> &'static str {
    match intent {
        QueryIntent::SingleFact => "single_fact",
        QueryIntent::MultiSessionEnumeration => "multi_session_enumeration",
        QueryIntent::MultiHopRelational => "multi_hop_relational",
        QueryIntent::TemporalReasoning => "temporal_reasoning",
        QueryIntent::LongDocumentSummary => "long_document_summary",
        QueryIntent::InContextClassification => "in_context_classification",
        QueryIntent::AbstentionCheck => "abstention_check",
    }
}

fn intent_labels() -> Vec<String> {
    [
        "single_fact",
        "multi_session_enumeration",
        "multi_hop_relational",
        "temporal_reasoning",
        "long_document_summary",
        "in_context_classification",
        "abstention_check",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn tokenize_facets(query_lower: &str) -> Vec<&str> {
    query_lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|t| t.len() >= 3)
        .take(12)
        .collect()
}

pub fn diagnose_query(
    store: &NormaStore,
    req: &DiagnoseRequest,
) -> Result<DiagnoseReport, StoreError> {
    let t_total = Instant::now();
    let space = req.space_id.trim();
    let q_trimmed = req.query.trim();
    let q_lower = q_trimmed.to_ascii_lowercase();
    let mut waterfall = Vec::with_capacity(7);

    let t1 = Instant::now();
    let intent = classify_query_intent(q_trimmed);
    let signals = QueryRoutingSignals::from_query(q_trimmed, false);
    let d1_us = t1.elapsed().as_micros() as u64;
    waterfall.push(WaterfallStage {
        stage_index: 1,
        stage_name: "query_parse_and_intent".into(),
        status: "ok".into(),
        elapsed_us: d1_us,
        detail: format!(
            "intent={} wh_target={:?} legs={} pref={} abst={}",
            intent_name(intent),
            signals.wh_target,
            signals.query_leg_count,
            signals.has_preference_cue,
            signals.has_abstention_cue
        ),
    });

    let t2 = Instant::now();
    let mut r_req = RecallRequest::new(space, q_trimmed);
    r_req.target_scope = req.target_scope.clone();
    r_req.limit = 16;
    let r_resp = store.recall(&r_req)?;
    let d2_us = t2.elapsed().as_micros() as u64;
    let top_score = r_resp.hits.first().map_or(0, |h| h.score_milli);
    waterfall.push(WaterfallStage {
        stage_index: 2,
        stage_name: "recall_channels".into(),
        status: if r_resp.hits.is_empty() {
            "empty".into()
        } else {
            "ok".into()
        },
        elapsed_us: d2_us,
        detail: format!(
            "hits={} total_candidates={} top_score_milli={}",
            r_resp.hits.len(),
            r_resp.total_candidates,
            top_score
        ),
    });

    let t3 = Instant::now();
    let facets = tokenize_facets(&q_lower);
    let facet_total = u16::try_from(facets.len()).unwrap_or(u16::MAX);
    let mut rows = Vec::with_capacity(r_resp.hits.len());
    for (idx, h) in r_resp.hits.iter().enumerate() {
        let lower = h.clause.to_ascii_lowercase();
        let mut f_hits = 0u16;
        for f in &facets {
            if lower.contains(f) {
                f_hits = f_hits.saturating_add(1);
            }
        }
        let bm25_milli = u32::try_from(h.lex_score_milli.saturating_add(h.trig_score_milli))
            .unwrap_or(2_400)
            .min(2_400);
        rows.push(DecisionFeatureRow {
            item_id: idx as u32,
            bm25f_q16: bm25_milli << 10,
            exact_entity_hits: f_hits.min(4),
            query_facet_hits: f_hits,
            query_facet_total: facet_total,
            ontology_syn_hits: u16::from(
                h.matched_channels
                    .iter()
                    .any(|c| c == "concept" || c == "alias"),
            ),
            ontology_isa_hits: 0,
            coref_inherited_hits: u16::from(lower.contains("[coref:")),
            temporal_overlap_milli: if lower.contains("[resolved_date:") || lower.contains("[date:")
            {
                1_000
            } else {
                0
            },
            aspect_match_milli: 0,
            is_superseded_span: lower.contains("[superseded"),
            is_active_latest_slot: !lower.contains("[superseded"),
            is_contested: false,
            is_user_profile: lower.contains("user:self"),
            is_assistant_turn: lower.contains("[role:assistant]") || lower.contains("assistant:"),
            leg_mask: 0,
            authority_milli: 500,
            distractor_penalty_milli: 0,
        });
    }
    let ctx = DecisionContext::from_rows(rows).with_query_signals(signals);
    let mut questions = vec![
        DecisionQuestion::choice("query_intent", intent_labels(), None),
        DecisionQuestion::choice("wh_target", wh_labels(), None),
        DecisionQuestion::noul("inject_user_profile", "inject", "skip", None),
        DecisionQuestion::noul("abstention_guard", "evidence_present", "abstain_ok", None),
    ];
    for r in ctx.rows.iter().take(4) {
        questions.push(DecisionQuestion::score(
            "evidence_rubric_5",
            5,
            Some(r.item_id),
        ));
        questions.push(DecisionQuestion::noul(
            "is_superseded_or_stale",
            "stale",
            "fresh",
            Some(r.item_id),
        ));
    }
    let d_cfg = store.decision_engine_config();
    let mut decision_verdicts = Vec::new();
    if d_cfg.enabled
        && let Ok(batch) = DecisionEngine::new(d_cfg).evaluate_batch(&ctx, &questions)
    {
        for ans in &batch.answers {
            let kind = match ans.verdict.probs_milli.len() {
                2 => "Noul",
                5 => "Score",
                _ => "Choice",
            };
            decision_verdicts.push(DecisionVerdictSummary::from_verdict(
                kind,
                ans.trace.target_item_id,
                &ans.verdict,
            ));
        }
    }
    let d3_us = t3.elapsed().as_micros() as u64;
    waterfall.push(WaterfallStage {
        stage_index: 3,
        stage_name: "decision2_candidate_rubric".into(),
        status: if d_cfg.enabled {
            "ok".into()
        } else {
            "disabled".into()
        },
        elapsed_us: d3_us,
        detail: format!(
            "enabled={} rows={} verdicts={}",
            d_cfg.enabled,
            ctx.rows.len(),
            decision_verdicts.len()
        ),
    });

    let t4 = Instant::now();
    let mut c_req = CompileRequest::new(space);
    c_req.target_scope = req.target_scope.clone();
    c_req.query = q_trimmed.to_owned();
    c_req.budget_tokens = req.budget_tokens.max(64);
    let c_resp = store.compile(c_req)?;
    let d_compile_us = t4.elapsed().as_micros() as u64;

    let has_ttl_choice = c_resp.delta_block.contains("[DECISION2_TTL_CHOICE");
    waterfall.push(WaterfallStage {
        stage_index: 4,
        stage_name: "tier0_and_ttl_calibration".into(),
        status: if c_resp.tier0_direct_answer.is_some() || has_ttl_choice {
            "active".into()
        } else {
            "pass".into()
        },
        elapsed_us: 0,
        detail: format!(
            "direct_answer={} ttl_choice={}",
            c_resp.tier0_direct_answer.is_some(),
            has_ttl_choice
        ),
    });

    waterfall.push(WaterfallStage {
        stage_index: 5,
        stage_name: "bitemporal_and_counterfactual".into(),
        status: "ok".into(),
        elapsed_us: 0,
        detail: format!(
            "auth_update={} temporal_span={} leg_cov={} abstention_anchor={} profile_lines_injected={}",
            c_resp.delta_block.contains("[!AUTHORITATIVE_UPDATE]"),
            c_resp.delta_block.contains("[!DECISION2_TEMPORAL_SPAN]"),
            c_resp.delta_block.contains("[!DECISION2_LEG_COVERAGE]"),
            c_resp.delta_block.contains("[!DECISION2_EVIDENCE_PRESENT]"),
            c_resp.profile_lines_injected()
        ),
    });

    let prefix_tokens = estimate_tokens(&c_resp.prefix_block);
    let handles_tokens = estimate_tokens(&c_resp.handles_block);
    let delta_tokens = estimate_tokens(&c_resp.delta_block);
    waterfall.push(WaterfallStage {
        stage_index: 6,
        stage_name: "context_compile_and_budget".into(),
        status: if c_resp.tokens_used <= c_resp.tokens_budget {
            "ok".into()
        } else {
            "over_budget".into()
        },
        elapsed_us: d_compile_us,
        detail: format!(
            "tokens_used={}/{} prefix={} handles={} delta={} exposed={}",
            c_resp.tokens_used,
            c_resp.tokens_budget,
            prefix_tokens,
            handles_tokens,
            delta_tokens,
            c_resp.delta_exposed.len()
        ),
    });

    waterfall.push(WaterfallStage {
        stage_index: 7,
        stage_name: "zero_vector_zero_llm_guard".into(),
        status: "enforced".into(),
        elapsed_us: 0,
        detail: format!(
            "zero_embedding={} vector_calls=0 llm_calls=0",
            ZERO_EMBEDDING_RUNTIME_ENFORCED
        ),
    });

    Ok(DiagnoseReport {
        space_id: space.to_owned(),
        scope: req.target_scope.canonical_str(),
        query: q_trimmed.to_owned(),
        intent: intent_name(intent).to_owned(),
        decision_engine_enabled: d_cfg.enabled,
        zero_embedding_enforced: ZERO_EMBEDDING_RUNTIME_ENFORCED,
        vector_calls: 0,
        llm_calls: 0,
        total_elapsed_us: t_total.elapsed().as_micros() as u64,
        recall_candidates: r_resp.total_candidates,
        waterfall,
        decision_verdicts,
        budget: TokenBudgetBreakdown {
            budget_tokens: c_resp.tokens_budget,
            tokens_used: c_resp.tokens_used,
            prefix_tokens,
            handles_tokens,
            delta_tokens,
            prefix_unchanged: c_resp.prefix_unchanged,
            delta_exposed_count: c_resp.delta_exposed.len(),
        },
    })
}

impl NormaStore {
    pub fn diagnose_query(&self, req: &DiagnoseRequest) -> Result<DiagnoseReport, StoreError> {
        diagnose_query(self, req)
    }
}
