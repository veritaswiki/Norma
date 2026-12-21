use std::borrow::Cow;

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, EpistemicTier, RedactMode, Redactor, ScopeKey,
    WitnessKind,
};

use crate::bulk::{BulkAtomInput, BulkAtomStatus, BulkBlobInput};

use super::extract::fit_atom_kind_to_budget;

pub(super) const TARGET_ATOM_TOKENS: u32 = 104;
pub(super) const MAX_HINT_BYTES: usize = 260;
pub const DEFAULT_MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;

macro_rules! doc_kinds {
    ($($v:ident => $s:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum DocKind { $($v),* }
        impl DocKind {
            #[must_use]
            pub const fn as_str(self) -> &'static str { match self { $(Self::$v => $s),* } }
        }
    };
}
doc_kinds!(
    Memory => "memory", Rule => "rule", Skill => "skill", Experience => "experience",
    Case => "case", Entity => "entity", Preference => "preference", Event => "event",
    Profile => "profile", Wiki => "wiki", WorkingMemory => "working_memory",
    Resource => "resource", Crystal => "crystal", Trajectory => "trajectory",
);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DocLifecycle {
    #[default]
    Active,
    Draft,
    Deprecated,
    Archived,
    Superseded {
        replaced_by: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct DocumentInput {
    pub source_family: String,
    pub doc_kind: DocKind,
    pub source_id: String,
    pub space_id: Option<String>,
    pub scope: ScopeKey,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub created_at_ms: Option<i64>,
    pub lifecycle: DocLifecycle,
    pub witness_override: Option<WitnessKind>,
    pub max_blob_bytes: usize,
}

#[derive(Clone, Debug)]
pub struct SessionTurn {
    pub role: String,
    pub text: String,
    pub tool_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SessionInput {
    pub agent_family: String,
    pub session_id: String,
    pub space_id: Option<String>,
    pub workspace: Option<String>,
    pub title: String,
    pub created_at_ms: Option<i64>,
    pub turns: Vec<SessionTurn>,
    pub exclude_from_distillation: bool,
    pub max_blob_bytes: usize,
}

pub(super) struct RedactCounter(pub(super) u64);
impl RedactCounter {
    pub(super) fn cow<'a>(&mut self, s: &'a str) -> Cow<'a, str> {
        let r = Redactor::global();
        match r.redact_cow(s) {
            Cow::Borrowed(c) => Cow::Borrowed(c),
            Cow::Owned(red) => {
                let n = r
                    .scan_and_redact("distill", s, RedactMode::Redact)
                    .map_or(1, |o| {
                        o.hits.iter().map(|h| h.count as u64).sum::<u64>().max(1)
                    });
                self.0 = self.0.saturating_add(n);
                Cow::Owned(red)
            }
        }
    }
    pub(super) fn owned(&mut self, s: String) -> String {
        match self.cow(&s) {
            Cow::Borrowed(_) => s,
            Cow::Owned(r) => r,
        }
    }
    pub(super) fn opt(&mut self, s: Option<String>) -> Option<String> {
        s.map(|v| self.owned(v))
    }
}

pub(super) struct ItemBuilder {
    pub(super) space: String,
    pub(super) scope: ScopeKey,
    pub(super) ev_ref: String,
    pub(super) harness: String,
    pub(super) sid: String,
    pub(super) now_ms: Option<i64>,
}
impl ItemBuilder {
    pub(super) fn blob(&self, k: BlobKind, h: String, t: String, hits: u64) -> BulkBlobInput {
        let mut b = BulkBlobInput::text(self.space.clone(), k, h, t);
        (b.actor_harness, b.session_id, b.now_ms, b.pre_redact_hits) =
            (self.harness.clone(), self.sid.clone(), self.now_ms, hits);
        b
    }
    pub(super) fn atom(
        &self,
        k: AtomKind,
        t: EpistemicTier,
        w: WitnessKind,
        st: Option<BulkAtomStatus>,
    ) -> BulkAtomInput {
        let kind = fit_atom_kind_to_budget(k, t);
        let mut a = BulkAtomInput::new(self.space.clone(), self.scope.clone(), kind, w);
        (a.evidence_ref, a.actor_harness, a.session_id, a.now_ms) = (
            self.ev_ref.clone(),
            self.harness.clone(),
            self.sid.clone(),
            self.now_ms,
        );
        a.target_status = st.unwrap_or(BulkAtomStatus::DefaultFromWitness);
        a
    }
    pub(super) fn atom_ok(&self, k: AtomKind, t: EpistemicTier, w: WitnessKind) -> BulkAtomInput {
        self.atom(k, t, w, None)
    }
}

pub(super) fn state_atom(subject: String, slot: &str, card: Cardinality, val: String) -> AtomKind {
    AtomKind::State {
        subject,
        slot: slot.into(),
        cardinality: card,
        value: AtomValue::Literal(val),
    }
}

pub(super) fn redact_str(s: &str) -> String {
    Redactor::global().redact_cow(s).into_owned()
}

#[must_use]
pub fn infer_space_id(explicit: Option<&str>, ws: Option<&str>, title: &str, body: &str) -> String {
    if let Some(sp) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return normalize_space_name(sp);
    }
    let s = format!(
        "{} {} {}",
        ws.unwrap_or(""),
        title,
        truncate_utf8_bytes(body, 512)
    )
    .to_lowercase();
    let rules = [
        ("sim", "simulation|simulator|模拟器"),
        ("team-doc", "team-doc|project-docs|项目文档"),
        (
            "infra-lab",
            "infra-lab|ops-console|norma|monitoring|vps|监控",
        ),
    ];
    for (sp, kws) in rules {
        if kws.split('|').any(|k| s.contains(k)) {
            return sp.into();
        }
    }
    "default".into()
}

#[must_use]
pub fn normalize_space_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "default" | "global" | "main" => "default".into(),
        "infra-lab" | "infra_lab" | "ops" | "infra" => "infra-lab".into(),
        "team-doc" | "team_doc" => "team-doc".into(),
        "sim" => "sim".into(),
        _ => redact_str(raw.trim()),
    }
}

#[must_use]
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    let end = (0..=s.len().min(max_bytes))
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0);
    s.get(..end).unwrap_or_default()
}

#[must_use]
pub fn cap_blob_text(text: &str, max_bytes: usize) -> String {
    cap_blob_text_sanitized(Redactor::global().redact_cow(text).as_ref(), max_bytes)
}

pub(super) fn cap_blob_text_sanitized(text: &str, max_bytes: usize) -> String {
    let limit = max_bytes.max(1024);
    if text.len() <= limit {
        return text.into();
    }
    let marker = "\n... [TRUNCATED_BY_NORMA_IMPORTER] ...\n";
    let avail = limit.saturating_sub(marker.len());
    let head = (avail * 65) / 100;
    let tmin = text.len().saturating_sub(avail.saturating_sub(head));
    let tail = (tmin..=text.len())
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(text.len());
    format!(
        "{}{marker}{}",
        truncate_utf8_bytes(text, head),
        text.get(tail..).unwrap_or_default()
    )
}

#[must_use]
pub fn collapse_whitespace(s: &str) -> String {
    let ws: Vec<&str> = s
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    ws.join(" ")
}

#[must_use]
pub fn short_slug(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(max_len.min(64));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || (!ch.is_ascii() && !ch.is_whitespace()) {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if out.len() >= max_len {
            break;
        }
    }
    let t = out.trim_end_matches('_');
    if t.is_empty() {
        short_hash12(raw)
            .get(..12.min(max_len.max(8)))
            .unwrap_or_default()
            .into()
    } else {
        t.into()
    }
}

#[must_use]
pub fn short_hash12(key: &str) -> String {
    let h = blake3::hash(key.as_bytes()).to_hex();
    h.get(..12).unwrap_or(&h).into()
}
