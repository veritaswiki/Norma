#[path = "native_db_space_query.rs"]
mod query;

use std::cell::RefCell;

use norma_core::fxhash::FxHashMap;
use norma_core::{Atom, BitemporalAblationConfig, DocumentSynopsis, LifecycleState, RedactMode};
use query::tokenize_query_fast;

use crate::bmp::BmpScratch;
use crate::epistemic::{EpistemicResult, EpistemicState};
use crate::error::EngineError;
use crate::graph_recall::{NativeGraphRecall, RecallConfig, RecallScratch};
use crate::hyperedge::{DoubleCsrHypergraph, HyperEdgeRecord};
use crate::hypergraph_ppr::{
    HypergraphPprConfig, HypergraphPprScratch, strongly_local_hypergraph_ppr,
};
use crate::ledger::{EventLedger, EventRecord};
use crate::native_db::codec::{
    SPACE_SECTION_VERSION_V2, SPACE_SECTION_VERSION_V3, SPACE_SECTION_VERSION_V4,
    SPACE_SECTION_VERSION_V6, SPACE_SECTION_VERSION_V7, decode_space_v1, decode_space_v2,
    decode_space_v3_atoms, decode_space_v3_with_events, decode_space_v4_atoms,
    decode_space_v4_with_events, decode_space_v6_atoms, decode_space_v6_with_events,
    parse_section_header,
};
use crate::native_db::soa::{
    SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_QUARANTINE, SpaceSoaArena,
};
use crate::sheaf::{SheafConsistencyReport, compute_coboundary_energy};
use crate::sym_table::SymId;

const SPACE_SECTION_VERSION_V1: u16 = 1;
const WORD_W_Q8: u16 = 256;
const TRI_W_Q8: u16 = 144;

pub(super) struct ThreadLocalRecallBuf {
    pub(super) scratch: RecallScratch,
    pub(super) bmp_scratch: BmpScratch,
    pub(super) ppr_scratch: HypergraphPprScratch,
    pub(super) terms: Vec<(SymId, u16)>,
    pub(super) word_terms: Vec<(SymId, u16)>,
    pub(super) anchors: Vec<(u32, u32)>,
    pub(super) raw_hits: Vec<(u32, u32)>,
    pub(super) masked_bits: Vec<u64>,
}

impl ThreadLocalRecallBuf {
    fn new() -> Self {
        Self {
            scratch: RecallScratch::with_capacity(256, 32, 16),
            bmp_scratch: BmpScratch::with_capacity(32, 64),
            ppr_scratch: HypergraphPprScratch::with_capacity(256),
            terms: Vec::with_capacity(32),
            word_terms: Vec::with_capacity(16),
            anchors: Vec::with_capacity(64),
            raw_hits: Vec::with_capacity(32),
            masked_bits: Vec::new(),
        }
    }
}

thread_local! {
    pub(super) static RECALL_BUF: RefCell<ThreadLocalRecallBuf> = RefCell::new(ThreadLocalRecallBuf::new());
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceSummary {
    pub space_id: String,
    pub head_seq: u64,
    pub atom_count: usize,
    pub active_atom_count: usize,
    pub event_count: u64,
    pub frame_count: usize,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallMatch {
    pub atom: Atom,
    pub score: u32,
    pub doc_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedChainHop {
    pub subject: String,
    pub relation: String,
    pub object: String,
    pub atom_id: Option<String>,
    pub atom_idx: u32,
    pub tx_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRelationChain {
    pub start_subject: String,
    pub final_object: String,
    pub hops: Vec<ResolvedChainHop>,
}

#[derive(Clone, Debug)]
pub(crate) struct SpaceState {
    pub(crate) space_id: String,
    pub(crate) epistemic: EpistemicState,
    pub(crate) recall: NativeGraphRecall,
    pub(crate) soa: SpaceSoaArena,
    pub(crate) double_csr: DoubleCsrHypergraph,
    pub(crate) atom_to_doc: FxHashMap<String, u32>,
    pub(crate) doc_to_atom: Vec<String>,
    pub(crate) entity_to_docs: FxHashMap<String, Vec<u32>>,
    pub(crate) pending_edges: Vec<HyperEdgeRecord>,
    pub(crate) custom_edges: Vec<(u32, String, u32, u16)>,
    pub(crate) origin_sessions: FxHashMap<String, String>,
    pub(crate) prefix_state: Option<(u32, String)>,
    pub(crate) synopses: Vec<DocumentSynopsis>,
    pub(crate) lazy_v6_recall: Option<(u16, Vec<u8>)>,
    pub(crate) recall_built: bool,
    pub(crate) persisted_events_indexed: bool,
    pub(crate) graph_edges_built: bool,
    pub(crate) relation_state_built: bool,
    pub(crate) indexed_ledger_len: usize,
    pub(crate) active_atom_count: usize,
    pub(crate) events_loaded: bool,
    pub(crate) persisted_event_count: u64,
    pub(crate) index_dirty: bool,
    pub(crate) edges_dirty: bool,
    pub(crate) dirty: bool,
    pub(crate) word_bucket: Vec<(u8, u8, u8, SymId)>,
    pub(crate) word_bucket_sym_len: usize,
    pub(crate) bitemporal_cfg: BitemporalAblationConfig,
}

impl SpaceState {
    pub(crate) fn new(space_id: impl Into<String>, redact_mode: RedactMode) -> Self {
        Self {
            space_id: space_id.into(),
            epistemic: EpistemicState::new().with_redact_mode(redact_mode),
            recall: NativeGraphRecall::new(),
            soa: SpaceSoaArena::new(),
            double_csr: DoubleCsrHypergraph::empty(0).unwrap_or_else(|_| DoubleCsrHypergraph {
                v2e_ptr: vec![0],
                e2v_ptr: vec![0],
                ..DoubleCsrHypergraph::default()
            }),
            atom_to_doc: FxHashMap::default(),
            doc_to_atom: Vec::new(),
            entity_to_docs: FxHashMap::default(),
            pending_edges: Vec::new(),
            custom_edges: Vec::new(),
            origin_sessions: FxHashMap::default(),
            prefix_state: None,
            synopses: Vec::new(),
            lazy_v6_recall: None,
            recall_built: false,
            persisted_events_indexed: false,
            graph_edges_built: false,
            relation_state_built: false,
            indexed_ledger_len: 0,
            active_atom_count: 0,
            events_loaded: true,
            persisted_event_count: 0,
            index_dirty: false,
            edges_dirty: false,
            dirty: false,
            word_bucket: Vec::new(),
            word_bucket_sym_len: 0,
            bitemporal_cfg: BitemporalAblationConfig::from_env(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_decoded_lazy(
        space_id: String,
        epistemic: EpistemicState,
        mut doc_order: Vec<String>,
        mut custom_edges: Vec<(u32, String, u32, u16)>,
        active_atom_count: usize,
        mut origin_sessions: FxHashMap<String, String>,
        events_loaded: bool,
        persisted_event_count: u64,
        prebuilt_soa: Option<SpaceSoaArena>,
    ) -> EpistemicResult<Self> {
        doc_order.shrink_to_fit();
        custom_edges.shrink_to_fit();
        origin_sessions.shrink_to_fit();
        let mut atom_to_doc =
            FxHashMap::with_capacity_and_hasher(doc_order.len(), Default::default());
        for (i, aid) in doc_order.iter().enumerate() {
            atom_to_doc.insert(aid.clone(), i as u32);
        }
        let soa = match prebuilt_soa {
            Some(s) => s,
            None => {
                let head_seq = epistemic.spaces().get(&space_id).map_or(0, |m| m.head_seq);
                let mut s = SpaceSoaArena::new();
                if !doc_order.is_empty() {
                    s.rebuild_from_atoms(&doc_order, &epistemic, head_seq)?;
                }
                s
            }
        };
        Ok(Self {
            space_id,
            epistemic,
            recall: NativeGraphRecall::new(),
            soa,
            double_csr: DoubleCsrHypergraph::empty(0).unwrap_or_else(|_| DoubleCsrHypergraph {
                v2e_ptr: vec![0],
                e2v_ptr: vec![0],
                ..DoubleCsrHypergraph::default()
            }),
            atom_to_doc,
            doc_to_atom: doc_order,
            entity_to_docs: FxHashMap::default(),
            pending_edges: Vec::new(),
            custom_edges,
            origin_sessions,
            prefix_state: None,
            synopses: Vec::new(),
            lazy_v6_recall: None,
            recall_built: false,
            persisted_events_indexed: false,
            graph_edges_built: false,
            relation_state_built: false,
            indexed_ledger_len: 0,
            active_atom_count,
            events_loaded,
            persisted_event_count,
            index_dirty: false,
            edges_dirty: false,
            dirty: false,
            word_bucket: Vec::new(),
            word_bucket_sym_len: 0,
            bitemporal_cfg: BitemporalAblationConfig::from_env(),
        })
    }

    pub(crate) fn from_epistemic_state(
        space_id: String,
        epistemic: EpistemicState,
        doc_order: Option<Vec<String>>,
        custom_edges: Vec<(u32, String, u32, u16)>,
    ) -> EpistemicResult<Self> {
        let active_atom_count = epistemic
            .atoms()
            .values()
            .filter(|a| a.status == LifecycleState::Active)
            .count();
        let ev_count = epistemic.ledger().len() as u64;
        Self::from_decoded_lazy(
            space_id,
            epistemic,
            doc_order.unwrap_or_default(),
            custom_edges,
            active_atom_count,
            FxHashMap::default(),
            true,
            ev_count,
            None,
        )
    }

    pub(crate) fn refresh_active_count(&mut self) {
        self.active_atom_count = self
            .epistemic
            .atoms()
            .values()
            .filter(|a| a.status == LifecycleState::Active)
            .count();
    }

    pub(crate) fn total_event_count(&self) -> u64 {
        if self.events_loaded || self.epistemic.ledger().base_seq() > 0 {
            self.epistemic.ledger().len() as u64
        } else {
            self.persisted_event_count
        }
    }

    pub(crate) fn unload_persisted_events(&mut self) {
        if !self.events_loaded {
            return;
        }
        let cnt = self.epistemic.ledger().len() as u64;
        self.persisted_event_count = cnt;
        if cnt == 0 {
            return;
        }
        let head_seq = self.epistemic.ledger().head_seq();
        let head_hash = self.epistemic.ledger().head_hash();
        *self.epistemic.ledger_mut() = EventLedger::with_cursor(head_seq, head_hash);
        self.events_loaded = false;
        self.persisted_events_indexed = !self.index_dirty
            && self.indexed_ledger_len == cnt as usize
            && (self.recall_built || self.lazy_v6_recall.is_some());
        if self.persisted_events_indexed {
            self.indexed_ledger_len = cnt as usize;
        } else {
            self.lazy_v6_recall = None;
            self.recall_built = false;
            self.indexed_ledger_len = 0;
        }
        self.entity_to_docs.shrink_to_fit();
        self.pending_edges.shrink_to_fit();
        self.origin_sessions.shrink_to_fit();
        self.atom_to_doc.shrink_to_fit();
        self.doc_to_atom.shrink_to_fit();
        self.custom_edges.shrink_to_fit();
        self.soa.shrink_arenas();
        self.recall.shrink_to_fit();
    }

    pub(crate) fn encode_section_bytes_opts(
        &self,
        high_compress: bool,
        include_recall: bool,
    ) -> EpistemicResult<Vec<u8>> {
        crate::native_db::codec::encode_space_v6_opts(self, high_compress, include_recall)
    }

    pub(crate) fn decode_section_bytes(
        bytes: &[u8],
        redact_mode: RedactMode,
    ) -> EpistemicResult<Self> {
        let version = parse_section_header(bytes)?;
        if version == SPACE_SECTION_VERSION_V6 || version == SPACE_SECTION_VERSION_V7 {
            return decode_space_v6_atoms(bytes, redact_mode);
        }
        if version == SPACE_SECTION_VERSION_V4 {
            return decode_space_v4_atoms(bytes, redact_mode);
        }
        if version == SPACE_SECTION_VERSION_V3 {
            return decode_space_v3_atoms(bytes, redact_mode);
        }
        if version == SPACE_SECTION_VERSION_V2 {
            return decode_space_v2(bytes, redact_mode);
        }
        if version != SPACE_SECTION_VERSION_V1 {
            return Err(EngineError::UnsupportedVersion(version).into());
        }
        decode_space_v1(bytes, redact_mode)
    }

    pub(crate) fn decode_section_with_events(
        bytes: &[u8],
        redact_mode: RedactMode,
        after_seq: u64,
        limit: usize,
    ) -> EpistemicResult<(Self, Vec<EventRecord>)> {
        let version = parse_section_header(bytes)?;
        if version == SPACE_SECTION_VERSION_V6 || version == SPACE_SECTION_VERSION_V7 {
            return decode_space_v6_with_events(bytes, redact_mode, after_seq, limit);
        }
        if version == SPACE_SECTION_VERSION_V4 {
            return decode_space_v4_with_events(bytes, redact_mode, after_seq, limit);
        }
        if version == SPACE_SECTION_VERSION_V3 {
            return decode_space_v3_with_events(bytes, redact_mode, after_seq, limit);
        }
        let space = Self::decode_section_bytes(bytes, redact_mode)?;
        let sp = space.space_id.clone();
        let events = space
            .epistemic
            .ledger()
            .events_after(Some(&sp), after_seq, limit)
            .into_iter()
            .cloned()
            .collect();
        Ok((space, events))
    }

    pub(crate) fn summary(&self) -> SpaceSummary {
        let meta = self.epistemic.spaces().get(&self.space_id);
        SpaceSummary {
            space_id: self.space_id.clone(),
            head_seq: meta.map_or(self.epistemic.ledger().head_seq(), |m| m.head_seq),
            atom_count: self.epistemic.atoms().len(),
            active_atom_count: self.active_atom_count,
            event_count: self.total_event_count(),
            frame_count: self.epistemic.frames().len(),
            created_at_ms: meta.map_or(0, |m| m.created_at_ms),
        }
    }

    pub(crate) fn recall(
        &self,
        query: &str,
        cfg: &RecallConfig,
    ) -> EpistemicResult<Vec<RecallMatch>> {
        if query.trim().is_empty() || cfg.top_k == 0 || self.doc_to_atom.is_empty() {
            return Ok(Vec::new());
        }
        RECALL_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let ThreadLocalRecallBuf {
                scratch,
                terms,
                anchors,
                raw_hits,
                ..
            } = &mut *buf;
            tokenize_query_fast(&self.recall, query, terms);
            if terms.is_empty() {
                return Ok(Vec::new());
            }
            let anchor_k = cfg.top_k.saturating_mul(2).max(16);
            self.recall
                .score_terms_into(terms, anchor_k, scratch, anchors);
            if anchors.is_empty() {
                return Ok(Vec::new());
            }
            if cfg.hops == 0 && cfg.turn_window == 0 && cfg.round_robin_max_per_session.is_none() {
                anchors.truncate(cfg.top_k);
                return Ok(self.materialize_matches(anchors));
            }
            if let Some(&(_, top_score)) = anchors.first() {
                let cutoff = top_score / 4;
                let max_anchors = cfg.top_k.clamp(1, 8);
                let mut keep = 0usize;
                for &(_, sc) in anchors.iter() {
                    if keep < max_anchors && (keep == 0 || sc >= cutoff) {
                        keep += 1;
                    } else {
                        break;
                    }
                }
                anchors.truncate(keep);
            }
            self.recall
                .diffuse_bidirectional_into(anchors, cfg, scratch, raw_hits)?;
            Ok(self.materialize_matches(raw_hits))
        })
    }

    fn materialize_matches(&self, hits: &[(u32, u32)]) -> Vec<RecallMatch> {
        let mut out = Vec::with_capacity(hits.len());
        for &(doc_id, score) in hits {
            let atom_opt = self
                .doc_to_atom
                .get(doc_id as usize)
                .and_then(|aid| self.epistemic.get_atom(aid));
            if let Some(atom) = atom_opt
                && atom.status == LifecycleState::Active
            {
                out.push(RecallMatch {
                    atom: atom.clone(),
                    score,
                    doc_id,
                });
            }
        }
        out
    }

    pub(crate) fn resolve_relation_chain(
        &self,
        start_subject: &str,
        relation_hops: &[&str],
    ) -> Option<ResolvedRelationChain> {
        let start_key = format!("ent:{}", start_subject.trim());
        let start_sym = self.recall.sym.get_id(&start_key)?;
        let mut rel_syms = Vec::with_capacity(relation_hops.len());
        for &rel in relation_hops {
            let rel_sym = self.recall.sym.get_id(&format!("rel:{}", rel.trim()))?;
            rel_syms.push(rel_sym);
        }
        let chain = self
            .recall
            .relation_state
            .resolve_chain(start_sym, &rel_syms)?;
        let mut hops = Vec::with_capacity(chain.hops.len());
        for hop in chain.hops {
            let subject = strip_prefix(self.recall.sym.get_str(hop.subj_sym)?, "ent:");
            let relation = strip_prefix(self.recall.sym.get_str(hop.rel_sym)?, "rel:");
            let object = strip_prefix(self.recall.sym.get_str(hop.obj_sym)?, "ent:");
            let atom_id = self.doc_to_atom.get(hop.atom_idx as usize).cloned();
            hops.push(ResolvedChainHop {
                subject,
                relation,
                object,
                atom_id,
                atom_idx: hop.atom_idx,
                tx_seq: hop.tx_seq,
            });
        }
        let final_object = strip_prefix(self.recall.sym.get_str(chain.final_obj)?, "ent:");
        Some(ResolvedRelationChain {
            start_subject: start_subject.trim().to_owned(),
            final_object,
            hops,
        })
    }

    pub(crate) fn turn_neighbors(&self, atom_id: &str, window: usize) -> Vec<Atom> {
        let Some(&doc_id) = self.atom_to_doc.get(atom_id) else {
            return Vec::new();
        };
        let neighbor_docs = self.recall.turn_chain.neighbors(doc_id, window);
        let mut out = Vec::with_capacity(neighbor_docs.len());
        for nid in neighbor_docs {
            if let Some(aid) = self.doc_to_atom.get(nid as usize)
                && let Some(atom) = self.epistemic.get_atom(aid)
            {
                out.push(atom.clone());
            }
        }
        out
    }

    pub(crate) fn round_robin_sessions(
        &self,
        scored_atoms: &[(String, u32)],
        max_per_session: usize,
        limit: usize,
    ) -> Vec<(String, u32)> {
        let mut mapped = Vec::with_capacity(scored_atoms.len());
        for (aid, score) in scored_atoms {
            if let Some(&doc_id) = self.atom_to_doc.get(aid) {
                mapped.push((doc_id, *score));
            }
        }
        let selected =
            self.recall
                .turn_chain
                .round_robin_session_select(&mapped, max_per_session, limit);
        let mut out = Vec::with_capacity(selected.len());
        for (doc_id, score) in selected {
            if let Some(aid) = self.doc_to_atom.get(doc_id as usize) {
                out.push((aid.clone(), score));
            }
        }
        out
    }

    pub(crate) fn materialize_atoms(&self, doc_ids: &[u32]) -> Vec<Atom> {
        let mut out = Vec::with_capacity(doc_ids.len());
        for &doc_id in doc_ids {
            if let Some(aid) = self.doc_to_atom.get(doc_id as usize)
                && let Some(atom) = self.epistemic.get_atom(aid)
            {
                out.push(atom.clone());
            }
        }
        out
    }

    pub(crate) fn recall_unified(
        &self,
        cfg: &RecallConfig,
        query_terms: &[&str],
        active_symbols: &[&str],
    ) -> EpistemicResult<Vec<RecallMatch>> {
        if cfg.top_k == 0 || self.doc_to_atom.is_empty() {
            return Ok(Vec::new());
        }
        let terms = self.intern_query_terms(query_terms);
        let mut anchors = Vec::with_capacity(cfg.top_k.saturating_mul(2).max(16));
        self.score_doc_ids(
            &terms,
            active_symbols,
            cfg.top_k.saturating_mul(2).max(16),
            &mut anchors,
        );
        if anchors.is_empty() {
            return Ok(Vec::new());
        }
        if cfg.hops == 0 && cfg.turn_window == 0 && cfg.round_robin_max_per_session.is_none() {
            anchors.truncate(cfg.top_k);
            return Ok(self.materialize_matches(&anchors));
        }
        RECALL_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let ThreadLocalRecallBuf {
                scratch, raw_hits, ..
            } = &mut *buf;
            self.recall
                .diffuse_bidirectional_into(&anchors, cfg, scratch, raw_hits)?;
            Ok(self.materialize_matches(raw_hits))
        })
    }

    pub(crate) fn local_hypergraph_ppr(
        &self,
        seeds: &[(u32, u32)],
        cfg: &HypergraphPprConfig,
        top_k: usize,
    ) -> Vec<(u32, u32)> {
        if top_k == 0 || seeds.is_empty() || self.double_csr.edge_meta.is_empty() {
            return Vec::new();
        }
        RECALL_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let ThreadLocalRecallBuf {
                ppr_scratch,
                raw_hits,
                ..
            } = &mut *buf;
            if strongly_local_hypergraph_ppr(&self.double_csr, seeds, cfg, ppr_scratch, raw_hits)
                .is_err()
            {
                return Vec::new();
            }
            if raw_hits.len() > top_k {
                raw_hits.truncate(top_k);
            }
            raw_hits.clone()
        })
    }

    pub(crate) fn sheaf_conflict_peers(&self, observed_docs: &[u32]) -> Vec<u32> {
        if self.double_csr.edge_meta.is_empty() || observed_docs.len() < 2 {
            return Vec::new();
        }
        let n = self.soa.len().max(self.double_csr.num_vertices());
        let has_contested = observed_docs.iter().any(|&doc_id| {
            let idx = doc_id as usize;
            idx < n && (self.soa.flag(idx) & (SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE)) != 0
        });
        if !has_contested {
            return Vec::new();
        }
        let mut node_states = vec![0i32; n];
        for &doc_id in observed_docs {
            let idx = doc_id as usize;
            if idx >= n {
                continue;
            }
            let f = self.soa.flag(idx);
            if (f & SOA_FLAG_ACTIVE) != 0 {
                node_states[idx] = 1;
            } else if (f & (SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE)) != 0 {
                node_states[idx] = -1;
            }
        }
        let report = compute_coboundary_energy(&self.double_csr, &[], &node_states);
        if report.consistent {
            return Vec::new();
        }
        let mut peers = Vec::new();
        for eid in report.conflict_hyperedges {
            for &v in self.double_csr.edge_vertices(eid) {
                if !peers.contains(&v) {
                    peers.push(v);
                }
            }
        }
        peers
    }

    pub(crate) fn check_sheaf_consistency(&self) -> SheafConsistencyReport {
        if self.double_csr.edge_meta.is_empty() {
            return SheafConsistencyReport {
                total_energy_q16: 0,
                conflict_hyperedges: Vec::new(),
                consistent: true,
            };
        }
        let n = self.soa.len().max(self.double_csr.num_vertices());
        let mut node_states = Vec::with_capacity(n);
        for i in 0..n {
            let f = self.soa.flag(i);
            let s = if (f & SOA_FLAG_ACTIVE) != 0 {
                1
            } else if (f & (SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE)) != 0 {
                -1
            } else {
                0
            };
            node_states.push(s);
        }
        compute_coboundary_energy(&self.double_csr, &[], &node_states)
    }
}

fn strip_prefix(raw: &str, prefix: &str) -> String {
    raw.strip_prefix(prefix).unwrap_or(raw).to_owned()
}
