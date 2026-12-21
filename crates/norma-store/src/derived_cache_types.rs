use std::sync::Arc;

use norma_core::fxhash::FxHashMap;
use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, BlobKind, BlobMeta, PinnedSingleState, PrecompiledPrefixRef,
    ScopeKey, TokenCounter, format_blob_handle,
};
use norma_engine::frame_store::FrameRecord;
pub(crate) use norma_engine::native_db::soa::{
    SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_E0, SOA_FLAG_GLOBAL_SCOPE, SOA_FLAG_GUARD,
    SOA_FLAG_HARD_PIN, SOA_FLAG_HAS_BLOBS, SOA_FLAG_HAS_FILE_ANCHOR, SOA_FLAG_HAS_LEASE,
    SOA_FLAG_OPERATOR, SOA_FLAG_QUARANTINE,
};

pub(crate) type DocId = u32;

#[derive(Clone, Copy, Debug)]
pub(crate) struct EmptyQueryDoc {
    pub(crate) doc_id: DocId,
    pub(crate) flags: u16,
    pub(crate) utility_milli: u64,
    pub(crate) origin_seq: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedBlobMeta {
    pub(crate) meta: BlobMeta,
    pub(crate) handle_line: Arc<str>,
    pub(crate) handle_counter: TokenCounter,
}

impl CachedBlobMeta {
    pub(crate) fn from_meta(meta: BlobMeta) -> Self {
        let line = format_blob_handle(&meta);
        let ctr = TokenCounter::of(&line);
        Self {
            meta,
            handle_line: Arc::from(line),
            handle_counter: ctr,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CachedFrame {
    pub(crate) frame_id: Arc<str>,
    pub(crate) space_id: Arc<str>,
    pub(crate) session_id: Box<str>,
    pub(crate) epoch_num: u32,
    pub(crate) epoch_base_seq: u64,
    pub(crate) read_seq: u64,
    pub(crate) prefix_hash: Arc<str>,
    pub(crate) pinned_atoms: Arc<[(String, u64)]>,
    pub(crate) delta_exposed_lines: Box<str>,
    pub(crate) used_tokens: u32,
    pub(crate) budget_tokens: u32,
    pub(crate) created_at_ms: i64,
    pub(crate) expires_at_ms: i64,
}

impl CachedFrame {
    pub(crate) fn to_core(&self) -> norma_core::Frame {
        norma_core::Frame {
            frame_id: self.frame_id.to_string(),
            space_id: self.space_id.to_string(),
            session_id: self.session_id.to_string(),
            target_scope: ScopeKey::global(),
            epoch_num: self.epoch_num,
            epoch_base_seq: self.epoch_base_seq,
            read_seq: self.read_seq,
            prefix_hash: self.prefix_hash.to_string(),
            pinned_prefix: self.pinned_atoms.to_vec(),
            delta_exposed: Vec::new(),
            used_tokens: self.used_tokens,
            budget_tokens: self.budget_tokens,
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }

    pub(crate) fn to_record(&self) -> FrameRecord {
        let delta_exposed = if self.delta_exposed_lines.is_empty() {
            Vec::new()
        } else {
            self.delta_exposed_lines
                .split('\n')
                .map(ToOwned::to_owned)
                .collect()
        };
        FrameRecord {
            frame_id: self.frame_id.to_string(),
            space_id: self.space_id.to_string(),
            session_id: self.session_id.to_string(),
            epoch_num: self.epoch_num,
            epoch_base_seq: self.epoch_base_seq,
            read_seq: self.read_seq,
            prefix_hash: self.prefix_hash.to_string(),
            pinned_atoms: self.pinned_atoms.to_vec(),
            delta_exposed,
            used_tokens: self.used_tokens,
            budget_tokens: self.budget_tokens,
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PrefixCacheKey {
    pub(crate) scope_key: ScopeKey,
    pub(crate) prefix_budget: u32,
    pub(crate) prefix_ratio_milli: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedPrefix {
    pub(crate) prefix_block: String,
    pub(crate) prefix_counter: TokenCounter,
    pub(crate) prefix_hash: Arc<str>,
    pub(crate) pinned_prefix: Arc<[(String, u64)]>,
    pub(crate) blob_ids: Box<[Box<str>]>,
    pub(crate) single_states: Vec<PinnedSingleState>,
    pub(crate) unpinned_hard_pins: Box<[DocId]>,
    pub(crate) unpinned_filler: Box<[DocId]>,
    pub(crate) min_lease_ms: Option<i64>,
    pub(crate) synthetic_head_seq: Option<u64>,
    pub(crate) is_fallback: bool,
}

impl CachedPrefix {
    pub(crate) fn as_precompiled_ref(&self) -> PrecompiledPrefixRef<'_> {
        PrecompiledPrefixRef {
            prefix_block: self.prefix_block.as_str(),
            prefix_counter: self.prefix_counter,
            prefix_hash: self.prefix_hash.as_ref(),
            pinned_prefix: self.pinned_prefix.as_ref(),
            blob_ids: self.blob_ids.as_ref(),
            single_states: self.single_states.as_slice(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct IndexedBlobTile {
    pub(crate) text: Box<str>,
    pub(crate) bloom: u64,
    pub(crate) hashes: Box<[u64]>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedBlobIndex {
    pub(crate) tiles: Arc<[IndexedBlobTile]>,
    pub(crate) byte_len: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BlobTokenCache {
    pub(crate) by_blob: FxHashMap<Box<str>, CachedBlobIndex>,
    pub(crate) tile_docs: Box<[DocId]>,
    pub(crate) tok_to_tiles: FxHashMap<u64, Box<[u32]>>,
    pub(crate) has_any_tiles: bool,
    pub(crate) postings_4mib: Option<Arc<crate::blob_tile_postings::BlobTilePostingsIndex>>,
}

impl BlobTokenCache {
    #[inline]
    pub(crate) fn get(&self, key: &str) -> Option<&CachedBlobIndex> {
        self.by_blob.get(key)
    }
}

#[inline]
pub(crate) fn token_bloom_mask(h: u64) -> u64 {
    let b1 = (h as usize) & 63;
    let b2 = ((h >> 17) as usize) & 63;
    (1u64 << b1) | (1u64 << b2)
}

#[inline]
pub(crate) fn clause_body_slice(clause: &str) -> &str {
    match clause.split_once(']') {
        Some((_, rest)) => rest.trim_start(),
        None => clause,
    }
}

#[inline]
pub(crate) fn base_score_bonus_from_soa(flags: u16, tier: u8) -> u32 {
    let mut bonus = match tier {
        3 => 450u32,
        2 => 300,
        1 => 150,
        _ => 0,
    };
    if (flags & SOA_FLAG_HARD_PIN) != 0 {
        bonus = bonus.saturating_add(400);
    }
    if (flags & SOA_FLAG_ACTIVE) != 0 {
        bonus = bonus.saturating_add(100);
    }
    if (flags & (SOA_FLAG_GUARD | SOA_FLAG_OPERATOR)) != 0 {
        bonus = bonus.saturating_add(150);
    }
    bonus
}

#[inline]
pub(crate) fn default_blob_meta_from_engine(
    blob_id: String,
    raw_len: u32,
    created_at_ms: i64,
) -> BlobMeta {
    let norm = crate::projection::normalize_blob_id(&blob_id);
    let len64 = u64::from(raw_len);
    BlobMeta {
        blob_id: norm,
        kind: BlobKind::TextUtf8,
        byte_len: len64,
        est_tokens: raw_len.div_ceil(4).max(1),
        ref_count: 1,
        created_seq: 0,
        hint: String::new(),
        created_at_ms,
    }
}

#[inline]
pub(crate) fn normalize_alias_phrase_into(s: &str, out: &mut String) {
    out.clear();
    let mut prev_space = true;
    for raw in s.chars() {
        let ch = norma_core::normalize_fullwidth_char(raw);
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
}

#[inline]
pub(crate) fn normalize_alias_phrase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    normalize_alias_phrase_into(s, &mut out);
    out
}

#[inline]
pub(crate) fn matches_bounded_alias_parts(
    q_norm: &str,
    needle: &str,
    ascii_start: bool,
    ascii_end: bool,
) -> bool {
    if needle.is_empty() || q_norm.len() < needle.len() {
        return false;
    }
    let bytes = q_norm.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = q_norm.get(search_from..).and_then(|s| s.find(needle)) {
        let pos = search_from + rel;
        let end = pos + needle.len();
        let left_ok =
            !ascii_start || pos == 0 || !bytes.get(pos - 1).is_some_and(u8::is_ascii_alphanumeric);
        let right_ok = !ascii_end
            || end == bytes.len()
            || !bytes.get(end).is_some_and(u8::is_ascii_alphanumeric);
        if left_ok && right_ok {
            return true;
        }
        search_from = end.max(pos + 1);
    }
    false
}

pub(crate) fn extract_atom_anchor_iso(atom: &Atom) -> Option<String> {
    if let Some(ref s) = atom.scope.session
        && let Some(d) = norma_core::extract_or_resolve_iso_date(s, None)
    {
        return Some(d);
    }
    if let Some(ref t) = atom.scope.task
        && let Some(d) = norma_core::extract_or_resolve_iso_date(t, None)
    {
        return Some(d);
    }
    for anc in &atom.anchors {
        let candidate = match anc {
            Anchor::ProbeHash { probe_key, .. } => Some(probe_key.as_str()),
            Anchor::FileDigest { path, .. } => Some(path.as_str()),
            _ => None,
        };
        if let Some(raw) = candidate
            && let Some(d) = norma_core::extract_or_resolve_iso_date(raw, None)
        {
            return Some(d);
        }
    }
    if let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = &atom.kind
    {
        if let Some(d) = norma_core::extract_or_resolve_iso_date(subject, None) {
            return Some(d);
        }
        if let AtomValue::Literal(lit) = value {
            if let Some(d) = norma_core::extract_or_resolve_iso_date(lit, None) {
                return Some(d);
            }
        } else {
            let low_slot = slot.to_ascii_lowercase();
            if low_slot.contains("date")
                || low_slot.contains("time")
                || low_slot.contains("session")
            {
                let mut buf = String::new();
                append_value_text(value, &mut buf);
                if let Some(d) = norma_core::extract_or_resolve_iso_date(&buf, None) {
                    return Some(d);
                }
            }
        }
    }
    None
}

pub(crate) fn append_value_text(val: &AtomValue, buf: &mut String) {
    use std::fmt::Write as _;
    match val {
        AtomValue::Literal(s) | AtomValue::Sym(s) | AtomValue::BlobRef(s) => {
            buf.push(' ');
            buf.push_str(s);
        }
        AtomValue::Int(n) => {
            buf.push(' ');
            let _ = write!(buf, "{n}");
        }
        AtomValue::Bool(b) => {
            buf.push_str(if *b { " true" } else { " false" });
        }
        AtomValue::Tuple(items) => {
            for it in items {
                append_value_text(it, buf);
            }
        }
    }
}

pub(crate) fn atom_plain_text(atom: &Atom) -> Option<String> {
    match &atom.kind {
        AtomKind::State { value, .. } => {
            let mut buf = String::new();
            append_value_text(value, &mut buf);
            let t = buf.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        AtomKind::Operator { domain, .. } => Some(domain.clone()),
        AtomKind::Guard { target, rule, .. } => Some(format!("{target}: {rule}")),
    }
}

fn line_has_label_key(line: &str) -> bool {
    const LABEL_KEYS: &[&str] = &[
        "label",
        "category",
        "sentiment",
        "intent",
        "class",
        "output",
        "answer",
        "tag",
        "topic",
        "type",
        "标签",
        "类别",
        "分类",
        "意图",
        "情感",
        "答案",
        "输出",
    ];
    for (idx, ch) in line.char_indices().take_while(|&(i, _)| i <= 40) {
        if ch == ':' || ch == '：' {
            if let Some(key) = line.get(..idx) {
                return LABEL_KEYS.contains(&key.trim().to_ascii_lowercase().as_str());
            }
            return false;
        }
    }
    false
}

fn line_has_input_key_or_delim(line: &str) -> bool {
    const INPUT_KEYS: &[&str] = &[
        "input",
        "text",
        "sentence",
        "query",
        "review",
        "example",
        "question",
        "utterance",
        "message",
        "passage",
        "document",
        "headline",
        "comment",
        "输入",
        "文本",
        "句子",
        "问题",
        "示例",
        "评论",
    ];
    if ["->", "=>", "\t"].iter().any(|d| line.contains(d)) {
        return true;
    }
    for (idx, ch) in line.char_indices().take_while(|&(i, _)| i <= 40) {
        if ch == ':' || ch == '：' {
            if let Some(key) = line.get(..idx) {
                return INPUT_KEYS.contains(&key.trim().to_ascii_lowercase().as_str());
            }
            return false;
        }
    }
    false
}

pub(crate) fn normalize_exemplar_text(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw_line in raw.lines() {
        let mut line = String::with_capacity(raw_line.len());
        let mut prev_ws = true;
        for ch in raw_line.chars() {
            let c = norma_core::normalize_fullwidth_char(ch);
            if c.is_whitespace() {
                if !prev_ws {
                    line.push(' ');
                    prev_ws = true;
                }
            } else {
                line.push(c);
                prev_ws = false;
            }
        }
        if line.ends_with(' ') {
            line.pop();
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    let mut out = String::with_capacity(raw.len() + 16);
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let next_is_lbl = lines.get(i + 1).is_some_and(|n| line_has_label_key(n));
        if next_is_lbl && !line_has_label_key(line) && !line_has_input_key_or_delim(line) {
            out.push_str("text: ");
        }
        out.push_str(line);
    }
    out
}

pub(crate) fn atom_looks_like_exemplar(atom: &Atom) -> bool {
    let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = &atom.kind
    else {
        return false;
    };
    let AtomValue::Literal(text) = value else {
        return false;
    };
    let low_subj = subject.to_ascii_lowercase();
    let low_slot = slot.to_ascii_lowercase();
    low_subj.starts_with("ex:")
        || low_subj.starts_with("exemplar:")
        || low_subj.starts_with("shot:")
        || low_slot.contains("exemplar")
        || low_slot.contains("label")
        || text.contains("->")
        || text.contains("Label:")
        || text.contains("label:")
}
