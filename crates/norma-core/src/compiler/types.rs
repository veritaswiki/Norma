use std::borrow::Cow;

use crate::budget::TokenCounter;
use crate::canonical::PreformattedAtomMeta;
use crate::types::{Atom, BlobMeta, EpistemicTier, Frame, ScopeKey};

pub const DEFAULT_PREFIX_RATIO_MILLI: u32 = 450;
pub const MAX_PREFIX_RATIO_MILLI: u32 = 800;
pub(super) const MAX_OVERFLOW_ATOM_HANDLES: usize = 8;
pub(super) const MANDATORY_CONFLICT_GAIN_BOOST: u64 = 100_000_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateAtom {
    pub atom: Atom,
    pub struct_score_milli: u64,
    pub trig_score_milli: u64,
    pub lex_score_milli: u64,
    pub sem_score_milli: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileInput {
    pub space_id: String,
    pub session_id: String,
    pub target_scope: ScopeKey,
    pub head_seq: u64,
    pub budget_tokens: u32,
    pub prefix_ratio_milli: u32,
    pub prev_frame: Option<Frame>,
    pub known_prefix_hash: Option<String>,
    pub include_quarantine: bool,
    pub prefix_eligible: Vec<Atom>,
    pub candidates: Vec<CandidateAtom>,
    pub referenced_blobs: Vec<BlobMeta>,
}

#[derive(Clone, Copy, Debug)]
pub struct PreformattedAtomRef<'a> {
    pub atom: &'a Atom,
    pub clause: &'a str,
    pub clause_counter: TokenCounter,
    pub handle: &'a str,
    pub handle_counter: TokenCounter,
}

impl<'a> PreformattedAtomRef<'a> {
    #[inline]
    #[must_use]
    pub fn from_meta(atom: &'a Atom, meta: &'a PreformattedAtomMeta) -> Self {
        Self {
            atom,
            clause: meta.clause.as_str(),
            clause_counter: meta.clause_counter,
            handle: meta.handle.as_str(),
            handle_counter: meta.handle_counter,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreformattedCandidate<'a> {
    pub view: PreformattedAtomRef<'a>,
    pub struct_score_milli: u64,
    pub trig_score_milli: u64,
    pub lex_score_milli: u64,
    pub sem_score_milli: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct PreformattedBlobRef<'a> {
    pub blob_id: &'a str,
    pub handle_line: &'a str,
    pub handle_counter: TokenCounter,
}

impl<'a> PreformattedBlobRef<'a> {
    #[inline]
    #[must_use]
    pub fn new(blob_id: &'a str, handle_line: &'a str) -> Self {
        Self {
            blob_id,
            handle_line,
            handle_counter: TokenCounter::of(handle_line),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PinnedSingleState {
    pub subject: Box<str>,
    pub slot: Box<str>,
    pub atom_id: Box<str>,
    pub scope: ScopeKey,
    pub tier: EpistemicTier,
}

#[derive(Clone, Copy, Debug)]
pub struct PrecompiledPrefixRef<'a> {
    pub prefix_block: &'a str,
    pub prefix_counter: TokenCounter,
    pub prefix_hash: &'a str,
    pub pinned_prefix: &'a [(String, u64)],
    pub blob_ids: &'a [Box<str>],
    pub single_states: &'a [PinnedSingleState],
}

#[derive(Clone, Debug)]
pub struct PreformattedCompileInput<'a> {
    pub space_id: &'a str,
    pub session_id: &'a str,
    pub target_scope: &'a ScopeKey,
    pub head_seq: u64,
    pub budget_tokens: u32,
    pub prefix_ratio_milli: u32,
    pub prev_frame: Option<&'a Frame>,
    pub known_prefix_hash: Option<&'a str>,
    pub include_quarantine: bool,
    pub prefix_eligible: &'a [PreformattedAtomRef<'a>],
    pub precompiled_prefix: Option<PrecompiledPrefixRef<'a>>,
    pub candidates: &'a [PreformattedCandidate<'a>],
    pub referenced_blobs: &'a [PreformattedBlobRef<'a>],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledContext {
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
    pub handles_block: String,
    pub delta_block: String,
    pub delta_exposed: Vec<(String, u64)>,
    pub emitted_blobs: Vec<String>,
    pub overflow_handles: Vec<String>,
    pub full_text: String,
    pub tier0_direct_answer: Option<String>,
}

impl CompiledContext {
    #[must_use]
    pub fn to_frame(
        &self,
        frame_id: String,
        session_id: String,
        target_scope: ScopeKey,
        created_at_ms: i64,
        expires_at_ms: i64,
    ) -> Frame {
        Frame {
            frame_id,
            space_id: self.space_id.clone(),
            session_id,
            target_scope,
            epoch_num: self.epoch_num,
            epoch_base_seq: self.epoch_base_seq,
            read_seq: self.snapshot_seq,
            prefix_hash: self.prefix_hash.clone(),
            pinned_prefix: self.pinned_prefix.clone(),
            delta_exposed: self.delta_exposed.clone(),
            budget_tokens: self.tokens_budget,
            used_tokens: self.tokens_used,
            created_at_ms,
            expires_at_ms,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PreparedAtom<'a> {
    pub(super) atom: &'a Atom,
    pub(super) clause: Cow<'a, str>,
    pub(super) clause_counter: TokenCounter,
    pub(super) handle: Option<(Cow<'a, str>, TokenCounter)>,
}

pub(super) struct CompileCoreParams<'a> {
    pub(super) space_id: &'a str,
    pub(super) target_scope: &'a ScopeKey,
    pub(super) head_seq: u64,
    pub(super) budget_tokens: u32,
    pub(super) prefix_ratio_milli: u32,
    pub(super) prev_frame: Option<&'a Frame>,
    pub(super) known_prefix_hash: Option<&'a str>,
    pub(super) include_quarantine: bool,
    pub(super) redact_egress: bool,
    pub(super) value_free_conflicts: bool,
    pub(super) precompiled_prefix: Option<PrecompiledPrefixRef<'a>>,
}
