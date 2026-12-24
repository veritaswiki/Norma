use std::collections::{BTreeMap, HashSet};

use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, CompactStep, FromJson, GuardPolarity, JsonValue,
    MAX_OPERATOR_STEPS, ScopeKey, WitnessKind,
};
use norma_store::bulk::{BulkAtomInput, BulkAtomStatus, BulkIngestItem};

#[cfg(test)]
use super::MAX_ASSERT_BATCH_ITEMS;
use crate::mcp_dispatch::{current_unix_ms, non_empty_owned, opt_non_empty};

struct RawBatchRequest {
    space_id: Option<String>,
    items: Vec<RawBatchAtomItem>,
}

#[derive(Default)]
struct RawBatchAtomItem {
    space_id: Option<String>,
    target_scope: Option<ScopeKey>,
    workspace: Option<String>,
    repo: Option<String>,
    task: Option<String>,
    session: Option<String>,
    kind: Option<String>,
    subject: Option<String>,
    slot: Option<String>,
    cardinality: Option<String>,
    value_type: Option<String>,
    value: Option<JsonValue>,
    domain: Option<String>,
    match_terms: Vec<String>,
    steps: Vec<String>,
    postcondition: Option<String>,
    target: Option<String>,
    polarity: Option<String>,
    rule: Option<String>,
    redirect: Option<String>,
    hard_pin: bool,
    witness_kind: Option<String>,
    evidence_ref: Option<String>,
    lease_seconds: Option<u64>,
    anchor_file: Option<String>,
    anchor_digest: Option<String>,
    blob_ids: Vec<String>,
    deref_blobs: Vec<String>,
    custom_atom_id: Option<String>,
    note: Option<String>,
    now_ms: Option<i64>,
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

impl RawBatchAtomItem {
    fn from_json(v: &JsonValue) -> Result<Self, String> {
        let m = v
            .as_object()
            .ok_or_else(|| "expected JSON object for batch item".to_string())?;
        Ok(Self {
            space_id: f_opt(m, "space_id")?,
            target_scope: parse_opt_scope(m)?,
            workspace: f_opt(m, "workspace")?,
            repo: f_opt(m, "repo")?,
            task: f_opt(m, "task")?,
            session: f_opt(m, "session")?,
            kind: f_opt(m, "kind")?,
            subject: f_opt(m, "subject")?,
            slot: f_opt(m, "slot")?,
            cardinality: f_opt(m, "cardinality")?,
            value_type: f_opt(m, "value_type")?,
            value: m.get("value").filter(|x| !x.is_null()).cloned(),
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
            lease_seconds: f_opt(m, "lease_seconds")?,
            anchor_file: f_opt(m, "anchor_file")?,
            anchor_digest: f_opt(m, "anchor_digest")?,
            blob_ids: f_def(m, "blob_ids")?,
            deref_blobs: f_def(m, "deref_blobs")?,
            custom_atom_id: f_opt(m, "custom_atom_id")?,
            note: f_opt(m, "note")?,
            now_ms: f_opt(m, "now_ms")?,
        })
    }
}

impl RawBatchRequest {
    fn from_json(v: &JsonValue) -> Result<Self, String> {
        let m = v
            .as_object()
            .ok_or_else(|| "expected JSON object".to_string())?;
        let space_id = f_opt(m, "space_id")?;
        let items_val = m
            .get("items")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| "missing array field 'items'".to_string())?;
        let mut items = Vec::with_capacity(items_val.len());
        for (idx, item) in items_val.iter().enumerate() {
            items
                .push(RawBatchAtomItem::from_json(item).map_err(|e| format!("items[{idx}]: {e}"))?);
        }
        Ok(Self { space_id, items })
    }
}

fn item_err(idx: usize, msg: impl std::fmt::Display) -> String {
    format!("items[{idx}]: {msg}")
}

fn req(val: Option<String>, idx: usize, kind: &str, field: &str) -> Result<String, String> {
    opt_non_empty(val)
        .ok_or_else(|| item_err(idx, format_args!("kind='{kind}' requires '{field}'")))
}

fn parse_val(vt: &str, v: JsonValue, idx: usize) -> Result<AtomValue, String> {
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
                return Err(item_err(idx, "'value' must be finite"));
            }
        }
        JsonValue::Bool(b) => b.to_string(),
        _ => {
            return Err(item_err(
                idx,
                "'value' must be string, integer, float, or bool",
            ));
        }
    };
    match vt.trim().to_ascii_lowercase().as_str() {
        "" | "literal" => Ok(AtomValue::Literal(raw)),
        "int" => raw
            .trim()
            .parse()
            .map(AtomValue::Int)
            .map_err(|_| item_err(idx, format_args!("invalid int value '{raw}'"))),
        "bool" => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(AtomValue::Bool(true)),
            "false" | "0" => Ok(AtomValue::Bool(false)),
            _ => Err(item_err(idx, format_args!("invalid bool value '{raw}'"))),
        },
        "sym" => opt_non_empty(Some(raw))
            .map(AtomValue::Sym)
            .ok_or_else(|| item_err(idx, "sym value must not be empty")),
        "blob_ref" => opt_non_empty(Some(raw))
            .map(AtomValue::BlobRef)
            .ok_or_else(|| item_err(idx, "blob_ref value must not be empty")),
        o => Err(item_err(
            idx,
            format_args!("unsupported value_type '{o}' (expected literal|int|bool|sym|blob_ref)"),
        )),
    }
}

pub(super) fn parse_batch_steps(raw: Vec<String>, idx: usize) -> Result<Vec<CompactStep>, String> {
    if raw.len() > MAX_OPERATOR_STEPS {
        return Err(item_err(
            idx,
            format_args!(
                "operator steps count {} exceeds maximum {MAX_OPERATOR_STEPS}",
                raw.len()
            ),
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
                .ok_or_else(|| item_err(idx, "operator step command before '=>' must not be empty"))
        })
        .collect()
}

fn parse_anchors(item: &mut RawBatchAtomItem, idx: usize) -> Result<Vec<Anchor>, String> {
    let mut out = Vec::new();
    match (
        opt_non_empty(item.anchor_file.take()),
        opt_non_empty(item.anchor_digest.take()),
    ) {
        (Some(path), Some(blake3_hex)) => out.push(Anchor::FileDigest { path, blake3_hex }),
        (None, None) => {}
        _ => {
            return Err(item_err(
                idx,
                "anchor_file and anchor_digest must both be provided together",
            ));
        }
    }
    if let Some(secs) = item.lease_seconds.take() {
        if secs == 0 {
            return Err(item_err(idx, "lease_seconds must be >= 1"));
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

fn parse_kind(item: &mut RawBatchAtomItem, idx: usize) -> Result<AtomKind, String> {
    let ks = item
        .kind
        .take()
        .ok_or_else(|| item_err(idx, "missing field 'kind'"))?;
    match ks.trim().to_ascii_lowercase().as_str() {
        "state" => {
            let subject = req(item.subject.take(), idx, "state", "subject")?;
            let slot = req(item.slot.take(), idx, "state", "slot")?;
            let cardinality =
                opt_non_empty(item.cardinality.take()).map_or(Ok(Cardinality::Single), |c| {
                    Cardinality::from_str_opt(&c).ok_or_else(|| {
                        item_err(
                            idx,
                            format_args!("unexpected cardinality '{c}' (expected single|set)"),
                        )
                    })
                })?;
            let raw_val = item
                .value
                .take()
                .ok_or_else(|| item_err(idx, "kind='state' requires 'value'"))?;
            let value = parse_val(
                item.value_type.as_deref().unwrap_or("literal"),
                raw_val,
                idx,
            )?;
            Ok(AtomKind::State {
                subject,
                slot,
                cardinality,
                value,
            })
        }
        "operator" => {
            let domain = req(item.domain.take(), idx, "operator", "domain")?;
            let post = req(item.postcondition.take(), idx, "operator", "postcondition")?;
            let steps = parse_batch_steps(std::mem::take(&mut item.steps), idx)?;
            AtomKind::try_operator(domain, std::mem::take(&mut item.match_terms), steps, post)
                .map_err(|e| item_err(idx, e))
        }
        "guard" => {
            let target = req(item.target.take(), idx, "guard", "target")?;
            let pr = opt_non_empty(item.polarity.take()).ok_or_else(|| {
                item_err(idx, "kind='guard' requires 'polarity' (require|forbid)")
            })?;
            let polarity = GuardPolarity::from_str_opt(&pr).ok_or_else(|| {
                item_err(
                    idx,
                    format_args!("unexpected polarity '{pr}' (expected require|forbid)"),
                )
            })?;
            let rule = req(item.rule.take(), idx, "guard", "rule")?;
            Ok(AtomKind::Guard {
                target,
                polarity,
                rule,
                redirect: opt_non_empty(item.redirect.take()),
                hard_pin: item.hard_pin,
            })
        }
        o => Err(item_err(
            idx,
            format_args!("unexpected kind '{o}' (expected state|operator|guard)"),
        )),
    }
}

#[cfg(test)]
pub(crate) fn parse_assert_batch_items(
    v: JsonValue,
    harness: &str,
    agent: &str,
    session_id: &str,
) -> Result<(Vec<BulkIngestItem>, Vec<String>), String> {
    parse_assert_batch_items_with_limit(v, harness, agent, session_id, MAX_ASSERT_BATCH_ITEMS)
}

pub(crate) fn parse_assert_batch_items_with_limit(
    v: JsonValue,
    harness: &str,
    agent: &str,
    session_id: &str,
    max_items: usize,
) -> Result<(Vec<BulkIngestItem>, Vec<String>), String> {
    let raw =
        RawBatchRequest::from_json(&v).map_err(|e| format!("invalid batch ingest args: {e}"))?;
    if raw.items.is_empty() {
        return Err("invalid batch ingest args: 'items' must contain at least 1 entry".into());
    }
    if raw.items.len() > max_items {
        return Err(format!(
            "invalid batch ingest args: items count {} exceeds maximum {max_items}",
            raw.items.len()
        ));
    }
    let default_space = opt_non_empty(raw.space_id).unwrap_or_else(|| "global".into());
    let (actor_harness, actor_agent, fallback_session) = (
        non_empty_owned(harness, "mcp"),
        non_empty_owned(agent, "agent"),
        non_empty_owned(session_id, "default"),
    );
    let (mut out, mut seen_spaces, mut spaces) = (
        Vec::with_capacity(raw.items.len()),
        HashSet::new(),
        Vec::new(),
    );

    for (idx, mut item) in raw.items.into_iter().enumerate() {
        let space_id = opt_non_empty(item.space_id.take()).unwrap_or_else(|| default_space.clone());
        if seen_spaces.insert(space_id.clone()) {
            spaces.push(space_id.clone());
        }
        let mut scope = item.target_scope.take().unwrap_or_default();
        scope.workspace = opt_non_empty(item.workspace.take()).or(scope.workspace);
        scope.repo = opt_non_empty(item.repo.take()).or(scope.repo);
        scope.task = opt_non_empty(item.task.take()).or(scope.task);
        scope.session = opt_non_empty(item.session.take()).or(scope.session);
        let anchors = parse_anchors(&mut item, idx)?;
        let kind = parse_kind(&mut item, idx)?;
        let witness_kind = opt_non_empty(item.witness_kind.take()).map_or(
            Ok(WitnessKind::ModelAssertion),
            |w| {
                WitnessKind::from_str_opt(&w)
                    .ok_or_else(|| item_err(idx, format_args!("unexpected witness_kind '{w}'")))
            },
        )?;
        let mut deref_blobs = item.blob_ids;
        for b in item.deref_blobs {
            if !deref_blobs.contains(&b) {
                deref_blobs.push(b);
            }
        }
        let item_session = scope
            .session
            .clone()
            .unwrap_or_else(|| fallback_session.clone());
        out.push(BulkIngestItem::Atom(Box::new(BulkAtomInput {
            space_id,
            scope,
            kind,
            witness_kind,
            evidence_ref: item.evidence_ref.unwrap_or_default(),
            actor_harness: actor_harness.clone(),
            actor_agent: actor_agent.clone(),
            session_id: item_session,
            anchors,
            deref_blobs,
            custom_atom_id: opt_non_empty(item.custom_atom_id),
            target_status: BulkAtomStatus::DefaultFromWitness,
            read_cut_seq: None,
            note: opt_non_empty(item.note),
            now_ms: item.now_ms,
        })));
    }
    Ok((out, spaces))
}
