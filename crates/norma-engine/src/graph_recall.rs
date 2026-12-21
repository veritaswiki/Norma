#[path = "graph_recall_codec.rs"]
mod codec;
#[path = "graph_recall_delta.rs"]
mod delta;

use codec::{for_each_token, for_each_token_with_case};
pub(crate) use delta::mask_override_bits;

use norma_core::fxhash::FxHashMap;

use crate::bitemporal::BitemporalIntervalTree;
pub use crate::bm25f::{
    BM25F_DEFAULT_AVG_Q8, BM25F_DEFAULT_INV_AVG_Q16, FIELD_ATTACHMENT_META, FIELD_BLOB_TILE,
    FIELD_BODY, FIELD_ENTITY, FIELD_INHERITED_ENTITY, FIELD_NUMBER_UNIT, FIELD_ONTOLOGY_ISA,
    FIELD_ONTOLOGY_SYN, FIELD_SLOT_CANONICAL, FIELD_TEMPORAL_ISO, FIELD_TITLE, FIELD_TRIGRAM,
    NUM_BM25F_FIELDS, compute_avg_field_lens_q8, compute_inv_avg_field_lens_q16,
    compute_norm_teb_q8,
};
use crate::error::EngineResult;
use crate::graphblas::{
    GraphBlasScratch, MaxTimesQ16Semiring, PlusTimesQ16Semiring, Semiring, multi_hop_recall_into,
    top_k_in_place,
};
use crate::hyperedge::{HyperEdgeCsr, HyperEdgeRecord};
use crate::postings::{PostingEntry, PostingsIndex};
use crate::relation_state::RelationStateIndex;
use crate::sym_table::{SymId, SymTable};
use crate::turn_chain::{RoundRobinScratch, TurnAdjacencyIndex};

pub const HUB_DEGREE_LIMIT: u32 = 96;

const HOP_DAMPING_Q16: u64 = 55_705;
const WORD_W_Q8: u16 = 256;
const TRI_W_Q8: u16 = 144;
const BLOCK_SIZE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffusionSemiring {
    MaxTimes,
    PlusTimes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecallConfig {
    pub hops: usize,
    pub top_k: usize,
    pub semiring: DiffusionSemiring,
    pub rel_filter: Option<u32>,
    pub reverse_weight_q16: u16,
    pub turn_window: usize,
    pub turn_boost_q16: u16,
    pub round_robin_max_per_session: Option<usize>,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            hops: 2,
            top_k: 16,
            semiring: DiffusionSemiring::MaxTimes,
            rel_filter: None,
            reverse_weight_q16: 49_152,
            turn_window: 1,
            turn_boost_q16: 16_384,
            round_robin_max_per_session: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecallScratch {
    pub graph: GraphBlasScratch<u32>,
    pub round_robin: RoundRobinScratch,
    slots: Vec<(u32, u32)>,
    touched: Vec<u32>,
    generation: u32,
    ranked_terms: Vec<(SymId, u16, u32, u32)>,
    frontier_a: Vec<(u32, u32)>,
    frontier_b: Vec<(u32, u32)>,
    anchor_buf: Vec<(u32, u32)>,
    u32_buf: Vec<u32>,
}

impl RecallScratch {
    pub fn with_capacity(num_nodes: usize, max_terms: usize, max_sessions: usize) -> Self {
        Self {
            graph: GraphBlasScratch::with_capacity(num_nodes, 0u32),
            round_robin: RoundRobinScratch::with_capacity(num_nodes, max_sessions),
            slots: vec![(0, 0); num_nodes],
            touched: Vec::with_capacity(num_nodes),
            generation: 0,
            ranked_terms: Vec::with_capacity(max_terms),
            frontier_a: Vec::with_capacity(num_nodes),
            frontier_b: Vec::with_capacity(num_nodes),
            anchor_buf: Vec::with_capacity(num_nodes),
            u32_buf: Vec::with_capacity(num_nodes.max(16)),
        }
    }

    pub fn capacities(&self) -> (usize, usize, usize, usize) {
        let (s, t) = (self.slots.capacity(), self.touched.capacity());
        (s, t, self.frontier_a.capacity(), self.anchor_buf.capacity())
    }

    fn next_stamp(&mut self) -> u32 {
        if self.generation == u32::MAX {
            self.slots.fill((0, 0));
            self.generation = 0;
        }
        self.generation += 1;
        self.touched.clear();
        self.generation
    }

    fn add_score(&mut self, node: u32, delta: u32, stamp: u32) {
        if delta == 0 {
            return;
        }
        let idx = node as usize;
        self.slots.resize(self.slots.len().max(idx + 1), (0, 0));
        if let Some(slot) = self.slots.get_mut(idx) {
            if slot.0 != stamp {
                *slot = (stamp, delta);
                self.touched.push(node);
            } else {
                slot.1 = slot.1.saturating_add(delta);
            }
        }
    }

    fn drain_to(&self, dst: &mut Vec<(u32, u32)>) {
        dst.clear();
        for &n in &self.touched {
            let v = self.slots.get(n as usize).map_or(0, |s| s.1);
            if v > 0 {
                dst.push((n, v));
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NativeGraphRecall {
    pub sym: SymTable,
    pub relation_state: RelationStateIndex,
    pub turn_chain: TurnAdjacencyIndex,
    pub bitemporal: BitemporalIntervalTree,
    pub fwd_csr: HyperEdgeCsr,
    pub rev_csr: HyperEdgeCsr,
    pub postings: PostingsIndex,
    raw_edges: Vec<HyperEdgeRecord>,
    doc_lengths: Vec<u32>,
    avg_doc_len_q8: u32,
    field_lens: Vec<[u16; NUM_BM25F_FIELDS]>,
    norm_teb: Vec<[u16; 3]>,
    avg_field_len_q8: [u32; NUM_BM25F_FIELDS],
    inv_avg_field_len_q16: [u32; NUM_BM25F_FIELDS],
    node_degree: Vec<u32>,
    active_bits: Option<Vec<u64>>,
    indexed_terms: Vec<SymId>,
    term_max_q16: FxHashMap<u32, u32>,
    delta_postings: FxHashMap<u32, Vec<PostingEntry>>,
    delta_docs: Vec<u32>,
    delta_override_docs: Vec<u32>,
    lex_canon_cache: Vec<u32>,
}

impl NativeGraphRecall {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn node_degree(&self, node: u32) -> u32 {
        self.node_degree.get(node as usize).copied().unwrap_or(0)
    }

    pub fn is_hub_isolated(&self, node: u32) -> bool {
        self.node_degree(node) > HUB_DEGREE_LIMIT
    }

    pub fn set_active_doc_mask(&mut self, bits: &[u64]) {
        self.active_bits = Some(bits.to_vec());
    }

    pub fn set_doc_active(&mut self, doc_id: u32, active: bool) {
        let wi = (doc_id as usize) >> 6;
        let cap = self.fwd_csr.num_nodes().max(self.doc_lengths.len());
        let bits = self
            .active_bits
            .get_or_insert_with(|| vec![u64::MAX; cap.max(doc_id as usize + 1).div_ceil(64)]);
        bits.resize(bits.len().max(wi + 1), 0);
        if let Some(w) = bits.get_mut(wi) {
            let bit = 1u64 << (doc_id & 63);
            *w = if active { *w | bit } else { *w & !bit };
        }
    }

    pub fn doc_lengths(&self) -> &[u32] {
        &self.doc_lengths
    }

    pub fn avg_doc_len_q8(&self) -> u32 {
        self.avg_doc_len_q8
    }

    pub fn field_lens(&self) -> &[[u16; NUM_BM25F_FIELDS]] {
        &self.field_lens
    }

    pub fn norm_teb(&self) -> &[[u16; 3]] {
        &self.norm_teb
    }

    pub fn avg_field_len_q8(&self) -> &[u32; NUM_BM25F_FIELDS] {
        &self.avg_field_len_q8
    }

    pub fn inv_avg_field_len_q16(&self) -> &[u32; NUM_BM25F_FIELDS] {
        &self.inv_avg_field_len_q16
    }

    pub fn active_bits(&self) -> Option<&[u64]> {
        self.active_bits.as_deref()
    }

    pub fn raw_edges(&self) -> &[HyperEdgeRecord] {
        &self.raw_edges
    }

    pub fn is_doc_active(&self, doc_id: u32) -> bool {
        let (wi, sh) = ((doc_id as usize) >> 6, doc_id & 63);
        self.active_bits
            .as_ref()
            .is_none_or(|b| b.get(wi).is_some_and(|&w| (w >> sh) & 1 != 0))
    }

    pub fn ingest_hyperedges_batch(
        &mut self,
        num_nodes: usize,
        edges: &[HyperEdgeRecord],
    ) -> EngineResult<usize> {
        let n = num_nodes.max(self.fwd_csr.num_nodes());
        self.raw_edges.extend_from_slice(edges);
        let canon = HyperEdgeCsr::from_edges(n, &self.raw_edges)?;
        let mut deg = vec![0u32; n];
        for e in canon.all_edges().iter().filter(|e| e.is_live()) {
            for id in [e.src as usize, e.dst as usize] {
                if let Some(s) = deg.get_mut(id) {
                    *s = s.saturating_add(1);
                }
            }
        }
        let cap = canon.edge_count();
        let (mut fwd, mut rev) = (Vec::with_capacity(cap), Vec::with_capacity(cap));
        for e in canon.all_edges().iter().filter(|e| e.is_live()) {
            let ds = deg.get(e.src as usize).copied().unwrap_or(0);
            let dd = deg.get(e.dst as usize).copied().unwrap_or(0);
            if ds <= HUB_DEGREE_LIMIT && dd <= HUB_DEGREE_LIMIT {
                let (fw, rw) = (damped_w(e.weight_q16, ds), damped_w(e.weight_q16, dd));
                fwd.push(HyperEdgeRecord::new(e.src, e.rel, e.dst, fw, e.flags));
                rev.push(HyperEdgeRecord::new(e.dst, e.rel, e.src, rw, e.flags));
            }
        }
        self.fwd_csr = HyperEdgeCsr::from_edges(n, &fwd)?;
        self.rev_csr = HyperEdgeCsr::from_edges(n, &rev)?;
        self.node_degree = deg;
        Ok(edges.len())
    }

    pub fn index_doc_fields(&mut self, doc_id: u32, fields: &[(&str, u16)]) -> EngineResult<()> {
        thread_local! {
            static TF_SCRATCH: std::cell::RefCell<FxHashMap<SymId, [u16; NUM_BM25F_FIELDS]>> =
                std::cell::RefCell::new(FxHashMap::default());
        }
        TF_SCRATCH.with(|cell| {
            let mut tf_map = cell.borrow_mut();
            tf_map.clear();
            let mut doc_fl = [0u16; NUM_BM25F_FIELDS];
            let mut total = 0u32;
            let mut lex_tags = Vec::new();
            let lex_opt = norma_lexicon::default_lexicon();
            for &(txt, mask) in fields {
                let field_bit = if mask == 0 {
                    2usize
                } else {
                    (mask.trailing_zeros() as usize).min(NUM_BM25F_FIELDS - 1)
                };
                let run_lex = lex_opt.is_some() && (mask == FIELD_BODY || mask == FIELD_ENTITY);
                for_each_token_with_case(txt, |tok, tri, capitalized| {
                    let tid = self.sym.intern(tok)?;
                    let target_f = if tri { 3usize } else { field_bit };
                    let mut is_new_tok = false;
                    let arr = tf_map.entry(tid).or_insert_with(|| {
                        is_new_tok = !tri;
                        [0u16; NUM_BM25F_FIELDS]
                    });
                    arr[target_f] = arr[target_f].saturating_add(1);
                    doc_fl[target_f] = doc_fl[target_f].saturating_add(1);
                    total = total.saturating_add(u32::from(!tri));
                    if is_new_tok
                        && run_lex
                        && (3..=24).contains(&tok.len())
                        && tok.bytes().all(|b| b.is_ascii_alphabetic())
                        && let Some(l) = lex_opt
                    {
                        if capitalized {
                            lex_tags.clear();
                            l.index_time_tags(tok, true, &mut lex_tags);
                            for tag in &lex_tags {
                                let t_tid = self.sym.intern(&tag.term)?;
                                let tf_idx = if tag.is_slot_canonical {
                                    7usize
                                } else if tag.is_synonym {
                                    8usize
                                } else {
                                    9usize
                                };
                                let t_arr = tf_map.entry(t_tid).or_insert([0u16; NUM_BM25F_FIELDS]);
                                if t_arr[tf_idx] == 0 {
                                    t_arr[tf_idx] = 1;
                                    doc_fl[tf_idx] = doc_fl[tf_idx].saturating_add(1);
                                }
                            }
                        } else if let Some((t_tid, tf_idx)) =
                            self.resolve_lex_canonical(tid, tok, l)?
                        {
                            let t_arr = tf_map.entry(t_tid).or_insert([0u16; NUM_BM25F_FIELDS]);
                            if t_arr[tf_idx] == 0 {
                                t_arr[tf_idx] = 1;
                                doc_fl[tf_idx] = doc_fl[tf_idx].saturating_add(1);
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            for (tid, field_tfs) in tf_map.drain() {
                self.postings.add_posting_fields(tid, doc_id, &field_tfs)?;
                self.indexed_terms.push(tid);
            }
            if tf_map.capacity() > 4096 {
                tf_map.shrink_to(256);
            }
            let idx = doc_id as usize;
            self.doc_lengths
                .resize(self.doc_lengths.len().max(idx + 1), 0);
            if let Some(s) = self.doc_lengths.get_mut(idx) {
                *s = total.max(1);
            }
            self.field_lens
                .resize(self.field_lens.len().max(idx + 1), [0u16; NUM_BM25F_FIELDS]);
            if let Some(slot) = self.field_lens.get_mut(idx) {
                *slot = doc_fl;
            }
            Ok(())
        })
    }

    pub fn finalize_postings(&mut self) -> EngineResult<()> {
        self.bitemporal.finalize();
        let nz = self.doc_lengths.iter().filter(|&&l| l > 0).count() as u64;
        let sum: u64 = self.doc_lengths.iter().map(|&l| u64::from(l)).sum();
        self.avg_doc_len_q8 = (sum * 256 / nz.max(1)).clamp(256, u64::from(u32::MAX)) as u32;
        self.avg_field_len_q8 = compute_avg_field_lens_q8(&self.field_lens);
        self.inv_avg_field_len_q16 = compute_inv_avg_field_lens_q16(&self.avg_field_len_q8);
        self.norm_teb = compute_norm_teb_q8(&self.field_lens, &self.inv_avg_field_len_q16);
        let prev_doc_count = self.postings.doc_count();
        let touched = self.postings.finalize_with_field_docs(
            &self.doc_lengths,
            self.avg_doc_len_q8,
            &self.field_lens,
            &self.avg_field_len_q8,
        )?;
        let n_docs = self.postings.doc_count().max(1);
        match touched {
            Some(tids)
                if !self.term_max_q16.is_empty() && prev_doc_count == self.postings.doc_count() =>
            {
                for tid_raw in tids {
                    let tid = SymId(tid_raw);
                    let list = self.postings.lookup(tid);
                    if !list.is_empty() {
                        let idf = bm25_idf_q8(n_docs, list.len() as u32);
                        let mut mx = 0u32;
                        for e in list {
                            mx = mx.max(self.score_entry(idf, e, WORD_W_Q8));
                        }
                        self.term_max_q16.insert(tid_raw, mx);
                    }
                }
            }
            _ => {
                self.indexed_terms.sort_unstable();
                self.indexed_terms.dedup();
                self.term_max_q16.clear();
                for &tid in &self.indexed_terms {
                    let list = self.postings.lookup(tid);
                    if !list.is_empty() {
                        let idf = bm25_idf_q8(n_docs, list.len() as u32);
                        let mut mx = 0u32;
                        for e in list {
                            mx = mx.max(self.score_entry(idf, e, WORD_W_Q8));
                        }
                        self.term_max_q16.insert(tid.0, mx);
                    }
                }
            }
        }
        if self.indexed_terms.capacity() > self.indexed_terms.len().saturating_mul(2).max(256) {
            self.indexed_terms.shrink_to_fit();
        }
        Ok(())
    }

    pub fn shrink_to_fit(&mut self) {
        self.sym.shrink_to_fit();
        self.postings.shrink_to_fit();
        self.raw_edges.shrink_to_fit();
        self.doc_lengths.shrink_to_fit();
        self.field_lens.shrink_to_fit();
        self.norm_teb.shrink_to_fit();
        self.node_degree.shrink_to_fit();
        self.indexed_terms.shrink_to_fit();
        self.term_max_q16.shrink_to_fit();
        self.delta_postings.shrink_to_fit();
        self.delta_docs.shrink_to_fit();
        self.delta_override_docs.shrink_to_fit();
    }

    pub fn tokenize_query_into(&self, query: &str, out: &mut Vec<(SymId, u16)>) {
        out.clear();
        let _ = for_each_token(query, |tok, tri| {
            if let Some(tid) = self.sym.get_id(tok) {
                out.push((tid, if tri { TRI_W_Q8 } else { WORD_W_Q8 }));
            }
            Ok(())
        });
    }

    pub fn score_terms_into(
        &self,
        terms: &[(SymId, u16)],
        k: usize,
        sc: &mut RecallScratch,
        out: &mut Vec<(u32, u32)>,
    ) {
        out.clear();
        if terms.is_empty() || k == 0 {
            return;
        }
        let n_docs = self.postings.doc_count().max(1);
        let mut rt = std::mem::take(&mut sc.ranked_terms);
        rt.clear();
        let mut rem_ub = 0u32;
        for &(tid, q_w) in terms {
            let list = self.postings.lookup(tid);
            if !list.is_empty() {
                let idf = bm25_idf_q8(n_docs, list.len() as u32);
                let b = self.term_max_q16.get(&tid.0).copied().unwrap_or(idf * 600);
                let ub = ((u64::from(b) * u64::from(q_w)) >> 8).min(u64::from(u32::MAX)) as u32;
                rem_ub = rem_ub.saturating_add(ub);
                rt.push((tid, q_w, idf, ub));
            }
        }
        rt.sort_unstable_by_key(|&(tid, ..)| self.postings.lookup(tid).len());
        let stamp = sc.next_stamp();
        let (mut thresh, m) = (0u32, rt.len());
        for (t_idx, &(tid, q_w, idf, term_ub)) in rt.iter().enumerate() {
            rem_ub = rem_ub.saturating_sub(term_ub);
            let list = self.postings.lookup(tid);
            if thresh > 0 && term_ub.saturating_add(rem_ub) < thresh {
                for j in 0..sc.touched.len() {
                    if let Some(&d) = sc.touched.get(j)
                        && let Ok(p) = list.binary_search_by_key(&d, |e| e.doc_id)
                        && let Some(e) = list.get(p)
                        && let Some(slot) = sc.slots.get_mut(d as usize)
                    {
                        slot.1 = slot.1.saturating_add(self.score_entry(idf, e, q_w));
                    }
                }
            } else {
                let skip_new = thresh > 0 && term_ub.saturating_add(rem_ub) <= thresh;
                for blk in list.chunks(BLOCK_SIZE) {
                    for e in blk {
                        let d = e.doc_id as usize;
                        let seen = sc.slots.get(d).is_some_and(|s| s.0 == stamp);
                        if !self.is_doc_active(e.doc_id)
                            || self.delta_override_docs.contains(&e.doc_id)
                            || (skip_new && !seen)
                        {
                            continue;
                        }
                        let delta = self.score_entry(idf, e, q_w);
                        if seen || thresh == 0 || delta.saturating_add(rem_ub) > thresh {
                            sc.add_score(e.doc_id, delta, stamp);
                        }
                    }
                }
            }
            if sc.touched.len() >= k && t_idx + 1 < m {
                sc.u32_buf.clear();
                for &d in &sc.touched {
                    sc.u32_buf.push(sc.slots.get(d as usize).map_or(0, |s| s.1));
                }
                let nth = k.saturating_sub(1);
                if nth < sc.u32_buf.len() {
                    thresh = *sc.u32_buf.select_nth_unstable_by(nth, |a, b| b.cmp(a)).1;
                }
            }
        }
        sc.ranked_terms = rt;
        sc.drain_to(out);
        top_k_in_place(out, k);
        if self.has_delta() {
            self.merge_delta_scores(terms, self.active_bits.as_deref(), k, out);
        }
    }

    pub fn diffuse_bidirectional_into(
        &self,
        anchors: &[(u32, u32)],
        cfg: &RecallConfig,
        sc: &mut RecallScratch,
        out: &mut Vec<(u32, u32)>,
    ) -> EngineResult<()> {
        out.clear();
        if anchors.is_empty() || cfg.top_k == 0 {
            return Ok(());
        }
        match cfg.semiring {
            DiffusionSemiring::MaxTimes => self.bidir::<MaxTimesQ16Semiring>(anchors, cfg, sc)?,
            DiffusionSemiring::PlusTimes => self.bidir::<PlusTimesQ16Semiring>(anchors, cfg, sc)?,
        }
        let stamp = sc.next_stamp();
        let mut fa = std::mem::take(&mut sc.frontier_a);
        let fb = std::mem::take(&mut sc.frontier_b);
        for (list, rev_w) in [(&fa, None), (&fb, Some(cfg.reverse_weight_q16))] {
            for &(n, v) in list {
                if self.is_doc_active(n) {
                    sc.add_score(n, rev_w.map_or(v, |w| scale_q16(v, w)), stamp);
                }
            }
        }
        sc.frontier_b = fb;
        if cfg.turn_window > 0 && cfg.turn_boost_q16 > 0 && !self.turn_chain.is_empty() {
            sc.drain_to(&mut fa);
            top_k_in_place(&mut fa, cfg.top_k.max(16));
            let mut nbs = std::mem::take(&mut sc.u32_buf);
            for &(doc_id, score) in &fa {
                let delta = scale_q16(score, cfg.turn_boost_q16);
                self.turn_chain
                    .neighbors_into(doc_id, cfg.turn_window, &mut nbs);
                for &nb in &nbs {
                    if self.is_doc_active(nb) {
                        sc.add_score(nb, delta, stamp);
                    }
                }
            }
            sc.u32_buf = nbs;
        }
        if let Some(m) = cfg.round_robin_max_per_session {
            sc.drain_to(&mut fa);
            let rr = &mut sc.round_robin;
            self.turn_chain
                .round_robin_session_select_into(&fa, m, cfg.top_k, rr, out);
        } else {
            sc.drain_to(out);
            top_k_in_place(out, cfg.top_k);
        }
        sc.frontier_a = fa;
        Ok(())
    }

    pub fn recall_query_into(
        &self,
        terms: &[(SymId, u16)],
        cfg: &RecallConfig,
        sc: &mut RecallScratch,
        out: &mut Vec<(u32, u32)>,
    ) -> EngineResult<()> {
        self.score_terms_into(terms, cfg.top_k.saturating_mul(2).max(16), sc, out);
        if out.is_empty() {
            return Ok(());
        }
        let mut anchors = std::mem::take(&mut sc.anchor_buf);
        anchors.clear();
        anchors.extend_from_slice(out);
        let res = self.diffuse_bidirectional_into(&anchors, cfg, sc, out);
        sc.anchor_buf = anchors;
        res
    }

    fn bidir<S: Semiring<Scalar = u32>>(
        &self,
        a: &[(u32, u32)],
        c: &RecallConfig,
        sc: &mut RecallScratch,
    ) -> EngineResult<()> {
        let (h, r) = (c.hops.min(3), c.rel_filter);
        multi_hop_recall_into::<S>(&self.fwd_csr, a, h, r, &mut sc.graph, &mut sc.frontier_a)?;
        multi_hop_recall_into::<S>(&self.rev_csr, a, h, r, &mut sc.graph, &mut sc.frontier_b)
    }

    fn score_entry(&self, idf: u32, e: &PostingEntry, q_w: u16) -> u32 {
        if e.tf == 0 || q_w == 0 {
            return 0;
        }
        let boost = match e.field_mask {
            m if (m & FIELD_TITLE) != 0 => 512u64,
            m if (m & FIELD_ENTITY) != 0 => 448u64,
            m if (m & FIELD_BODY) != 0 => 256u64,
            _ => 160u64,
        };
        let tf_eff = ((u64::from(e.tf) * boost) >> 8).max(1);
        let d = self
            .doc_lengths
            .get(e.doc_id as usize)
            .copied()
            .unwrap_or(1);
        let len_norm =
            64 + (192 * u64::from(d.max(1)) * 256) / u64::from(self.avg_doc_len_q8.max(256));
        let tf_norm = (tf_eff * 563 * 256) / (tf_eff * 256 + ((307 * len_norm) >> 8)).max(1);
        ((u64::from(idf) * tf_norm * u64::from(q_w)) >> 16).min(u64::from(u32::MAX)) as u32
    }
}

fn scale_q16(val: u32, w: u16) -> u32 {
    ((u64::from(val) * u64::from(w)) >> 16) as u32
}

fn damped_w(w: u16, deg: u32) -> u16 {
    let root = u64::from(deg.max(1).isqrt()).max(1);
    let scaled = (((u64::from(w) * HOP_DAMPING_Q16) >> 16) / root).clamp(1, 65_535) as u16;
    if w == 0 { 0 } else { scaled }
}

fn bm25_idf_q8(n_docs: u32, df: u32) -> u32 {
    let (n, d) = (f64::from(n_docs.max(1)), f64::from(df.min(n_docs)));
    let s = ((((n - d + 0.5) / (d + 0.5)) + 1.0).ln() * 256.0).round();
    (if s.is_finite() { s as u32 } else { 64 }).clamp(64, 65_535)
}
