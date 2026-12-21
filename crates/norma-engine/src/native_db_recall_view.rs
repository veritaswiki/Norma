use crate::epistemic::{EpistemicResult, EpistemicState};
use crate::graph_recall::RecallConfig;
use crate::hypergraph_ppr::HypergraphPprConfig;
use crate::native_db::soa::SpaceSoaArena;
use crate::native_db::space::{RecallMatch, ResolvedRelationChain, SpaceState};
use crate::sym_table::SymId;

pub struct SpaceRecallView<'a> {
    pub soa: &'a SpaceSoaArena,
    pub ep: &'a EpistemicState,
    state: &'a SpaceState,
}

impl<'a> SpaceRecallView<'a> {
    #[inline]
    pub(super) const fn new(
        soa: &'a SpaceSoaArena,
        ep: &'a EpistemicState,
        state: &'a SpaceState,
    ) -> Self {
        Self { soa, ep, state }
    }

    #[inline]
    pub fn head_seq(&self) -> u64 {
        self.soa.header.head_seq
    }

    #[inline]
    pub fn doc_count(&self) -> usize {
        self.soa.len()
    }

    #[inline]
    pub fn prefix_epoch(&self) -> u64 {
        let ep = self
            .ep
            .spaces()
            .get(&self.state.space_id)
            .map_or(1, |m| m.prefix_epoch);
        (u64::from(ep) << 32) ^ self.soa.prefix_epoch
    }

    #[inline]
    pub fn relation_state_ready(&self) -> bool {
        !self.state.needs_relation_state_sync()
    }

    #[inline]
    pub fn resolve_relation_chain(
        &self,
        start_subject: &str,
        relation_hops: &[&str],
    ) -> Option<ResolvedRelationChain> {
        self.state
            .resolve_relation_chain(start_subject, relation_hops)
    }

    #[inline]
    pub fn has_term(&self, term: &str) -> bool {
        self.state.recall.sym.get_id(term).is_some()
    }

    #[inline]
    pub fn bitemporal(&self) -> &'a crate::bitemporal::BitemporalIntervalTree {
        &self.state.recall.bitemporal
    }

    #[inline]
    pub fn turn_chain(&self) -> &'a crate::turn_chain::TurnAdjacencyIndex {
        &self.state.recall.turn_chain
    }

    #[inline]
    pub fn recall_doc_to_atom(&self, doc_id: u32) -> Option<&'a str> {
        self.state
            .doc_to_atom
            .get(doc_id as usize)
            .map(String::as_str)
    }

    #[inline]
    pub fn recall_doc_id_of(&self, atom_id: &str) -> Option<u32> {
        self.state.atom_to_doc.get(atom_id).copied()
    }

    #[inline]
    pub fn intern_terms(&self, tokens: &[&str]) -> Vec<(SymId, u16)> {
        self.state.intern_query_terms(tokens)
    }

    #[inline]
    pub fn query_bmp(
        &self,
        terms: &[(SymId, u16)],
        top_k: usize,
        active_only: bool,
    ) -> Vec<(u32, u32)> {
        self.state.query_bmp(terms, top_k, active_only)
    }

    #[inline]
    pub fn score_doc_ids(
        &self,
        query_terms: &[(SymId, u16)],
        active_symbols: &[&str],
        top_k: usize,
        out_scores: &mut Vec<(u32, u32)>,
    ) {
        self.state
            .score_doc_ids(query_terms, active_symbols, top_k, out_scores);
    }

    #[inline]
    pub fn score_doc_ids_with_opts(
        &self,
        query_terms: &[(SymId, u16)],
        active_symbols: &[&str],
        top_k: usize,
        skip_trigram_fallback: bool,
        out_scores: &mut Vec<(u32, u32)>,
    ) {
        self.state.score_doc_ids_with_opts(
            query_terms,
            active_symbols,
            top_k,
            skip_trigram_fallback,
            out_scores,
        );
    }

    #[inline]
    pub fn recall_unified(
        &self,
        cfg: &RecallConfig,
        query_terms: &[&str],
        active_symbols: &[&str],
    ) -> EpistemicResult<Vec<RecallMatch>> {
        self.state.recall_unified(cfg, query_terms, active_symbols)
    }

    #[inline]
    pub fn fuzzy_candidates(&self, missing: &[&str], scores_empty: bool) -> Vec<String> {
        self.state.fuzzy_sym_candidates(missing, scores_empty)
    }

    #[inline]
    pub fn local_hypergraph_ppr(
        &self,
        seeds: &[(u32, u32)],
        cfg: &HypergraphPprConfig,
        top_k: usize,
    ) -> Vec<(u32, u32)> {
        self.state.local_hypergraph_ppr(seeds, cfg, top_k)
    }

    #[inline]
    pub fn sheaf_conflict_peers(&self, observed_docs: &[u32]) -> Vec<u32> {
        self.state.sheaf_conflict_peers(observed_docs)
    }

    #[inline]
    pub fn term_df(&self, term: &str) -> u32 {
        self.state
            .recall
            .sym
            .get_id(term)
            .map_or(0, |sid| self.state.recall.postings.lookup(sid).len() as u32)
    }
}
