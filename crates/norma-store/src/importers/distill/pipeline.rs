use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use norma_core::distill_contract::{DistillCandidateInput, unix_ms_to_iso_date};
use norma_core::{
    AtomKind, BlobKind, Cardinality, EpistemicTier, GuardPolarity, ScopeKey, WitnessKind,
};

use crate::bulk::{BulkAtomStatus, BulkIngestItem};

use super::builders::{build_concise_summary, build_operator_kind, build_rule_kind};
use super::consolidate::{
    ConsolidationOptions, LONG_DOC_FOLD_MIN_BYTES, extract_deterministic_consolidations,
    fold_long_document_chapters,
};
use super::extract::{
    build_blob_hint, collect_scored_literals, extract_alias_pairs,
    extract_technical_literals_sanitized, is_prohibition_line, score_kernel_line,
    select_top_literals, split_prohibition_and_redirect, strip_line_prefix, trim_field,
};
use super::types::{
    DEFAULT_MAX_BLOB_BYTES, DocKind, DocLifecycle, DocumentInput, ItemBuilder, RedactCounter,
    SessionInput, cap_blob_text_sanitized, collapse_whitespace, infer_space_id, redact_str,
    short_hash12, short_slug, state_atom, truncate_utf8_bytes,
};

fn effective_max_bytes(n: usize) -> usize {
    if n == 0 { DEFAULT_MAX_BLOB_BYTES } else { n }
}

fn clean_opt<'a>(rc: &mut RedactCounter, s: Option<&'a str>) -> Option<Cow<'a, str>> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| rc.cow(v))
}

fn clean_title(rc: &mut RedactCounter, raw: &str) -> String {
    let t = collapse_whitespace(rc.cow(raw).as_ref());
    rc.owned(t)
}

fn make_builder(
    space: String,
    scope: ScopeKey,
    fam: &str,
    ev_ref: String,
    sid: String,
    now_ms: Option<i64>,
) -> ItemBuilder {
    ItemBuilder {
        space,
        scope,
        ev_ref,
        harness: format!("importer:{fam}"),
        sid,
        now_ms,
    }
}

#[must_use]
pub fn distill_document(doc: DocumentInput) -> Option<BulkIngestItem> {
    distill_document_with_options(doc, ConsolidationOptions::default())
}

#[must_use]
pub fn distill_document_with_options(
    doc: DocumentInput,
    opts: ConsolidationOptions,
) -> Option<BulkIngestItem> {
    let mut rc = RedactCounter(0);
    let content_cow = rc.cow(&doc.content);
    let raw_content = content_cow.trim();
    let raw_title = clean_title(&mut rc, &doc.title);
    if raw_content.is_empty() && raw_title.is_empty() {
        return None;
    }
    let (fam, sid) = (rc.cow(&doc.source_family), rc.cow(&doc.source_id));
    let explicit_space = doc.space_id.as_deref().map(|s| rc.cow(s));
    let scope = ScopeKey {
        workspace: rc.opt(doc.scope.workspace),
        repo: rc.opt(doc.scope.repo),
        task: rc.opt(doc.scope.task),
        session: rc.opt(doc.scope.session),
    };
    let tags: Vec<String> = doc.tags.into_iter().map(|t| rc.owned(t)).collect();
    let lifecycle = match doc.lifecycle {
        DocLifecycle::Superseded { replaced_by } => DocLifecycle::Superseded {
            replaced_by: rc.opt(replaced_by),
        },
        other => other,
    };
    let space = infer_space_id(
        explicit_space.as_deref(),
        scope.workspace.as_deref(),
        &raw_title,
        raw_content,
    );
    let max_b = effective_max_bytes(doc.max_blob_bytes);
    let blob_text = if raw_title.is_empty() || raw_content.starts_with(&raw_title) {
        cap_blob_text_sanitized(raw_content, max_b)
    } else {
        cap_blob_text_sanitized(&format!("# {raw_title}\n\n{raw_content}"), max_b)
    };
    let lits = extract_technical_literals_sanitized(&blob_text, 12);
    let ks = doc.doc_kind.as_str();
    let hint = build_blob_hint(
        fam.as_ref(),
        ks,
        &space,
        scope.workspace.as_deref(),
        &raw_title,
        &lits,
    );
    let b = make_builder(
        space,
        scope,
        fam.as_ref(),
        format!("{fam}:{}", trim_field(sid.as_ref(), 96)),
        format!("import:{fam}"),
        doc.created_at_ms,
    );
    let blob = b.blob(BlobKind::TextUtf8, hint, blob_text, rc.0);
    let (witness, status) = match &lifecycle {
        DocLifecycle::Draft => (
            WitnessKind::ModelAssertion,
            Some(BulkAtomStatus::Quarantine),
        ),
        DocLifecycle::Deprecated | DocLifecycle::Archived => {
            (WitnessKind::ToolReceipt, Some(BulkAtomStatus::Tombstone))
        }
        DocLifecycle::Superseded { replaced_by } => (
            WitnessKind::ToolReceipt,
            Some(BulkAtomStatus::Superseded {
                superseded_by: replaced_by.clone(),
            }),
        ),
        DocLifecycle::Active => (
            doc.witness_override.unwrap_or(match doc.doc_kind {
                DocKind::Rule | DocKind::Profile => WitnessKind::PrincipalDirective,
                DocKind::Event | DocKind::Resource | DocKind::Trajectory => {
                    WitnessKind::Corroboration
                }
                _ => WitnessKind::ToolReceipt,
            }),
            None,
        ),
    };
    let tier = norma_core::ingest_policy(witness).0;
    let subj = format!("{fam}:{ks}:{}", short_hash12(&format!("{fam}:{ks}:{sid}")));
    let primary = match doc.doc_kind {
        DocKind::Rule | DocKind::Preference => build_rule_kind(
            &subj,
            &raw_title,
            raw_content,
            doc.doc_kind == DocKind::Rule,
        ),
        DocKind::Skill | DocKind::Experience | DocKind::Case => {
            build_operator_kind(&subj, &raw_title, raw_content, &tags, &lits)
        }
        _ => state_atom(
            subj.clone(),
            "summary",
            Cardinality::Single,
            build_concise_summary(&raw_title, raw_content, &lits, 210),
        ),
    };
    let mut atoms = vec![b.atom(primary, tier, witness, status)];
    if lifecycle == DocLifecycle::Active {
        for (lhs, rhs) in extract_alias_pairs(raw_content, 4) {
            if atoms.len() >= 5 {
                break;
            }
            let k = state_atom(
                format!("alias:{}", short_slug(&lhs, 32)),
                "canonical",
                Cardinality::Set,
                format!("{lhs} = {rhs}"),
            );
            atoms.push(b.atom_ok(k, tier, WitnessKind::ToolReceipt));
        }
        if !matches!(doc.doc_kind, DocKind::Rule | DocKind::Trajectory) {
            for line in raw_content.lines().take(160) {
                if atoms.len() >= 5 {
                    break;
                }
                let t = strip_line_prefix(line);
                if (10..=220).contains(&t.len()) && is_prohibition_line(t) {
                    let (rule, red) = split_prohibition_and_redirect(t);
                    let k = AtomKind::Guard {
                        target: format!("policy:{fam}:{}", short_hash12(t)),
                        polarity: GuardPolarity::Forbid,
                        rule,
                        redirect: Some(red),
                        hard_pin: false,
                    };
                    atoms.push(b.atom_ok(k, EpistemicTier::E2Verified, WitnessKind::ToolReceipt));
                }
            }
        }
        if atoms.len() < 5 && raw_content.len() > 300 && !lits.is_empty() {
            let joined: Vec<&str> = lits.iter().take(6).map(String::as_str).collect();
            let val = format!("{}: {}", trim_field(&raw_title, 48), joined.join(" | "));
            atoms.push(b.atom_ok(
                state_atom(subj.clone(), "refs", Cardinality::Set, val),
                tier,
                WitnessKind::Corroboration,
            ));
        }
    }
    if opts.enabled && matches!(lifecycle, DocLifecycle::Active) {
        let anchor_iso = unix_ms_to_iso_date(doc.created_at_ms.unwrap_or_default());
        let blob_utf8 = String::from_utf8_lossy(&blob.data);
        let cand = DistillCandidateInput {
            event_seq: 0,
            space_id: b.space.clone(),
            scope: b.scope.clone(),
            blob_id: None,
            blob_kind: Some(BlobKind::TextUtf8),
            source_atom_id: None,
            actor_harness: b.harness.clone(),
            session_id: b.sid.clone(),
            anchor_iso_date: anchor_iso.clone(),
            text: blob_utf8.as_ref().to_owned(),
        };
        for draft in extract_deterministic_consolidations(&cand) {
            atoms.push(b.atom_ok(
                state_atom(draft.subject, &draft.slot, draft.cardinality, draft.value),
                tier,
                WitnessKind::Corroboration,
            ));
        }
        if opts.fold_chapters && blob.data.len() >= LONG_DOC_FOLD_MIN_BYTES {
            let doc_key = format!(
                "{}_{}",
                short_slug(fam.as_ref(), 16),
                short_hash12(sid.as_ref())
            );
            for node in
                fold_long_document_chapters(&doc_key, &raw_title, blob_utf8.as_ref(), &anchor_iso)
            {
                atoms.push(b.atom_ok(
                    state_atom(node.subject, &node.slot, Cardinality::Single, node.summary),
                    tier,
                    WitnessKind::Corroboration,
                ));
            }
        }
    }
    Some(BulkIngestItem::DocumentWithAtoms { blob, atoms })
}

#[must_use]
pub fn distill_session(session: SessionInput) -> Option<BulkIngestItem> {
    distill_session_with_options(session, ConsolidationOptions::default())
}

#[must_use]
pub fn distill_session_with_options(
    session: SessionInput,
    opts: ConsolidationOptions,
) -> Option<BulkIngestItem> {
    if session.turns.is_empty() && session.title.trim().is_empty() {
        return None;
    }
    let mut rc = RedactCounter(0);
    let (agent, sid) = (rc.cow(&session.agent_family), rc.cow(&session.session_id));
    let clean_space = session.space_id.as_deref().map(|s| rc.cow(s));
    let clean_ws = clean_opt(&mut rc, session.workspace.as_deref());
    let clean_title = clean_title(&mut rc, &session.title);
    let max_b = effective_max_bytes(session.max_blob_bytes);
    let tail_cap = max_b.max(1024);
    let mut transcript = String::with_capacity(max_b.min(4096));
    if !clean_title.is_empty() {
        let _ = writeln!(transcript, "# Session: {clean_title}");
    }
    if let Some(ref ws) = clean_ws {
        let _ = writeln!(transcript, "workspace: {ws}");
    }
    let _ = writeln!(transcript, "agent_family: {agent} session_id: {sid}\n---");
    let (mut first_intent, mut tail_buf) = (String::new(), String::new());
    let (mut lit_pool, mut seen_lits) = (Vec::new(), BTreeSet::new());
    let (mut anchors, mut seen_anchors) = (Vec::new(), BTreeSet::new());

    for (turn_idx, turn) in session.turns.iter().enumerate() {
        let raw_trimmed = turn.text.trim();
        if raw_trimmed.is_empty() {
            continue;
        }
        let redacted = rc.cow(raw_trimmed);
        let text = redacted.trim();
        if text.is_empty() {
            continue;
        }
        let role = rc.cow(turn.role.trim());
        let tool = clean_opt(&mut rc, turn.tool_name.as_deref());
        let dst = if transcript.len() < tail_cap {
            &mut transcript
        } else {
            &mut tail_buf
        };
        let _ = match tool {
            Some(ref tn) => writeln!(dst, "[{role}:{tn}] {text}"),
            None => writeln!(dst, "[{role}] {text}"),
        };
        if tail_buf.len() > tail_cap.saturating_mul(2) {
            let mut cut = tail_buf.len().saturating_sub(tail_cap);
            while cut < tail_buf.len() && !tail_buf.is_char_boundary(cut) {
                cut = cut.saturating_add(1);
            }
            let start = tail_buf
                .get(cut..)
                .and_then(|s| s.find('\n'))
                .map_or(cut, |p| cut.saturating_add(p).saturating_add(1));
            if start <= tail_buf.len() && tail_buf.is_char_boundary(start) {
                tail_buf.drain(..start);
            }
        }
        let rlow = role.to_ascii_lowercase();
        if first_intent.is_empty()
            && rlow == "user"
            && text.len() >= 6
            && !text.starts_with("<system")
        {
            first_intent = redact_str(&trim_field(text, 120));
        }
        if lit_pool.len() < 96 {
            collect_scored_literals(
                truncate_utf8_bytes(text, 2048),
                &mut lit_pool,
                &mut seen_lits,
                turn_idx.saturating_mul(64),
                6,
            );
        }
        if matches!(rlow.as_str(), "assistant" | "user") && text.len() >= 16 {
            let is_asst = rlow == "assistant";
            let recency = u32::try_from(turn_idx.min(64)).unwrap_or(64) / 2;
            for (li, line) in text.lines().take(32).enumerate() {
                let lt = strip_line_prefix(line);
                let base = score_kernel_line(lt, is_asst);
                if base > 0 {
                    let clean = redact_str(&collapse_whitespace(lt));
                    if !clean.is_empty() && seen_anchors.insert(clean.clone()) {
                        anchors.push((
                            base.saturating_add(recency),
                            turn_idx.saturating_mul(32).saturating_add(li),
                            clean,
                        ));
                    }
                }
            }
        }
    }
    transcript.push_str(&tail_buf);
    let all_lits = select_top_literals(lit_pool, 12);
    anchors.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    anchors.truncate(5);
    anchors.sort_by_key(|a| a.1);
    let capped = cap_blob_text_sanitized(&transcript, max_b);
    let title = if !clean_title.is_empty() {
        clean_title
    } else if !first_intent.is_empty() {
        first_intent.clone()
    } else {
        format!("{agent}:{}", short_hash12(sid.as_ref()))
    };
    let space = infer_space_id(clean_space.as_deref(), clean_ws.as_deref(), &title, &capped);
    let hint = build_blob_hint(
        agent.as_ref(),
        "session",
        &space,
        clean_ws.as_deref(),
        &title,
        &all_lits,
    );
    let sid_t = trim_field(sid.as_ref(), 64);
    let b = make_builder(
        space,
        ScopeKey {
            workspace: clean_ws.as_deref().map(|w| trim_field(w, 96)),
            ..ScopeKey::global()
        },
        agent.as_ref(),
        format!("{agent}:{sid_t}"),
        sid_t,
        session.created_at_ms,
    );
    let blob = b.blob(BlobKind::DiagnosticLog, hint, capped, rc.0);
    let subj = format!(
        "sess:{}:{}",
        short_slug(agent.as_ref(), 16),
        short_hash12(sid.as_ref())
    );
    let (witness, status) = if session.exclude_from_distillation {
        (
            WitnessKind::ModelAssertion,
            Some(BulkAtomStatus::Quarantine),
        )
    } else {
        (WitnessKind::Corroboration, None)
    };
    let tier = norma_core::ingest_policy(witness).0;
    let mut parts = vec![trim_field(&title, 100)];
    if !first_intent.is_empty() && !title.contains(&first_intent) {
        parts.push(format!("intent: {}", trim_field(&first_intent, 64)));
    }
    if !all_lits.is_empty() {
        let refs: Vec<&str> = all_lits.iter().take(6).map(String::as_str).collect();
        parts.push(format!("refs: {}", refs.join(", ")));
    }
    parts.push(format!("turns={}", session.turns.len()));
    let summary = state_atom(
        subj.clone(),
        "summary",
        Cardinality::Single,
        parts.join(" | "),
    );
    let mut atoms = vec![b.atom(summary, tier, witness, status)];
    if !session.exclude_from_distillation {
        for (i, (_, _, hl)) in anchors.into_iter().enumerate() {
            let k = state_atom(subj.clone(), &format!("fact_{i}"), Cardinality::Set, hl);
            atoms.push(b.atom_ok(k, tier, WitnessKind::Corroboration));
        }
        if opts.enabled {
            let anchor_iso = unix_ms_to_iso_date(session.created_at_ms.unwrap_or_default());
            let blob_utf8 = String::from_utf8_lossy(&blob.data);
            let cand = DistillCandidateInput {
                event_seq: 0,
                space_id: b.space.clone(),
                scope: b.scope.clone(),
                blob_id: None,
                blob_kind: Some(BlobKind::TextUtf8),
                source_atom_id: None,
                actor_harness: b.harness.clone(),
                session_id: b.sid.clone(),
                anchor_iso_date: anchor_iso,
                text: blob_utf8.into_owned(),
            };
            for draft in extract_deterministic_consolidations(&cand) {
                atoms.push(b.atom_ok(
                    state_atom(draft.subject, &draft.slot, draft.cardinality, draft.value),
                    tier,
                    WitnessKind::Corroboration,
                ));
            }
        }
    }
    Some(BulkIngestItem::DocumentWithAtoms { blob, atoms })
}
