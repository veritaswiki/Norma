use std::collections::{BTreeMap, BTreeSet};

use norma_core::json::to_json_vec;
use norma_core::{
    Atom, AtomKind, AtomValue, BlobMeta, Cardinality, EpistemicTier, EventRecord, LifecycleState,
    Redactor, ScopeKey, compute_slot_key,
};
use norma_engine::epistemic::EpistemicError;

use crate::NormaStore;
use crate::config::current_unix_ms;
use crate::derived_cache::{
    collect_all_space_events, global_event_stats_for, global_events_after_via_db,
    inspect_global_events_via_db, resolve_atom_id_or_prefix_via_db, resolve_blob_id_via_db,
};
use crate::derived_cache_types::default_blob_meta_from_engine;
use crate::error::StoreError;
use crate::projection::{
    convert_engine_event, egress_redact_atom, engine_blob_id, normalize_blob_id,
    strip_handle_prefix,
};

use super::types::{
    DerefRequest, DerefResponse, MAX_DEREF_BYTES, MAX_DEREF_ITEMS, MAX_EVENTS_AFTER_LIMIT,
    MAX_STATUS_LIST_LIMIT, SpacePrefixInfo, SpaceSummaryRow, StatusRequest, StatusResponse,
};

fn dedup_trimmed(ids: &[String]) -> Vec<&str> {
    ids.iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn take_budget(b: &mut (usize, bool), bytes: usize) -> bool {
    if b.0.saturating_add(bytes) > MAX_DEREF_BYTES {
        b.1 = true;
        false
    } else {
        b.0 = b.0.saturating_add(bytes);
        true
    }
}

impl NormaStore {
    pub fn get_atom(&self, atom_id: &str) -> Result<Option<Atom>, StoreError> {
        let clean = strip_handle_prefix(atom_id, "@atom:");
        if clean.is_empty() {
            return Ok(None);
        }
        let r = Redactor::global();
        Ok(self.db.get_atom(clean)?.map(|a| egress_redact_atom(&a, r)))
    }

    pub fn get_atoms_batch(
        &self,
        atom_ids: &[String],
    ) -> Result<BTreeMap<String, Atom>, StoreError> {
        let ids = dedup_trimmed(atom_ids);
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let r = Redactor::global();
        let atoms = self.db.get_atoms_batch(&ids)?;
        Ok(atoms
            .into_iter()
            .map(|a| {
                let red = egress_redact_atom(&a, r);
                (red.atom_id.clone(), red)
            })
            .collect())
    }

    pub fn get_blob_metas_batch(
        &self,
        blob_ids: &[String],
    ) -> Result<BTreeMap<String, BlobMeta>, StoreError> {
        let ids = dedup_trimmed(blob_ids);
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let r = Redactor::global();
        let mut out = BTreeMap::new();
        for raw in ids {
            let resolved = resolve_blob_id_via_db(&self.db, raw);
            let eng = engine_blob_id(&resolved);
            let meta = if let Some(rec) = self.db.get_aux_blob_record(&resolved)? {
                let mut m = rec.meta;
                m.blob_id = normalize_blob_id(&m.blob_id);
                m.hint = r.redact_text(&m.hint);
                Some(m)
            } else {
                self.db.blob_meta(eng).map(|bm| {
                    default_blob_meta_from_engine(bm.blob_id, bm.raw_len, bm.created_at_ms)
                })
            };
            if let Some(m) = meta {
                out.insert(m.blob_id.clone(), m);
            }
        }
        Ok(out)
    }

    pub fn blob_accessible_in_spaces(
        &self,
        raw_bid: &str,
        allowed: &BTreeSet<String>,
    ) -> Result<bool, StoreError> {
        let clean = strip_handle_prefix(raw_bid, "@blob:");
        if allowed.is_empty() || clean.is_empty() {
            return Ok(false);
        }
        let resolved = resolve_blob_id_via_db(&self.db, clean);
        let allowed_vec: Vec<String> = allowed.iter().cloned().collect();
        if self.db.blob_accessible_in_spaces(&resolved, &allowed_vec)? {
            return Ok(true);
        }
        let eng = engine_blob_id(&resolved);
        if let Some(bm) = self.db.blob_meta(eng)
            && bm.spaces.iter().any(|sp| allowed.contains(sp))
        {
            return Ok(true);
        }
        Ok(false)
    }

    pub fn frame_space_id(&self, frame_id: &str) -> Result<Option<String>, StoreError> {
        if let Some(sp) = self.cache.frame_space_id(frame_id) {
            return Ok(Some(sp));
        }
        Ok(self.db.frame_space_id(frame_id)?)
    }

    pub fn get_space_prefix_info(&self, space_id: &str) -> Result<SpacePrefixInfo, StoreError> {
        let sid = space_id.trim();
        let head_seq = self
            .db
            .list_spaces_summary()?
            .into_iter()
            .find(|s| s.space_id == sid)
            .map_or(0, |s| s.head_seq);
        let (prefix_epoch, prefix_hash) = self
            .db
            .space_prefix_state(sid)?
            .unwrap_or_else(|| (1, String::new()));
        Ok(SpacePrefixInfo {
            space_id: sid.to_owned(),
            head_seq,
            prefix_epoch,
            prefix_hash,
        })
    }

    pub fn list_spaces_summary(&self) -> Result<Vec<SpaceSummaryRow>, StoreError> {
        let raw = self.db.list_spaces_summary()?;
        let mut out = Vec::with_capacity(raw.len());
        for s in raw {
            let (prefix_epoch, prefix_hash) = self
                .db
                .space_prefix_state(&s.space_id)?
                .unwrap_or_else(|| (1, String::new()));
            out.push(SpaceSummaryRow {
                space_id: s.space_id,
                head_seq: s.head_seq,
                prefix_epoch,
                prefix_hash,
                active_atoms: s.active_atom_count as u64,
                total_atoms: s.atom_count as u64,
            });
        }
        Ok(out)
    }

    pub fn deref(&self, req: DerefRequest) -> Result<DerefResponse, StoreError> {
        let r = Redactor::global();
        let sp = req
            .space_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let over = req.atom_ids.len() > MAX_DEREF_ITEMS || req.blob_ids.len() > MAX_DEREF_ITEMS;
        let mut budget = (0usize, over);
        let mut atoms = Vec::new();
        let mut blobs = Vec::new();
        let mut provenance = Vec::new();
        let mut excluded_ids = Vec::new();
        let mut not_found_ids = Vec::new();

        for raw in req.atom_ids.iter().take(MAX_DEREF_ITEMS) {
            if budget.1 {
                break;
            }
            let Some(atom) = resolve_atom_id_or_prefix_via_db(&self.db, raw, sp)? else {
                not_found_ids.push(raw.clone());
                continue;
            };
            let drop_q = atom.status == LifecycleState::Quarantine && !req.include_quarantined;
            let drop_s = matches!(
                atom.status,
                LifecycleState::Superseded | LifecycleState::Tombstone
            ) && !req.include_superseded;
            if drop_q || drop_s {
                excluded_ids.push(atom.atom_id);
                continue;
            }
            let clean = egress_redact_atom(&atom, r);
            let est = to_json_vec(&clean).len();
            if !take_budget(&mut budget, est) {
                break;
            }
            if req.include_provenance {
                for ev in self.inspect_events(Some(&clean.space_id), Some(&clean.atom_id), 10)? {
                    let ev_bytes = to_json_vec(&ev).len();
                    if !take_budget(&mut budget, ev_bytes) {
                        break;
                    }
                    provenance.push(ev);
                }
            }
            atoms.push(clean);
        }

        if req.neighbor_turn_radius > 0 && !atoms.is_empty() && !budget.1 {
            let neighbors = crate::deref_drilldown::expand_neighbor_turn_atoms(
                &self.db,
                &atoms,
                req.neighbor_turn_radius,
                req.include_quarantined,
                req.include_superseded,
                r,
            )?;
            for nb in neighbors {
                let est = to_json_vec(&nb).len();
                if !take_budget(&mut budget, est) {
                    break;
                }
                atoms.push(nb);
            }
        }

        let per_blob = if req.byte_limit == 0 {
            4_096
        } else {
            req.byte_limit.min(MAX_DEREF_BYTES)
        };
        if let Some(ref sec_id) = req.section_id {
            let rem = MAX_DEREF_BYTES.saturating_sub(budget.0);
            if rem <= 128 {
                budget.1 = true;
            } else {
                let sec_limit = if req.byte_limit == 0 {
                    rem.saturating_sub(128)
                } else {
                    per_blob.min(rem.saturating_sub(128))
                };
                match crate::deref_drilldown::resolve_doctree_section_deref(
                    self,
                    sp,
                    sec_id,
                    req.byte_offset,
                    sec_limit,
                    r,
                )? {
                    Some(sl) => {
                        budget.1 |= sl.truncated;
                        budget.0 = budget.0.saturating_add(sl.byte_len).saturating_add(128);
                        blobs.push(sl);
                    }
                    None => {
                        not_found_ids.push(sec_id.clone());
                    }
                }
            }
        }
        for raw_bid in req.blob_ids.iter().take(MAX_DEREF_ITEMS) {
            let rem = MAX_DEREF_BYTES.saturating_sub(budget.0);
            if rem <= 128 {
                budget.1 = true;
                break;
            }
            let resolved = resolve_blob_id_via_db(&self.db, raw_bid);
            let eng = engine_blob_id(&resolved);
            if !self.db.blob_exists(eng) {
                not_found_ids.push(raw_bid.clone());
                continue;
            }
            if let Some(req_sp) = sp {
                let mut set = BTreeSet::new();
                set.insert(req_sp.to_owned());
                if !self.blob_accessible_in_spaces(&resolved, &set)? {
                    excluded_ids.push(resolved);
                    continue;
                }
            }
            let sl = self.get_blob_slice(
                &resolved,
                req.byte_offset,
                per_blob.min(rem.saturating_sub(128)),
            )?;
            budget.1 |= sl.truncated;
            budget.0 = budget.0.saturating_add(sl.byte_len).saturating_add(128);
            blobs.push(sl);
        }

        Ok(DerefResponse {
            atoms,
            blobs,
            provenance,
            excluded_ids,
            not_found_ids,
            total_bytes: budget.0,
            truncated: budget.1,
        })
    }

    pub fn status(&self, req: StatusRequest) -> Result<StatusResponse, StoreError> {
        let r = Redactor::global();
        let sp = req
            .space_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let lim = if req.limit == 0 {
            20
        } else {
            req.limit.clamp(1, MAX_STATUS_LIST_LIMIT)
        };
        let mut by_st: BTreeMap<String, u64> = [
            "quarantine",
            "active",
            "drifted",
            "contested",
            "superseded",
            "tombstone",
        ]
        .into_iter()
        .map(|s| (s.into(), 0))
        .collect();
        let mut by_tier: BTreeMap<String, u64> = [
            EpistemicTier::E0Hypothesis,
            EpistemicTier::E1Corroborated,
            EpistemicTier::E2Verified,
            EpistemicTier::E3Axiom,
        ]
        .into_iter()
        .map(|t| (t.as_str().into(), 0))
        .collect();

        let summaries = self.db.list_spaces_summary()?;
        let target_spaces: Vec<_> = match sp {
            Some(s) => summaries.into_iter().filter(|x| x.space_id == s).collect(),
            None => summaries,
        };

        let mut head_seq = 0u64;
        let mut total_events = 0u64;
        let mut total_atoms = 0u64;
        let mut quarantined_atoms = Vec::new();
        let mut contested_atoms = Vec::new();
        let mut drifted_atoms = Vec::new();

        for s in &target_spaces {
            head_seq = head_seq.max(s.head_seq);
            total_events = total_events.saturating_add(s.event_count);
            self.db.with_space_soa(&s.space_id, |soa, ep| {
                for idx in 0..soa.len() {
                    let Some(atom) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                    else {
                        continue;
                    };
                    total_atoms = total_atoms.saturating_add(1);
                    *by_st.entry(atom.status.as_str().into()).or_insert(0) += 1;
                    *by_tier.entry(atom.tier.as_str().into()).or_insert(0) += 1;
                    match atom.status {
                        LifecycleState::Quarantine if req.list_quarantined => {
                            quarantined_atoms.push(egress_redact_atom(atom, r));
                        }
                        LifecycleState::Contested if req.list_contested => {
                            contested_atoms.push(egress_redact_atom(atom, r));
                        }
                        LifecycleState::Drifted if req.list_drifted => {
                            drifted_atoms.push(egress_redact_atom(atom, r));
                        }
                        _ => {}
                    }
                }
            })?;
        }
        let sort_recent = |list: &mut Vec<Atom>| {
            list.sort_by(|a, b| {
                b.updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| a.atom_id.cmp(&b.atom_id))
            });
            list.truncate(lim);
        };
        sort_recent(&mut quarantined_atoms);
        sort_recent(&mut contested_atoms);
        sort_recent(&mut drifted_atoms);

        let (prefix_epoch, prefix_hash) = match sp {
            Some(s) => self
                .db
                .space_prefix_state(s)?
                .unwrap_or_else(|| (1, String::new())),
            None => (1, String::new()),
        };
        if let Some((g_head, g_count)) = global_event_stats_for(&self.db, sp)? {
            head_seq = head_seq.max(g_head);
            total_events = g_count;
        }
        let total_blobs = self.db.stats().blob_count as u64;

        Ok(StatusResponse {
            space_id: sp.map(ToOwned::to_owned),
            head_seq,
            prefix_epoch,
            prefix_hash,
            total_atoms,
            total_events,
            total_blobs,
            counts_by_status: by_st,
            counts_by_tier: by_tier,
            quarantined_atoms,
            contested_atoms,
            drifted_atoms,
        })
    }

    pub fn inspect_events(
        &self,
        sp: Option<&str>,
        aid: Option<&str>,
        lim: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        let cap = lim.clamp(1, 1_000);
        let sp_clean = sp.map(str::trim).filter(|s| !s.is_empty());
        let aid_clean = aid
            .map(|a| strip_handle_prefix(a, "@atom:"))
            .filter(|s| !s.is_empty());
        if let Some(events) = inspect_global_events_via_db(&self.db, sp_clean, aid_clean, cap)? {
            return Ok(events);
        }
        let redactor = Redactor::global();

        let spaces: Vec<String> = match sp_clean {
            Some(s) => vec![s.to_owned()],
            None => self
                .db
                .list_spaces_summary()?
                .into_iter()
                .map(|s| s.space_id)
                .collect(),
        };

        let mut all = Vec::new();
        for sid in spaces {
            let mut prev_hash = [0u8; 32];
            for ev in collect_all_space_events(&self.db, &sid)? {
                let converted = convert_engine_event(&ev, None, prev_hash, redactor);
                prev_hash = converted.event_hash;
                if aid_clean.is_none_or(|a| converted.atom_id == a) {
                    all.push(converted);
                }
            }
        }
        if sp_clean.is_none() {
            all.sort_by(|a, b| {
                a.created_at_ms
                    .cmp(&b.created_at_ms)
                    .then_with(|| a.space_id.cmp(&b.space_id))
                    .then_with(|| a.seq.cmp(&b.seq))
            });
        }
        if all.len() > cap {
            let drop_n = all.len().saturating_sub(cap);
            all.drain(0..drop_n);
        }
        Ok(all)
    }

    pub fn events_after(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        self.events_after_with_head(since_seq, limit)
            .map(|(_, events)| events)
    }

    pub fn events_after_with_head(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Result<(u64, Vec<EventRecord>), StoreError> {
        let lim = limit.clamp(1, MAX_EVENTS_AFTER_LIMIT);
        if let Some(pair) = global_events_after_via_db(&self.db, since_seq, lim)? {
            return Ok(pair);
        }
        let redactor = Redactor::global();
        let spaces: Vec<String> = self
            .db
            .list_spaces_summary()?
            .into_iter()
            .map(|s| s.space_id)
            .collect();
        let mut raw = Vec::new();
        for sid in &spaces {
            raw.extend(collect_all_space_events(&self.db, sid)?);
        }
        raw.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.space_id.cmp(&b.space_id))
                .then_with(|| a.event_seq.cmp(&b.event_seq))
        });
        let head_seq = raw.len() as u64;
        let mut prev_hash = [0u8; 32];
        let mut out = Vec::new();
        for (idx, ev) in raw.iter().enumerate() {
            let gseq = (idx as u64).saturating_add(1);
            let converted = convert_engine_event(ev, Some(gseq), prev_hash, redactor);
            prev_hash = converted.event_hash;
            if gseq > since_seq && out.len() < lim {
                out.push(converted);
            }
        }
        Ok((head_seq, out))
    }

    pub fn find_contested_single_state_slots(
        &self,
        space_id: &str,
        target_scope: &ScopeKey,
        field_candidates: &[(&str, &str)],
        now_ms: Option<i64>,
        exposed_atoms: &[Atom],
    ) -> Result<Vec<(String, usize, usize)>, StoreError> {
        let detailed = self.find_contested_single_state_slots_detailed(
            space_id,
            target_scope,
            field_candidates,
            now_ms,
            exposed_atoms,
        )?;
        Ok(detailed
            .into_iter()
            .map(|(tag, _, total, unexp)| (tag, total, unexp))
            .collect())
    }

    pub fn find_contested_single_state_slots_detailed(
        &self,
        space_id: &str,
        target_scope: &ScopeKey,
        field_candidates: &[(&str, &str)],
        now_ms: Option<i64>,
        exposed_atoms: &[Atom],
    ) -> Result<Vec<(String, String, usize, usize)>, StoreError> {
        let sp = space_id.trim();
        if sp.is_empty() || field_candidates.is_empty() {
            return Ok(Vec::new());
        }
        let now = now_ms.unwrap_or_else(current_unix_ms);
        let exposed_contested: BTreeSet<&str> = exposed_atoms
            .iter()
            .filter(|a| a.status == LifecycleState::Contested)
            .map(|a| a.atom_id.as_str())
            .collect();
        let scopes = subsuming_scopes(target_scope);
        let matched = match self.db.with_space_soa(sp, |soa, ep| {
            if soa.meta.contested_docs.is_empty() {
                return Vec::new();
            }
            let mut groups: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
            let live = |atom: &Atom| {
                atom.space_id == sp
                    && atom.scope.subsumes(target_scope)
                    && !atom.anchors.iter().any(|a| a.is_lease_expired(now))
            };
            for &(subject, slot) in field_candidates.iter().take(32) {
                if subject.is_empty() || slot.is_empty() {
                    continue;
                }
                let lower = (subject.to_lowercase(), slot.to_lowercase());
                for (subject, slot) in [(subject, slot), (lower.0.as_str(), lower.1.as_str())] {
                    let mut found = false;
                    let probe = AtomKind::State {
                        subject: subject.to_owned(),
                        slot: slot.to_owned(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Bool(false),
                    };
                    let mut active_scopes = Vec::new();
                    for scope in &scopes {
                        let Some(key) = compute_slot_key(sp, scope, &probe) else {
                            continue;
                        };
                        if ep
                            .active_in_slot(sp, &key)
                            .is_some_and(|a| a.status == LifecycleState::Active && live(a))
                        {
                            found = true;
                            active_scopes.push(scope);
                            continue;
                        }
                        if active_scopes.iter().any(|s| scope.subsumes(s)) {
                            continue;
                        }
                        for atom in ep.contested_in_slot(sp, &key) {
                            if atom.status == LifecycleState::Contested && live(atom) {
                                found = true;
                                let label = norma_core::slot_label_for_atom(atom).into_owned();
                                groups
                                    .entry(contested_group_tag(atom))
                                    .or_insert_with(|| (label, BTreeSet::new()))
                                    .1
                                    .insert(atom.atom_id.clone());
                            }
                        }
                    }
                    if found || (subject == lower.0 && slot == lower.1) {
                        break;
                    }
                }
            }
            groups
                .into_iter()
                .filter(|(_, (_, ids))| !ids.is_empty())
                .take(4)
                .map(|(tag, (label, ids))| {
                    let unexp = ids
                        .iter()
                        .filter(|id| !exposed_contested.contains(id.as_str()))
                        .count();
                    (tag, label, ids.len(), unexp)
                })
                .collect::<Vec<_>>()
        }) {
            Ok(v) => v,
            Err(EpistemicError::NotFound {
                entity: "space", ..
            }) => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(matched)
    }
}

fn contested_group_tag(atom: &Atom) -> String {
    let hex_ok =
        |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(cg) = atom.conflict_group.as_deref()
        && hex_ok(cg)
    {
        return format!("conflict_group:{cg}");
    }
    if let Some(sk) = atom.slot_key.as_deref()
        && hex_ok(sk)
    {
        return format!("slot_key:{}", sk.get(..16).unwrap_or(sk));
    }
    "contested_slot".to_owned()
}

fn subsuming_scopes(t: &ScopeKey) -> Vec<ScopeKey> {
    (0u8..16)
        .rev()
        .filter(|&m| {
            ((m & 1) == 0 || t.workspace.is_some())
                && ((m & 2) == 0 || t.repo.is_some())
                && ((m & 4) == 0 || t.task.is_some())
                && ((m & 8) == 0 || t.session.is_some())
        })
        .map(|m| ScopeKey {
            workspace: ((m & 1) != 0).then(|| t.workspace.clone()).flatten(),
            repo: ((m & 2) != 0).then(|| t.repo.clone()).flatten(),
            task: ((m & 4) != 0).then(|| t.task.clone()).flatten(),
            session: ((m & 8) != 0).then(|| t.session.clone()).flatten(),
        })
        .collect()
}
