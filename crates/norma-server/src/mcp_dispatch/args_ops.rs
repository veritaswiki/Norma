use norma_core::{
    AttributionVerdict, BlobKind, EpistemicTier, FromJson, JsonValue, OutcomeVerdict,
    QueryOutcomeKind, WitnessKind,
};
use norma_store::{
    AssertRequest, MAX_STATUS_LIST_LIMIT, PutBlobRequest, StatusRequest, TransitionAction,
    TransitionRequest,
};

use super::args::{
    FlatArgs, actor, atom_val, bad, check_tool_fields, en, miss, need, parse_flat, parse_steps,
};
use crate::mcp_dispatch::opt_non_empty;

pub(crate) fn parse_assert_args(
    v: JsonValue,
    h: &str,
    ag: &str,
    sid: &str,
) -> Result<(AssertRequest, bool), String> {
    use norma_core::{AtomKind, Cardinality, GuardPolarity, LearningEdge};
    let mut a = parse_flat("mem_assert", &v)?;
    let auto_offload = a.auto_offload_blob.unwrap_or(true);
    let (scope, anchors) = (a.take_scope(), a.take_anchors()?);
    let kind = match a
        .kind
        .take()
        .ok_or_else(|| miss("mem_assert", "kind"))?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "state" => AtomKind::State {
            subject: need(a.subject, "state", "subject")?,
            slot: need(a.slot, "state", "slot")?,
            cardinality: en(a.cardinality, "cardinality", Cardinality::from_str_opt)?
                .unwrap_or(Cardinality::Single),
            value: atom_val(
                a.value_type.as_deref().unwrap_or("literal"),
                a.value.ok_or("mem_assert kind='state' requires 'value'")?,
            )?,
        },
        "operator" => AtomKind::try_operator(
            need(a.domain, "operator", "domain")?,
            a.match_terms,
            parse_steps(a.steps)?,
            need(a.postcondition, "operator", "postcondition")?,
        )
        .map_err(|e| e.to_string())?,
        "guard" => AtomKind::Guard {
            target: need(a.target, "guard", "target")?,
            polarity: en(a.polarity, "polarity", GuardPolarity::from_str_opt)?
                .ok_or("mem_assert kind='guard' requires 'polarity' (require|forbid)")?,
            rule: need(a.rule, "guard", "rule")?,
            redirect: opt_non_empty(a.redirect),
            hard_pin: a.hard_pin,
        },
        other => return Err(bad("kind", &format!("unexpected '{other}'"))),
    };
    let w = if a.feedback_note {
        WitnessKind::ModelAssertion
    } else {
        en(a.witness_kind, "witness_kind", WitnessKind::from_str_opt)?
            .unwrap_or(WitnessKind::ModelAssertion)
    };
    let (ah, aa, fb) = actor(h, ag, sid);
    let mut req = AssertRequest::new(
        opt_non_empty(a.space_id).unwrap_or_else(|| "global".into()),
        scope.clone(),
        kind,
        w,
    );
    (req.session_id, req.evidence_ref) = (
        scope.session.unwrap_or(fb),
        a.evidence_ref.unwrap_or_default(),
    );
    (req.actor_harness, req.actor_agent, req.read_cut_seq) = (ah, aa, a.read_cut_seq);
    (req.frame_id, req.anchors, req.deref_blobs) = (opt_non_empty(a.frame_id), anchors, a.blob_ids);
    (req.update_atom_id, req.expected_rev) = (opt_non_empty(a.update_atom_id), a.expected_rev);
    (req.supersedes_id, req.override_supersession) =
        (opt_non_empty(a.supersedes_id), a.override_supersession);
    req.attribution_verdict = en(
        a.attribution_verdict,
        "attribution_verdict",
        AttributionVerdict::from_str_opt,
    )?;
    if a.learning_failure_pattern.is_some()
        || a.learning_root_cause.is_some()
        || a.learning_splitter_rule_update.is_some()
    {
        let e = LearningEdge {
            failure_pattern: a.learning_failure_pattern.unwrap_or_default(),
            root_cause: a.learning_root_cause.unwrap_or_default(),
            splitter_rule_update: a.learning_splitter_rule_update.unwrap_or_default(),
        };
        e.validate().map_err(|err| err.to_string())?;
        req.learning_edge = Some(e);
    }
    Ok((req, auto_offload))
}

pub(crate) fn parse_blob_put_args(
    v: JsonValue,
    h: &str,
    ag: &str,
    sid: &str,
) -> Result<PutBlobRequest, String> {
    let a: FlatArgs = parse_flat("mem_blob_put", &v)?;
    let (rk, content) = (
        a.kind.ok_or_else(|| miss("mem_blob_put", "kind"))?,
        a.content.ok_or_else(|| miss("mem_blob_put", "content"))?,
    );
    let kind = BlobKind::from_str_opt(&rk)
        .ok_or_else(|| bad("blob_kind", &format!("unexpected '{rk}'")))?;
    let (actor_harness, actor_agent, session_id) = actor(h, ag, sid);
    Ok(PutBlobRequest {
        space_id: opt_non_empty(a.space_id).unwrap_or_else(|| "global".into()),
        kind,
        hint: a.hint.unwrap_or_default(),
        data: content.into_bytes(),
        actor_harness,
        actor_agent,
        session_id,
        now_ms: None,
    })
}

pub(crate) fn parse_transition_args(
    v: JsonValue,
    h: &str,
    ag: &str,
    sid: &str,
) -> Result<TransitionRequest, String> {
    use TransitionAction as TA;
    use WitnessKind as WK;
    let mut a = parse_flat("mem_transition", &v)?;
    let ak = a
        .action
        .take()
        .ok_or_else(|| miss("mem_transition", "action"))?
        .trim()
        .to_ascii_lowercase();
    let (action, def_w) = match ak.as_str() {
        "promote" => (
            TA::Promote {
                target_tier: en(a.target_tier, "target_tier", EpistemicTier::from_str_opt)?
                    .ok_or("mem_transition action='promote' requires 'target_tier'")?,
            },
            WK::ModelAssertion,
        ),
        "corroborate" => (
            TA::Corroborate {
                source_event_seqs: a.source_event_seqs,
            },
            WK::Corroboration,
        ),
        "drift" => (TA::Drift, WK::ToolReceipt),
        "reverify" => (
            TA::Reverify {
                refreshed_anchors: a.take_anchors()?,
            },
            WK::ModelAssertion,
        ),
        "quarantine" => (TA::Quarantine, WK::ToolReceipt),
        "supersede" => (
            TA::Supersede {
                new_atom_id: opt_non_empty(a.new_atom_id)
                    .ok_or("mem_transition action='supersede' requires 'new_atom_id'")?,
            },
            WK::ToolReceipt,
        ),
        "retract" => (TA::Retract, WK::ToolReceipt),
        "gc_compact" => (
            TA::GcCompact {
                retention_seq_delta: a.retention_seq_delta.unwrap_or(0),
            },
            WK::SystemGc,
        ),
        other => return Err(bad("action", &format!("unexpected '{other}'"))),
    };
    let witness_kind = en(a.witness_kind, "witness_kind", WK::from_str_opt)?.unwrap_or(def_w);
    let is_gc = matches!(action, TA::GcCompact { .. });
    let atom_id = opt_non_empty(a.atom_id).unwrap_or_default();
    if !is_gc && atom_id.is_empty() {
        return Err(format!(
            "mem_transition action='{ak}' requires non-empty 'atom_id'"
        ));
    }
    let (actor_harness, actor_agent, session_id) = actor(h, ag, sid);
    Ok(TransitionRequest {
        space_id: opt_non_empty(a.space_id).unwrap_or_else(|| {
            if is_gc {
                "global".into()
            } else {
                String::new()
            }
        }),
        atom_id,
        expected_rev: a.expected_rev,
        action,
        witness_kind,
        evidence_ref: a.evidence_ref.unwrap_or_default(),
        reason: opt_non_empty(a.reason),
        actor_harness,
        actor_agent,
        session_id,
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: None,
    })
}

pub(crate) fn parse_feedback_args(
    v: JsonValue,
    h: &str,
    ag: &str,
    sid: &str,
) -> Result<(FeedbackRequestWrapper, Option<QueryOutcomeKind>), String> {
    let a = parse_flat("mem_feedback", &v)?;
    let frame_id = a
        .frame_id
        .ok_or_else(|| miss("mem_feedback", "frame_id"))?
        .trim()
        .to_string();
    if frame_id.is_empty() {
        return Err(bad("frame_id", "must not be empty"));
    }
    let rv = a.verdict.ok_or_else(|| miss("mem_feedback", "verdict"))?;
    let verdict = OutcomeVerdict::from_str_opt(&rv)
        .ok_or_else(|| bad("verdict", &format!("unexpected '{rv}'")))?;
    let outcome_kind = match opt_non_empty(a.outcome_kind) {
        Some(raw) => Some(
            QueryOutcomeKind::from_str_opt(&raw)
                .ok_or_else(|| format!("invalid 'outcome_kind': unexpected '{raw}'"))?,
        ),
        None => None,
    };
    let (actor_harness, actor_agent, session_id) = actor(h, ag, sid);
    Ok((
        norma_store::FeedbackRequest {
            frame_id,
            cited_atoms: a.cited_atoms,
            verdict,
            evidence_ref: a.evidence_ref.unwrap_or_default(),
            actor_harness,
            actor_agent,
            session_id,
            now_ms: None,
        },
        outcome_kind,
    ))
}

type FeedbackRequestWrapper = norma_store::FeedbackRequest;

pub(crate) fn parse_status_args(v: JsonValue) -> Result<StatusRequest, String> {
    let _ = check_tool_fields("mem_status", &v)?;
    let has_lim = v.get("limit").is_some_and(|x| !x.is_null());
    let mut req =
        StatusRequest::from_json(&v).map_err(|e| format!("invalid mem_status args: {e}"))?;
    if has_lim && req.limit == 0 {
        return Err(bad("limit", "must be >= 1"));
    }
    req.limit = if has_lim {
        req.limit.min(MAX_STATUS_LIST_LIMIT)
    } else {
        20
    };
    req.space_id = opt_non_empty(req.space_id);
    Ok(req)
}

pub(crate) fn parse_wiki_export_args(
    v: JsonValue,
) -> Result<(Option<String>, bool, Option<String>), String> {
    let a = parse_flat("mem_wiki_export", &v)?;
    Ok((
        opt_non_empty(a.space_id),
        a.include_superseded,
        opt_non_empty(a.page),
    ))
}
