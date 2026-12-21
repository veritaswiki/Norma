use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use norma_core::{JsonValue, RedactMode, Redactor, json_obj};

const SECRET_PREFIX: &str = "@secret:";
pub const RULE_UNRESOLVED_SECRET_PLACEHOLDER: &str = "UNRESOLVED_SECRET_PLACEHOLDER";

#[derive(Default)]
pub struct ServerMetrics {
    pub requests_total: AtomicU64,
    pub active_in_flight: AtomicU64,
    pub space_denied_total: AtomicU64,
    pub redaction_firewall_hits_total: AtomicU64,
}

impl ServerMetrics {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn snapshot(&self) -> JsonValue {
        json_obj!({
            "requests_total": (self.requests_total.load(Ordering::Relaxed)),
            "active_in_flight": (self.active_in_flight.load(Ordering::Relaxed)),
            "space_denied_total": (self.space_denied_total.load(Ordering::Relaxed)),
            "redaction_firewall_hits_total": (self.redaction_firewall_hits_total.load(Ordering::Relaxed))
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngressScanReport {
    pub rule_ids: Vec<String>,
    pub hit_count: usize,
}

impl IngressScanReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.hit_count == 0
    }

    fn add(&mut self, rule_id: String, count: usize) {
        self.hit_count = self.hit_count.saturating_add(count);
        if !self.rule_ids.contains(&rule_id) {
            self.rule_ids.push(rule_id);
        }
    }
}

#[must_use]
pub fn contains_unresolved_secret_placeholder(mut rest: &str) -> bool {
    while let Some(pos) = rest.find(SECRET_PREFIX) {
        let Some(after) = rest.get(pos + SECRET_PREFIX.len()..) else {
            break;
        };
        if after
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return true;
        }
        rest = after;
    }
    false
}

fn redact_secret_placeholders(input: &str) -> Cow<'_, str> {
    if !contains_unresolved_secret_placeholder(input) {
        return Cow::Borrowed(input);
    }
    let (mut out, mut cur) = (String::with_capacity(input.len()), 0usize);
    while let Some(rel) = input.get(cur..).and_then(|s| s.find(SECRET_PREFIX)) {
        let start = cur + rel;
        out.push_str(input.get(cur..start).unwrap_or(""));
        let ns = start + SECRET_PREFIX.len();
        let nlen = input.get(ns..).map_or(0, |t| {
            t.bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                .count()
        });
        out.push_str(if nlen > 0 {
            "[REDACTED:UNRESOLVED_SECRET_PLACEHOLDER]"
        } else {
            SECRET_PREFIX
        });
        cur = ns + nlen;
    }
    out.push_str(input.get(cur..).unwrap_or(""));
    Cow::Owned(out)
}

pub fn inspect_ingress_text(
    field: &str,
    input: &str,
    strict: bool,
) -> Result<(String, IngressScanReport), String> {
    if input.is_empty() {
        return Ok((String::new(), IngressScanReport::default()));
    }
    let mut rep = IngressScanReport::default();
    if contains_unresolved_secret_placeholder(input) {
        if strict {
            return Err(RULE_UNRESOLVED_SECRET_PLACEHOLDER.into());
        }
        rep.add(RULE_UNRESOLVED_SECRET_PLACEHOLDER.into(), 1);
    }
    let pre = redact_secret_placeholders(input);
    let mode = if strict {
        RedactMode::StrictReject
    } else {
        RedactMode::Redact
    };
    match Redactor::global().scan_and_redact(field, pre.as_ref(), mode) {
        Ok(o) => {
            o.hits.into_iter().for_each(|h| rep.add(h.rule_id, h.count));
            Ok((o.sanitized, rep))
        }
        Err(norma_core::RedactError::SecretRejected { rule_id, .. }) => Err(rule_id),
    }
}

pub fn inspect_ingress_json_value(
    value: &mut JsonValue,
    strict: bool,
) -> Result<IngressScanReport, String> {
    let mut rep = IngressScanReport::default();
    walk_ingress("payload", value, strict, &mut rep)?;
    Ok(rep)
}

fn walk_ingress(
    field: &str,
    value: &mut JsonValue,
    strict: bool,
    acc: &mut IngressScanReport,
) -> Result<(), String> {
    match value {
        JsonValue::String(s) if !s.is_empty() => {
            let (clean, rep) = inspect_ingress_text(field, s, strict)?;
            if !rep.is_clean() {
                *s = clean;
                acc.hit_count = acc.hit_count.saturating_add(rep.hit_count);
                rep.rule_ids.into_iter().for_each(|r| acc.add(r, 0));
            }
            Ok(())
        }
        JsonValue::Array(xs) => xs
            .iter_mut()
            .try_for_each(|v| walk_ingress(field, v, strict, acc)),
        JsonValue::Object(m) => m
            .iter_mut()
            .try_for_each(|(k, v)| walk_ingress(k, v, strict, acc)),
        _ => Ok(()),
    }
}

fn log_audit(
    m: Option<&ServerMetrics>,
    key_id: &str,
    space_id: &str,
    dir: &str,
    act: &str,
    rules: &[String],
    hits: usize,
) {
    let delta = u64::try_from(hits.max(1)).unwrap_or(1);
    if let Some(m) = m {
        m.redaction_firewall_hits_total
            .fetch_add(delta, Ordering::Relaxed);
    }
    let safe_key = Redactor::global().redact_text(key_id);
    let safe_space = Redactor::global().redact_text(space_id);
    let rules_joined = rules.join(",");
    eprintln!(
        "WARN redaction_firewall key_id={safe_key} space_id={safe_space} direction={dir} action={act} rules=[{rules_joined}] hits={delta} msg=\"norma redaction firewall triggered (zero plaintext logged)\""
    );
}

pub(crate) fn audit_ingress<T>(
    res: Result<(T, IngressScanReport), String>,
    m: Option<&ServerMetrics>,
    key_id: &str,
    sp: &str,
) -> Result<(T, bool), String> {
    match res {
        Ok((val, rep)) => {
            let dirty = !rep.is_clean();
            if dirty {
                log_audit(
                    m,
                    key_id,
                    sp,
                    "ingress",
                    "redacted",
                    &rep.rule_ids,
                    rep.hit_count,
                );
            }
            Ok((val, dirty))
        }
        Err(rid) => {
            log_audit(
                m,
                key_id,
                sp,
                "ingress",
                "rejected",
                std::slice::from_ref(&rid),
                1,
            );
            Err(rid)
        }
    }
}

#[must_use]
pub fn scrub_text_unified(input: &str) -> Cow<'_, str> {
    match redact_secret_placeholders(input) {
        Cow::Borrowed(s) => Redactor::global().redact_cow(s),
        Cow::Owned(s) => match Redactor::global().redact_cow(&s) {
            Cow::Borrowed(_) => Cow::Owned(s),
            Cow::Owned(clean) => Cow::Owned(clean),
        },
    }
}

pub(crate) fn scrub_egress_json(
    value: &mut JsonValue,
    metrics: Option<&ServerMetrics>,
    key_id: &str,
    scope: &str,
) {
    let mut rep = IngressScanReport::default();
    if walk_ingress("mcp_egress", value, false, &mut rep).is_ok() && !rep.is_clean() {
        log_audit(
            metrics,
            key_id,
            scope,
            "egress",
            "redacted",
            &rep.rule_ids,
            rep.hit_count,
        );
    }
}
