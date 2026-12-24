use norma_core::{Atom, LifecycleState};

use crate::epistemic::{EpistemicError, EpistemicResult, EpistemicState};
use crate::frame_store::FrameRecord;
use crate::graph_recall::RecallConfig;
use crate::hypergraph_ppr::HypergraphPprConfig;
use crate::ledger::EventRecord;
use crate::native_db::codec::decode_space_events_slice;
use crate::native_db::recall_view::SpaceRecallView;
use crate::native_db::soa::SpaceSoaArena;
use crate::native_db::space::{RecallMatch, ResolvedRelationChain, SpaceState, SpaceSummary};
use crate::native_db::{NativeDb, lock_err};
use crate::sheaf::SheafConsistencyReport;
use crate::sym_table::SymId;

impl NativeDb {
    pub fn get_frame(&self, frame_id: &str) -> EpistemicResult<Option<FrameRecord>> {
        let fid = frame_id.trim();
        if fid.is_empty() {
            return Ok(None);
        }
        {
            let _hot = self.inner.check_xproc_hot()?;
            let sp_opt = {
                let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
                meta.frame_spaces.get(fid).cloned()
            };
            if let Some(sp) = sp_opt {
                let dir = self.inner.directory.load();
                if let Some(shard_arc) = dir.get(sp.as_str()) {
                    let snap = shard_arc.load_read_snap();
                    if let Some(ref space) = *snap {
                        return Ok(space.epistemic.frames().peek(fid).cloned());
                    }
                    drop(snap);
                    let shard = shard_arc.read().map_err(|_| lock_err("shard"))?;
                    if let Some(space) = shard.state_ref() {
                        return Ok(space.epistemic.frames().peek(fid).cloned());
                    }
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let Some(sp) = self.inner.resolve_space_for_frame(fid)? else {
            return Ok(None);
        };
        self.read_space_with(&sp, false, |s| Ok(s.epistemic.frames().peek(fid).cloned()))
            .map(Option::flatten)
    }

    pub fn latest_frame_for_session(
        &self,
        space_id: &str,
        session_id: &str,
    ) -> EpistemicResult<Option<FrameRecord>> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(None);
        }
        self.read_space_with_hot(sp, false, |s| {
            Ok(s.epistemic
                .frames()
                .latest_for_session(sp, session_id)
                .cloned())
        })
        .map(Option::flatten)
    }

    pub fn frame_space_id(&self, frame_id: &str) -> EpistemicResult<Option<String>> {
        let _xg = self.inner.enter_xproc_read()?;
        let fid = frame_id.trim();
        if fid.is_empty() {
            return Ok(None);
        }
        self.inner.resolve_space_for_frame(fid)
    }

    pub fn get_atom(&self, atom_id: &str) -> EpistemicResult<Option<Atom>> {
        let _xg = self.inner.enter_xproc_read()?;
        let aid = atom_id.trim();
        if aid.is_empty() {
            return Ok(None);
        }
        let Some(sp) = self.inner.resolve_space_for_atom(aid)? else {
            return Ok(None);
        };
        self.get_atom_in_space(&sp, aid)
    }

    pub fn get_atom_in_space(
        &self,
        space_id: &str,
        atom_id: &str,
    ) -> EpistemicResult<Option<Atom>> {
        let sp = space_id.trim();
        let aid = atom_id.trim();
        if sp.is_empty() || aid.is_empty() {
            return Ok(None);
        }
        self.read_space_with(sp, false, |s| Ok(s.epistemic.get_atom(aid).cloned()))
            .map(Option::flatten)
    }

    pub fn get_atoms_batch(&self, atom_ids: &[&str]) -> EpistemicResult<Vec<Atom>> {
        let mut out = Vec::with_capacity(atom_ids.len());
        for &aid in atom_ids {
            if let Some(atom) = self.get_atom(aid)? {
                out.push(atom);
            }
        }
        Ok(out)
    }

    pub fn list_active_atoms(&self, space_id: &str, limit: usize) -> EpistemicResult<Vec<Atom>> {
        let sp = space_id.trim();
        if sp.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, false, |s| {
                Ok(collect_active_atoms(s.epistemic.atoms().values(), limit))
            })?
            .unwrap_or_default())
    }

    pub fn list_spaces_summary(&self) -> EpistemicResult<Vec<SpaceSummary>> {
        let _xg = self.inner.enter_xproc_read()?;
        let shards = self.inner.snapshot_shards_sorted()?;
        let mut out = Vec::with_capacity(shards.len());
        for (_, arc) in shards {
            let snap = arc.load_read_snap();
            if let Some(ref space) = *snap {
                out.push(space.summary());
                continue;
            }
            drop(snap);
            let g = arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(space) = g.state_ref() {
                out.push(space.summary());
            } else {
                out.push(g.summary.clone());
            }
        }
        Ok(out)
    }

    pub fn events_after(
        &self,
        space_id: Option<&str>,
        after_seq: u64,
        limit: usize,
    ) -> EpistemicResult<Vec<EventRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let _xg = self.inner.enter_xproc_read()?;
        if let Some(sp) = space_id.map(str::trim).filter(|s| !s.is_empty()) {
            let Some(shard_arc) = self.inner.get_shard(sp)? else {
                return Ok(Vec::new());
            };
            {
                let shard = shard_arc.read().map_err(|_| lock_err("shard"))?;
                if let Some(space) = shard.state_ref() {
                    if space.events_loaded {
                        return Ok(space
                            .epistemic
                            .ledger()
                            .events_after(Some(sp), after_seq, limit)
                            .into_iter()
                            .cloned()
                            .collect());
                    }
                    let mut out = Vec::new();
                    if after_seq < space.persisted_event_count
                        && let Some(raw) = self.inner.read_persisted_space(sp)?
                    {
                        out = decode_space_events_slice(&raw, &space.epistemic, after_seq, limit)?;
                    }
                    if out.len() < limit && space.epistemic.ledger().base_seq() > 0 {
                        let rem = limit.saturating_sub(out.len());
                        let tail_after = out.last().map_or(after_seq, |ev| ev.event_seq);
                        out.extend(
                            space
                                .epistemic
                                .ledger()
                                .events_after(Some(sp), tail_after, rem)
                                .into_iter()
                                .cloned(),
                        );
                    }
                    return Ok(out);
                }
            }
            let mut shard = shard_arc.write_exclusive()?;
            if shard.state.is_none()
                && shard.in_segment
                && let Some(raw) = self.inner.read_persisted_space(sp)?
            {
                let (space, events) = SpaceState::decode_section_with_events(
                    &raw,
                    self.inner.config.redact_mode,
                    after_seq,
                    limit,
                )?;
                shard.summary = space.summary();
                shard.set_state(space);
                return Ok(events);
            }
            if !self.inner.ensure_shard_materialized(&mut shard)? {
                return Ok(Vec::new());
            }
            self.inner.ensure_shard_events_loaded(&mut shard)?;
            return Ok(shard.state_ref().map_or_else(Vec::new, |s| {
                s.epistemic
                    .ledger()
                    .events_after(Some(sp), after_seq, limit)
                    .into_iter()
                    .cloned()
                    .collect()
            }));
        }

        self.inner.ensure_all_spaces_events_loaded()?;
        let mut merged: Vec<EventRecord> = Vec::new();
        for (_, arc) in self.inner.snapshot_shards_sorted()? {
            let shard = arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(space) = shard.state_ref() {
                for ev in space
                    .epistemic
                    .ledger()
                    .events_after(None, after_seq, limit)
                {
                    merged.push(ev.clone());
                }
            }
        }
        merged.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.space_id.cmp(&b.space_id))
                .then_with(|| a.event_seq.cmp(&b.event_seq))
        });
        merged.truncate(limit);
        Ok(merged)
    }

    pub fn recall_space(
        &self,
        space_id: &str,
        query: &str,
        cfg: &RecallConfig,
    ) -> EpistemicResult<Vec<RecallMatch>> {
        let sp = space_id.trim();
        if sp.is_empty() || query.trim().is_empty() || cfg.top_k == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, true, |s| s.recall(query, cfg))?
            .unwrap_or_default())
    }

    pub fn multi_space_recall_parallel(
        &self,
        space_ids: &[&str],
        query: &str,
        cfg: &RecallConfig,
    ) -> EpistemicResult<Vec<(String, Vec<RecallMatch>)>> {
        if space_ids.is_empty() || query.trim().is_empty() || cfg.top_k == 0 {
            return Ok(Vec::new());
        }
        if space_ids.len() == 1 {
            let sp = space_ids[0].trim();
            let hits = self.recall_space(sp, query, cfg)?;
            return Ok(vec![(sp.to_owned(), hits)]);
        }
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(space_ids.len());
            for &sid in space_ids {
                let sp = sid.trim();
                handles.push((
                    sp.to_owned(),
                    scope.spawn(move || self.recall_space(sp, query, cfg)),
                ));
            }
            let mut results = Vec::with_capacity(handles.len());
            for (sp, handle) in handles {
                let hits = handle
                    .join()
                    .map_err(|_| lock_err("parallel recall thread"))??;
                results.push((sp, hits));
            }
            Ok(results)
        })
    }

    pub fn resolve_relation_chain(
        &self,
        space_id: &str,
        start_subject: &str,
        relation_hops: &[&str],
    ) -> EpistemicResult<Option<ResolvedRelationChain>> {
        let sp = space_id.trim();
        if sp.is_empty() || relation_hops.is_empty() {
            return Ok(None);
        }
        self.read_space_relation_state(sp, |s| {
            Ok(s.resolve_relation_chain(start_subject, relation_hops))
        })
        .map(Option::flatten)
    }

    pub fn turn_neighbors(
        &self,
        space_id: &str,
        atom_id: &str,
        window: usize,
    ) -> EpistemicResult<Vec<Atom>> {
        let sp = space_id.trim();
        if sp.is_empty() || window == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, true, |s| Ok(s.turn_neighbors(atom_id, window)))?
            .unwrap_or_default())
    }

    pub fn round_robin_sessions(
        &self,
        space_id: &str,
        scored_atoms: &[(String, u32)],
        max_per_session: usize,
        limit: usize,
    ) -> EpistemicResult<Vec<(String, u32)>> {
        let sp = space_id.trim();
        if sp.is_empty() || scored_atoms.is_empty() || max_per_session == 0 || limit == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, true, |s| {
                Ok(s.round_robin_sessions(scored_atoms, max_per_session, limit))
            })?
            .unwrap_or_default())
    }

    pub fn intern_space_query_terms(
        &self,
        space_id: &str,
        tokens: &[&str],
    ) -> EpistemicResult<Vec<(SymId, u16)>> {
        let sp = space_id.trim();
        if sp.is_empty() || tokens.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_postings(sp, |s| Ok(s.intern_query_terms(tokens)))?
            .unwrap_or_default())
    }

    pub fn query_space_bmp(
        &self,
        space_id: &str,
        terms: &[(SymId, u16)],
        top_k: usize,
        active_only: bool,
    ) -> EpistemicResult<Vec<(u32, u32)>> {
        let sp = space_id.trim();
        if sp.is_empty() || terms.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_postings(sp, |s| Ok(s.query_bmp(terms, top_k, active_only)))?
            .unwrap_or_default())
    }

    pub fn score_space_doc_ids(
        &self,
        space_id: &str,
        query_terms: &[(SymId, u16)],
        active_symbols: &[&str],
        top_k: usize,
        out_scores: &mut Vec<(u32, u32)>,
    ) -> EpistemicResult<()> {
        out_scores.clear();
        let sp = space_id.trim();
        if sp.is_empty() || top_k == 0 {
            return Ok(());
        }
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap {
                    space.score_doc_ids(query_terms, active_symbols, top_k, out_scores);
                    return Ok(());
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(());
        };
        {
            let snap = shard_arc.load_read_snap();
            if let Some(ref space) = *snap {
                space.score_doc_ids(query_terms, active_symbols, top_k, out_scores);
                return Ok(());
            }
        }
        {
            let shard = shard_arc.read_or_note_contention()?;
            if let Some(space) = shard.state_ref()
                && !space.needs_postings_sync()
            {
                space.score_doc_ids(query_terms, active_symbols, top_k, out_scores);
                return Ok(());
            }
        }
        shard_arc.record_slow_path_hit();
        let space_arc = {
            let mut shard = shard_arc.write_lock()?;
            let ready = shard
                .state_ref()
                .is_some_and(|space| !space.needs_postings_sync());
            if !ready {
                shard_arc.detach_for_mutation(&mut shard);
                if !self.inner.ensure_shard_materialized(&mut shard)? {
                    return Ok(());
                }
                if let Some(space) = shard.state_mut() {
                    space.ensure_postings_ready()?;
                }
            }
            shard_arc.publish_if_ready(&shard);
            shard.state.clone()
        };
        if let Some(space) = space_arc {
            space.score_doc_ids(query_terms, active_symbols, top_k, out_scores);
        }
        Ok(())
    }

    pub fn with_space_recall_view<R>(
        &self,
        space_id: &str,
        f: impl FnOnce(&SpaceRecallView<'_>) -> R,
    ) -> EpistemicResult<Option<R>> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(None);
        }
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap {
                    let view = SpaceRecallView::new(&space.soa, &space.epistemic, space);
                    return Ok(Some(f(&view)));
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let Some(shard_arc) = self.inner.get_shard(sp)? else {
            return Ok(None);
        };
        {
            let snap = shard_arc.load_read_snap();
            if let Some(ref space) = *snap {
                let view = SpaceRecallView::new(&space.soa, &space.epistemic, space);
                return Ok(Some(f(&view)));
            }
        }
        {
            let shard = shard_arc.read_or_note_contention()?;
            if let Some(space) = shard.state_ref()
                && !space.soa.meta.dirty
                && !space.needs_postings_sync()
            {
                let view = SpaceRecallView::new(&space.soa, &space.epistemic, space);
                return Ok(Some(f(&view)));
            }
        }
        shard_arc.record_slow_path_hit();
        let space_arc = {
            let mut shard = shard_arc.write_lock()?;
            let ready = shard
                .state_ref()
                .is_some_and(|space| !space.soa.meta.dirty && !space.needs_postings_sync());
            if !ready {
                shard_arc.detach_for_mutation(&mut shard);
                if !self.inner.ensure_shard_materialized(&mut shard)? {
                    return Ok(None);
                }
                if let Some(space) = shard.state_mut() {
                    if space.needs_postings_sync() {
                        space.ensure_postings_ready()?;
                    }
                    if space.soa.meta.dirty {
                        space.soa.ensure_meta_fresh(&space.epistemic);
                    }
                }
            }
            shard_arc.publish_if_ready(&shard);
            shard.state.clone()
        };
        Ok(space_arc.map(|space| {
            let view = SpaceRecallView::new(&space.soa, &space.epistemic, &space);
            f(&view)
        }))
    }

    pub fn with_space_soa<R>(
        &self,
        space_id: &str,
        f: impl FnOnce(&SpaceSoaArena, &EpistemicState) -> R,
    ) -> EpistemicResult<R> {
        let sp = space_id.trim();
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap {
                    return Ok(f(&space.soa, &space.epistemic));
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let shard_arc = self
            .inner
            .get_shard(sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })?;
        {
            let snap = shard_arc.load_read_snap();
            if let Some(ref space) = *snap {
                return Ok(f(&space.soa, &space.epistemic));
            }
        }
        {
            let shard = shard_arc.read_or_note_contention()?;
            if let Some(space) = shard.state_ref()
                && !space.soa.meta.dirty
            {
                return Ok(f(&space.soa, &space.epistemic));
            }
        }
        shard_arc.record_slow_path_hit();
        let space_arc = {
            let mut shard = shard_arc.write_lock()?;
            let ready = shard.state_ref().is_some_and(|space| !space.soa.meta.dirty);
            if !ready {
                shard_arc.detach_for_mutation(&mut shard);
                if !self.inner.ensure_shard_materialized(&mut shard)? {
                    return Err(EpistemicError::NotFound {
                        entity: "space",
                        id: sp.to_owned(),
                    });
                }
                let space = shard.state_mut().ok_or_else(|| EpistemicError::NotFound {
                    entity: "space",
                    id: sp.to_owned(),
                })?;
                if space.soa.meta.dirty {
                    space.soa.ensure_meta_fresh(&space.epistemic);
                }
            }
            shard_arc.publish_if_ready(&shard);
            shard
                .state
                .clone()
                .ok_or_else(|| EpistemicError::NotFound {
                    entity: "space",
                    id: sp.to_owned(),
                })?
        };
        Ok(f(&space_arc.soa, &space_arc.epistemic))
    }

    pub fn materialize_top_k_atoms(
        &self,
        space_id: &str,
        doc_ids: &[u32],
    ) -> EpistemicResult<Vec<Atom>> {
        let sp = space_id.trim();
        if sp.is_empty() || doc_ids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with_hot(sp, false, |s| Ok(s.materialize_atoms(doc_ids)))?
            .unwrap_or_default())
    }

    pub fn recall_space_unified(
        &self,
        space_id: &str,
        cfg: &RecallConfig,
        query_terms: &[&str],
        active_symbols: &[&str],
    ) -> EpistemicResult<Vec<RecallMatch>> {
        let sp = space_id.trim();
        if sp.is_empty() || cfg.top_k == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, true, |s| {
                s.recall_unified(cfg, query_terms, active_symbols)
            })?
            .unwrap_or_default())
    }

    pub fn local_space_hypergraph_ppr(
        &self,
        space_id: &str,
        seeds: &[(u32, u32)],
        cfg: &HypergraphPprConfig,
        top_k: usize,
    ) -> EpistemicResult<Vec<(u32, u32)>> {
        let sp = space_id.trim();
        if sp.is_empty() || top_k == 0 || seeds.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, true, |s| Ok(s.local_hypergraph_ppr(seeds, cfg, top_k)))?
            .unwrap_or_default())
    }

    pub fn space_sheaf_conflict_peers(
        &self,
        space_id: &str,
        observed_docs: &[u32],
    ) -> EpistemicResult<Vec<u32>> {
        let sp = space_id.trim();
        if sp.is_empty() || observed_docs.len() < 2 {
            return Ok(Vec::new());
        }
        Ok(self
            .read_space_with(sp, true, |s| Ok(s.sheaf_conflict_peers(observed_docs)))?
            .unwrap_or_default())
    }

    pub fn check_space_sheaf_consistency(
        &self,
        space_id: &str,
    ) -> EpistemicResult<SheafConsistencyReport> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Ok(SheafConsistencyReport {
                total_energy_q16: 0,
                conflict_hyperedges: Vec::new(),
                consistent: true,
            });
        }
        Ok(self
            .read_space_with(sp, true, |s| Ok(s.check_sheaf_consistency()))?
            .unwrap_or(SheafConsistencyReport {
                total_energy_q16: 0,
                conflict_hyperedges: Vec::new(),
                consistent: true,
            }))
    }

    pub fn space_soa_stats(&self, space_id: &str) -> EpistemicResult<SpaceSummary> {
        let sp = space_id.trim();
        {
            let _hot = self.inner.check_xproc_hot()?;
            let dir = self.inner.directory.load();
            if let Some(shard_arc) = dir.get(sp) {
                let snap = shard_arc.load_read_snap();
                if let Some(ref space) = *snap {
                    return Ok(space.summary());
                }
                drop(snap);
                let shard = shard_arc.read().map_err(|_| lock_err("shard"))?;
                if let Some(space) = shard.state_ref() {
                    return Ok(space.summary());
                }
                if shard.summary.atom_count > 0 || shard.summary.head_seq > 0 {
                    return Ok(shard.summary.clone());
                }
            }
        }
        let _xg = self.inner.enter_xproc_read()?;
        let shard_arc = self
            .inner
            .get_shard(sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })?;
        {
            let snap = shard_arc.load_read_snap();
            if let Some(ref space) = *snap {
                return Ok(space.summary());
            }
        }
        {
            let shard = shard_arc.read().map_err(|_| lock_err("shard"))?;
            if let Some(space) = shard.state_ref() {
                return Ok(space.summary());
            }
            if shard.summary.atom_count > 0 || shard.summary.head_seq > 0 {
                return Ok(shard.summary.clone());
            }
        }
        self.read_space_with(sp, false, |s| Ok(s.summary()))?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })
    }
}

fn collect_active_atoms<'a>(iter: impl Iterator<Item = &'a Atom>, limit: usize) -> Vec<Atom> {
    let mut out: Vec<Atom> = iter
        .filter(|a| a.status == LifecycleState::Active)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.origin_seq
            .cmp(&b.origin_seq)
            .then_with(|| a.atom_id.cmp(&b.atom_id))
    });
    out.truncate(limit);
    out
}
