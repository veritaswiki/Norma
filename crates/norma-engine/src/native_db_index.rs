use norma_core::fxhash::FxHashMap;
use norma_core::{Atom, AtomKind, LifecycleState};

#[path = "native_db_index_doc.rs"]
mod doc;

use doc::{
    IndexScratch, extract_value_string, index_atom_delta_into, index_atom_into,
    index_graph_edges_for_doc, upsert_relation_into,
};

use crate::epistemic::{EpistemicError, EpistemicResult};
use crate::error::EngineError;
use crate::hyperedge::{DoubleCsrHypergraph, EDGE_FLAG_LIVE, HyperEdgeRecord, HyperedgeSpec};
use crate::ledger::LedgerOp;
use crate::native_db::space::SpaceState;
use crate::relation_state::RelationStateIndex;

impl SpaceState {
    pub(crate) fn needs_postings_sync(&self) -> bool {
        !self.recall_built
            || self.lazy_v6_recall.is_some()
            || ((self.events_loaded
                || (self.persisted_events_indexed && self.epistemic.ledger().base_seq() > 0))
                && self.indexed_ledger_len < self.epistemic.ledger().len())
            || self.index_dirty
    }

    pub(crate) fn needs_recall_sync(&self) -> bool {
        self.needs_postings_sync()
            || !self.graph_edges_built
            || self.edges_dirty
            || !self.pending_edges.is_empty()
    }

    pub(crate) fn ensure_postings_ready(&mut self) -> EpistemicResult<()> {
        if let Some((flags, comp_bytes)) = self.lazy_v6_recall.take()
            && !self.index_dirty
        {
            crate::native_db::codec::hydrate_v6_recall(self, flags, &comp_bytes)?;
        }
        if !self.recall_built {
            self.build_full_recall()?;
        } else if (self.events_loaded
            || (self.persisted_events_indexed && self.epistemic.ledger().base_seq() > 0))
            && self.indexed_ledger_len < self.epistemic.ledger().len()
        {
            let from = self.indexed_ledger_len;
            let _ = self.sync_after_events(from)?;
            self.indexed_ledger_len = self.epistemic.ledger().len();
        }
        self.flush_postings_only()?;
        if self.word_bucket_sym_len != self.recall.sym.len() {
            let mut wb = Vec::new();
            for (sid, word) in self.recall.sym.iter() {
                if word.len() >= 3
                    && word.len() <= 64
                    && !word.starts_with("3g:")
                    && word.is_ascii()
                {
                    let b = word.as_bytes();
                    wb.push((b.len() as u8, b[0], b[b.len() - 1], sid));
                }
            }
            wb.sort_unstable_by_key(|&(len, f, _, sid)| (len, f, sid.0));
            self.word_bucket = wb;
            self.word_bucket_sym_len = self.recall.sym.len();
        }
        Ok(())
    }

    pub(crate) fn ensure_recall_ready(&mut self) -> EpistemicResult<()> {
        self.ensure_postings_ready()?;
        if !self.graph_edges_built {
            self.build_all_graph_edges()?;
        }
        self.flush_recall_indexes()
    }

    pub(crate) fn needs_relation_state_sync(&self) -> bool {
        self.needs_postings_sync() || !self.relation_state_built
    }

    pub(crate) fn ensure_relation_state_ready(&mut self) -> EpistemicResult<()> {
        self.ensure_postings_ready()?;
        if !self.relation_state_built {
            self.rebuild_relation_state()?;
            self.relation_state_built = true;
        }
        Ok(())
    }

    fn build_all_graph_edges(&mut self) -> EpistemicResult<()> {
        let mut atoms: Vec<&Atom> = self.epistemic.atoms().values().collect();
        atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        let mut sc = IndexScratch::new();
        for atom in atoms {
            let Some(&doc_id) = self.atom_to_doc.get(&atom.atom_id) else {
                continue;
            };
            let sess = resolve_atom_session_ref(&self.epistemic, &self.origin_sessions, atom);
            let tx_seq = atom.verified_seq.unwrap_or(atom.origin_seq);
            let is_active = atom.status == LifecycleState::Active;
            sc.entities.clear();
            let mut rel_label = "co_entity";
            match &atom.kind {
                AtomKind::State {
                    subject,
                    slot,
                    value,
                    ..
                } => {
                    sc.entities.push(subject.trim().to_owned());
                    rel_label = slot.as_str();
                    if let Some(obj) = extract_value_string(value) {
                        if is_active {
                            upsert_relation_into(
                                &mut self.recall,
                                subject,
                                slot,
                                &obj,
                                doc_id,
                                tx_seq,
                                atom,
                                &mut sc.fmt_buf,
                            )?;
                        }
                        sc.entities.push(obj);
                    }
                }
                AtomKind::Operator {
                    domain,
                    match_terms,
                    ..
                } => {
                    sc.entities.push(domain.trim().to_owned());
                    for t in match_terms {
                        sc.entities.push(t.trim().to_owned());
                    }
                }
                AtomKind::Guard { target, .. } => {
                    sc.entities.push(target.trim().to_owned());
                }
            }
            for s in &atom.subjects {
                sc.entities.push(s.trim().to_owned());
            }
            index_graph_edges_for_doc(
                doc_id,
                atom,
                sess,
                rel_label,
                &mut self.recall,
                &mut self.entity_to_docs,
                &mut self.pending_edges,
                &mut sc,
            )?;
            self.edges_dirty = true;
        }
        for &(src, ref rel, dst, weight_q16) in &self.custom_edges {
            sc.fmt_buf.clear();
            sc.fmt_buf.push_str("rel:");
            sc.fmt_buf.push_str(rel);
            let rel_sym = self.recall.sym.intern(&sc.fmt_buf)?;
            self.pending_edges.push(HyperEdgeRecord::new(
                src,
                rel_sym.0,
                dst,
                weight_q16,
                EDGE_FLAG_LIVE,
            ));
            self.edges_dirty = true;
        }
        self.graph_edges_built = true;
        self.relation_state_built = true;
        Ok(())
    }

    fn build_full_recall(&mut self) -> EpistemicResult<()> {
        if self.atom_to_doc.len() < self.doc_to_atom.len() {
            self.atom_to_doc.reserve(self.doc_to_atom.len());
            for (i, aid) in self.doc_to_atom.iter().enumerate() {
                let id = u32::try_from(i).map_err(|_| EngineError::CapacityOverflow("doc_id"))?;
                self.atom_to_doc.entry(aid.clone()).or_insert(id);
            }
        }
        let mut atoms: Vec<&Atom> = self.epistemic.atoms().values().collect();
        atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        let had_soa_len = self.soa.len();
        let had_docs_len = self.doc_to_atom.len();
        let mut scratch = IndexScratch::new();
        for atom in atoms {
            let sess = resolve_atom_session_ref(&self.epistemic, &self.origin_sessions, atom);
            let tx_seq = atom.verified_seq.unwrap_or(atom.origin_seq);
            index_atom_into(
                atom,
                sess,
                tx_seq,
                self.bitemporal_cfg,
                &mut self.recall,
                &mut self.atom_to_doc,
                &mut self.doc_to_atom,
                &mut self.entity_to_docs,
                &mut self.pending_edges,
                &mut scratch,
                false,
            )?;
            self.index_dirty = true;
        }
        let head_seq = self
            .epistemic
            .spaces()
            .get(&self.space_id)
            .map_or(0, |m| m.head_seq);
        if had_soa_len == 0
            || had_soa_len != self.doc_to_atom.len()
            || had_docs_len != self.doc_to_atom.len()
        {
            self.soa
                .rebuild_from_atoms(&self.doc_to_atom, &self.epistemic, head_seq)?;
        }
        self.recall_built = true;
        self.persisted_events_indexed = true;
        self.indexed_ledger_len = if self.events_loaded || self.epistemic.ledger().base_seq() > 0 {
            self.epistemic.ledger().len()
        } else {
            self.persisted_event_count as usize
        };
        Ok(())
    }

    pub(crate) fn sync_soa_atoms(&mut self, atom_ids: &[String]) -> EpistemicResult<()> {
        let head_seq = self
            .epistemic
            .spaces()
            .get(&self.space_id)
            .map_or(0, |m| m.head_seq);
        for aid in atom_ids {
            let Some(atom) = self.epistemic.get_atom(aid) else {
                continue;
            };
            let doc_id = if let Some(&id) = self.atom_to_doc.get(aid) {
                id
            } else {
                let id = u32::try_from(self.doc_to_atom.len())
                    .map_err(|_| EngineError::CapacityOverflow("doc_id"))?;
                self.doc_to_atom.push(aid.clone());
                self.atom_to_doc.insert(aid.clone(), id);
                id
            };
            while self.soa.len() < doc_id as usize {
                let fill_idx = self.soa.len();
                if let Some(fill_aid) = self.doc_to_atom.get(fill_idx)
                    && let Some(fill_atom) = self.epistemic.get_atom(fill_aid)
                {
                    self.soa.sync_atom(fill_idx as u32, fill_atom, head_seq)?;
                } else {
                    return self
                        .soa
                        .rebuild_from_atoms(&self.doc_to_atom, &self.epistemic, head_seq)
                        .map_err(Into::into);
                }
            }
            self.soa.sync_atom(doc_id, atom, head_seq)?;
        }
        Ok(())
    }

    pub(crate) fn record_ingested_events(&mut self, prev_ledger_len: usize) -> Vec<String> {
        let slice = self
            .epistemic
            .ledger()
            .records_since_total_len(prev_ledger_len);
        if slice.is_empty() {
            return Vec::new();
        }
        let mut touched = Vec::new();
        for ev in slice {
            for op in &ev.payload.ops {
                match op {
                    LedgerOp::UpsertAtomRef { atom_id, .. } => touched.push(atom_id.clone()),
                    LedgerOp::UpsertAtom { atom } => touched.push(atom.atom_id.clone()),
                    _ => {}
                }
            }
        }
        self.dirty = true;
        touched
    }

    pub(crate) fn sync_after_events(
        &mut self,
        prev_ledger_len: usize,
    ) -> EpistemicResult<Vec<String>> {
        let slice = self
            .epistemic
            .ledger()
            .records_since_total_len(prev_ledger_len);
        if slice.is_empty() {
            return Ok(Vec::new());
        }
        let new_records: Vec<(u64, String, Vec<String>)> = slice
            .iter()
            .map(|ev| {
                let mut ids = Vec::new();
                for op in &ev.payload.ops {
                    match op {
                        LedgerOp::UpsertAtomRef { atom_id, .. } => ids.push(atom_id.clone()),
                        LedgerOp::UpsertAtom { atom } => ids.push(atom.atom_id.clone()),
                        _ => {}
                    }
                }
                (ev.event_seq, ev.session_id.clone(), ids)
            })
            .collect();

        let mut touched_ids = Vec::new();
        let mut needs_relation_rebuild = false;
        let mut scratch = IndexScratch::new();
        if self.recall_built && !self.index_dirty && new_records.len() <= 256 {
            for (_, _, ids) in new_records {
                for aid in ids {
                    if let Some(atom) = self.epistemic.get_atom(&aid) {
                        let was_active = self
                            .atom_to_doc
                            .get(&aid)
                            .is_some_and(|&doc_id| self.recall.is_doc_active(doc_id));
                        let now_active = atom.status == LifecycleState::Active;
                        if self.graph_edges_built
                            && (now_active
                                || (was_active && matches!(atom.kind, AtomKind::State { .. })))
                        {
                            self.graph_edges_built = false;
                        }
                        if self.relation_state_built
                            && (now_active
                                || (was_active && matches!(atom.kind, AtomKind::State { .. })))
                        {
                            self.relation_state_built = false;
                        }
                        index_atom_delta_into(
                            atom,
                            self.bitemporal_cfg,
                            &mut self.recall,
                            &mut self.atom_to_doc,
                            &mut self.doc_to_atom,
                            &mut scratch,
                        )?;
                        touched_ids.push(aid);
                    }
                }
            }
            if self.recall.delta_doc_count() >= 2048 {
                self.recall.flush_delta_to_postings()?;
            }
            self.dirty = true;
            return Ok(touched_ids);
        }

        for (ev_seq, ev_session, ids) in new_records {
            for aid in ids {
                if let Some(atom) = self.epistemic.get_atom(&aid) {
                    let was_active = self
                        .atom_to_doc
                        .get(&aid)
                        .is_some_and(|&doc_id| self.recall.is_doc_active(doc_id));
                    let now_active = atom.status == LifecycleState::Active;
                    if was_active && !now_active && matches!(atom.kind, AtomKind::State { .. }) {
                        needs_relation_rebuild = true;
                    }
                    let session = atom
                        .scope
                        .session
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(ev_session.as_str());
                    let index_edges = self.graph_edges_built;
                    index_atom_into(
                        atom,
                        session,
                        ev_seq,
                        self.bitemporal_cfg,
                        &mut self.recall,
                        &mut self.atom_to_doc,
                        &mut self.doc_to_atom,
                        &mut self.entity_to_docs,
                        &mut self.pending_edges,
                        &mut scratch,
                        index_edges,
                    )?;
                    self.index_dirty = true;
                    if index_edges {
                        self.edges_dirty = true;
                    }
                    touched_ids.push(aid);
                }
            }
        }
        if self.graph_edges_built && needs_relation_rebuild {
            self.rebuild_relation_state()?;
        }
        self.dirty = true;
        Ok(touched_ids)
    }

    pub(crate) fn add_custom_hyperedge(
        &mut self,
        src_atom_id: &str,
        relation: &str,
        dst_atom_id: &str,
        weight_q16: u16,
    ) -> EpistemicResult<()> {
        let rel = relation.trim();
        if rel.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "relation must not be empty".into(),
            ));
        }
        self.ensure_recall_ready()?;
        let &src = self
            .atom_to_doc
            .get(src_atom_id)
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "atom",
                id: src_atom_id.to_owned(),
            })?;
        let &dst = self
            .atom_to_doc
            .get(dst_atom_id)
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "atom",
                id: dst_atom_id.to_owned(),
            })?;
        let rel_sym = self.recall.sym.intern(&format!("rel:{rel}"))?;
        let w = weight_q16.max(1);
        self.pending_edges
            .push(HyperEdgeRecord::new(src, rel_sym.0, dst, w, EDGE_FLAG_LIVE));
        self.custom_edges.push((src, rel.to_owned(), dst, w));
        self.edges_dirty = true;
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn index_touched_delta(&mut self, touched: &[String]) -> EpistemicResult<()> {
        if touched.is_empty() {
            return Ok(());
        }
        let mut sc = IndexScratch::new();
        let mut needs_relation_rebuild = false;
        for aid in touched {
            if let Some(atom) = self.epistemic.get_atom(aid) {
                let was_active = self
                    .atom_to_doc
                    .get(aid)
                    .is_some_and(|&doc_id| self.recall.is_doc_active(doc_id));
                let now_active = atom.status == LifecycleState::Active;
                if self.graph_edges_built
                    && (now_active || (was_active && matches!(atom.kind, AtomKind::State { .. })))
                {
                    self.graph_edges_built = false;
                }
                index_atom_delta_into(
                    atom,
                    self.bitemporal_cfg,
                    &mut self.recall,
                    &mut self.atom_to_doc,
                    &mut self.doc_to_atom,
                    &mut sc,
                )?;
                if self.relation_state_built
                    && let AtomKind::State {
                        subject,
                        slot,
                        value,
                        ..
                    } = &atom.kind
                {
                    if let Some(obj) = extract_value_string(value) {
                        if now_active {
                            if let Some(&doc_id) = self.atom_to_doc.get(aid) {
                                let tx_seq = atom.verified_seq.unwrap_or(atom.origin_seq);
                                upsert_relation_into(
                                    &mut self.recall,
                                    subject,
                                    slot,
                                    &obj,
                                    doc_id,
                                    tx_seq,
                                    atom,
                                    &mut sc.fmt_buf,
                                )?;
                            }
                        } else if was_active {
                            needs_relation_rebuild = true;
                        }
                    } else if was_active && !now_active {
                        needs_relation_rebuild = true;
                    }
                }
            }
        }
        if self.relation_state_built && needs_relation_rebuild {
            self.rebuild_relation_state()?;
        }
        if self.recall.delta_doc_count() >= 2048 {
            self.recall.flush_delta_to_postings()?;
        }
        Ok(())
    }

    pub(crate) fn flush_postings_only(&mut self) -> EpistemicResult<()> {
        if !self.index_dirty {
            return Ok(());
        }
        self.recall.flush_delta_to_postings()?;
        self.recall.finalize_postings()?;
        self.soa
            .sync_field_lens(self.recall.field_lens(), *self.recall.avg_field_len_q8());
        self.index_dirty = false;
        Ok(())
    }

    pub(crate) fn flush_recall_indexes(&mut self) -> EpistemicResult<()> {
        self.flush_postings_only()?;
        if !self.edges_dirty && self.pending_edges.is_empty() {
            return Ok(());
        }
        if !self.pending_edges.is_empty() {
            let edges = std::mem::take(&mut self.pending_edges);
            let num_nodes = self.doc_to_atom.len();
            self.recall.ingest_hyperedges_batch(num_nodes, &edges)?;
            let raw = self.recall.raw_edges();
            let mut pairs: Vec<[(u32, u16); 2]> = Vec::with_capacity(raw.len());
            for e in raw {
                pairs.push([(e.src, 0), (e.dst, 1)]);
            }
            let mut specs = Vec::with_capacity(raw.len());
            for (e, mem) in raw.iter().zip(pairs.iter()) {
                specs.push(HyperedgeSpec {
                    rel: e.rel,
                    weight_q16: e.weight_q16,
                    flags: e.flags,
                    scope_hash: 0,
                    timestamp_ms: 0,
                    members: mem,
                });
            }
            self.double_csr = DoubleCsrHypergraph::from_hyperedges(num_nodes, &specs)?;
        }
        self.edges_dirty = false;
        Ok(())
    }

    pub(crate) fn resolve_atom_session(&self, atom: &Atom) -> String {
        resolve_atom_session_ref(&self.epistemic, &self.origin_sessions, atom).to_owned()
    }

    fn rebuild_relation_state(&mut self) -> EpistemicResult<()> {
        self.recall.relation_state = RelationStateIndex::new();
        let mut active_atoms: Vec<&Atom> = self
            .epistemic
            .atoms()
            .values()
            .filter(|a| a.status == LifecycleState::Active)
            .collect();
        active_atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        let mut fmt_buf = String::with_capacity(64);
        for atom in active_atoms {
            if let AtomKind::State {
                subject,
                slot,
                value,
                ..
            } = &atom.kind
                && let Some(obj) = extract_value_string(value)
                && let Some(&doc_id) = self.atom_to_doc.get(&atom.atom_id)
            {
                let tx_seq = atom.verified_seq.unwrap_or(atom.origin_seq);
                upsert_relation_into(
                    &mut self.recall,
                    subject,
                    slot,
                    &obj,
                    doc_id,
                    tx_seq,
                    atom,
                    &mut fmt_buf,
                )?;
            }
        }
        Ok(())
    }
}

fn resolve_atom_session_ref<'a>(
    epistemic: &'a crate::epistemic::EpistemicState,
    origin_sessions: &'a FxHashMap<String, String>,
    atom: &'a Atom,
) -> &'a str {
    if let Some(ref s) = atom.scope.session {
        let t = s.trim();
        if !t.is_empty() {
            return t;
        }
    }
    if let Some(s) = origin_sessions.get(&atom.atom_id) {
        let t = s.trim();
        if !t.is_empty() {
            return t;
        }
    }
    if let Some(ev) = epistemic.ledger().get_by_seq(atom.origin_seq) {
        let t = ev.session_id.trim();
        if !t.is_empty() {
            return t;
        }
    }
    "default"
}
