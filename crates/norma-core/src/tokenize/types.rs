use std::cell::RefCell;

use crate::fxhash::FxHashMap;

pub const LEXICAL_HASH_TAG: u8 = 0x01;
pub const CHAR_TRIGRAM_HASH_TAG: u8 = 0x02;
pub const NO_PARENT_IDX: u16 = u16::MAX;
pub(super) const MAX_DOC_CJK_UNIGRAMS: usize = 64;
pub(super) const STACK_EDIT_MAX_LEN: usize = 64;
const SMALL_DEDUP_CAP: usize = 24;

#[inline]
#[must_use]
pub const fn hash_token_u64(kind_tag: u8, bytes: &[u8]) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = (0xcbf2_9ce4_8422_2325_u64 ^ kind_tag as u64).wrapping_mul(FNV_PRIME);
    let mut i = 0;
    while i < bytes.len() {
        h = (h ^ bytes[i] as u64).wrapping_mul(FNV_PRIME);
        i += 1;
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[inline]
#[must_use]
pub const fn hash_term_u64(text: &str) -> u64 {
    hash_token_u64(LEXICAL_HASH_TAG, text.as_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TokenKind {
    ExactCompound,
    SubCompound,
    CjkTrigram,
    SepFolded,
    CjkBigram,
    SubToken,
    CjkUnigram,
}

impl TokenKind {
    #[inline]
    #[must_use]
    pub const fn default_weight_milli(self) -> u16 {
        match self {
            Self::ExactCompound => 3_000,
            Self::SubCompound | Self::CjkTrigram => 2_200,
            Self::SepFolded => 1_800,
            Self::CjkBigram => 1_500,
            Self::SubToken => 1_000,
            Self::CjkUnigram => 400,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenizedTerm {
    pub hash: u64,
    pub text: String,
    pub kind: TokenKind,
    pub weight_milli: u16,
    pub tf: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryTerm {
    pub hash: u64,
    pub text_start: u32,
    pub text_len: u16,
    pub kind: TokenKind,
    pub weight_milli: u16,
    pub tf: u16,
    pub parent_exact_idx: u16,
    pub cjk_tri_span: u16,
}

impl QueryTerm {
    #[inline]
    #[must_use]
    pub fn text<'a>(&self, arena: &'a str) -> &'a str {
        let s = self.text_start as usize;
        arena
            .get(s..s.saturating_add(usize::from(self.text_len)))
            .unwrap_or("")
    }
}

pub(super) struct QueryAcc {
    pub(super) terms: Vec<QueryTerm>,
    pub(super) text_arena: String,
    dedup_small: [u64; SMALL_DEDUP_CAP],
    dedup_small_len: u8,
    dedup_map: FxHashMap<u64, u32>,
    using_map: bool,
    last_span: Vec<u32>,
    pub(super) cjk_unigrams_added: usize,
    pub(super) has_cjk_bigram: bool,
    pub(super) had_fullwidth: bool,
    pub(super) is_query: bool,
}

impl Default for QueryAcc {
    fn default() -> Self {
        Self {
            terms: Vec::new(),
            text_arena: String::new(),
            dedup_small: [0; SMALL_DEDUP_CAP],
            dedup_small_len: 0,
            dedup_map: FxHashMap::default(),
            using_map: false,
            last_span: Vec::new(),
            cjk_unigrams_added: 0,
            has_cjk_bigram: false,
            had_fullwidth: false,
            is_query: true,
        }
    }
}

impl QueryAcc {
    pub(super) fn clear(&mut self, is_query: bool) {
        self.terms.clear();
        self.text_arena.clear();
        self.last_span.clear();
        if self.using_map {
            self.dedup_map.clear();
            self.using_map = false;
        }
        (self.dedup_small_len, self.cjk_unigrams_added) = (0, 0);
        (self.has_cjk_bigram, self.had_fullwidth, self.is_query) = (false, false, is_query);
    }

    #[inline]
    fn find_idx(&self, hash: u64) -> Option<usize> {
        if self.using_map {
            self.dedup_map.get(&hash).map(|&i| i as usize)
        } else {
            self.dedup_small
                .iter()
                .take(usize::from(self.dedup_small_len))
                .position(|&h| h == hash)
        }
    }

    #[inline]
    pub(super) fn emit_default(
        &mut self,
        span_id: u32,
        text: &str,
        kind: TokenKind,
        parent: u16,
    ) -> u16 {
        self.emit(
            span_id,
            text,
            kind,
            kind.default_weight_milli(),
            parent,
            NO_PARENT_IDX,
        )
    }

    pub(super) fn emit(
        &mut self,
        span_id: u32,
        text: &str,
        kind: TokenKind,
        weight_milli: u16,
        parent_exact_idx: u16,
        cjk_tri_span: u16,
    ) -> u16 {
        if text.is_empty() {
            return NO_PARENT_IDX;
        }
        let hash = hash_term_u64(text);
        if let Some(idx) = self.find_idx(hash) {
            let ex = &mut self.terms[idx];
            if weight_milli > ex.weight_milli {
                (ex.weight_milli, ex.kind) = (weight_milli, kind);
                self.has_cjk_bigram |= kind == TokenKind::CjkBigram;
            }
            if ex.parent_exact_idx != parent_exact_idx {
                ex.parent_exact_idx = NO_PARENT_IDX;
            }
            if ex.cjk_tri_span != cjk_tri_span {
                ex.cjk_tri_span = NO_PARENT_IDX;
            }
            if self.last_span[idx] != span_id {
                ex.tf = ex.tf.saturating_add(1);
                self.last_span[idx] = span_id;
            }
            return u16::try_from(idx).unwrap_or(NO_PARENT_IDX);
        }
        if kind == TokenKind::CjkUnigram && !self.is_query {
            if self.cjk_unigrams_added >= MAX_DOC_CJK_UNIGRAMS {
                return NO_PARENT_IDX;
            }
            self.cjk_unigrams_added += 1;
        }
        let (Ok(idx_u32), Ok(text_start), Ok(text_len)) = (
            u32::try_from(self.terms.len()),
            u32::try_from(self.text_arena.len()),
            u16::try_from(text.len()),
        ) else {
            return NO_PARENT_IDX;
        };
        let small_len = usize::from(self.dedup_small_len);
        if !self.using_map && small_len < SMALL_DEDUP_CAP {
            self.dedup_small[small_len] = hash;
            self.dedup_small_len = (small_len + 1) as u8;
        } else {
            if !self.using_map {
                self.dedup_map.reserve(SMALL_DEDUP_CAP + 8);
                for (i, &h) in self.dedup_small.iter().enumerate() {
                    self.dedup_map.insert(h, i as u32);
                }
                self.using_map = true;
            }
            self.dedup_map.insert(hash, idx_u32);
        }
        self.has_cjk_bigram |= kind == TokenKind::CjkBigram;
        self.text_arena.push_str(text);
        self.terms.push(QueryTerm {
            hash,
            text_start,
            text_len,
            kind,
            weight_milli,
            tf: 1,
            parent_exact_idx,
            cjk_tri_span,
        });
        self.last_span.push(span_id);
        u16::try_from(idx_u32).unwrap_or(NO_PARENT_IDX)
    }
}

#[derive(Default)]
pub(super) struct TechScratch {
    pub(super) lower_buf: String,
    pub(super) fold_buf: String,
    pub(super) piece_lower_buf: String,
}

#[derive(Default)]
pub(super) struct QueryWorkBufs {
    pub(super) tech_buf: String,
    pub(super) tech_scratch: TechScratch,
    pub(super) cjk_offsets: Vec<usize>,
    pub(super) other_word_buf: String,
}

#[derive(Default)]
pub struct QueryTokenScratch {
    pub(super) acc: QueryAcc,
    pub(super) work: QueryWorkBufs,
}

impl QueryTokenScratch {
    #[inline]
    #[must_use]
    pub fn terms(&self) -> &[QueryTerm] {
        &self.acc.terms
    }
    #[inline]
    #[must_use]
    pub fn arena(&self) -> &str {
        &self.acc.text_arena
    }
    #[inline]
    #[must_use]
    pub fn term_text(&self, term: &QueryTerm) -> &str {
        term.text(&self.acc.text_arena)
    }

    pub fn trim_excess_capacity(&mut self) {
        if self.acc.terms.capacity() > 512 {
            (self.acc.terms, self.acc.last_span) = (Vec::new(), Vec::new());
        }
        if self.acc.text_arena.capacity() > 16_384 {
            self.acc.text_arena = String::new();
        }
        if self.acc.dedup_map.capacity() > 512 {
            (self.acc.dedup_map, self.acc.using_map) = (FxHashMap::default(), false);
        }
        if self.work.cjk_offsets.capacity() > 512 {
            self.work.cjk_offsets = Vec::new();
        }
        for s in [
            &mut self.work.tech_buf,
            &mut self.work.tech_scratch.lower_buf,
            &mut self.work.tech_scratch.fold_buf,
            &mut self.work.tech_scratch.piece_lower_buf,
            &mut self.work.other_word_buf,
        ] {
            if s.capacity() > 1_024 {
                *s = String::new();
            }
        }
    }
}

thread_local! {
    static DOC_TOKEN_SCRATCH: RefCell<QueryTokenScratch> = RefCell::new(QueryTokenScratch::default());
}

#[inline]
pub(super) fn with_doc_scratch<R>(f: impl FnOnce(&mut QueryTokenScratch) -> R) -> R {
    DOC_TOKEN_SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let out = f(&mut guard);
            guard.trim_excess_capacity();
            out
        } else {
            f(&mut QueryTokenScratch::default())
        }
    })
}
