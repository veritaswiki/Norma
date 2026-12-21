use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use norma_core::decision_engine::{
    DecisionContext, DecisionEngine, DecisionEngineConfig, DecisionQuestion, QueryRoutingSignals,
};
use norma_core::{
    BitemporalAblationConfig, ScopeKey, WitnessKind, ZERO_EMBEDDING_RUNTIME_ENFORCED,
};
use norma_store::{
    CompileRequest, CompileResponse, DurabilityMode, FoldedDocumentRequest, NormaStore,
    SessionFormat, StoreConfig,
};

use crate::corpus_loader::compute_latency_us_from_ns;
use crate::harness::TempWorkDir;
pub use crate::public_bench_datasets::{
    CategoryBenchMetrics, Decision2CalibrationStats, PublicBenchArmReport,
    PublicBenchComparisonRow, PublicBenchConfig, PublicBenchReport,
};
use crate::public_bench_datasets::{
    PublicBenchItem, PublicBenchSplit, build_sessions_jsonl_for_store, load_public_bench_split,
    resolve_public_bench_dir,
};

const LONG_TURN_FOLD_THRESHOLD_BYTES: usize = 24_000;
const LONG_NARRATIVE_MIN_CHARS: usize = 50_000;

fn sanitize_space_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "pb_default".to_owned()
    } else {
        out
    }
}

fn is_folded_narrative_group(item: &PublicBenchItem) -> bool {
    if item.category == "LRU" {
        return true;
    }
    let mut max_turn = 0usize;
    let mut total_chars = 0usize;
    let mut has_assistant = false;
    for s in &item.sessions {
        for t in &s.turns {
            if t.role.eq_ignore_ascii_case("assistant") {
                has_assistant = true;
            }
            max_turn = max_turn.max(t.content.len());
            total_chars = total_chars.saturating_add(t.content.len());
        }
    }
    if max_turn >= LONG_TURN_FOLD_THRESHOLD_BYTES {
        return true;
    }
    item.category == "AR" && !has_assistant && total_chars >= LONG_NARRATIVE_MIN_CHARS
}

fn ingest_group_into_store(
    store: &NormaStore,
    space_id: &str,
    rep_item: &PublicBenchItem,
) -> Result<(), String> {
    if is_folded_narrative_group(rep_item) {
        let mut full = String::new();
        for sess in &rep_item.sessions {
            for turn in &sess.turns {
                let txt = turn.content.trim();
                if !txt.is_empty() {
                    if !full.is_empty() {
                        full.push('\n');
                    }
                    full.push_str(txt);
                }
            }
        }
        if !full.is_empty() {
            let req = FoldedDocumentRequest {
                space_id: space_id.to_owned(),
                doc_id: space_id.to_owned(),
                scope: ScopeKey::global(),
                content: full,
                max_section_bytes: 4_096,
                witness_kind: WitnessKind::ToolReceipt,
                actor_harness: "norma-eval".into(),
                actor_agent: "public-bench".into(),
                session_id: "public-bench".into(),
                now_ms: None,
            };
            store
                .assert_folded_document(req)
                .map_err(|e| format!("fold group {space_id}: {e}"))?;
        }
        return Ok(());
    }

    let jsonl = build_sessions_jsonl_for_store(&rep_item.sessions);
    if jsonl.trim().is_empty() {
        return Ok(());
    }
    let bitemporal_cfg = BitemporalAblationConfig::all_enabled();
    store
        .ingest_sessions(space_id, SessionFormat::Jsonl, &jsonl, &bitemporal_cfg)
        .map_err(|e| format!("ingest_sessions {space_id}: {e}"))?;
    Ok(())
}

fn contains_term_icase(haystack_low: &str, needle: &str) -> bool {
    let n = needle.trim().to_ascii_lowercase();
    if n.is_empty() {
        return false;
    }
    if !n.is_ascii() {
        return haystack_low.contains(&n);
    }
    let hb = haystack_low.as_bytes();
    let nb = n.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + nb.len() <= hb.len() {
        if let Some(win) = hb.get(i..i + nb.len())
            && win == nb
        {
            let left_ok = i == 0 || !hb[i - 1].is_ascii_alphanumeric();
            let right_ok = i + nb.len() == hb.len() || !hb[i + nb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn extract_key_tokens(text: &str, min_len: usize) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric() && c.is_ascii()) {
        let low = raw.trim().to_ascii_lowercase();
        if low.len() >= min_len && seen.insert(low.clone()) {
            out.push(low);
        }
    }
    out
}

struct ItemEvalResult {
    evidence_recall: f64,
    subquery_all_hit: Option<f64>,
    latest_truth_only: Option<f64>,
    abstention_clean: Option<f64>,
    ttl_acc: Option<f64>,
    lru_recall: Option<f64>,
    spread_conf_milli: u64,
    elapsed_ns: u64,
}

fn measure_decision2_spread_conf(
    d2_cfg: DecisionEngineConfig,
    item: &PublicBenchItem,
    resp: &CompileResponse,
) -> u64 {
    if !d2_cfg.enabled {
        return 0;
    }
    for line in resp.delta_block.lines() {
        if line.starts_with("[!DECISION2_EVIDENCE_PRESENT]")
            && let Some((_, tail)) = line.split_once("spread_conf=")
            && let Some(num) = tail.split_whitespace().next()
            && let Ok(v) = num.parse::<u64>()
        {
            return v;
        }
    }
    let engine = DecisionEngine::new(d2_cfg);
    let signals = QueryRoutingSignals::from_query(&item.question, false);
    let ctx = DecisionContext::default().with_query_signals(signals);
    let q = vec![DecisionQuestion::choice(
        "query_intent",
        vec![
            "single_fact".into(),
            "multi_session_enumeration".into(),
            "multi_hop_relational".into(),
            "temporal_reasoning".into(),
            "long_document_summary".into(),
            "in_context_classification".into(),
            "abstention_check".into(),
        ],
        None,
    )];
    engine
        .evaluate_batch(&ctx, &q)
        .ok()
        .and_then(|out| {
            out.answers
                .first()
                .map(|a| u64::from(a.verdict.spread_confidence_milli))
        })
        .unwrap_or(0)
}

fn evaluate_compiled_item(
    item: &PublicBenchItem,
    resp: &CompileResponse,
    d2_cfg: DecisionEngineConfig,
    elapsed_ns: u64,
) -> ItemEvalResult {
    let prompt_low = resp.full_text.to_ascii_lowercase();
    let abstention_clean = if item.is_abstention {
        let tier0_clean = match resp.tier0_direct_answer.as_deref() {
            None => true,
            Some(ans) => {
                let low = ans.trim().to_ascii_lowercase();
                low.is_empty()
                    || low.contains("not mentioned")
                    || low.contains("insufficient")
                    || low.contains("no information")
                    || low.contains("unknown")
                    || low.contains("abstain")
            }
        };
        let clean = !resp.delta_block.contains("[DECISION2_USER_PROFILE")
            && !resp.delta_block.contains("[!DECISION2_EVIDENCE_PRESENT]")
            && !resp.delta_block.contains("[USER_PROFILE_STATE]")
            && tier0_clean;
        Some(if clean { 1.0 } else { 0.0 })
    } else {
        None
    };

    let evidence_recall = if item.is_abstention {
        abstention_clean.unwrap_or(1.0)
    } else if !item.gold_evidence.evidence_terms.is_empty() {
        let hits = item
            .gold_evidence
            .evidence_terms
            .iter()
            .filter(|t| contains_term_icase(&prompt_low, t))
            .count();
        hits as f64 / item.gold_evidence.evidence_terms.len() as f64
    } else {
        let q_toks = extract_key_tokens(&item.question, 4);
        if q_toks.is_empty() {
            0.0
        } else {
            let hits = q_toks
                .iter()
                .filter(|t| contains_term_icase(&prompt_low, t))
                .count();
            hits as f64 / q_toks.len() as f64
        }
    };

    let subquery_all_hit = if matches!(item.category.as_str(), "multi-session" | "multi-hop" | "AR")
    {
        Some(if evidence_recall >= 0.6 { 1.0 } else { 0.0 })
    } else {
        None
    };

    let latest_truth_only = if item.is_knowledge_update || item.category == "CR" {
        let ok = if item.gold_evidence.evidence_terms.is_empty() {
            evidence_recall >= 0.6
        } else {
            let hits = item
                .gold_evidence
                .evidence_terms
                .iter()
                .filter(|t| contains_term_icase(&prompt_low, t))
                .count();
            hits * 2 >= item.gold_evidence.evidence_terms.len()
        };
        Some(if ok { 1.0 } else { 0.0 })
    } else {
        None
    };

    let ttl_acc = if item.category == "TTL" {
        let ttl_top = resp
            .delta_block
            .find("[DECISION2_TTL_CHOICE ")
            .and_then(|pos| {
                let rest = resp.delta_block.get(pos..)?;
                let end = rest.find(']')?;
                let tag = rest.get(..end)?;
                let top_pos = tag.find("top=")?;
                let val_rest = tag.get(top_pos + 4..)?;
                let val_end = val_rest.find(char::is_whitespace).unwrap_or(val_rest.len());
                Some(val_rest.get(..val_end)?.trim().to_ascii_lowercase())
            })
            .filter(|s| !s.is_empty());
        let tier0_norm = resp
            .tier0_direct_answer
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let matched = item
            .answer
            .split(';')
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .any(|ans_low| {
                tier0_norm.as_deref() == Some(ans_low.as_str())
                    || ttl_top.as_deref() == Some(ans_low.as_str())
            });
        Some(if matched { 1.0 } else { 0.0 })
    } else {
        None
    };

    let lru_recall = if item.category == "LRU" {
        if item.gold_evidence.keypoints.is_empty() {
            Some(evidence_recall)
        } else {
            let mut kp_hits = 0usize;
            for kp in &item.gold_evidence.keypoints {
                let toks = extract_key_tokens(kp, 5);
                if toks.is_empty() {
                    continue;
                }
                let matched = toks
                    .iter()
                    .filter(|t| contains_term_icase(&prompt_low, t))
                    .count();
                if matched * 3 >= toks.len() {
                    kp_hits += 1;
                }
            }
            let kp_frac = kp_hits as f64 / item.gold_evidence.keypoints.len() as f64;
            Some(kp_frac.max(evidence_recall))
        }
    } else {
        None
    };

    let spread_conf_milli = measure_decision2_spread_conf(d2_cfg, item, resp);
    ItemEvalResult {
        evidence_recall,
        subquery_all_hit,
        latest_truth_only,
        abstention_clean,
        ttl_acc,
        lru_recall,
        spread_conf_milli,
        elapsed_ns,
    }
}

fn mean_opt(vals: &[Option<f64>]) -> Option<f64> {
    let mut sum = 0.0;
    let mut cnt = 0usize;
    for v in vals.iter().flatten() {
        sum += *v;
        cnt += 1;
    }
    if cnt == 0 {
        None
    } else {
        Some(sum / cnt as f64)
    }
}

fn run_arm(
    items: &[PublicBenchItem],
    split: PublicBenchSplit,
    budget_tokens: u32,
    decision_engine_enabled: bool,
) -> Result<PublicBenchArmReport, String> {
    let tmp = TempWorkDir::new(if decision_engine_enabled {
        "pub-bench-d2"
    } else {
        "pub-bench-base"
    })?;
    let d2_cfg = if decision_engine_enabled {
        DecisionEngineConfig::default()
    } else {
        DecisionEngineConfig::disabled()
    };
    let store_cfg = StoreConfig::new(tmp.path())
        .with_durability(DurabilityMode::BulkIngest)
        .with_decision_engine(d2_cfg);
    let store = NormaStore::open(store_cfg).map_err(|e| format!("open public-bench store: {e}"))?;

    let mut ingested_groups: BTreeSet<String> = BTreeSet::new();
    let mut per_cat: BTreeMap<String, Vec<ItemEvalResult>> = BTreeMap::new();
    let mut all_lat_ns: Vec<u64> = Vec::with_capacity(items.len());
    let mut all_spread: Vec<u64> = Vec::with_capacity(items.len());

    for item in items {
        let space_id = sanitize_space_id(&item.context_group);
        if ingested_groups.insert(item.context_group.clone()) {
            ingest_group_into_store(&store, &space_id, item)?;
        }
        let mut req = CompileRequest::new(&space_id);
        req.query = item.question.clone();
        req.budget_tokens = budget_tokens;
        req.question_date =
            (!item.question_date.trim().is_empty()).then(|| item.question_date.clone());
        let t0 = Instant::now();
        let resp = store
            .compile(req)
            .map_err(|e| format!("compile {} ({}): {e}", item.item_id, item.category_key()))?;
        let elapsed_ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let ev = evaluate_compiled_item(item, &resp, d2_cfg, elapsed_ns);
        all_lat_ns.push(elapsed_ns);
        all_spread.push(ev.spread_conf_milli);
        per_cat.entry(item.category_key()).or_default().push(ev);
    }

    drop(store);
    drop(tmp);

    let mut by_category = Vec::with_capacity(per_cat.len());
    let (mut ev_sum, mut subq_vals, mut upd_vals, mut abs_vals, mut ttl_vals, mut lru_vals) = (
        0.0,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    for (cat, rows) in per_cat {
        let n = rows.len().max(1) as f64;
        let cat_ev = rows.iter().map(|r| r.evidence_recall).sum::<f64>() / n;
        ev_sum += rows.iter().map(|r| r.evidence_recall).sum::<f64>();
        let cat_subq: Vec<Option<f64>> = rows.iter().map(|r| r.subquery_all_hit).collect();
        let cat_upd: Vec<Option<f64>> = rows.iter().map(|r| r.latest_truth_only).collect();
        let cat_abs: Vec<Option<f64>> = rows.iter().map(|r| r.abstention_clean).collect();
        let cat_ttl: Vec<Option<f64>> = rows.iter().map(|r| r.ttl_acc).collect();
        let cat_lru: Vec<Option<f64>> = rows.iter().map(|r| r.lru_recall).collect();
        subq_vals.extend_from_slice(&cat_subq);
        upd_vals.extend_from_slice(&cat_upd);
        abs_vals.extend_from_slice(&cat_abs);
        ttl_vals.extend_from_slice(&cat_ttl);
        lru_vals.extend_from_slice(&cat_lru);
        let mut lats: Vec<u64> = rows.iter().map(|r| r.elapsed_ns).collect();
        let lat_sum = compute_latency_us_from_ns(&mut lats);
        let avg_sp =
            rows.iter().map(|r| r.spread_conf_milli).sum::<u64>() / rows.len().max(1) as u64;
        by_category.push(CategoryBenchMetrics {
            category: cat,
            item_count: rows.len(),
            evidence_recall_at_1200: cat_ev,
            subquery_all_hit_at_1200: mean_opt(&cat_subq),
            latest_truth_only_at_update: mean_opt(&cat_upd),
            abstention_margin_clean: mean_opt(&cat_abs),
            ttl_choice_acc: mean_opt(&cat_ttl),
            lru_tile_recall_at_1200: mean_opt(&cat_lru),
            avg_spread_confidence_milli: avg_sp,
            compile_p50_us: lat_sum.p50_us.round().max(0.0) as u64,
            compile_p95_us: lat_sum.p95_us.round().max(0.0) as u64,
        });
    }

    let lat = compute_latency_us_from_ns(&mut all_lat_ns);
    let avg_spread = all_spread.iter().sum::<u64>() / all_spread.len().max(1) as u64;
    Ok(PublicBenchArmReport {
        arm_name: if decision_engine_enabled {
            "decision2_enabled".into()
        } else {
            "decision2_ablated".into()
        },
        decision_engine_enabled,
        split: split.as_str().into(),
        total_items: items.len(),
        budget_tokens,
        evidence_recall_at_1200: ev_sum / items.len().max(1) as f64,
        subquery_all_hit_at_1200: mean_opt(&subq_vals).unwrap_or(0.0),
        latest_truth_only_at_update: mean_opt(&upd_vals).unwrap_or(0.0),
        abstention_margin_clean: mean_opt(&abs_vals).unwrap_or(1.0),
        ttl_choice_acc: mean_opt(&ttl_vals).unwrap_or(0.0),
        lru_tile_recall_at_1200: mean_opt(&lru_vals).unwrap_or(0.0),
        decision2_calibration: Decision2CalibrationStats {
            avg_spread_confidence_milli: avg_spread,
            p50_us: lat.p50_us.round().max(0.0) as u64,
            p95_us: lat.p95_us.round().max(0.0) as u64,
            zero_llm_verified: std::env::var("NORMA_ZERO_LLM_STRICT").ok().as_deref() != Some("0"),
            zero_vector_verified: ZERO_EMBEDDING_RUNTIME_ENFORCED,
        },
        by_category,
    })
}

pub fn run_public_bench(config: &PublicBenchConfig) -> Result<PublicBenchReport, String> {
    let dir = resolve_public_bench_dir(config.bench_dir.as_deref())?;
    run_public_bench_in_dir(&dir, config)
}

pub fn run_public_bench_in_dir(
    dir: &Path,
    config: &PublicBenchConfig,
) -> Result<PublicBenchReport, String> {
    let items = load_public_bench_split(dir, config.split)?;
    let ablated = if config.ablate_decision2 {
        Some(run_arm(&items, config.split, config.budget_tokens, false)?)
    } else {
        None
    };
    let decision2 = run_arm(&items, config.split, config.budget_tokens, true)?;

    let comparison = if let Some(ref base) = ablated {
        let base_map: BTreeMap<&str, f64> = base
            .by_category
            .iter()
            .map(|c| (c.category.as_str(), c.evidence_recall_at_1200))
            .collect();
        decision2
            .by_category
            .iter()
            .map(|c| {
                let b = base_map.get(c.category.as_str()).copied().unwrap_or(0.0);
                PublicBenchComparisonRow {
                    category: c.category.clone(),
                    baseline_evidence_recall: b,
                    decision2_evidence_recall: c.evidence_recall_at_1200,
                    delta_evidence_recall: c.evidence_recall_at_1200 - b,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let passed = decision2.decision2_calibration.zero_llm_verified
        && decision2.decision2_calibration.zero_vector_verified
        && decision2.total_items > 0
        && decision2.evidence_recall_at_1200 + 1e-9 >= 0.4766
        && ablated.as_ref().is_none_or(|b| {
            comparison
                .iter()
                .all(|row| row.delta_evidence_recall >= -1e-9)
                && decision2.evidence_recall_at_1200 + 1e-9 >= b.evidence_recall_at_1200
                && decision2.subquery_all_hit_at_1200 + 1e-9 >= b.subquery_all_hit_at_1200
                && decision2.latest_truth_only_at_update + 1e-9 >= b.latest_truth_only_at_update
                && decision2.abstention_margin_clean + 1e-9 >= b.abstention_margin_clean
                && decision2.ttl_choice_acc + 1e-9 >= b.ttl_choice_acc
                && decision2.lru_tile_recall_at_1200 + 1e-9 >= b.lru_tile_recall_at_1200
        });

    Ok(PublicBenchReport {
        schema_version: "norma-public-bench-report-v1".into(),
        split: config.split.as_str().into(),
        bench_dir: dir.display().to_string(),
        ablated,
        decision2,
        comparison,
        passed,
    })
}

#[must_use]
pub fn render_public_bench_markdown(report: &PublicBenchReport) -> String {
    let d2 = &report.decision2;
    let mut out = format!(
        "# Offline Retrieval Proxies (`{}`)\n\n\
         Term overlap is not answer accuracy. Update hits do not exclude stale values. Runtime flags are not network telemetry.\n\n\
         - Items: `{}` | Budget: `{}` tokens | `zero_llm`: `{}` | `zero_vector`: `{}` | Passed: `{}`\n\
         - `EvidenceRecall@1200`: `{:.4}` | `SubqueryAllHit@1200`: `{:.4}` | `LatestTruthOnly@Update`: `{:.4}`\n\
         - `AbstentionMarginClean`: `{:.4}` | `TTL_Choice_Acc`: `{:.4}` | `LRU_Tile_Recall@1200`: `{:.4}`\n\
         - `Decision2`: `avg_spread_conf={}` | `compile_p50={} us` | `compile_p95={} us`\n\n",
        report.split,
        d2.total_items,
        d2.budget_tokens,
        d2.decision2_calibration.zero_llm_verified,
        d2.decision2_calibration.zero_vector_verified,
        report.passed,
        d2.evidence_recall_at_1200,
        d2.subquery_all_hit_at_1200,
        d2.latest_truth_only_at_update,
        d2.abstention_margin_clean,
        d2.ttl_choice_acc,
        d2.lru_tile_recall_at_1200,
        d2.decision2_calibration.avg_spread_confidence_milli,
        d2.decision2_calibration.p50_us,
        d2.decision2_calibration.p95_us,
    );
    if !report.comparison.is_empty() {
        out.push_str("| Category | Baseline (D2=OFF) | Decision-2 (D2=ON) | Delta |\n| :--- | ---: | ---: | ---: |\n");
        for row in &report.comparison {
            out.push_str(&format!(
                "| {} | {:.4} | {:.4} | {:+.4} |\n",
                row.category,
                row.baseline_evidence_recall,
                row.decision2_evidence_recall,
                row.delta_evidence_recall
            ));
        }
    } else {
        out.push_str("| Category | Items | EvidenceRecall@1200 | SpreadConf | p50 (us) |\n| :--- | ---: | ---: | ---: | ---: |\n");
        for cat in &d2.by_category {
            out.push_str(&format!(
                "| {} | {} | {:.4} | {} | {} |\n",
                cat.category,
                cat.item_count,
                cat.evidence_recall_at_1200,
                cat.avg_spread_confidence_milli,
                cat.compile_p50_us
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use norma_core::json::{JsonValue, ToJson};

    #[test]
    fn empty_overlap_cannot_earn_evidence_credit() {
        let dir = TempWorkDir::new("pub-bench-unscorable").expect("fixture dir");
        std::fs::write(
            dir.path().join("holdout128.jsonl"),
            r#"{"split":"holdout","item_id":"empty","dataset":"test","category":"single-hop","context_group":"a","question":"Is it?","answer":"blue","sessions":[{"session_id":"s","turns":[{"turn_id":"t","role":"user","content":"A red item."}]}],"gold_evidence":{"evidence_terms":[]}}"#,
        ).expect("write fixture");
        let report =
            run_public_bench_in_dir(dir.path(), &PublicBenchConfig::default()).expect("evaluate");
        assert_eq!(report.decision2.evidence_recall_at_1200, 0.0);
        assert!(!report.passed);
    }

    #[test]
    fn public_bench_runs_offline_on_synthetic_jsonl_with_ablation_and_cleans_tempdir() {
        let fixture_dir = TempWorkDir::new("pub-bench-fixture").expect("fixture dir");
        let jsonl = concat!(
            "{\"schema_version\":\"norma-public-bench-v1\",\"split\":\"holdout\",\"item_id\":\"locomo:s1:1\",\"dataset\":\"locomo\",\"category\":\"single-hop\",\"context_group\":\"g1\",\"question\":\"What pet did Alice adopt?\",\"answer\":\"greyhound\",\"question_date\":\"2026-04-10\",\"is_abstention\":false,\"is_knowledge_update\":false,\"sessions\":[{\"session_id\":\"s1\",\"timestamp\":\"2026-04-01\",\"turns\":[{\"turn_id\":\"t1\",\"role\":\"user\",\"content\":\"Alice adopted a rescue greyhound named Comet.\",\"has_answer\":true}]}],\"gold_evidence\":{\"answer_session_ids\":[],\"evidence_turn_ids\":[\"t1\"],\"evidence_terms\":[\"greyhound\",\"Comet\"],\"keypoints\":[],\"qa_pair_id\":\"\",\"source\":\"test\",\"raw_category\":\"4\"}}\n",
            "{\"schema_version\":\"norma-public-bench-v1\",\"split\":\"holdout\",\"item_id\":\"lme:abs:1\",\"dataset\":\"longmemeval\",\"category\":\"abstention\",\"context_group\":\"g2\",\"question\":\"Did Alice ever mention owning a submarine?\",\"answer\":\"Not mentioned\",\"question_date\":\"2026-04-10\",\"is_abstention\":true,\"is_knowledge_update\":false,\"sessions\":[{\"session_id\":\"s2\",\"timestamp\":\"2026-04-02\",\"turns\":[{\"turn_id\":\"t2\",\"role\":\"user\",\"content\":\"Alice likes hiking in Washington.\",\"has_answer\":false}]}],\"gold_evidence\":{\"answer_session_ids\":[],\"evidence_turn_ids\":[],\"evidence_terms\":[],\"keypoints\":[],\"qa_pair_id\":\"\",\"source\":\"test\",\"raw_category\":\"abstention\"}}\n"
        );
        std::fs::write(fixture_dir.path().join("holdout128.jsonl"), jsonl).expect("write fixture");

        let cfg = PublicBenchConfig {
            bench_dir: Some(fixture_dir.path().to_path_buf()),
            split: PublicBenchSplit::Holdout,
            ablate_decision2: true,
            budget_tokens: 1_200,
        };
        let report = run_public_bench(&cfg).expect("run synthetic public bench");
        assert!(report.passed);
        assert_eq!(report.decision2.total_items, 2);
        assert!(report.ablated.is_some());
        assert!(report.decision2.decision2_calibration.zero_llm_verified);
        assert!(report.decision2.decision2_calibration.zero_vector_verified);
        assert!(report.decision2.evidence_recall_at_1200 >= 0.99);
        assert!(report.decision2.abstention_margin_clean >= 0.99);
        let md = render_public_bench_markdown(&report);
        assert!(md.contains("Decision-2"));
        assert!(md.contains("not answer accuracy"));
        let data = report.to_json();
        assert_eq!(
            data.get("model_answer_accuracy_measured")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            data.get("latest_truth_excludes_stale_values")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
    }
}
