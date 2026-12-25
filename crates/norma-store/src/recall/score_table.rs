use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use norma_core::decision_engine::DecisionEngineConfig;
use norma_core::query_planner::{has_narrative_mcq_cues, has_relational_hop_cues};
use norma_core::{
    NO_PARENT_IDX, QueryIntent, QueryTerm, QueryTokenScratch, ScopeKey, TokenKind,
    classify_query_intent, hash_term_u64, lemmatize_english_token, tokenize_query_into,
};
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{
    BlobTokenCache, DocId, SOA_FLAG_GLOBAL_SCOPE, SOA_FLAG_HAS_LEASE, normalize_alias_phrase_into,
};

use super::engine_bridge::BridgeExpansion;
use super::engine_channels::bm25_idf;
use super::engine_diversity::detect_user_and_entity_focus;
use super::entity_state_table::EntityStateTable;
use super::multihop_subengine::{MultiHopAppliedHints, MultiHopPrepared};
use super::types::{CH_REDIRECT, RecallRequest};

pub(super) struct PreparedRecall {
    pub(super) empty_result: Option<(usize, Vec<(DocId, CandScore)>)>,
    pub(super) now_ms: i64,
    pub(super) intent: QueryIntent,
    pub(super) space_cnt: usize,
    pub(super) is_rel_hop: bool,
    pub(super) is_mcq: bool,
    pub(super) is_user_q: bool,
    pub(super) live_n: f32,
    pub(super) keep: usize,
    pub(super) blob_tiles: Option<Arc<BlobTokenCache>>,
    pub(super) blob_tile_4mib_active: bool,
    pub(super) file_probes: std::collections::BTreeMap<std::path::PathBuf, Option<blake3::Hash>>,
    pub(super) bmp_scores_local: Vec<(u32, u32)>,
    pub(super) has_bmp_word_or_cjk: bool,
    pub(super) alias_targets: Vec<String>,
    pub(super) alias_bmp_hits: Vec<(u32, u32)>,
    pub(super) typo_bmp_hits: Vec<(u32, u32)>,
    pub(super) concept_bmp_hits: Vec<(u32, u32)>,
    pub(super) temp_terms: Vec<String>,
    pub(super) temp_bmp_hits: Vec<(u32, u32)>,
    pub(super) bridge: Option<BridgeExpansion>,
    pub(super) subquery_plan: Option<norma_core::SubqueryPlan>,
    pub(super) multihop: Option<MultiHopPrepared>,
    pub(super) multihop_hints: MultiHopAppliedHints,
    pub(super) decision_engine: DecisionEngineConfig,
    pub(super) entity_state_table: Option<Arc<EntityStateTable>>,
}

impl PreparedRecall {
    #[inline]
    pub(super) fn intent(&self) -> QueryIntent {
        self.intent
    }
    #[inline]
    pub(super) fn blob_tiles_ref(&self) -> Option<&BlobTokenCache> {
        self.blob_tiles.as_deref()
    }
}

#[derive(Clone, Copy)]
pub(super) struct RecallParams<'a> {
    pub(super) space_id: &'a str,
    pub(super) target_scope: &'a ScopeKey,
    pub(super) query: &'a str,
    pub(super) active_symbols: &'a [String],
    pub(super) include_quarantine: bool,
    pub(super) session_id: Option<&'a str>,
    pub(super) check_file_anchors: bool,
    pub(super) workspace_dir: Option<&'a Path>,
    pub(super) now_ms: Option<i64>,
    pub(super) external_semantic_seeds: &'a [(String, u64)],
}

impl<'a> RecallParams<'a> {
    #[inline]
    pub(super) fn from_request(req: &'a RecallRequest) -> Self {
        Self {
            space_id: req.space_id.trim(),
            target_scope: &req.target_scope,
            query: req.query.trim(),
            active_symbols: &req.active_symbols,
            include_quarantine: req.include_quarantine,
            session_id: req.session_id.as_deref(),
            check_file_anchors: req.check_file_anchors,
            workspace_dir: req.workspace_dir.as_deref(),
            now_ms: req.now_ms,
            external_semantic_seeds: &req.external_semantic_seeds,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct CandScore {
    pub(super) struct_milli: u32,
    pub(super) trig_milli: u32,
    pub(super) lex_milli: u32,
    pub(super) sem_milli: u32,
    pub(super) channels: u16,
}

impl CandScore {
    #[inline]
    pub(super) fn total_score_milli_bonus(self, base_score_bonus: u32) -> u64 {
        u64::from(self.lex_milli)
            .saturating_mul(2)
            .saturating_add(u64::from(self.trig_milli).saturating_mul(2))
            .saturating_add(u64::from(self.struct_milli))
            .saturating_add(u64::from(self.sem_milli))
            .saturating_add(u64::from(base_score_bonus))
    }
}

#[derive(Default)]
pub(super) struct ScoreTable {
    epoch: u32,
    slots: Vec<(u32, CandScore)>,
    touched: Vec<DocId>,
    max_lex: u32,
}

impl ScoreTable {
    #[inline]
    pub(super) fn reset(&mut self, len: usize) {
        self.touched.clear();
        self.max_lex = 0;
        if self.epoch == u32::MAX {
            for slot in &mut self.slots {
                slot.0 = 0;
            }
            self.epoch = 1;
        } else {
            self.epoch += 1;
        }
        if self.slots.len() < len {
            self.slots.resize(len, (0, CandScore::default()));
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.touched.is_empty()
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.touched.len()
    }

    #[inline]
    pub(super) fn max_lex(&self) -> u32 {
        self.max_lex
    }

    #[inline]
    pub(super) fn get(&self, doc_id: DocId) -> Option<CandScore> {
        self.slots
            .get(doc_id as usize)
            .and_then(|&(ep, sc)| (ep == self.epoch).then_some(sc))
    }

    #[inline]
    pub(super) fn entry_mut(&mut self, doc_id: DocId) -> &mut CandScore {
        let idx = doc_id as usize;
        if idx >= self.slots.len() {
            self.slots.resize(idx + 1, (0, CandScore::default()));
        }
        let slot = &mut self.slots[idx];
        if slot.0 != self.epoch {
            slot.0 = self.epoch;
            slot.1 = CandScore::default();
            self.touched.push(doc_id);
        }
        &mut slot.1
    }

    #[inline]
    pub(super) fn add_lex(&mut self, doc_id: DocId, pts: u32, ch: u16) -> &mut CandScore {
        let idx = doc_id as usize;
        if idx >= self.slots.len() {
            self.slots.resize(idx + 1, (0, CandScore::default()));
        }
        let slot = &mut self.slots[idx];
        if slot.0 != self.epoch {
            slot.0 = self.epoch;
            slot.1 = CandScore::default();
            self.touched.push(doc_id);
        }
        slot.1.lex_milli = slot.1.lex_milli.saturating_add(pts);
        slot.1.channels |= ch;
        if slot.1.lex_milli > self.max_lex {
            self.max_lex = slot.1.lex_milli;
        }
        &mut slot.1
    }

    #[inline]
    pub(super) fn add_lex_if_present(&mut self, doc_id: DocId, pts: u32, ch: u16) {
        if let Some((ep, sc)) = self.slots.get_mut(doc_id as usize)
            && *ep == self.epoch
        {
            sc.lex_milli = sc.lex_milli.saturating_add(pts);
            sc.channels |= ch;
            if sc.lex_milli > self.max_lex {
                self.max_lex = sc.lex_milli;
            }
        }
    }

    #[inline]
    pub(super) fn max_lex_at(&mut self, doc_id: DocId, pts: u32, ch: u16) {
        let sc = self.entry_mut(doc_id);
        if pts > sc.lex_milli {
            sc.lex_milli = pts;
        }
        sc.channels |= ch;
        let new_lex = sc.lex_milli;
        if new_lex > self.max_lex {
            self.max_lex = new_lex;
        }
    }

    #[inline]
    pub(super) fn for_each(&self, mut f: impl FnMut(DocId, CandScore)) {
        for &id in &self.touched {
            if let Some(&(_, sc)) = self.slots.get(id as usize) {
                f(id, sc);
            }
        }
    }
}

pub(super) fn score_redirects(
    soa: &SpaceSoaArena,
    terms: &[QueryTerm],
    live_n: f32,
    scores: &mut ScoreTable,
) -> u64 {
    if soa.meta.redirect_keys.is_empty() {
        return 0;
    }
    let mut redirect_exact_mask = 0u64;

    for (idx, qt) in terms.iter().enumerate() {
        if !matches!(
            qt.kind,
            TokenKind::ExactCompound | TokenKind::SubCompound | TokenKind::CjkTrigram
        ) {
            continue;
        }
        let docs = soa.meta.redirect_docs_for_tok(qt.hash);
        if docs.is_empty() {
            continue;
        }
        let is_ex = qt.kind == TokenKind::ExactCompound;
        if is_ex && idx < 64 {
            redirect_exact_mask |= 1u64 << idx;
        }
        let cnt = docs.len();
        if !is_ex && cnt > 8 {
            continue;
        }
        let idf = bm25_idf(live_n, cnt);
        let lex = if is_ex {
            if cnt <= 2 { 4_600u32 } else { 3_400u32 }
        } else {
            ((idf * 620.0) as u32).clamp(600, 2_200)
        };
        let sm = if is_ex { 1_500 } else { 900 };
        for &doc_id in docs {
            if soa.is_active(doc_id) {
                let sc = scores.add_lex(doc_id, lex, CH_REDIRECT);
                sc.struct_milli = sc.struct_milli.max(sm);
            }
        }
    }

    for qt in terms {
        if matches!(
            qt.kind,
            TokenKind::ExactCompound | TokenKind::SubCompound | TokenKind::CjkTrigram
        ) {
            continue;
        }
        if qt.parent_exact_idx != NO_PARENT_IDX
            && (qt.parent_exact_idx as usize) < 64
            && (redirect_exact_mask & (1u64 << qt.parent_exact_idx)) != 0
        {
            continue;
        }
        let docs = soa.meta.redirect_docs_for_tok(qt.hash);
        if docs.is_empty() || docs.len() > 8 {
            continue;
        }
        let idf = bm25_idf(live_n, docs.len());
        let lex = ((idf * 480.0) as u32).clamp(400, 1_800);
        for &doc_id in docs {
            if soa.is_active(doc_id) {
                let sc = scores.add_lex(doc_id, lex, CH_REDIRECT);
                sc.struct_milli = sc.struct_milli.max(800);
            }
        }
    }
    redirect_exact_mask
}

#[inline]
fn starts_with_icase(s: &str, pfx_lower: &str) -> bool {
    s.as_bytes()
        .get(..pfx_lower.len())
        .is_some_and(|h| h.eq_ignore_ascii_case(pfx_lower.as_bytes()))
}

#[inline]
pub(super) fn fast_classify_query_intent(query: &str) -> QueryIntent {
    if query.len() > 80 {
        return classify_query_intent(query);
    }
    if !query.is_ascii() {
        if query.len() <= 36
            && !query.bytes().any(|b| b == b' ')
            && !query.chars().any(|c| {
                matches!(
                    c,
                    '哪' | '几'
                        | '多'
                        | '什'
                        | '怎'
                        | '总'
                        | '全'
                        | '列'
                        | '分'
                        | '概'
                        | '摘'
                        | '时'
                        | '先'
                        | '后'
                        | '前'
                        | '是'
                        | '吗'
                        | '？'
                        | '?'
                        | '最'
                        | '类'
                        | '过'
                        | '曾'
                        | '有'
                )
            })
        {
            return QueryIntent::SingleFact;
        }
        return classify_query_intent(query);
    }
    let bytes = query.as_bytes();
    if bytes.contains(&b'\'') || bytes.iter().filter(|&&b| b == b' ').count() >= 2 {
        return classify_query_intent(query);
    }
    const INTENT_PFX: [&str; 30] = [
        "classif",
        "categor",
        "summar",
        "synops",
        "chronolog",
        "earliest",
        "what",
        "which",
        "when",
        "how",
        "list",
        "name",
        "all",
        "every",
        "total",
        "count",
        "main",
        "key",
        "whole",
        "entire",
        "overall",
        "recap",
        "before",
        "first",
        "last",
        "sentiment",
        "intent",
        "did",
        "have",
        "whether",
    ];
    for word in query.split_ascii_whitespace() {
        if INTENT_PFX.iter().any(|p| starts_with_icase(word, p)) {
            return classify_query_intent(query);
        }
    }
    QueryIntent::SingleFact
}

#[inline]
pub(super) fn normalize_query_alias_into(query: &str, out: &mut String) {
    if query.is_ascii() {
        out.clear();
        let mut prev_ws = true;
        for &b in query.as_bytes() {
            if b.is_ascii_whitespace() {
                if !prev_ws {
                    out.push(' ');
                    prev_ws = true;
                }
            } else {
                out.push((b as char).to_ascii_lowercase());
                prev_ws = false;
            }
        }
        if out.ends_with(' ') {
            out.pop();
        }
    } else {
        normalize_alias_phrase_into(query, out);
    }
}

#[inline]
pub(super) fn fast_meta_doc_eligible(
    soa: &SpaceSoaArena,
    doc_id: DocId,
    flags: u16,
    target_scope: &ScopeKey,
    now_ms: i64,
) -> Option<bool> {
    let has_global = (flags & SOA_FLAG_GLOBAL_SCOPE) != 0;
    let scope_ok = if has_global || !soa.meta.has_non_global_scope {
        true
    } else {
        let sk = soa.meta.scope_of(doc_id)?;
        sk.subsumes(target_scope)
    };
    let lease_ok = !soa.meta.has_leases
        || (flags & SOA_FLAG_HAS_LEASE) == 0
        || soa.meta.lease_expiry_of(doc_id).is_none_or(|u| u > now_ms);
    Some(scope_ok && lease_ok)
}

const QUERY_PARSE_SLOTS: usize = 512;

pub(super) struct ParsedQueryEntry {
    hash: u64,
    query: Box<str>,
    pub(super) intent: QueryIntent,
    pub(super) space_cnt: usize,
    pub(super) ends_q: bool,
    pub(super) is_rel_hop: bool,
    pub(super) is_mcq: bool,
    pub(super) is_deep_query: bool,
    pub(super) is_nl_question: bool,
    pub(super) is_user_q: bool,
    pub(super) query_entities: Vec<String>,
    pub(super) q_norm: String,
    pub(super) tok: QueryTokenScratch,
    pub(super) q_blob_hashes: Box<[u64]>,
}

impl Default for ParsedQueryEntry {
    fn default() -> Self {
        Self {
            hash: 0,
            query: Box::from(""),
            intent: QueryIntent::SingleFact,
            space_cnt: 0,
            ends_q: false,
            is_rel_hop: false,
            is_mcq: false,
            is_deep_query: false,
            is_nl_question: false,
            is_user_q: false,
            query_entities: Vec::new(),
            q_norm: String::new(),
            tok: QueryTokenScratch::default(),
            q_blob_hashes: Box::new([]),
        }
    }
}

impl ParsedQueryEntry {
    fn rebuild(&mut self, hash: u64, query: &str) {
        self.hash = hash;
        self.query = Box::from(query);
        self.intent = fast_classify_query_intent(query);
        self.space_cnt = query.bytes().filter(|&b| b == b' ').count();
        self.ends_q = query.ends_with('?') || query.ends_with('？');
        let rel_cues =
            (self.ends_q || self.space_cnt >= 2 || query.contains("'s") || !query.is_ascii())
                && has_relational_hop_cues(query);
        let mcq_cues = query.len() >= 20
            && (self.ends_q || self.space_cnt >= 2 || query.contains('(') || !query.is_ascii())
            && has_narrative_mcq_cues(query);
        self.is_rel_hop =
            (self.space_cnt >= 2 || query.contains("'s") || !query.is_ascii()) && rel_cues;
        self.is_mcq =
            (query.len() >= 20 && (self.space_cnt >= 3 || query.contains('('))) && mcq_cues;
        self.is_deep_query = matches!(
            self.intent,
            QueryIntent::MultiSessionEnumeration | QueryIntent::MultiHopRelational
        ) || rel_cues
            || mcq_cues;
        self.is_nl_question = self.ends_q || self.space_cnt >= 5 || query.len() >= 48;
        let (is_user_q, query_entities) = detect_user_and_entity_focus(query);
        self.is_user_q = is_user_q;
        self.query_entities = query_entities;
        normalize_query_alias_into(query, &mut self.q_norm);
        tokenize_query_into(query, &mut self.tok);
        let terms = self.tok.terms();
        let arena = self.tok.arena();
        let mut qh: Vec<u64> = Vec::with_capacity(terms.len().saturating_mul(2));
        for qt in terms {
            qh.push(qt.hash);
            let txt = qt.text(arena);
            if txt.len() >= 4 && txt.is_ascii() {
                let lem = lemmatize_english_token(txt);
                if lem.len() >= 3 && lem != txt {
                    qh.push(hash_term_u64(&lem));
                }
            }
        }
        qh.sort_unstable();
        qh.dedup();
        self.q_blob_hashes = qh.into_boxed_slice();
    }
}

struct ParsedQueryCache {
    slots: Box<[ParsedQueryEntry]>,
}

impl Default for ParsedQueryCache {
    fn default() -> Self {
        let mut v = Vec::with_capacity(QUERY_PARSE_SLOTS);
        v.resize_with(QUERY_PARSE_SLOTS, ParsedQueryEntry::default);
        Self {
            slots: v.into_boxed_slice(),
        }
    }
}

thread_local! {
    static PARSED_QUERY_CACHE: RefCell<ParsedQueryCache> = RefCell::new(ParsedQueryCache::default());
}

pub(super) fn with_parsed_query<R>(query: &str, f: impl FnOnce(&ParsedQueryEntry) -> R) -> R {
    let h = hash_term_u64(query);
    let idx = (h as usize) & (QUERY_PARSE_SLOTS - 1);
    PARSED_QUERY_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let entry = &mut cache.slots[idx];
        if entry.hash != h || entry.query.as_ref() != query {
            entry.rebuild(h, query);
        }
        f(entry)
    })
}
