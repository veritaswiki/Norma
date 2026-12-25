use std::collections::BTreeMap;

use norma_core::{
    Anchor, AtomValue, CompactStep, DEFAULT_PREFIX_RATIO_MILLI, FromJson, JsonValue,
    MAX_BUDGET_TOKENS, MAX_OPERATOR_STEPS, MAX_PREFIX_RATIO_MILLI, MIN_BUDGET_TOKENS, ScopeKey,
};
use norma_store::{CompileRequest, DerefRequest, MAX_DEREF_BYTES};

use crate::schemas::tool_allows_field;

use super::{current_unix_ms, non_empty_owned, opt_non_empty};

pub(crate) use super::args_ops::{
    parse_assert_args, parse_blob_put_args, parse_feedback_args, parse_status_args,
    parse_transition_args, parse_wiki_export_args,
};

const ERR_SPECS: &str = r#"prefix_ratio;prefix_ratio;0.0..=0.8;{"prefix_ratio":0.35}
atom_id|blob_id;atom_id|blob_id;non-empty atom_id or blob_id;{"atom_id":"01J..."}
cardinality;cardinality;single|set;{"cardinality":"single"}
polarity;polarity;require|forbid;{"kind":"guard","target":"x","polarity":"forbid","rule":"y"}
kind;kind;state|operator|guard;{"kind":"state","subject":"svc","slot":"port","value":"9090"}
witness_kind;witness_kind;see tools/list for this tool;{"witness_kind":"tool_receipt"}
attribution_verdict;attribution_verdict;attributed|confounded|no_entry;{"attribution_verdict":"attributed"}
blob_kind;kind;json|unified_diff|code_slice|diagnostic_log|script|text_utf8;{"kind":"text_utf8","content":"..."}
target_tier;target_tier;e0_hypothesis|e1_corroborated|e2_verified|e3_axiom;{"target_tier":"e2_verified"}
action;action;promote|corroborate|drift|reverify|quarantine|supersede|retract|gc_compact;{"action":"retract","atom_id":"01J..."}
frame_id;frame_id;non-empty frame_id string;{"frame_id":"frm_123","verdict":"verified_success"}
verdict;verdict;verified_success|verified_failure|contradicted;{"frame_id":"frm_123","verdict":"verified_success"}
limit;limit;integer >= 1;{"limit":10}"#;

#[derive(Default)]
pub(crate) struct FlatArgs {
    pub(crate) space_id: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) target_scope: Option<ScopeKey>,
    pub(crate) workspace: Option<String>,
    pub(crate) repo: Option<String>,
    pub(crate) task: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) active_symbols: Vec<String>,
    pub(crate) query: Option<String>,
    pub(crate) max_tokens: Option<u32>,
    pub(crate) budget_tokens: Option<u32>,
    pub(crate) prefix_ratio: Option<f64>,
    pub(crate) prefix_ratio_milli: Option<u32>,
    pub(crate) prev_frame_id: Option<String>,
    pub(crate) known_prefix_hash: Option<String>,
    pub(crate) include_quarantine: bool,
    pub(crate) check_file_anchors: bool,
    pub(crate) workspace_dir: Option<String>,
    pub(crate) auto_deref_blobs: bool,
    pub(crate) deref_byte_limit: Option<usize>,
    pub(crate) include_evidence_report: bool,
    pub(crate) dynamic_budget: bool,
    pub(crate) max_compile_rounds: Option<u8>,
    pub(crate) verify_evidence: bool,
    pub(crate) explain: bool,
    pub(crate) feedback_note: bool,
    pub(crate) include_superseded: bool,
    pub(crate) page: Option<String>,
    pub(crate) auto_offload_blob: Option<bool>,
    pub(crate) limit: Option<usize>,
    pub(crate) now_ms: Option<i64>,
    pub(crate) question_date: Option<String>,
    pub(crate) reference_timestamp_ms: Option<i64>,
    pub(super) blob_ids: Vec<String>,
    pub(super) kind: Option<String>,
    pub(super) subject: Option<String>,
    pub(super) slot: Option<String>,
    pub(super) cardinality: Option<String>,
    pub(super) value_type: Option<String>,
    pub(super) value: Option<JsonValue>,
    pub(super) domain: Option<String>,
    pub(super) match_terms: Vec<String>,
    pub(super) steps: Vec<String>,
    pub(super) postcondition: Option<String>,
    pub(super) target: Option<String>,
    pub(super) polarity: Option<String>,
    pub(super) rule: Option<String>,
    pub(super) redirect: Option<String>,
    pub(super) hard_pin: bool,
    pub(super) witness_kind: Option<String>,
    pub(super) evidence_ref: Option<String>,
    pub(super) attribution_verdict: Option<String>,
    pub(super) learning_failure_pattern: Option<String>,
    pub(super) learning_root_cause: Option<String>,
    pub(super) learning_splitter_rule_update: Option<String>,
    pub(super) read_cut_seq: u64,
    pub(super) frame_id: Option<String>,
    pub(super) supersedes_id: Option<String>,
    pub(super) expected_rev: Option<u64>,
    pub(super) update_atom_id: Option<String>,
    pub(super) override_supersession: bool,
    pub(super) lease_seconds: Option<u64>,
    pub(super) anchor_file: Option<String>,
    pub(super) anchor_digest: Option<String>,
    pub(super) hint: Option<String>,
    pub(super) content: Option<String>,
    pub(super) atom_id: Option<String>,
    pub(super) action: Option<String>,
    pub(super) target_tier: Option<String>,
    pub(super) source_event_seqs: Vec<u64>,
    pub(super) new_atom_id: Option<String>,
    pub(super) retention_seq_delta: Option<u64>,
    pub(super) reason: Option<String>,
    pub(super) cited_atoms: Vec<String>,
    pub(super) verdict: Option<String>,
    pub(super) outcome_kind: Option<String>,
}

fn f_opt<T: FromJson>(m: &BTreeMap<String, JsonValue>, k: &str) -> Result<Option<T>, String> {
    match m.get(k) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => T::from_json(v).map(Some).map_err(|e| format!("{k}: {e}")),
    }
}

fn f_def<T: FromJson + Default>(m: &BTreeMap<String, JsonValue>, k: &str) -> Result<T, String> {
    match m.get(k) {
        None | Some(JsonValue::Null) => Ok(T::default()),
        Some(v) => T::from_json(v).map_err(|e| format!("{k}: {e}")),
    }
}

fn parse_opt_scope(m: &BTreeMap<String, JsonValue>) -> Result<Option<ScopeKey>, String> {
    match m.get("target_scope") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => {
            let obj = v
                .as_object()
                .ok_or_else(|| "target_scope: expected JSON object".to_string())?;
            Ok(Some(ScopeKey {
                workspace: f_opt(obj, "workspace")?,
                repo: f_opt(obj, "repo")?,
                task: f_opt(obj, "task")?,
                session: f_opt(obj, "session")?,
            }))
        }
    }
}

impl FlatArgs {
    pub(crate) fn from_map(m: &BTreeMap<String, JsonValue>) -> Result<Self, String> {
        Ok(Self {
            space_id: f_opt(m, "space_id")?,
            session_id: f_opt(m, "session_id")?,
            target_scope: parse_opt_scope(m)?,
            workspace: f_opt(m, "workspace")?,
            repo: f_opt(m, "repo")?,
            task: f_opt(m, "task")?,
            session: f_opt(m, "session")?,
            active_symbols: f_def(m, "active_symbols")?,
            query: f_opt(m, "query")?,
            max_tokens: f_opt(m, "max_tokens")?,
            budget_tokens: f_opt(m, "budget_tokens")?,
            prefix_ratio: f_opt(m, "prefix_ratio")?,
            prefix_ratio_milli: f_opt(m, "prefix_ratio_milli")?,
            prev_frame_id: f_opt(m, "prev_frame_id")?,
            known_prefix_hash: f_opt(m, "known_prefix_hash")?,
            include_quarantine: f_def(m, "include_quarantine")?,
            check_file_anchors: f_def(m, "check_file_anchors")?,
            workspace_dir: f_opt(m, "workspace_dir")?,
            auto_deref_blobs: f_def(m, "auto_deref_blobs")?,
            deref_byte_limit: f_opt(m, "deref_byte_limit")?,
            include_evidence_report: f_def(m, "include_evidence_report")?,
            dynamic_budget: f_def(m, "dynamic_budget")?,
            max_compile_rounds: f_opt(m, "max_compile_rounds")?,
            verify_evidence: f_def(m, "verify_evidence")?,
            explain: f_def(m, "explain")?,
            feedback_note: f_def(m, "feedback_note")?,
            include_superseded: f_def(m, "include_superseded")?,
            page: f_opt(m, "page")?,
            auto_offload_blob: f_opt(m, "auto_offload_blob")?,
            limit: f_opt(m, "limit")?,
            now_ms: f_opt(m, "now_ms")?,
            question_date: f_opt(m, "question_date")?,
            reference_timestamp_ms: f_opt(m, "reference_timestamp_ms")?,
            blob_ids: f_def(m, "blob_ids")?,
            kind: f_opt(m, "kind")?,
            subject: f_opt(m, "subject")?,
            slot: f_opt(m, "slot")?,
            cardinality: f_opt(m, "cardinality")?,
            value_type: f_opt(m, "value_type")?,
            value: m.get("value").filter(|v| !v.is_null()).cloned(),
            domain: f_opt(m, "domain")?,
            match_terms: f_def(m, "match_terms")?,
            steps: f_def(m, "steps")?,
            postcondition: f_opt(m, "postcondition")?,
            target: f_opt(m, "target")?,
            polarity: f_opt(m, "polarity")?,
            rule: f_opt(m, "rule")?,
            redirect: f_opt(m, "redirect")?,
            hard_pin: f_def(m, "hard_pin")?,
            witness_kind: f_opt(m, "witness_kind")?,
            evidence_ref: f_opt(m, "evidence_ref")?,
            attribution_verdict: f_opt(m, "attribution_verdict")?,
            learning_failure_pattern: f_opt(m, "learning_failure_pattern")?,
            learning_root_cause: f_opt(m, "learning_root_cause")?,
            learning_splitter_rule_update: f_opt(m, "learning_splitter_rule_update")?,
            read_cut_seq: f_def(m, "read_cut_seq")?,
            frame_id: f_opt(m, "frame_id")?,
            supersedes_id: f_opt(m, "supersedes_id")?,
            expected_rev: f_opt(m, "expected_rev")?,
            update_atom_id: f_opt(m, "update_atom_id")?,
            override_supersession: f_def(m, "override_supersession")?,
            lease_seconds: f_opt(m, "lease_seconds")?,
            anchor_file: f_opt(m, "anchor_file")?,
            anchor_digest: f_opt(m, "anchor_digest")?,
            hint: f_opt(m, "hint")?,
            content: f_opt(m, "content")?,
            atom_id: f_opt(m, "atom_id")?,
            action: f_opt(m, "action")?,
            target_tier: f_opt(m, "target_tier")?,
            source_event_seqs: f_def(m, "source_event_seqs")?,
            new_atom_id: f_opt(m, "new_atom_id")?,
            retention_seq_delta: f_opt(m, "retention_seq_delta")?,
            reason: f_opt(m, "reason")?,
            cited_atoms: f_def(m, "cited_atoms")?,
            verdict: f_opt(m, "verdict")?,
            outcome_kind: f_opt(m, "outcome_kind")?,
        })
    }

    pub(crate) fn into_compile_request(
        mut self,
        space_id: String,
        target_scope: ScopeKey,
        session_id: String,
        budget_tokens: u32,
        prefix_ratio_milli: u32,
        check_file_anchors: bool,
    ) -> CompileRequest {
        CompileRequest {
            session_id,
            target_scope,
            query: self.query.take().unwrap_or_default(),
            active_symbols: std::mem::take(&mut self.active_symbols),
            budget_tokens,
            prefix_ratio_milli,
            prev_frame_id: opt_non_empty(self.prev_frame_id.take()),
            known_prefix_hash: opt_non_empty(self.known_prefix_hash.take()),
            include_quarantine: self.include_quarantine,
            check_file_anchors,
            workspace_dir: opt_non_empty(self.workspace_dir.take()).map(std::path::PathBuf::from),
            question_date: opt_non_empty(self.question_date.take()),
            reference_timestamp_ms: self.reference_timestamp_ms.take(),
            ..CompileRequest::new(space_id)
        }
    }

    pub(crate) fn take_scope(&mut self) -> ScopeKey {
        let mut sc = self.target_scope.take().unwrap_or_default();
        sc.workspace = opt_non_empty(self.workspace.take()).or(sc.workspace);
        sc.repo = opt_non_empty(self.repo.take()).or(sc.repo);
        sc.task = opt_non_empty(self.task.take()).or(sc.task);
        sc.session = opt_non_empty(self.session.take()).or(sc.session);
        sc
    }

    pub(super) fn take_anchors(&mut self) -> Result<Vec<Anchor>, String> {
        let mut out = Vec::new();
        match (
            opt_non_empty(self.anchor_file.take()),
            opt_non_empty(self.anchor_digest.take()),
        ) {
            (Some(path), Some(blake3_hex)) => out.push(Anchor::FileDigest { path, blake3_hex }),
            (None, None) => {}
            _ => return Err("anchor_file and anchor_digest must both be provided together".into()),
        }
        if let Some(secs) = self.lease_seconds.take() {
            if secs == 0 {
                return Err("lease_seconds must be >= 1".into());
            }
            let delta = i64::try_from(secs)
                .unwrap_or(i64::MAX / 1_000)
                .saturating_mul(1_000);
            out.push(Anchor::LeaseUntilMs {
                unix_ms: current_unix_ms().saturating_add(delta),
            });
        }
        Ok(out)
    }
}

pub(super) fn check_tool_fields<'a>(
    tool: &str,
    v: &'a JsonValue,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("invalid {tool} args: expected JSON object"))?;
    if let Some(k) = obj.keys().find(|k| !tool_allows_field(tool, k)) {
        return Err(format!("invalid {tool} args: unknown field `{k}`"));
    }
    Ok(obj)
}

pub(super) fn parse_flat(tool: &str, v: &JsonValue) -> Result<FlatArgs, String> {
    let obj = check_tool_fields(tool, v)?;
    FlatArgs::from_map(obj).map_err(|e| format!("invalid {tool} args: {e}"))
}

pub(super) fn bad(key: &str, msg: &str) -> String {
    let (f, exp, ex) = ERR_SPECS
        .lines()
        .find_map(|l| {
            let mut p = l.splitn(4, ';');
            (p.next()? == key).then(|| {
                (
                    p.next().unwrap_or(key),
                    p.next().unwrap_or(""),
                    p.next().unwrap_or(""),
                )
            })
        })
        .unwrap_or((key, "", ""));
    format!("invalid '{f}': {msg} (expected: {exp}; example: {ex})")
}

pub(super) fn miss(tool: &str, f: &str) -> String {
    format!("invalid {tool} args: missing field `{f}`")
}

pub(super) fn need(v: Option<String>, kind: &str, f: &str) -> Result<String, String> {
    opt_non_empty(v).ok_or_else(|| format!("mem_assert kind='{kind}' requires non-empty '{f}'"))
}

pub(super) fn en<T>(
    v: Option<String>,
    key: &str,
    f: fn(&str) -> Option<T>,
) -> Result<Option<T>, String> {
    opt_non_empty(v)
        .map(|s| f(&s).ok_or_else(|| bad(key, &format!("unexpected '{s}'"))))
        .transpose()
}

pub(super) fn actor(h: &str, a: &str, s: &str) -> (String, String, String) {
    (
        non_empty_owned(h, "mcp"),
        non_empty_owned(a, "agent"),
        non_empty_owned(s, "default"),
    )
}

pub(crate) fn parse_budget_tokens(raw: Option<u32>, field: &str) -> Result<u32, String> {
    match raw {
        Some(v) if !(MIN_BUDGET_TOKENS..=MAX_BUDGET_TOKENS).contains(&v) => Err(format!(
            "{field} {v} out of bounds ({MIN_BUDGET_TOKENS}..={MAX_BUDGET_TOKENS})"
        )),
        Some(v) => Ok(v),
        None => Ok(1_500),
    }
}

pub(crate) fn parse_prefix_ratio_f64(r: f64) -> Option<u32> {
    if !r.is_finite() || !(0.0..=0.8).contains(&r) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(((r * 1_000.0).round() as u32).min(MAX_PREFIX_RATIO_MILLI))
}

pub(crate) struct ParsedCompileArgs {
    pub(crate) req: CompileRequest,
    pub(crate) omitted: bool,
    pub(crate) auto_deref: bool,
    pub(crate) deref_limit: Option<usize>,
    pub(crate) include_evidence_report: bool,
    pub(crate) dynamic_budget: bool,
    pub(crate) max_compile_rounds: u8,
    pub(crate) verify_evidence: bool,
    pub(crate) explain: bool,
}

pub(crate) fn parse_compile_args(v: JsonValue, sid: &str) -> Result<ParsedCompileArgs, String> {
    let mut a = parse_flat("mem_compile", &v)?;
    let exp = opt_non_empty(a.space_id.take());
    let omitted = exp.is_none();
    let ratio = match a.prefix_ratio {
        Some(r) => parse_prefix_ratio_f64(r)
            .ok_or_else(|| bad("prefix_ratio", &format!("{r} out of bounds")))?,
        None => DEFAULT_PREFIX_RATIO_MILLI,
    };
    let budget = parse_budget_tokens(a.max_tokens, "max_tokens")?;
    if a.deref_byte_limit == Some(0) {
        return Err("invalid 'deref_byte_limit': must be >= 1".into());
    }
    let max_compile_rounds = match a.max_compile_rounds {
        Some(r) if !(1..=3).contains(&r) => {
            return Err(format!("max_compile_rounds {r} out of bounds (1..=3)"));
        }
        Some(r) => r,
        None => 1,
    };
    let scope = a.take_scope();
    let session = scope
        .session
        .clone()
        .unwrap_or_else(|| non_empty_owned(sid, "default"));
    let (
        auto_deref,
        deref_limit,
        include_evidence_report,
        dynamic_budget,
        verify_evidence,
        explain,
    ) = (
        a.auto_deref_blobs,
        a.deref_byte_limit,
        a.include_evidence_report,
        a.dynamic_budget,
        a.verify_evidence,
        a.explain,
    );
    let check_file_anchors = a.check_file_anchors;
    Ok(ParsedCompileArgs {
        req: a.into_compile_request(
            exp.unwrap_or_else(|| "global".into()),
            scope,
            session,
            budget,
            ratio,
            check_file_anchors,
        ),
        omitted,
        auto_deref,
        deref_limit,
        include_evidence_report,
        dynamic_budget,
        max_compile_rounds,
        verify_evidence,
        explain,
    })
}

pub(crate) fn parse_deref_args(v: JsonValue) -> Result<DerefRequest, String> {
    let fields = check_tool_fields("mem_deref", &v)?;
    let mut req =
        DerefRequest::from_json(&v).map_err(|e| format!("invalid mem_deref args: {e}"))?;
    if fields.contains_key("byte_limit") && req.byte_limit == 0 {
        return Err("invalid 'byte_limit': must be >= 1".into());
    }
    req.section_id = opt_non_empty(req.section_id);
    if req.neighbor_turn_radius > norma_core::MAX_NEIGHBOR_TURN_RADIUS {
        return Err(bad("neighbor_turn_radius", "expected integer within 0..=5"));
    }
    if req.atom_ids.is_empty() && req.blob_ids.is_empty() && req.section_id.is_none() {
        return Err(bad(
            "atom_id|blob_id|section_id",
            "at least one handle or section_id is required",
        ));
    }
    (req.space_id, req.byte_limit) = (
        opt_non_empty(req.space_id),
        req.byte_limit.min(MAX_DEREF_BYTES),
    );
    Ok(req)
}

pub(super) fn atom_val(vt: &str, v: JsonValue) -> Result<AtomValue, String> {
    let raw = match v {
        JsonValue::String(s) => s,
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                f.to_string()
            } else {
                return Err("invalid mem_assert args: non-finite number".into());
            }
        }
        JsonValue::Bool(b) => b.to_string(),
        _ => {
            return Err(
                "invalid mem_assert args: 'value' must be string, integer, float, or bool".into(),
            );
        }
    };
    match vt.trim().to_ascii_lowercase().as_str() {
        "" | "literal" => Ok(AtomValue::Literal(raw)),
        "int" => raw
            .trim()
            .parse()
            .map(AtomValue::Int)
            .map_err(|_| format!("invalid int value '{raw}'")),
        "bool" => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(AtomValue::Bool(true)),
            "false" | "0" => Ok(AtomValue::Bool(false)),
            _ => Err(format!("invalid bool value '{raw}'")),
        },
        "sym" => opt_non_empty(Some(raw))
            .map(AtomValue::Sym)
            .ok_or_else(|| "sym value must not be empty".into()),
        "blob_ref" => opt_non_empty(Some(raw))
            .map(AtomValue::BlobRef)
            .ok_or_else(|| "blob_ref value must not be empty".into()),
        other => Err(format!(
            "unsupported value_type '{other}' (expected literal|int|bool|sym|blob_ref)"
        )),
    }
}

pub(super) fn parse_steps(raw: Vec<String>) -> Result<Vec<CompactStep>, String> {
    if raw.len() > MAX_OPERATOR_STEPS {
        return Err(format!(
            "operator steps count {} exceeds maximum {MAX_OPERATOR_STEPS}",
            raw.len()
        ));
    }
    raw.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|t| {
            let (c, ex) = t.split_once("=>").map_or((t, None), |(c, e)| {
                (c.trim(), (!e.trim().is_empty()).then(|| e.trim().into()))
            });
            (!c.is_empty())
                .then(|| CompactStep {
                    cmd: c.into(),
                    expect: ex,
                })
                .ok_or_else(|| "operator step command before '=>' must not be empty".into())
        })
        .collect()
}
