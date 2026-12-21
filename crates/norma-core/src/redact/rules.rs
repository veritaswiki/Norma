use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::RegexSet;

use crate::entropy::{has_high_entropy_spans, is_benign_token, is_redaction_sentinel};

use super::prefilter::may_contain_candidate_secret;
pub(super) use super::specs::SpanMatch;
use super::specs::{
    CompiledRule, RedactError, RedactHit, RedactMode, RedactOutcome, RuleKind, compile_rules,
};
pub(super) use super::validators::resolve_non_overlapping;
use super::validators::{
    collect_cookie_secret_spans, entropy_spans, has_mixed_secret_chars,
    has_short_secret_complexity, has_trailing_token_boundary, is_benign_kv_key,
    is_benign_tech_term, is_explicit_placeholder, is_followed_by_kv_sep, is_redactable_email,
    is_redactable_kv_value, is_standalone_bearer_secret, is_valid_basic_auth_base64,
    is_valid_cn_id, is_valid_payment_card, is_valid_us_ssn, kv_capture, replace_spans,
    starts_with_ci, starts_with_english_kv_assignment,
};

pub struct Redactor {
    set: RegexSet,
    rules: Vec<CompiledRule>,
}

static GLOBAL_REDACTOR: OnceLock<Redactor> = OnceLock::new();

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}

impl Redactor {
    pub fn new() -> Self {
        let (set, rules) = compile_rules();
        Self { set, rules }
    }

    pub fn global() -> &'static Self {
        GLOBAL_REDACTOR.get_or_init(Self::new)
    }

    fn find_l12(&self, input: &str) -> Vec<SpanMatch> {
        if self.set.is_match(input) {
            self.find_l12_spans_after_match(input)
        } else {
            Vec::new()
        }
    }

    pub fn redact_cow<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if !may_contain_candidate_secret(input) {
            return Cow::Borrowed(input);
        }
        let l12 = self.find_l12(input);
        if l12.is_empty() {
            if !has_high_entropy_spans(input) {
                return Cow::Borrowed(input);
            }
            return Cow::Owned(replace_spans(input, &entropy_spans(input), None));
        }
        Cow::Owned(self.apply_redaction(input, &l12).sanitized)
    }

    pub fn scan_and_redact(
        &self,
        field: &str,
        input: &str,
        mode: RedactMode,
    ) -> Result<RedactOutcome, RedactError> {
        if !may_contain_candidate_secret(input) {
            return Ok(RedactOutcome {
                sanitized: input.to_owned(),
                hits: Vec::new(),
            });
        }
        let l12 = self.find_l12(input);
        if mode == RedactMode::StrictReject {
            if let Some(rule_id) = l12
                .first()
                .map(|s| s.rule_id)
                .or_else(|| has_high_entropy_spans(input).then_some("HIGH_ENTROPY"))
            {
                return Err(RedactError::SecretRejected {
                    rule_id: rule_id.to_owned(),
                    field: field.to_owned(),
                });
            }
            return Ok(RedactOutcome {
                sanitized: input.to_owned(),
                hits: Vec::new(),
            });
        }
        if l12.is_empty() && !has_high_entropy_spans(input) {
            return Ok(RedactOutcome {
                sanitized: input.to_owned(),
                hits: Vec::new(),
            });
        }
        Ok(self.apply_redaction(input, &l12))
    }

    pub fn redact_text(&self, input: &str) -> String {
        self.redact_cow(input).into_owned()
    }

    pub fn contains_secret(&self, input: &str) -> bool {
        may_contain_candidate_secret(input)
            && (!self.find_l12(input).is_empty() || has_high_entropy_spans(input))
    }

    pub fn self_test(&self) -> Result<(), String> {
        let aws = ["AKIA", "IOSFODNN7EXAMPLE"].concat();
        let cjk = ["密钥", "AKIA", "IOSFODNN7EXAMPLE"].concat();
        let pem = [
            "-----BEGIN ",
            "RSA PRIVATE KEY-----\n",
            "MIIEpAIBAAKCAQEA7VZn4k9xQ2mP5rT8vW1yB3nC6dF0hJ2lK4mN7pQ9rS1tU3vW\n",
            "-----END ",
            "RSA PRIVATE KEY-----",
        ]
        .concat();
        let ent = ["kJ8mP2qR5sT9vW1x", "Y4zA7bC0dE3fG6hI"].concat();
        for (input, want, leak, label) in [
            (
                aws.as_str(),
                "[REDACTED:AWS_ACCESS_KEY]",
                aws.as_str(),
                "AWS",
            ),
            (
                cjk.as_str(),
                "密钥[REDACTED:AWS_ACCESS_KEY]",
                aws.as_str(),
                "CJK-adjacent AWS",
            ),
            (
                pem.as_str(),
                "[REDACTED:PEM_PRIVATE_KEY]",
                "MIIEpAIBAAKCAQEA",
                "PEM",
            ),
            (
                ent.as_str(),
                "[REDACTED:HIGH_ENTROPY]",
                ent.as_str(),
                "entropy",
            ),
        ] {
            let out = self.redact_text(input);
            if out != want || out.contains(leak) {
                return Err(format!("{label} canary redaction failed: {out}"));
            }
        }
        if !matches!(
            self.scan_and_redact("self_test", &aws, RedactMode::StrictReject),
            Err(RedactError::SecretRejected { ref rule_id, .. }) if rule_id == "AWS_ACCESS_KEY"
        ) {
            return Err("StrictReject did not reject AWS canary with AWS_ACCESS_KEY".to_owned());
        }
        let sentinel = "[REDACTED:AWS_ACCESS_KEY]";
        if self.contains_secret(sentinel) || !matches!(self.redact_cow(sentinel), Cow::Borrowed(_))
        {
            return Err("redaction output is not idempotent".to_owned());
        }
        let benign = "remote=git@github.com:example/norma.git ts_us=1733285850123456 ref=git:a1b2c3d4e5f6a7b8 digest=sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 ulid=01ARZ3NDEKTSV4RRFFQ69G5FAV path=/srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs";
        let out = self
            .scan_and_redact("self_test", benign, RedactMode::Redact)
            .map_err(|e| format!("benign self_test failed: {e}"))?;
        if out.sanitized != benign || !out.hits.is_empty() {
            return Err(format!(
                "benign developer text triggered false positive: {:?}",
                out.hits
            ));
        }
        if !matches!(self.redact_cow(benign), Cow::Borrowed(_)) {
            return Err(
                "benign developer text did not take zero-alloc Cow::Borrowed path".to_owned(),
            );
        }
        Ok(())
    }

    fn find_l12_spans_after_match(&self, input: &str) -> Vec<SpanMatch> {
        let matched = self.set.matches(input);
        if !matched.matched_any() {
            return Vec::new();
        }
        let bytes = input.as_bytes();
        let mut raw = Vec::new();
        let push = |out: &mut Vec<SpanMatch>, start: usize, end: usize, rule: &CompiledRule| {
            out.push(SpanMatch {
                start,
                end,
                priority: rule.priority,
                rule_id: rule.rule_id,
            });
        };

        for idx in matched.iter() {
            let Some(rule) = self.rules.get(idx) else {
                continue;
            };
            match rule.kind {
                RuleKind::Direct
                | RuleKind::TrailingBoundary
                | RuleKind::AlibabaKey
                | RuleKind::OpenAiKey
                | RuleKind::TelegramToken
                | RuleKind::PypiToken
                | RuleKind::CloudflareToken
                | RuleKind::PaymentCard
                | RuleKind::UsSsn
                | RuleKind::CnId
                | RuleKind::Email => {
                    for m in rule.regex.find_iter(input) {
                        let s = m.as_str();
                        let ok = match rule.kind {
                            RuleKind::Direct => true,
                            RuleKind::TrailingBoundary => {
                                has_trailing_token_boundary(bytes, m.end())
                            }
                            RuleKind::AlibabaKey => s.get(4..).is_some_and(|x| {
                                x.bytes()
                                    .any(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
                            }),
                            RuleKind::OpenAiKey => {
                                has_trailing_token_boundary(bytes, m.end())
                                    && ([
                                        "sk-proj-",
                                        "sk-ant-",
                                        "sk-svcacct-",
                                        "sk-admin-",
                                        "sk-none-",
                                    ]
                                    .iter()
                                    .any(|p| s.starts_with(p))
                                        || s.get(3..).is_some_and(has_mixed_secret_chars))
                            }
                            RuleKind::TelegramToken => {
                                has_trailing_token_boundary(bytes, m.end())
                                    && s.split_once(':').is_some_and(|(_, p)| !is_benign_token(p))
                            }
                            RuleKind::PypiToken => {
                                has_trailing_token_boundary(bytes, m.end())
                                    && s.get(5..).is_some_and(has_mixed_secret_chars)
                            }
                            RuleKind::CloudflareToken => {
                                has_trailing_token_boundary(bytes, m.end())
                                    && if let Some(rest) = s.strip_prefix("v1.0-") {
                                        rest.split_once('-')
                                            .is_some_and(|(a, b)| a.len() == 24 && b.len() >= 64)
                                    } else if s.starts_with("cfat_") || s.starts_with("cfut_") {
                                        true
                                    } else if let Some(rest) = s.strip_prefix("cf_") {
                                        rest.len() >= 24
                                            && has_mixed_secret_chars(rest)
                                            && !is_benign_token(s)
                                    } else {
                                        false
                                    }
                            }
                            RuleKind::PaymentCard => {
                                is_valid_payment_card(bytes, m.start(), m.end())
                            }
                            RuleKind::UsSsn => is_valid_us_ssn(bytes, m.start(), m.end()),
                            RuleKind::CnId => is_valid_cn_id(s),
                            RuleKind::Email => is_redactable_email(input, m.start(), m.end()),
                            _ => false,
                        };
                        if ok {
                            push(&mut raw, m.start(), m.end(), rule);
                        }
                    }
                }
                RuleKind::CredentialUri => {
                    for c in rule.regex.captures_iter(input) {
                        if let (Some(full), Some(pass)) = (c.get(0), c.get(1)) {
                            let p = pass.as_str();
                            if !(p.starts_with("[REDACTED:")
                                || p.starts_with(['$', '<'])
                                || p.starts_with("{{")
                                || is_explicit_placeholder(p))
                            {
                                push(&mut raw, full.start(), full.end(), rule);
                            }
                        }
                    }
                }
                RuleKind::AuthHeader => {
                    for c in rule.regex.captures_iter(input) {
                        let (Some(cred), Some(tok)) = (c.get(1), c.get(2)) else {
                            continue;
                        };
                        let t = tok.as_str();
                        if t.starts_with("[REDACTED:")
                            || is_redaction_sentinel(t)
                            || t.starts_with(['$', '<'])
                            || t.starts_with("{{")
                            || t.starts_with("%{")
                            || t.bytes().all(|b| b == b'*')
                            || starts_with_ci(t, "http://")
                            || starts_with_ci(t, "https://")
                            || bytes.get(cred.end()) == Some(&b'(')
                            || (t.len() < 8 && !has_short_secret_complexity(t))
                        {
                            continue;
                        }
                        let sep = input.get(cred.start()..tok.start()).unwrap_or_default();
                        let crossed = sep.contains(['\n', '\r'])
                            || sep.contains("\\n")
                            || sep.contains("\\r");
                        if crossed {
                            let folded = sep.ends_with([' ', '\t']);
                            if t.ends_with(':') || (!folded && t.len() < 16 && is_benign_token(t)) {
                                continue;
                            }
                        }
                        push(&mut raw, cred.start(), cred.end(), rule);
                    }
                }
                RuleKind::StandaloneAuth => {
                    for c in rule.regex.captures_iter(input) {
                        let (Some(cred), Some(tok)) = (c.get(1), c.get(2)) else {
                            continue;
                        };
                        if !has_trailing_token_boundary(bytes, cred.end())
                            || bytes.get(cred.end()) == Some(&b'(')
                        {
                            continue;
                        }
                        let ok = if starts_with_ci(cred.as_str(), "Bearer") {
                            is_standalone_bearer_secret(tok.as_str())
                        } else {
                            is_valid_basic_auth_base64(tok.as_str())
                        };
                        if ok {
                            push(&mut raw, cred.start(), cred.end(), rule);
                        }
                    }
                }
                RuleKind::CookieHeader => {
                    for c in rule.regex.captures_iter(input) {
                        if let Some(v) = c.get(1) {
                            collect_cookie_secret_spans(
                                v.as_str(),
                                v.start(),
                                rule.priority,
                                rule.rule_id,
                                &mut raw,
                            );
                        }
                    }
                }
                RuleKind::GenericKv => {
                    let is_id = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
                    let mut pos = 0_usize;
                    while pos < input.len() {
                        let Some(caps) = rule.regex.captures_at(input, pos) else {
                            break;
                        };
                        let Some(full) = caps.get(0) else {
                            break;
                        };
                        let kw = full.start();
                        let mut k_start = kw;
                        while k_start > 0 && bytes.get(k_start - 1).is_some_and(|&b| is_id(b)) {
                            k_start -= 1;
                        }
                        let mut k_end = kw;
                        while k_end < full.end() && bytes.get(k_end).is_some_and(|&b| is_id(b)) {
                            k_end += 1;
                        }
                        let next_rej = if k_end > pos && full.end().saturating_sub(k_end) <= 256 {
                            k_end
                        } else {
                            full.end()
                        };
                        let (has_sep, quoted, val) = kv_capture(&caps);
                        let ok = (kw == 0
                            || !bytes.get(kw - 1).is_some_and(u8::is_ascii_alphanumeric))
                            && !input.get(k_start..k_end).is_some_and(is_benign_kv_key)
                            && val.is_some_and(|v| {
                                let s = v.as_str();
                                (has_sep
                                    || ((!quoted && !starts_with_english_kv_assignment(s))
                                        || (quoted && !is_followed_by_kv_sep(bytes, full.end()))))
                                    && is_redactable_kv_value(s, has_sep)
                            });
                        if let Some(v) = val.filter(|_| ok) {
                            push(&mut raw, v.start(), v.end(), rule);
                            pos = full.end();
                        } else {
                            pos = next_rej;
                        }
                    }
                }
                RuleKind::ChineseKv => {
                    for caps in rule.regex.captures_iter(input) {
                        let (has_sep, quoted, Some(v)) = kv_capture(&caps) else {
                            continue;
                        };
                        let s = v.as_str();
                        if s.is_ascii()
                            && (has_sep || quoted || !starts_with_english_kv_assignment(s))
                            && is_redactable_kv_value(s, has_sep)
                            && (has_sep || !is_benign_tech_term(s))
                        {
                            push(&mut raw, v.start(), v.end(), rule);
                        }
                    }
                }
            }
        }
        resolve_non_overlapping(raw)
    }

    fn apply_redaction(&self, input: &str, l12_spans: &[SpanMatch]) -> RedactOutcome {
        let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut cur = if l12_spans.is_empty() {
            input.to_owned()
        } else {
            let mut s = replace_spans(input, l12_spans, Some(&mut counts));
            for _ in 0..3 {
                let next = self.find_l12_spans_after_match(&s);
                if next.is_empty() {
                    break;
                }
                let out = replace_spans(&s, &next, Some(&mut counts));
                if out == s {
                    break;
                }
                s = out;
            }
            s
        };
        let l3 = entropy_spans(&cur);
        if !l3.is_empty() {
            cur = replace_spans(&cur, &l3, Some(&mut counts));
        }
        let hits = counts
            .into_iter()
            .map(|(rule_id, count)| RedactHit {
                rule_id: rule_id.to_owned(),
                count,
            })
            .collect();
        RedactOutcome {
            sanitized: cur,
            hits,
        }
    }
}
