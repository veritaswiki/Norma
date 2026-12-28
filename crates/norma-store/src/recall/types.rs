use std::path::PathBuf;

use norma_core::compiler::shared_wire_prefix_bytes;
use norma_core::{Atom, BlobMeta, CompiledContext, DEFAULT_PREFIX_RATIO_MILLI, ScopeKey};

use super::explain::ExplainReport;

pub(super) const DEFAULT_BUDGET_TOKENS: u32 = 1_500;
pub(super) const DEFAULT_FRAME_TTL_MS: i64 = 3_600_000;
pub const DEFAULT_RECALL_LIMIT: usize = 20;
pub const MAX_RECALL_LIMIT: usize = 256;

pub(super) const CH_EXACT: u16 = 0x0001;
pub(super) const CH_BM25: u16 = 0x0002;
pub(super) const CH_ALIAS: u16 = 0x0004;
pub(super) const CH_TYPO: u16 = 0x0008;
pub(super) const CH_TRIGGER: u16 = 0x0010;
pub(super) const CH_SYMBOL: u16 = 0x0020;
pub(super) const CH_REDIRECT: u16 = 0x0040;
pub(super) const CH_BLOB_HINT: u16 = 0x0080;
pub(super) const CH_CONCEPT: u16 = 0x0100;
pub(super) const CH_SCOPE: u16 = 0x0200;
pub(super) const CH_GRAPH_NEIGHBOR: u16 = 0x0800;

fn default_session_id() -> String {
    "default".to_string()
}

#[derive(Clone)]
pub struct RecallRequest {
    pub space_id: String,
    pub target_scope: ScopeKey,
    pub query: String,
    pub active_symbols: Vec<String>,
    pub limit: usize,
    pub include_quarantine: bool,
    pub session_id: Option<String>,
    pub check_file_anchors: bool,
    pub workspace_dir: Option<PathBuf>,
    pub now_ms: Option<i64>,
    pub question_date: Option<String>,
    pub reference_timestamp_ms: Option<i64>,
    pub external_semantic_seeds: Vec<(String, u64)>,
    pub explain: bool,
}

// Allowlist operational settings only. Queries, identifiers, semantic seeds
// and workspace paths can contain user input before any redaction.
impl std::fmt::Debug for RecallRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecallRequest")
            .field("limit", &self.limit)
            .field("include_quarantine", &self.include_quarantine)
            .field("check_file_anchors", &self.check_file_anchors)
            .field("explain", &self.explain)
            .finish_non_exhaustive()
    }
}

impl RecallRequest {
    #[must_use]
    pub fn new(space_id: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            space_id: space_id.into(),
            target_scope: ScopeKey::global(),
            query: query.into(),
            active_symbols: Vec::new(),
            limit: DEFAULT_RECALL_LIMIT,
            include_quarantine: false,
            session_id: None,
            check_file_anchors: false,
            workspace_dir: None,
            now_ms: None,
            question_date: None,
            reference_timestamp_ms: None,
            external_semantic_seeds: Vec::new(),
            explain: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallHit {
    pub atom: Atom,
    pub clause: String,
    pub score_milli: u64,
    pub struct_score_milli: u64,
    pub trig_score_milli: u64,
    pub lex_score_milli: u64,
    pub sem_score_milli: u64,
    pub matched_channels: Vec<String>,
    pub blobs: Vec<BlobMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallResponse {
    pub space_id: String,
    pub snapshot_seq: u64,
    pub total_candidates: usize,
    pub hits: Vec<RecallHit>,
    pub explanation: Option<ExplainReport>,
}

#[derive(Clone)]
pub struct CompileRequest {
    pub space_id: String,
    pub session_id: String,
    pub target_scope: ScopeKey,
    pub query: String,
    pub active_symbols: Vec<String>,
    pub budget_tokens: u32,
    pub prefix_ratio_milli: u32,
    pub prev_frame_id: Option<String>,
    pub known_prefix_hash: Option<String>,
    pub include_quarantine: bool,
    pub check_file_anchors: bool,
    pub workspace_dir: Option<PathBuf>,
    pub frame_ttl_ms: Option<i64>,
    pub now_ms: Option<i64>,
    pub question_date: Option<String>,
    pub reference_timestamp_ms: Option<i64>,
    pub external_semantic_seeds: Vec<(String, u64)>,
    pub hybrid_mode: bool,
}

impl std::fmt::Debug for CompileRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompileRequest")
            .field("budget_tokens", &self.budget_tokens)
            .field("prefix_ratio_milli", &self.prefix_ratio_milli)
            .field("include_quarantine", &self.include_quarantine)
            .field("check_file_anchors", &self.check_file_anchors)
            .field("hybrid_mode", &self.hybrid_mode)
            .finish_non_exhaustive()
    }
}

impl CompileRequest {
    #[must_use]
    pub fn new(space_id: impl Into<String>) -> Self {
        Self {
            space_id: space_id.into(),
            session_id: default_session_id(),
            target_scope: ScopeKey::global(),
            query: String::new(),
            active_symbols: Vec::new(),
            budget_tokens: DEFAULT_BUDGET_TOKENS,
            prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
            prev_frame_id: None,
            known_prefix_hash: None,
            include_quarantine: false,
            check_file_anchors: false,
            workspace_dir: None,
            frame_ttl_ms: None,
            now_ms: None,
            question_date: None,
            reference_timestamp_ms: None,
            external_semantic_seeds: Vec::new(),
            hybrid_mode: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompileResponse {
    pub space_id: String,
    pub epoch_num: u32,
    pub epoch_base_seq: u64,
    pub prefix_hash: String,
    pub tokens_budget: u32,
    pub pinned_prefix: Vec<(String, u64)>,
    pub prefix_block: String,
    pub prefix_unchanged: bool,
    pub snapshot_seq: u64,
    pub tokens_used: u32,
    pub frame_id: String,
    pub handles_block: String,
    pub delta_block: String,
    pub delta_exposed: Vec<(String, u64)>,
    pub emitted_blobs: Vec<String>,
    pub overflow_handles: Vec<String>,
    pub full_text: String,
    pub tier0_direct_answer: Option<String>,
}

macro_rules! map_compiled_fields {
    ($src:expr $(, $extra_k:ident : $extra_v:expr)*) => {
        Self {
            $($extra_k: $extra_v,)*
            space_id: $src.space_id,
            snapshot_seq: $src.snapshot_seq,
            epoch_num: $src.epoch_num,
            epoch_base_seq: $src.epoch_base_seq,
            prefix_hash: $src.prefix_hash,
            prefix_unchanged: $src.prefix_unchanged,
            tokens_used: $src.tokens_used,
            tokens_budget: $src.tokens_budget,
            prefix_block: $src.prefix_block,
            handles_block: $src.handles_block,
            delta_block: $src.delta_block,
            full_text: $src.full_text,
            pinned_prefix: $src.pinned_prefix,
            delta_exposed: $src.delta_exposed,
            emitted_blobs: $src.emitted_blobs,
            overflow_handles: $src.overflow_handles,
            tier0_direct_answer: $src.tier0_direct_answer,
        }
    };
}

impl CompileResponse {
    pub(super) fn from_compiled(frame_id: String, c: CompiledContext) -> Self {
        map_compiled_fields!(c, frame_id: frame_id)
    }

    pub fn omit_known_prefix(&mut self, known_hash: Option<&str>) {
        if known_hash != Some(self.prefix_hash.as_str()) || self.prefix_hash.is_empty() {
            return;
        }
        if !self.prefix_block.is_empty() {
            let Some((header, body)) = self.full_text.split_once('\n') else {
                return;
            };
            if !body.starts_with(&self.prefix_block) {
                return;
            }
            let header_end = header.len();
            self.full_text
                .drain(header_end..header_end + 1 + self.prefix_block.len());
            self.prefix_block.clear();
        }
        self.prefix_unchanged = true;
    }

    #[must_use]
    pub fn profile_lines_injected(&self) -> usize {
        super::decision_eval::count_injected_profile_lines(&self.delta_block)
    }

    #[must_use]
    pub fn empty(space_id: String, tokens_budget: u32) -> Self {
        Self {
            space_id,
            epoch_num: 1,
            tokens_budget,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn kv_wire_split(&self) -> (&str, String) {
        let hdr = self
            .full_text
            .split_once('\n')
            .map_or(self.full_text.as_str(), |(h, _)| h);
        let tail = [hdr, &self.handles_block, &self.delta_block]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (&self.prefix_block, tail)
    }

    #[must_use]
    pub fn kv_wire_prompt(&self) -> String {
        match self.kv_wire_split() {
            ("", tail) => tail,
            (pfx, tail) if tail.is_empty() => pfx.to_owned(),
            (pfx, tail) => format!("{pfx}\n{tail}"),
        }
    }

    #[must_use]
    pub fn shared_wire_prefix_ratio_milli(a: &str, b: &str) -> u32 {
        let max_len = a.len().max(b.len());
        if max_len == 0 {
            return 1_000;
        }
        let shared = shared_wire_prefix_bytes(a.as_bytes(), b.as_bytes());
        u32::try_from((shared as u128 * 1_000) / max_len as u128)
            .unwrap_or(1_000)
            .min(1_000)
    }
}

impl From<CompileResponse> for CompiledContext {
    fn from(r: CompileResponse) -> Self {
        map_compiled_fields!(r)
    }
}

pub(super) fn channel_names(mask: u16) -> Vec<String> {
    let mut out = Vec::new();
    if mask & CH_EXACT != 0 {
        out.push("exact_id".to_owned());
    }
    if mask & CH_BM25 != 0 {
        out.push("lexical".to_owned());
    }
    if mask & CH_ALIAS != 0 {
        out.push("alias".to_owned());
    }
    if mask & CH_TYPO != 0 {
        out.push("typo".to_owned());
    }
    if mask & CH_TRIGGER != 0 {
        out.push("trigger".to_owned());
    }
    if mask & CH_SYMBOL != 0 {
        out.push("symbol".to_owned());
    }
    if mask & CH_REDIRECT != 0 {
        out.push("redirect".to_owned());
    }
    if mask & CH_BLOB_HINT != 0 {
        out.push("blob_hint".to_owned());
    }
    if mask & CH_CONCEPT != 0 {
        out.push("concept".to_owned());
    }
    if mask & CH_GRAPH_NEIGHBOR != 0 {
        out.push("graph_neighbor".to_owned());
    }
    if mask & CH_SCOPE != 0 || out.is_empty() {
        out.push("scope".to_owned());
    }
    out
}
