use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::budget::{TokenCounter, estimate_tokens};
use crate::redact::{RedactError, RedactHit, RedactMode, Redactor};
use crate::types::{
    Atom, AtomKind, AtomValue, BlobMeta, Cardinality, GuardPolarity, truncate_utf8_chars,
};

pub const WIRE_FORMAT: &str = "NORM/1";
pub const WIRE_PREFIX_HEADER_PREFIX: &str = "=== NORM/1 prefix_hash=";

fn push_quoted(out: &mut String, s: &str) {
    if !s.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\') {
        out.push('"');
        out.push_str(s);
        out.push('"');
        return;
    }
    crate::json::write_json_escaped_str(out, s);
}

fn push_joined<T>(
    out: &mut String,
    it: impl IntoIterator<Item = T>,
    sep: &str,
    mut f: impl FnMut(&mut String, T),
) {
    for (i, item) in it.into_iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        f(out, item);
    }
}

fn short_blob_id(id: &str) -> &str {
    id.strip_prefix("b3:").map_or_else(
        || truncate_utf8_chars(id, 12),
        |r| id.get(..3 + truncate_utf8_chars(r, 12).len()).unwrap_or(id),
    )
}

fn push_atom_value(out: &mut String, val: &AtomValue) {
    match val {
        AtomValue::Int(n) => _ = write!(out, "{n}"),
        AtomValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        AtomValue::Sym(s) => out.push_str(s),
        AtomValue::Literal(s) => push_quoted(out, s),
        AtomValue::BlobRef(id) => _ = write!(out, "@blob:{}", short_blob_id(id)),
        AtomValue::Tuple(items) => {
            out.push('(');
            push_joined(out, items, ", ", push_atom_value);
            out.push(')');
        }
    }
}

pub fn format_atom_clause(atom: &Atom) -> String {
    let (id8, tier) = (atom.short_id(), atom.tier.short_tag());
    let mut out = String::with_capacity(96);
    match &atom.kind {
        AtomKind::State {
            subject: s,
            slot,
            cardinality: c,
            value: v,
        } => {
            let op = if *c == Cardinality::Single { "=" } else { "+=" };
            let _ = write!(out, "[{id8} {tier}] {s}.{slot} {op} ");
            push_atom_value(&mut out, v);
        }
        AtomKind::Guard {
            target: t,
            polarity: p,
            rule: r,
            redirect,
            ..
        } => {
            let _ = write!(out, "[{id8} {tier} {}] {t} :: {r}", p.directive_tag());
            if let Some(u) = redirect
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| (*p == GuardPolarity::Forbid).then_some("follow_approved_alternative"))
            {
                out.push_str(" => USE ");
                push_quoted(&mut out, u);
            }
        }
        AtomKind::Operator {
            domain: d,
            match_terms: mt,
            steps,
            postcondition: post,
        } => {
            let _ = write!(out, "[{id8} {tier}] WHEN {d}(");
            push_joined(&mut out, mt, ", ", |b, t| push_quoted(b, t));
            out.push_str(") -> DO [");
            push_joined(&mut out, steps, ", ", |b, st| {
                push_quoted(b, &st.cmd);
                if let Some(exp) = &st.expect {
                    b.push_str(" -> ");
                    push_quoted(b, exp);
                }
            });
            out.push_str("] => EXPECT ");
            push_quoted(&mut out, post);
        }
    }
    out
}

pub fn format_conflict_clause(slot_label: &str, entries: &[&Atom]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|a| (a.origin_seq, a.atom_id.as_str()));
    let mut out = String::with_capacity(128);
    let _ = write!(out, "[!CONFLICT slot={slot_label}] ");
    push_joined(&mut out, sorted, " | ", |b, a| {
        let _ = write!(b, "{}=", a.short_id());
        match &a.kind {
            AtomKind::State { value, .. } => push_atom_value(b, value),
            AtomKind::Guard { polarity, rule, .. } => {
                _ = write!(b, "{}:{rule}", polarity.directive_tag())
            }
            AtomKind::Operator { postcondition, .. } => push_quoted(b, postcondition),
        }
        let _ = write!(b, "@seq{}", a.origin_seq);
    });
    out.push_str(" => PROBE_REQUIRED");
    out
}

pub fn format_blob_handle(blob: &BlobMeta) -> String {
    let mut out = String::with_capacity(96);
    let _ = write!(
        out,
        "@blob:{} kind={} bytes={} tok={} hint=",
        short_blob_id(&blob.blob_id),
        blob.kind.wire_tag(),
        blob.byte_len,
        blob.est_tokens
    );
    push_quoted(&mut out, &blob.hint);
    out
}

pub fn slot_label_for_atom(atom: &Atom) -> Cow<'_, str> {
    match &atom.kind {
        AtomKind::State { subject, slot, .. } => Cow::Owned(format!("{subject}.{slot}")),
        AtomKind::Guard { target, .. } => Cow::Borrowed(target.as_str()),
        AtomKind::Operator { domain, .. } => Cow::Borrowed(domain.as_str()),
    }
}

fn atom_handle(atom: &Atom, tok: u32) -> String {
    let mut out = String::with_capacity(64);
    let _ = write!(
        out,
        "@atom:{} kind={} slot=",
        atom.short_id(),
        atom.kind.kind_tag()
    );
    match &atom.kind {
        AtomKind::State { subject, slot, .. } => {
            out.push_str(subject);
            out.push('.');
            out.push_str(slot);
        }
        AtomKind::Guard { target, .. } => out.push_str(target),
        AtomKind::Operator { domain, .. } => out.push_str(domain),
    }
    let _ = write!(out, " tok={tok}");
    out
}

pub fn format_atom_handle(atom: &Atom) -> String {
    let tok = u32::from(atom.token_len);
    atom_handle(
        atom,
        if tok > 0 {
            tok
        } else {
            estimate_tokens(&format_atom_clause(atom))
        },
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreformattedAtomMeta {
    pub clause: String,
    pub clause_counter: TokenCounter,
    pub clause_tokens: u16,
    pub handle: String,
    pub handle_counter: TokenCounter,
    pub handle_tokens: u16,
}

fn build_preformatted_meta(
    clause: String,
    clause_counter: TokenCounter,
    handle: String,
    handle_counter: TokenCounter,
) -> PreformattedAtomMeta {
    let clause_tok = clause_counter.tokens().max(1);
    PreformattedAtomMeta {
        clause,
        clause_counter,
        clause_tokens: u16::try_from(clause_tok).unwrap_or(u16::MAX),
        handle,
        handle_tokens: u16::try_from(handle_counter.tokens().max(1)).unwrap_or(u16::MAX),
        handle_counter,
    }
}

#[must_use]
pub fn format_atom_meta_already_redacted(atom: &Atom) -> PreformattedAtomMeta {
    let clause = format_atom_clause(atom);
    let clause_counter = TokenCounter::of(&clause);
    let disp = if atom.token_len > 0 {
        u32::from(atom.token_len)
    } else {
        clause_counter.tokens().max(1)
    };
    let handle = atom_handle(atom, disp);
    let handle_counter = TokenCounter::of(&handle);
    build_preformatted_meta(clause, clause_counter, handle, handle_counter)
}

fn redact_and_count(raw: String, r: &Redactor) -> (String, TokenCounter, bool) {
    let (line, clean) = match r.redact_cow(&raw) {
        Cow::Borrowed(_) => (raw, true),
        Cow::Owned(san) => (san, false),
    };
    let counter = TokenCounter::of(&line);
    (line, counter, clean)
}

pub fn format_pre_redacted_atom(atom: &Atom, r: &Redactor) -> PreformattedAtomMeta {
    let (clause, clause_counter, clean) = redact_and_count(format_atom_clause(atom), r);
    let disp = if atom.token_len > 0 {
        u32::from(atom.token_len)
    } else {
        clause_counter.tokens().max(1)
    };
    let raw_handle = atom_handle(atom, disp);
    let (handle, handle_counter) = if clean {
        let hc = TokenCounter::of(&raw_handle);
        (raw_handle, hc)
    } else {
        let (h, hc, _) = redact_and_count(raw_handle, r);
        (h, hc)
    };
    build_preformatted_meta(clause, clause_counter, handle, handle_counter)
}

pub fn format_pre_redacted_blob_handle(blob: &BlobMeta, r: &Redactor) -> (String, TokenCounter) {
    let (line, counter, _) = redact_and_count(format_blob_handle(blob), r);
    (line, counter)
}

fn redact_val(
    v: &mut AtomValue,
    f: &mut impl FnMut(&str, &mut String) -> Result<(), RedactError>,
) -> Result<(), RedactError> {
    match v {
        AtomValue::Sym(s) => f("state.value.sym", s),
        AtomValue::Literal(s) => f("state.value.literal", s),
        AtomValue::BlobRef(b) => f("state.value.blob_ref", b),
        AtomValue::Tuple(items) => items.iter_mut().try_for_each(|i| redact_val(i, f)),
        AtomValue::Int(_) | AtomValue::Bool(_) => Ok(()),
    }
}

pub fn redact_atom_kind(
    kind: &AtomKind,
    r: &Redactor,
    mode: RedactMode,
) -> Result<(AtomKind, Vec<RedactHit>), RedactError> {
    let mut totals: BTreeMap<String, usize> = BTreeMap::new();
    let mut clean = |field: &str, text: &mut String| -> Result<(), RedactError> {
        if mode == RedactMode::Redact && !r.contains_secret(text) {
            return Ok(());
        }
        let out = r.scan_and_redact(field, text, mode)?;
        if !out.hits.is_empty() {
            out.hits
                .into_iter()
                .for_each(|h| *totals.entry(h.rule_id).or_insert(0) += h.count);
            *text = out.sanitized;
        }
        Ok(())
    };
    let mut out = kind.clone();
    match &mut out {
        AtomKind::State {
            subject,
            slot,
            value,
            ..
        } => {
            clean("state.subject", subject)?;
            clean("state.slot", slot)?;
            redact_val(value, &mut clean)?;
        }
        AtomKind::Operator {
            domain,
            match_terms,
            steps,
            postcondition,
        } => {
            clean("operator.domain", domain)?;
            match_terms
                .iter_mut()
                .try_for_each(|t| clean("operator.match_term", t))?;
            steps.iter_mut().try_for_each(|st| {
                clean("operator.step.cmd", &mut st.cmd)?;
                st.expect
                    .as_mut()
                    .map_or(Ok(()), |e| clean("operator.step.expect", e))
            })?;
            clean("operator.postcondition", postcondition)?;
        }
        AtomKind::Guard {
            target,
            rule,
            redirect,
            ..
        } => {
            clean("guard.target", target)?;
            clean("guard.rule", rule)?;
            redirect
                .as_mut()
                .map_or(Ok(()), |x| clean("guard.redirect", x))?;
        }
    }
    let hits = totals
        .into_iter()
        .map(|(rule_id, count)| RedactHit { rule_id, count })
        .collect();
    Ok((out, hits))
}
