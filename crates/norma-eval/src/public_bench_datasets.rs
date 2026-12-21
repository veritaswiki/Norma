use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use norma_core::json::{JsonValue, ToJson, parse_json, to_json_string};

pub const DEFAULT_PUBLIC_BENCH_BUDGET_TOKENS: u32 = 1_200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicBenchConfig {
    pub bench_dir: Option<PathBuf>,
    pub split: PublicBenchSplit,
    pub ablate_decision2: bool,
    pub budget_tokens: u32,
}

impl Default for PublicBenchConfig {
    fn default() -> Self {
        Self {
            bench_dir: None,
            split: PublicBenchSplit::Holdout,
            ablate_decision2: false,
            budget_tokens: DEFAULT_PUBLIC_BENCH_BUDGET_TOKENS,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision2CalibrationStats {
    pub avg_spread_confidence_milli: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub zero_llm_verified: bool,
    pub zero_vector_verified: bool,
}

impl ToJson for Decision2CalibrationStats {
    fn to_json(&self) -> JsonValue {
        crate::eval_json!({
            "avg_spread_confidence_milli": self.avg_spread_confidence_milli,
            "p50_us": self.p50_us,
            "p95_us": self.p95_us,
            "zero_llm_verified": self.zero_llm_verified,
            "zero_vector_verified": self.zero_vector_verified,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CategoryBenchMetrics {
    pub category: String,
    pub item_count: usize,
    pub evidence_recall_at_1200: f64,
    pub subquery_all_hit_at_1200: Option<f64>,
    pub latest_truth_only_at_update: Option<f64>,
    pub abstention_margin_clean: Option<f64>,
    pub ttl_choice_acc: Option<f64>,
    pub lru_tile_recall_at_1200: Option<f64>,
    pub avg_spread_confidence_milli: u64,
    pub compile_p50_us: u64,
    pub compile_p95_us: u64,
}

impl ToJson for CategoryBenchMetrics {
    fn to_json(&self) -> JsonValue {
        crate::eval_json!({
            "category": self.category,
            "item_count": self.item_count,
            "evidence_recall_at_1200": self.evidence_recall_at_1200,
            "subquery_all_hit_at_1200": self.subquery_all_hit_at_1200,
            "latest_truth_only_at_update": self.latest_truth_only_at_update,
            "abstention_margin_clean": self.abstention_margin_clean,
            "ttl_choice_acc": self.ttl_choice_acc,
            "lru_tile_recall_at_1200": self.lru_tile_recall_at_1200,
            "avg_spread_confidence_milli": self.avg_spread_confidence_milli,
            "compile_p50_us": self.compile_p50_us,
            "compile_p95_us": self.compile_p95_us,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicBenchArmReport {
    pub arm_name: String,
    pub decision_engine_enabled: bool,
    pub split: String,
    pub total_items: usize,
    pub budget_tokens: u32,
    pub evidence_recall_at_1200: f64,
    pub subquery_all_hit_at_1200: f64,
    pub latest_truth_only_at_update: f64,
    pub abstention_margin_clean: f64,
    pub ttl_choice_acc: f64,
    pub lru_tile_recall_at_1200: f64,
    pub decision2_calibration: Decision2CalibrationStats,
    pub by_category: Vec<CategoryBenchMetrics>,
}

impl ToJson for PublicBenchArmReport {
    fn to_json(&self) -> JsonValue {
        crate::eval_json!({
            "arm_name": self.arm_name,
            "decision_engine_enabled": self.decision_engine_enabled,
            "split": self.split,
            "total_items": self.total_items,
            "budget_tokens": self.budget_tokens,
            "evidence_recall_at_1200": self.evidence_recall_at_1200,
            "subquery_all_hit_at_1200": self.subquery_all_hit_at_1200,
            "latest_truth_only_at_update": self.latest_truth_only_at_update,
            "abstention_margin_clean": self.abstention_margin_clean,
            "ttl_choice_acc": self.ttl_choice_acc,
            "lru_tile_recall_at_1200": self.lru_tile_recall_at_1200,
            "decision2_calibration": self.decision2_calibration,
            "by_category": self.by_category,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicBenchComparisonRow {
    pub category: String,
    pub baseline_evidence_recall: f64,
    pub decision2_evidence_recall: f64,
    pub delta_evidence_recall: f64,
}

impl ToJson for PublicBenchComparisonRow {
    fn to_json(&self) -> JsonValue {
        crate::eval_json!({
            "category": self.category,
            "baseline_evidence_recall": self.baseline_evidence_recall,
            "decision2_evidence_recall": self.decision2_evidence_recall,
            "delta_evidence_recall": self.delta_evidence_recall,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicBenchReport {
    pub schema_version: String,
    pub split: String,
    pub bench_dir: String,
    pub ablated: Option<PublicBenchArmReport>,
    pub decision2: PublicBenchArmReport,
    pub comparison: Vec<PublicBenchComparisonRow>,
    pub passed: bool,
}

impl ToJson for PublicBenchReport {
    fn to_json(&self) -> JsonValue {
        crate::eval_json!({
            "schema_version": self.schema_version,
            "split": self.split,
            "bench_dir": self.bench_dir,
            "measurement_scope": "offline_retrieval_proxies",
            "latest_truth_excludes_stale_values": false,
            "model_answer_accuracy_measured": false,
            "ablated": self.ablated,
            "decision2": self.decision2,
            "comparison": self.comparison,
            "passed": self.passed,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PublicBenchSplit {
    #[default]
    Holdout,
    Dev,
}

impl PublicBenchSplit {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Holdout => "holdout",
            Self::Dev => "dev",
        }
    }

    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Holdout => "holdout128.jsonl",
            Self::Dev => "dev128.jsonl",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "holdout" | "holdout128" => Ok(Self::Holdout),
            "dev" | "dev128" => Ok(Self::Dev),
            other => Err(format!(
                "invalid public-bench split '{other}' (expected 'holdout' or 'dev')"
            )),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublicBenchTurn {
    pub turn_id: String,
    pub role: String,
    pub content: String,
    pub has_answer: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublicBenchSession {
    pub session_id: String,
    pub timestamp: String,
    pub turns: Vec<PublicBenchTurn>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublicBenchGoldEvidence {
    pub answer_session_ids: Vec<String>,
    pub evidence_turn_ids: Vec<String>,
    pub evidence_terms: Vec<String>,
    pub keypoints: Vec<String>,
    pub qa_pair_id: String,
    pub source: String,
    pub raw_category: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublicBenchItem {
    pub schema_version: String,
    pub split: String,
    pub item_id: String,
    pub dataset: String,
    pub category: String,
    pub context_group: String,
    pub question: String,
    pub answer: String,
    pub question_date: String,
    pub is_abstention: bool,
    pub is_knowledge_update: bool,
    pub sessions: Vec<PublicBenchSession>,
    pub gold_evidence: PublicBenchGoldEvidence,
}

impl PublicBenchItem {
    #[must_use]
    pub fn category_key(&self) -> String {
        format!("{}/{}", self.dataset, self.category)
    }
}

pub fn resolve_public_bench_dir(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        if dir.is_dir() {
            return Ok(dir.to_path_buf());
        }
        return Err(format!(
            "public bench dir does not exist: {}",
            dir.display()
        ));
    }
    if let Ok(env_dir) = std::env::var("NORMA_PUBLIC_BENCH_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                return Ok(p);
            }
            return Err(format!(
                "NORMA_PUBLIC_BENCH_DIR does not exist: {}",
                p.display()
            ));
        }
    }
    let rel_cache = PathBuf::from(".local_cache/norma_public_bench_jsonl");
    if rel_cache.is_dir() {
        return Ok(rel_cache);
    }
    Err("unable to locate norma_public_bench_jsonl; pass --public-bench-dir <PATH> or set NORMA_PUBLIC_BENCH_DIR".into())
}

fn json_str(obj: &BTreeMap<String, JsonValue>, key: &str) -> String {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn json_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> bool {
    obj.get(key).and_then(JsonValue::as_bool).unwrap_or(false)
}

fn json_str_vec(obj: &BTreeMap<String, JsonValue>, key: &str) -> Vec<String> {
    let Some(arr) = obj.get(key).and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect()
}

fn parse_turn(val: &JsonValue) -> Result<PublicBenchTurn, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "expected turn JSON object".to_owned())?;
    Ok(PublicBenchTurn {
        turn_id: json_str(obj, "turn_id"),
        role: json_str(obj, "role"),
        content: json_str(obj, "content"),
        has_answer: json_bool(obj, "has_answer"),
    })
}

fn parse_session(val: &JsonValue) -> Result<PublicBenchSession, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "expected session JSON object".to_owned())?;
    let turns_arr = obj
        .get("turns")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "session missing 'turns' array".to_owned())?;
    let mut turns = Vec::with_capacity(turns_arr.len());
    for t in turns_arr {
        turns.push(parse_turn(t)?);
    }
    Ok(PublicBenchSession {
        session_id: json_str(obj, "session_id"),
        timestamp: json_str(obj, "timestamp"),
        turns,
    })
}

fn parse_gold_evidence(val: Option<&JsonValue>) -> PublicBenchGoldEvidence {
    let Some(obj) = val.and_then(JsonValue::as_object) else {
        return PublicBenchGoldEvidence::default();
    };
    PublicBenchGoldEvidence {
        answer_session_ids: json_str_vec(obj, "answer_session_ids"),
        evidence_turn_ids: json_str_vec(obj, "evidence_turn_ids"),
        evidence_terms: json_str_vec(obj, "evidence_terms"),
        keypoints: json_str_vec(obj, "keypoints"),
        qa_pair_id: json_str(obj, "qa_pair_id"),
        source: json_str(obj, "source"),
        raw_category: json_str(obj, "raw_category"),
    }
}

pub fn parse_public_bench_item(line: &str) -> Result<PublicBenchItem, String> {
    let root = parse_json(line.trim()).map_err(|e| format!("invalid JSONL row: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "expected JSON object row".to_owned())?;
    let sessions_arr = obj
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "item missing 'sessions' array".to_owned())?;
    let mut sessions = Vec::with_capacity(sessions_arr.len());
    for s in sessions_arr {
        sessions.push(parse_session(s)?);
    }
    Ok(PublicBenchItem {
        schema_version: json_str(obj, "schema_version"),
        split: json_str(obj, "split"),
        item_id: json_str(obj, "item_id"),
        dataset: json_str(obj, "dataset"),
        category: json_str(obj, "category"),
        context_group: json_str(obj, "context_group"),
        question: json_str(obj, "question"),
        answer: json_str(obj, "answer"),
        question_date: json_str(obj, "question_date"),
        is_abstention: json_bool(obj, "is_abstention"),
        is_knowledge_update: json_bool(obj, "is_knowledge_update"),
        sessions,
        gold_evidence: parse_gold_evidence(obj.get("gold_evidence")),
    })
}

pub fn load_public_bench_split(
    dir: &Path,
    split: PublicBenchSplit,
) -> Result<Vec<PublicBenchItem>, String> {
    let path = dir.join(split.file_name());
    let file = File::open(&path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut items = Vec::new();
    let mut buf = String::new();
    let mut line_no = 0usize;
    loop {
        buf.clear();
        let read = reader.read_line(&mut buf).map_err(|e| {
            format!(
                "failed reading {} line {}: {e}",
                path.display(),
                line_no + 1
            )
        })?;
        if read == 0 {
            break;
        }
        line_no += 1;
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item = parse_public_bench_item(trimmed)
            .map_err(|e| format!("{} line {line_no}: {e}", path.display()))?;
        items.push(item);
    }
    if items.is_empty() {
        return Err(format!("public bench file {} is empty", path.display()));
    }
    Ok(items)
}

#[must_use]
pub fn build_sessions_jsonl_for_store(sessions: &[PublicBenchSession]) -> String {
    let mut out = String::new();
    for sess in sessions {
        for turn in &sess.turns {
            let content = turn.content.trim();
            if content.is_empty() {
                continue;
            }
            let mut m = BTreeMap::new();
            m.insert(
                "session_id".to_owned(),
                JsonValue::String(sess.session_id.clone()),
            );
            if !sess.timestamp.trim().is_empty() {
                m.insert(
                    "timestamp".to_owned(),
                    JsonValue::String(sess.timestamp.clone()),
                );
            }
            let role = if turn.role.trim().is_empty() {
                "user"
            } else {
                turn.role.trim()
            };
            m.insert("role".to_owned(), JsonValue::String(role.to_owned()));
            m.insert("content".to_owned(), JsonValue::String(content.to_owned()));
            out.push_str(&to_json_string(&JsonValue::Object(m)));
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_public_bench_item_and_build_sessions_jsonl() {
        let sample = concat!(
            "{\"schema_version\":\"norma-public-bench-v1\",\"split\":\"holdout\",",
            "\"item_id\":\"locomo:synthetic-73:1\",\"dataset\":\"locomo\",\"category\":\"temporal\",",
            "\"context_group\":\"locomo:synthetic-73\",\"question\":\"In which year did Orla commission the beacon?\",",
            "\"answer\":\"2022\",\"question_date\":\"2023-10-22\",\"is_abstention\":false,",
            "\"is_knowledge_update\":false,\"sessions\":[{\"session_id\":\"s1\",\"timestamp\":\"2023-05-08\",",
            "\"turns\":[{\"turn_id\":\"D1:1\",\"role\":\"Orla\",\"content\":\"Last year I commissioned the beacon by the northern pier.\",\"has_answer\":true}]}],",
            "\"gold_evidence\":{\"answer_session_ids\":[],\"evidence_turn_ids\":[\"D1:1\"],",
            "\"evidence_terms\":[\"2022\",\"beacon\"],\"keypoints\":[],\"qa_pair_id\":\"\",\"source\":\"synthetic.json\",\"raw_category\":\"2\"}}"
        );
        let item = parse_public_bench_item(sample).expect("parse sample");
        assert_eq!(item.category_key(), "locomo/temporal");
        assert_eq!(item.sessions.len(), 1);
        assert_eq!(item.gold_evidence.evidence_terms, vec!["2022", "beacon"]);

        let jsonl = build_sessions_jsonl_for_store(&item.sessions);
        assert!(jsonl.contains("\"session_id\":\"s1\""));
        assert!(jsonl.contains("\"role\":\"Orla\""));
        assert!(jsonl.contains("Last year I commissioned the beacon by the northern pier."));
    }

    #[test]
    fn split_parse_accepts_holdout_and_dev() {
        assert_eq!(
            PublicBenchSplit::parse("holdout").expect("holdout"),
            PublicBenchSplit::Holdout
        );
        assert_eq!(
            PublicBenchSplit::parse("dev128").expect("dev128"),
            PublicBenchSplit::Dev
        );
        assert!(PublicBenchSplit::parse("unknown").is_err());
    }
}
