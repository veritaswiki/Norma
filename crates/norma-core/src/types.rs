use std::fmt::Write as _;

#[path = "core_error.rs"]
mod core_error;
pub use core_error::CoreError;

pub const MAX_OPERATOR_STEPS: usize = 4;

macro_rules! str_enums {
    ($($(#[$meta:meta])* pub enum $name:ident { $($variant:ident $(= $disc:expr)? => $canon:literal $(| $alias:literal)*),+ $(,)? } $(impl { $($extra:item)* })?)*) => {$(
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $(#[$meta])*
        pub enum $name { $($variant $(= $disc)?),+ }
        impl $name {
            pub const fn as_str(self) -> &'static str { match self { $(Self::$variant => $canon),+ } }
            pub fn from_str_opt(s: &str) -> Option<Self> {
                match s.trim().to_ascii_lowercase().as_str() { $($canon $(| $alias)* => Some(Self::$variant),)+ _ => None }
            }
            $($($extra)*)?
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
        }
    )*};
}

str_enums! {
    #[derive(PartialOrd, Ord)] #[repr(u8)]
    pub enum EpistemicTier {
        E0Hypothesis = 0 => "e0_hypothesis" | "e0" | "hypothesis" | "quarantined",
        E1Corroborated = 1 => "e1_corroborated" | "e1" | "corroborated" | "provisional",
        E2Verified = 2 => "e2_verified" | "e2" | "verified",
        E3Axiom = 3 => "e3_axiom" | "e3" | "axiom" | "invariant",
    } impl {
        pub const fn short_tag(self) -> &'static str { ["E0", "E1", "E2", "E3"][self as usize] }
        pub const fn weight_milli(self) -> u64 { [300, 1_200, 2_000, 4_000][self as usize] }
    }
    #[derive(PartialOrd, Ord)] #[repr(u8)]
    pub enum LifecycleState {
        Quarantine = 0 => "quarantine" | "quarantined", Active = 1 => "active", Drifted = 2 => "drifted",
        Contested = 3 => "contested", Superseded = 4 => "superseded", Tombstone = 5 => "tombstone" | "retracted" | "archived",
    } impl {
        pub const fn is_absorbing(self) -> bool { matches!(self, Self::Superseded | Self::Tombstone) }
        pub const fn is_fts_indexed(self) -> bool { matches!(self, Self::Active | Self::Contested) }
    }
    pub enum Cardinality { Single => "single", Set => "set" }
    pub enum GuardPolarity { Require => "require" | "!require", Forbid => "forbid" | "!forbid" } impl {
        pub const fn directive_tag(self) -> &'static str { if matches!(self, Self::Require) { "!REQUIRE" } else { "!FORBID" } }
    }
    pub enum WitnessKind {
        ModelAssertion => "model_assertion" | "llm_hypothesis", Corroboration => "corroboration",
        ToolReceipt => "tool_receipt" | "tool_output", TestPass => "test_pass", CommandExit => "command_exit",
        FileHash => "file_hash", PrincipalDirective => "principal_directive" | "user_confirm",
        OutcomeFeedback => "outcome_feedback", SystemGc => "system_gc",
    }
    pub enum AttributionVerdict { Attributed => "attributed", Confounded => "confounded", NoEntry => "no_entry" } impl {
        pub const fn is_attributed(self) -> bool { matches!(self, Self::Attributed) }
    }
    pub enum OutcomeVerdict {
        VerifiedSuccess => "verified_success" | "success" | "useful",
        VerifiedFailure => "verified_failure" | "failure" | "harmful", Contradicted => "contradicted" | "stale",
    }
    #[repr(u8)]
    pub enum BlobKind {
        Json => "json", UnifiedDiff => "unified_diff" | "diff", CodeSlice => "code_slice" | "code",
        DiagnosticLog => "diagnostic_log" | "log", Script => "script", TextUtf8 => "text_utf8" | "text",
    } impl {
        pub const fn wire_tag(self) -> &'static str { ["json", "diff", "code", "log", "script", "text"][self as usize] }
    }
    pub enum EventType {
        Assert => "assert" | "update", Corroborate => "corroborate", Promote => "promote", Quarantine => "quarantine",
        MarkDrifted => "mark_drifted" | "drifted", MarkContested => "mark_contested" | "contested",
        Supersede => "supersede", TombstoneGc => "tombstone_gc" | "retract" | "decay_gc",
        BlobPut => "blob_put", CreditFeedback => "credit_feedback" | "credit", AttentionRent => "attention_rent",
    } impl {
        pub const fn as_u8(self) -> u8 {
            match self {
                Self::Assert => 0,
                Self::Corroborate => 1,
                Self::Promote => 2,
                Self::Quarantine => 3,
                Self::MarkDrifted => 4,
                Self::MarkContested => 5,
                Self::Supersede => 6,
                Self::TombstoneGc => 7,
                Self::BlobPut => 8,
                Self::CreditFeedback => 9,
                Self::AttentionRent => 10,
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeKey {
    pub workspace: Option<String>,
    pub repo: Option<String>,
    pub task: Option<String>,
    pub session: Option<String>,
}

impl ScopeKey {
    pub fn global() -> Self {
        Self::default()
    }

    pub fn subsumes(&self, t: &ScopeKey) -> bool {
        [
            (&self.workspace, &t.workspace),
            (&self.repo, &t.repo),
            (&self.task, &t.task),
            (&self.session, &t.session),
        ]
        .into_iter()
        .all(|(a, b)| a.is_none() || a == b)
    }

    pub const fn specificity(&self) -> u8 {
        self.workspace.is_some() as u8
            + self.repo.is_some() as u8
            + self.task.is_some() as u8
            + self.session.is_some() as u8
    }

    pub fn canonical_str(&self) -> String {
        let mut out = String::new();
        for (k, v) in [
            ("ws", &self.workspace),
            ("repo", &self.repo),
            ("task", &self.task),
            ("session", &self.session),
        ] {
            if let Some(s) = v {
                let _ = write!(
                    out,
                    "{}{k}={}",
                    if out.is_empty() { "" } else { ";" },
                    escape_scope_val(s)
                );
            }
        }
        if out.is_empty() { "global".into() } else { out }
    }

    pub fn from_canonical(raw: &str) -> Self {
        let (t, mut key) = (raw.trim(), Self::default());
        if t.is_empty() || t == "global" || t == "*" {
            return key;
        }
        if t.contains('=') {
            for (k, v) in t.split(';').filter_map(|s| s.trim().split_once('=')) {
                let slot = match k.trim() {
                    "ws" | "workspace" => &mut key.workspace,
                    "repo" | "repository" => &mut key.repo,
                    "task" => &mut key.task,
                    "session" | "sess" => &mut key.session,
                    _ => continue,
                };
                *slot = Some(unescape_scope_val(v));
            }
            return key;
        }
        let mut segs = t
            .splitn(4, '/')
            .map(str::trim)
            .map(|s| (!s.is_empty() && s != "*" && s != "_").then(|| s.to_owned()));
        let mut next = || segs.next().flatten();
        Self {
            workspace: next(),
            repo: next(),
            task: next(),
            session: next(),
        }
    }
}

impl std::fmt::Display for ScopeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.canonical_str())
    }
}

fn escape_scope_val(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '%' | ';' | '=') || ch.is_whitespace() || ch.is_control() {
            ch.encode_utf8(&mut [0u8; 4]).bytes().for_each(|b| {
                let _ = write!(out, "%{b:02X}");
            });
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn has_visible_text(s: &str) -> bool {
    const INV: &str =
        "\u{00AD}\u{034F}\u{061C}\u{115F}\u{1160}\u{17B4}\u{17B5}\u{180E}\u{3164}\u{FEFF}\u{FFA0}";
    s.chars().any(|c| {
        !c.is_whitespace() && !c.is_control() && !INV.contains(c)
            && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202F}' | '\u{2060}'..='\u{206F}')
    })
}

fn unescape_scope_val(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        if b[i] == b'%'
            && let Some(&[h, l]) = b.get(i + 1..i + 3)
            && let (Some(hi), Some(lo)) = ((h as char).to_digit(16), (l as char).to_digit(16))
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AtomValue {
    Int(i64),
    Bool(bool),
    Sym(String),
    Literal(String),
    Tuple(Vec<AtomValue>),
    BlobRef(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CompactStep {
    pub cmd: String,
    pub expect: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AtomKind {
    State {
        subject: String,
        slot: String,
        cardinality: Cardinality,
        value: AtomValue,
    },
    Operator {
        domain: String,
        match_terms: Vec<String>,
        steps: Vec<CompactStep>,
        postcondition: String,
    },
    Guard {
        target: String,
        polarity: GuardPolarity,
        rule: String,
        redirect: Option<String>,
        hard_pin: bool,
    },
}

fn req_non_empty(fields: &[(&str, &str)], visible: bool) -> Result<(), CoreError> {
    for &(v, lbl) in fields {
        let ok = if visible {
            has_visible_text(v)
        } else {
            !v.trim().is_empty()
        };
        if !ok {
            return Err(CoreError::InvalidInput(format!("{lbl} must not be empty")));
        }
    }
    Ok(())
}

fn check_operator_steps(len: usize) -> Result<(), CoreError> {
    if len > MAX_OPERATOR_STEPS {
        return Err(CoreError::InvalidInput(format!(
            "operator has {len} steps, exceeding maximum {MAX_OPERATOR_STEPS}"
        )));
    }
    Ok(())
}

impl AtomKind {
    pub fn try_operator(
        domain: String,
        match_terms: Vec<String>,
        steps: Vec<CompactStep>,
        postcondition: String,
    ) -> Result<Self, CoreError> {
        check_operator_steps(steps.len())?;
        Ok(Self::Operator {
            domain,
            match_terms,
            steps,
            postcondition,
        })
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::State { subject, slot, .. } => {
                req_non_empty(&[(subject, "state subject"), (slot, "state slot")], false)
            }
            Self::Operator {
                domain,
                steps,
                postcondition,
                ..
            } => {
                req_non_empty(
                    &[
                        (domain, "operator domain"),
                        (postcondition, "operator postcondition"),
                    ],
                    false,
                )?;
                check_operator_steps(steps.len())
            }
            Self::Guard {
                target,
                polarity,
                rule,
                redirect,
                ..
            } => {
                req_non_empty(&[(target, "guard target"), (rule, "guard rule")], true)?;
                if *polarity == GuardPolarity::Forbid
                    && !redirect.as_deref().is_some_and(has_visible_text)
                {
                    return Err(CoreError::InvalidInput(
                        "forbid guard requires a non-empty redirect (=> USE ...) to prevent pink-elephant failure".into(),
                    ));
                }
                Ok(())
            }
        }
    }

    pub const fn kind_tag(&self) -> &'static str {
        match self {
            Self::State { .. } => "state",
            Self::Operator { .. } => "operator",
            Self::Guard { .. } => "guard",
        }
    }

    pub const fn is_hard_pin(&self) -> bool {
        matches!(self, Self::Guard { hard_pin: true, .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    FileDigest {
        path: String,
        blake3_hex: String,
    },
    VcsRevision {
        repo: String,
        oid: String,
    },
    ProbeHash {
        probe_key: String,
        expected_blake3_hex: String,
    },
    SchemaRev {
        target: String,
        rev: u64,
    },
    LeaseUntilMs {
        unix_ms: i64,
    },
}

impl Anchor {
    pub const fn is_lease_expired(&self, now_ms: i64) -> bool {
        matches!(self, Self::LeaseUntilMs { unix_ms } if *unix_ms <= now_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LearningEdge {
    pub failure_pattern: String,
    pub root_cause: String,
    pub splitter_rule_update: String,
}

impl LearningEdge {
    pub fn validate(&self) -> Result<(), CoreError> {
        req_non_empty(
            &[
                (&self.failure_pattern, "learning_edge.failure_pattern"),
                (&self.root_cause, "learning_edge.root_cause"),
                (
                    &self.splitter_rule_update,
                    "learning_edge.splitter_rule_update",
                ),
            ],
            true,
        )
    }
}

pub fn validate_attribution_write_gate(
    t: EpistemicTier,
    v: Option<AttributionVerdict>,
    e: Option<&LearningEdge>,
) -> Result<(), CoreError> {
    if let Some(le) = e {
        le.validate()?;
    }
    if !matches!(t, EpistemicTier::E2Verified | EpistemicTier::E3Axiom) {
        return Ok(());
    }
    let reason = match v {
        Some(ver) if !ver.is_attributed() => {
            format!("attribution_verdict '{ver}' cannot write into {t} (requires 'attributed')")
        }
        None if e.is_some() => {
            format!("learning_edge write into {t} requires attribution_verdict='attributed'")
        }
        _ => return Ok(()),
    };
    Err(CoreError::AttributionBlocked { reason })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CreditStats {
    pub alpha_milli: u32,
    pub beta_milli: u32,
    pub exposures: u32,
    pub citations: u32,
    pub ghost_exposures: u32,
    pub last_outcome_seq: u64,
}

impl CreditStats {
    pub const fn new(alpha_milli: u32, beta_milli: u32) -> Self {
        Self {
            alpha_milli,
            beta_milli,
            exposures: 0,
            citations: 0,
            ghost_exposures: 0,
            last_outcome_seq: 0,
        }
    }
}

impl Default for CreditStats {
    fn default() -> Self {
        Self::new(1_000, 1_000)
    }
}

fn push_unique_str(out: &mut Vec<String>, s: &str) {
    if !s.is_empty() && !out.iter().any(|x| x == s) {
        out.push(s.to_string());
    }
}

fn walk_value<'a>(val: &'a AtomValue, blob: bool, f: &mut impl FnMut(&'a str)) {
    match val {
        AtomValue::Sym(s) if !blob => f(s),
        AtomValue::BlobRef(b) if blob => f(b),
        AtomValue::Tuple(items) => items.iter().for_each(|i| walk_value(i, blob, f)),
        _ => {}
    }
}

pub fn visit_value_blob_refs<'a, F: FnMut(&'a str)>(val: &'a AtomValue, visit: &mut F) {
    walk_value(val, true, visit);
}

pub fn extract_subjects(kind: &AtomKind) -> Vec<String> {
    let mut subjects = Vec::new();
    let mut push = |sym: &str| push_unique_str(&mut subjects, sym.trim());
    match kind {
        AtomKind::State { subject, value, .. } => {
            push(subject);
            walk_value(value, false, &mut push);
        }
        AtomKind::Operator { domain, .. } => push(domain),
        AtomKind::Guard { target, .. } => push(target),
    }
    subjects
}

pub fn collect_atom_blob_refs(atom: &Atom) -> Vec<String> {
    let mut out = Vec::new();
    atom.deref_blobs
        .iter()
        .for_each(|b| push_unique_str(&mut out, b));
    if let AtomKind::State { ref value, .. } = atom.kind {
        visit_value_blob_refs(value, &mut |b| push_unique_str(&mut out, b));
    }
    out
}

macro_rules! data_struct {
    ($($(#[$m:meta])* pub struct $n:ident { $($f:ident : $t:ty),* $(,)? })+) => {
        $(#[derive(Clone, Debug, PartialEq, Eq)] $(#[$m])* pub struct $n { $(pub $f: $t,)* })+
    };
}

data_struct! {
    pub struct Atom {
        atom_id: String, space_id: String, revision: u64, scope: ScopeKey, kind: AtomKind,
        slot_key: Option<String>, subjects: Vec<String>, body_hash: String, tier: EpistemicTier,
        status: LifecycleState, origin_seq: u64, verified_seq: Option<u64>,
        superseded_by: Option<String>, conflict_group: Option<String>, anchors: Vec<Anchor>,
        credit: CreditStats, token_len: u16, deref_blobs: Vec<String>,
        created_at_ms: i64, updated_at_ms: i64,
    }
}

impl Atom {
    pub fn extract_subjects(kind: &AtomKind) -> Vec<String> {
        extract_subjects(kind)
    }
    pub const fn is_hard_pin(&self) -> bool {
        self.kind.is_hard_pin()
    }
    pub fn cas_etag(&self) -> String {
        let s = self
            .body_hash
            .strip_prefix("b3:")
            .unwrap_or(&self.body_hash);
        format!("v{}:{}", self.revision, truncate_utf8_chars(s, 8))
    }
    pub fn short_id(&self) -> &str {
        truncate_utf8_chars(&self.atom_id, 8)
    }
}

pub(crate) fn truncate_utf8_chars(s: &str, max_chars: usize) -> &str {
    s.char_indices()
        .nth(max_chars)
        .and_then(|(i, _)| s.get(..i))
        .unwrap_or(s)
}

data_struct! {
    #[derive(Hash)]
    pub struct BlobMeta {
        blob_id: String, kind: BlobKind, byte_len: u64, est_tokens: u32,
        ref_count: u32, created_seq: u64, hint: String, created_at_ms: i64,
    }
    pub struct Blob { meta: BlobMeta, data: Vec<u8> }
    pub struct Frame {
        frame_id: String, space_id: String, session_id: String, target_scope: ScopeKey,
        epoch_num: u32, epoch_base_seq: u64, read_seq: u64, prefix_hash: String,
        pinned_prefix: Vec<(String, u64)>, delta_exposed: Vec<(String, u64)>,
        budget_tokens: u32, used_tokens: u32, created_at_ms: i64, expires_at_ms: i64,
    }
    pub struct EventRecord {
        seq: u64, event_id: String, space_id: String, atom_id: String, event_type: EventType,
        actor_harness: String, actor_session: String, read_cut_seq: u64,
        causal_parents: Vec<u64>, witness_kind: WitnessKind, witness_ref: String,
        expected_rev: Option<u64>, resulting_rev: u64, payload_json: String,
        prev_hash: [u8; 32], event_hash: [u8; 32], hash_version: u8, payload_digest: [u8; 32],
        created_at_ms: i64,
    }
}

impl EventRecord {
    pub fn verify_hash(&self) -> bool {
        if self.hash_version == 2 {
            let Some(canonical_bytes) =
                crate::canonical::canonicalize_json_payload_bytes(&self.payload_json)
            else {
                return false;
            };
            self.verify_hash_v2_with_payload(&canonical_bytes)
        } else {
            crate::canonical::compute_event_hash(
                &self.prev_hash,
                self.seq,
                &self.space_id,
                &self.atom_id,
                self.event_type.as_str(),
                &self.payload_json,
            ) == self.event_hash
        }
    }

    pub fn verify_hash_v2(&self, payload_digest: &[u8; 32]) -> bool {
        crate::canonical::compute_event_hash_v2(
            &self.prev_hash,
            self.seq,
            &self.space_id,
            &self.atom_id,
            self.event_type.as_u8(),
            payload_digest,
        ) == self.event_hash
    }

    pub fn verify_hash_v2_with_payload(&self, canonical_bytes: &[u8]) -> bool {
        let recomputed_digest = crate::canonical::compute_payload_digest_v2_bin(canonical_bytes);
        recomputed_digest == self.payload_digest && self.verify_hash_v2(&recomputed_digest)
    }
}

#[cfg(test)]
#[path = "types_test.rs"]
mod tests;
