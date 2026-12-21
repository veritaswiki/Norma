use std::borrow::Cow;

use norma_core::{
    Atom, AtomKind, AtomValue, CreditStats, EpistemicTier, GuardPolarity, LifecycleState,
    MAX_OPERATOR_STEPS, RedactMode, Redactor, ScopeKey, estimate_tokens, format_atom_clause,
    redact_atom_kind,
};

use super::super::types::{
    MAX_HINT_BYTES, TARGET_ATOM_TOKENS, collapse_whitespace, truncate_utf8_bytes,
};
use super::is_sentinel;

fn cap_str(s: &mut String, max: Option<usize>, fallback: &str) {
    *s = ensure_non_empty(
        truncate_utf8_bytes(s, max.unwrap_or(s.len() * 3 / 4)),
        fallback,
    );
}

#[must_use]
pub fn fit_atom_kind_to_budget(kind: AtomKind, tier: EpistemicTier) -> AtomKind {
    let mut kind =
        redact_atom_kind(&kind, Redactor::global(), RedactMode::Redact).map_or(kind, |(k, _)| k);
    for step in 0..12 {
        if measure_kind_tokens(&kind, tier) <= TARGET_ATOM_TOKENS {
            return kind;
        }
        let (first, last) = (step == 0, step == 11);
        let pick = |a, b| first.then_some(a).or_else(|| last.then_some(b));
        match &mut kind {
            AtomKind::State {
                subject: s,
                slot: sl,
                value: v,
                ..
            } => {
                if first {
                    (*s, *sl) = (trim_field(s, 48), trim_field(sl, 32));
                }
                let AtomValue::Literal(lit) = v else { break };
                *lit =
                    truncate_utf8_bytes(lit, pick(280, 24).unwrap_or((lit.len() * 3 / 4).max(16)))
                        .into();
            }
            AtomKind::Guard {
                target: t,
                polarity: pol,
                rule,
                redirect,
                ..
            } => {
                if first {
                    *t = trim_field(t, 48);
                    if *pol == GuardPolarity::Forbid
                        && redirect.as_deref().is_none_or(|r| r.trim().is_empty())
                    {
                        *redirect = Some("follow active policy".into());
                    }
                }
                cap_str(rule, pick(180, 48), "policy");
                if let Some(r) = redirect {
                    cap_str(r, pick(100, 36), "use_active");
                }
            }
            AtomKind::Operator {
                domain: d,
                match_terms: mt,
                steps,
                postcondition: post,
            } => {
                if first {
                    *d = trim_field(d, 40);
                    mt.truncate(4);
                    mt.iter_mut().for_each(|t| *t = trim_field(t, 28));
                    steps.truncate(MAX_OPERATOR_STEPS.min(3));
                    steps.iter_mut().for_each(|st| {
                        st.cmd = trim_field(&st.cmd, 60);
                        st.expect = st.expect.as_deref().map(|e| trim_field(e, 32));
                    });
                    *post = ensure_non_empty(&trim_field(post, 64), "ok");
                } else if last {
                    mt.truncate(2);
                    steps.truncate(1);
                    cap_str(post, Some(32), "ok");
                } else if steps.len() > 1 {
                    steps.pop();
                } else if mt.len() > 2 {
                    mt.pop();
                } else {
                    if let Some(st) = steps.first_mut() {
                        cap_str(&mut st.cmd, None, "run");
                        st.expect = None;
                    }
                    cap_str(post, None, "ok");
                }
            }
        }
    }
    kind
}

pub(crate) fn trim_field(s: &str, max_bytes: usize) -> String {
    collapse_whitespace(truncate_utf8_bytes(s.trim(), max_bytes))
}

pub(crate) fn ensure_non_empty(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.is_empty() { fallback } else { t }.into()
}

pub(crate) fn measure_kind_tokens(kind: &AtomKind, tier: EpistemicTier) -> u32 {
    let dummy = Atom {
        atom_id: "0123456789abcdef01234567".into(),
        space_id: "default".into(),
        revision: 1,
        scope: ScopeKey::global(),
        kind: kind.clone(),
        slot_key: None,
        subjects: Vec::new(),
        body_hash: String::new(),
        tier,
        status: LifecycleState::Active,
        origin_seq: 1,
        verified_seq: None,
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::default(),
        token_len: 1,
        deref_blobs: Vec::new(),
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    estimate_tokens(&format_atom_clause(&dummy))
}

#[must_use]
pub fn build_blob_hint(
    src: &str,
    kind: &str,
    space: &str,
    ws: Option<&str>,
    title: &str,
    lits: &[String],
) -> String {
    let r = Redactor::global();
    let mut parts = vec![
        format!("src={}", r.redact_cow(src)),
        format!("kind={}", r.redact_cow(kind)),
        format!("space={}", r.redact_cow(space)),
    ];
    if let Some(w) = ws.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("ws={}", trim_field(r.redact_cow(w).as_ref(), 48)));
    }
    let ct = trim_field(r.redact_cow(title).as_ref(), 80);
    if !ct.is_empty() {
        parts.push(format!("title={ct}"));
    }
    let clean: Vec<Cow<'_, str>> = lits
        .iter()
        .take(7)
        .filter_map(|lit| {
            let c = r.redact_cow(lit);
            (!c.is_empty() && !is_sentinel(lit, c.as_ref())).then_some(c)
        })
        .collect();
    if !clean.is_empty() {
        parts.push(format!("topics={}", trim_field(&clean.join(","), 104)));
    }
    let joined = parts.join(" ");
    let full = r.redact_cow(&joined);
    let bounded = truncate_utf8_bytes(full.as_ref(), MAX_HINT_BYTES);
    match r.redact_cow(bounded) {
        Cow::Borrowed(s) => s.into(),
        Cow::Owned(s) => truncate_utf8_bytes(&s, MAX_HINT_BYTES).into(),
    }
}
