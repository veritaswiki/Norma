use std::sync::atomic::{AtomicU64, Ordering};

use norma_core::fxhash::FxHashMap;
use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, LifecycleState, QueryTokenScratch, ScopeKey,
    credit_feedback_delta_rank, prior_credit_for_tier, tokenize_query_into,
};

use crate::epistemic::EpistemicState;
use crate::error::EngineResult;
use crate::native_db::soa::{
    SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, SOA_FLAG_GLOBAL_SCOPE, SOA_FLAG_GUARD, SOA_FLAG_HAS_BLOBS,
    SOA_FLAG_HAS_FILE_ANCHOR, SOA_FLAG_HAS_LEASE, SOA_FLAG_OPERATOR, SOA_FLAG_PREF_PARTITION,
    SOA_FLAG_PREFIX_ELIGIBLE, SOA_FLAG_QUARANTINE, SOA_FLAG_RULE_PARTITION,
};
use crate::native_db::soa_meta_codec::{
    append_value_text, build_alias_graph, build_trigger_entry, decode_meta_index,
    encode_meta_index, extract_alias_edges_from_atom, index_trigger_tokens,
};

static SOA_META_REBUILD_COUNT: AtomicU64 = AtomicU64::new(0);

pub fn soa_meta_rebuild_count() -> u64 {
    SOA_META_REBUILD_COUNT.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoaTriggerEntry {
    pub doc_id: u32,
    pub is_operator: bool,
    pub target_lower: Box<str>,
    pub rule_lower: Box<str>,
    pub terms_lower: Box<[Box<str>]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoaAliasEntry {
    pub phrase: Box<str>,
    pub ascii_start: bool,
    pub ascii_end: bool,
    pub targets: Box<[Box<str>]>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoaAliasGraph {
    pub entries: Vec<SoaAliasEntry>,
    pub anchor_keys: Vec<u64>,
    pub anchor_ptr: Vec<u32>,
    pub anchor_vals: Vec<u32>,
}

impl SoaAliasGraph {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn anchor_entries(&self, tok_hash: u64) -> &[u32] {
        csr_get(
            &self.anchor_keys,
            &self.anchor_ptr,
            &self.anchor_vals,
            tok_hash,
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoaMetaIndex {
    pub triggers: Vec<SoaTriggerEntry>,
    pub trig_tok_keys: Vec<u64>,
    pub trig_tok_ptr: Vec<u32>,
    pub trig_tok_vals: Vec<u32>,
    pub aliases: SoaAliasGraph,
    pub redirect_keys: Vec<u64>,
    pub redirect_ptr: Vec<u32>,
    pub redirect_docs: Vec<u32>,
    pub lease_expiries: Vec<(u32, i64)>,
    pub credit_deltas: Vec<(u32, i64)>,
    pub scope_table: Vec<ScopeKey>,
    pub non_global_scopes: Vec<(u32, u16)>,
    pub pref_docs: Vec<u32>,
    pub rule_docs: Vec<u32>,
    pub contested_docs: Vec<u32>,
    pub quarantine_docs: Vec<u32>,
    pub blob_docs: Vec<u32>,
    pub prefix_eligible_docs: Vec<u32>,
    pub has_non_global_scope: bool,
    pub has_leases: bool,
    pub has_file_anchors: bool,
    pub has_credit_feedback: bool,
    pub has_potential_exemplars: bool,
    pub is_exemplar_bank: bool,
    pub dirty: bool,
}

#[inline]
#[must_use]
pub fn csr_get<'a>(keys: &[u64], ptr: &[u32], vals: &'a [u32], key: u64) -> &'a [u32] {
    let Ok(idx) = keys.binary_search(&key) else {
        return &[];
    };
    let start = ptr.get(idx).copied().unwrap_or(0) as usize;
    let end = ptr.get(idx + 1).copied().unwrap_or(start as u32) as usize;
    vals.get(start..end).unwrap_or(&[])
}

pub fn build_csr_from_map(map: FxHashMap<u64, Vec<u32>>) -> (Vec<u64>, Vec<u32>, Vec<u32>) {
    if map.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let mut pairs: Vec<(u64, Vec<u32>)> = map.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    pairs.sort_unstable_by_key(|(k, _)| *k);
    let total_vals: usize = pairs.iter().map(|(_, v)| v.len()).sum();
    let mut keys = Vec::with_capacity(pairs.len());
    let mut ptr = Vec::with_capacity(pairs.len() + 1);
    let mut vals = Vec::with_capacity(total_vals);
    ptr.push(0);
    for (k, mut v) in pairs {
        v.sort_unstable();
        v.dedup();
        keys.push(k);
        vals.extend_from_slice(&v);
        ptr.push(u32::try_from(vals.len()).unwrap_or(u32::MAX));
    }
    (keys, ptr, vals)
}

#[inline]
fn atom_may_have_alias(atom: &Atom) -> bool {
    let AtomKind::State { slot, value, .. } = &atom.kind else {
        return false;
    };
    const ALIAS_SLOTS: &[&str] = &[
        "alias",
        "aliases",
        "aka",
        "same_as",
        "canonical",
        "canonical_name",
        "synonym",
        "synonyms",
    ];
    if ALIAS_SLOTS.iter().any(|s| slot.eq_ignore_ascii_case(s)) {
        return true;
    }
    if let AtomValue::Literal(txt) = value {
        const EQ_SEPS: &[&str] = &[
            " <=> ", " <-> ", " -> ", " = ", " ↔ ", " → ", "↔", "→", " aka ", " AKA ", " alias ",
            "别名", "简称", "亦称",
        ];
        return EQ_SEPS.iter().any(|sep| txt.contains(sep));
    }
    false
}

#[inline]
fn sync_sorted_doc_flag(vec: &mut Vec<u32>, doc_id: u32, had: bool, has: bool) {
    if had == has {
        return;
    }
    if has {
        if vec.last().is_none_or(|&last| last < doc_id) {
            vec.push(doc_id);
        } else if let Err(pos) = vec.binary_search(&doc_id) {
            vec.insert(pos, doc_id);
        }
    } else if let Ok(pos) = vec.binary_search(&doc_id) {
        vec.remove(pos);
    }
}

#[inline]
fn sync_sorted_kv<V: Copy + Eq>(vec: &mut Vec<(u32, V)>, doc_id: u32, val: Option<V>) {
    match val {
        Some(v) => {
            if vec.last().is_none_or(|&(last, _)| last < doc_id) {
                vec.push((doc_id, v));
            } else {
                match vec.binary_search_by_key(&doc_id, |&(d, _)| d) {
                    Ok(pos) => {
                        if let Some(slot) = vec.get_mut(pos) {
                            slot.1 = v;
                        }
                    }
                    Err(pos) => vec.insert(pos, (doc_id, v)),
                }
            }
        }
        None => {
            if let Ok(pos) = vec.binary_search_by_key(&doc_id, |&(d, _)| d) {
                vec.remove(pos);
            }
        }
    }
}

impl SoaMetaIndex {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[inline]
    #[must_use]
    pub fn trigger_indices_for_tok(&self, tok_hash: u64) -> &[u32] {
        csr_get(
            &self.trig_tok_keys,
            &self.trig_tok_ptr,
            &self.trig_tok_vals,
            tok_hash,
        )
    }

    #[inline]
    #[must_use]
    pub fn redirect_docs_for_tok(&self, tok_hash: u64) -> &[u32] {
        csr_get(
            &self.redirect_keys,
            &self.redirect_ptr,
            &self.redirect_docs,
            tok_hash,
        )
    }

    #[inline]
    #[must_use]
    pub fn lease_expiry_of(&self, doc_id: u32) -> Option<i64> {
        let idx = self
            .lease_expiries
            .binary_search_by_key(&doc_id, |&(d, _)| d)
            .ok()?;
        self.lease_expiries.get(idx).map(|&(_, v)| v)
    }

    #[inline]
    #[must_use]
    pub fn credit_delta_of(&self, doc_id: u32) -> i64 {
        let Ok(idx) = self
            .credit_deltas
            .binary_search_by_key(&doc_id, |&(d, _)| d)
        else {
            return 0;
        };
        self.credit_deltas.get(idx).map_or(0, |&(_, v)| v)
    }

    #[inline]
    #[must_use]
    pub fn scope_idx_of(&self, doc_id: u32) -> Option<u16> {
        let idx = self
            .non_global_scopes
            .binary_search_by_key(&doc_id, |&(d, _)| d)
            .ok()?;
        self.non_global_scopes.get(idx).map(|&(_, v)| v)
    }

    #[inline]
    #[must_use]
    pub fn scope_of(&self, doc_id: u32) -> Option<&ScopeKey> {
        let sidx = self.scope_idx_of(doc_id)?;
        self.scope_table.get(sidx as usize)
    }

    pub fn encode_bin(&self) -> EngineResult<Vec<u8>> {
        encode_meta_index(self)
    }

    pub fn decode_bin(bytes: &[u8]) -> EngineResult<Self> {
        decode_meta_index(bytes)
    }

    pub fn apply_incremental_sync(
        &mut self,
        doc_id: u32,
        old_flags: Option<u16>,
        new_flags: u16,
        atom: &Atom,
        is_exemplar: bool,
    ) -> bool {
        if self.dirty || atom.status == LifecycleState::Superseded || is_exemplar {
            return false;
        }
        let old = old_flags.unwrap_or(0);
        let live_mask = SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE;
        if old_flags.is_some() && (old & live_mask) != 0 && (new_flags & live_mask) == 0 {
            return false;
        }
        if ((old | new_flags) & (SOA_FLAG_GUARD | SOA_FLAG_OPERATOR)) != 0 {
            return false;
        }
        if self.is_exemplar_bank {
            return false;
        }
        if (new_flags & live_mask) != 0 && atom_may_have_alias(atom) {
            return false;
        }
        if old_flags.is_some()
            && !self.aliases.is_empty()
            && matches!(
                atom.kind,
                AtomKind::State {
                    value: AtomValue::Literal(_),
                    ..
                }
            )
        {
            return false;
        }

        let is_live = (new_flags & live_mask) != 0;
        let was_live = old_flags.is_some() && (old & live_mask) != 0;
        sync_sorted_doc_flag(
            &mut self.pref_docs,
            doc_id,
            was_live && (old & SOA_FLAG_PREF_PARTITION) != 0,
            is_live && (new_flags & SOA_FLAG_PREF_PARTITION) != 0,
        );
        sync_sorted_doc_flag(
            &mut self.rule_docs,
            doc_id,
            was_live && (old & SOA_FLAG_RULE_PARTITION) != 0,
            is_live && (new_flags & SOA_FLAG_RULE_PARTITION) != 0,
        );
        sync_sorted_doc_flag(
            &mut self.contested_docs,
            doc_id,
            old_flags.is_some() && (old & SOA_FLAG_CONTESTED) != 0,
            (new_flags & SOA_FLAG_CONTESTED) != 0,
        );
        sync_sorted_doc_flag(
            &mut self.quarantine_docs,
            doc_id,
            old_flags.is_some() && (old & SOA_FLAG_QUARANTINE) != 0,
            (new_flags & SOA_FLAG_QUARANTINE) != 0,
        );
        sync_sorted_doc_flag(
            &mut self.blob_docs,
            doc_id,
            was_live && (old & SOA_FLAG_HAS_BLOBS) != 0,
            is_live && (new_flags & SOA_FLAG_HAS_BLOBS) != 0,
        );
        sync_sorted_doc_flag(
            &mut self.prefix_eligible_docs,
            doc_id,
            old_flags.is_some() && (old & SOA_FLAG_PREFIX_ELIGIBLE) != 0,
            (new_flags & SOA_FLAG_PREFIX_ELIGIBLE) != 0,
        );

        if ((old | new_flags) & SOA_FLAG_HAS_LEASE) != 0 {
            let min_lease = if (new_flags & SOA_FLAG_HAS_LEASE) != 0 {
                self.has_leases = true;
                atom.anchors
                    .iter()
                    .filter_map(|a| match a {
                        Anchor::LeaseUntilMs { unix_ms } => Some(*unix_ms),
                        _ => None,
                    })
                    .min()
            } else {
                None
            };
            sync_sorted_kv(&mut self.lease_expiries, doc_id, min_lease);
        }

        if (new_flags & SOA_FLAG_HAS_FILE_ANCHOR) != 0 {
            self.has_file_anchors = true;
        }

        let cd = credit_feedback_delta_rank(&atom.credit, atom.tier);
        if cd != 0 {
            sync_sorted_kv(&mut self.credit_deltas, doc_id, Some(cd));
        } else if old_flags.is_some() && !self.credit_deltas.is_empty() {
            sync_sorted_kv(&mut self.credit_deltas, doc_id, None);
        }
        if !self.has_credit_feedback {
            let (a0, b0) = prior_credit_for_tier(atom.tier);
            if atom.credit.citations > 0
                || atom.credit.alpha_milli != a0
                || atom.credit.beta_milli != b0
            {
                self.has_credit_feedback = true;
            }
        }

        if (new_flags & SOA_FLAG_GLOBAL_SCOPE) == 0 {
            self.has_non_global_scope = true;
            let sidx = if self.scope_table.last().is_some_and(|s| s == &atom.scope) {
                (self.scope_table.len() - 1) as u16
            } else if let Some(pos) = self.scope_table.iter().position(|s| s == &atom.scope) {
                pos as u16
            } else if let Ok(next_idx) = u16::try_from(self.scope_table.len()) {
                self.scope_table.push(atom.scope.clone());
                next_idx
            } else {
                return false;
            };
            sync_sorted_kv(&mut self.non_global_scopes, doc_id, Some(sidx));
        } else if old_flags.is_some() && (old & SOA_FLAG_GLOBAL_SCOPE) == 0 {
            sync_sorted_kv(&mut self.non_global_scopes, doc_id, None);
        }

        true
    }

    pub fn rebuild_from_arena<'a, F>(
        &mut self,
        doc_count: usize,
        get_flag: impl Fn(usize) -> u16,
        get_aid: impl Fn(u32) -> Option<&'a str>,
        ep: &EpistemicState,
        skip_exemplar: F,
    ) where
        F: Fn(&Atom) -> bool,
    {
        SOA_META_REBUILD_COUNT.fetch_add(1, Ordering::Relaxed);
        self.clear();
        let mut triggers_by_tok: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
        let mut alias_edges = Vec::new();
        let mut redirect_map: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
        let mut slot_to_live_doc: FxHashMap<String, u32> = FxHashMap::default();
        let mut scope_idx_map: FxHashMap<ScopeKey, u16> = FxHashMap::default();
        let mut scratch = QueryTokenScratch::default();
        let mut has_inactive = false;
        let mut active_cnt = 0usize;
        let mut exemplar_cnt = 0usize;

        for idx in 0..doc_count {
            let doc_id = idx as u32;
            let f = get_flag(idx);
            let is_live = (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) != 0;
            if (f & SOA_FLAG_ACTIVE) != 0 {
                active_cnt += 1;
            }
            if is_live && (f & SOA_FLAG_PREF_PARTITION) != 0 {
                self.pref_docs.push(doc_id);
            }
            if is_live && (f & SOA_FLAG_RULE_PARTITION) != 0 {
                self.rule_docs.push(doc_id);
            }
            if (f & SOA_FLAG_CONTESTED) != 0 {
                self.contested_docs.push(doc_id);
            }
            if (f & SOA_FLAG_QUARANTINE) != 0 {
                self.quarantine_docs.push(doc_id);
            }
            if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE)) != 0 {
                if (f & SOA_FLAG_HAS_BLOBS) != 0 {
                    self.blob_docs.push(doc_id);
                }
                if (f & SOA_FLAG_PREFIX_ELIGIBLE) != 0 {
                    self.prefix_eligible_docs.push(doc_id);
                }
            } else {
                has_inactive = true;
            }
            if (f & SOA_FLAG_GLOBAL_SCOPE) == 0 {
                self.has_non_global_scope = true;
            }
            if (f & SOA_FLAG_HAS_LEASE) != 0 {
                self.has_leases = true;
            }
            if (f & SOA_FLAG_HAS_FILE_ANCHOR) != 0 {
                self.has_file_anchors = true;
            }
            let Some(atom) = get_aid(doc_id).and_then(|aid| ep.get_atom(aid)) else {
                continue;
            };
            if (f & SOA_FLAG_HAS_LEASE) != 0
                && let Some(min_u) = atom
                    .anchors
                    .iter()
                    .filter_map(|a| match a {
                        Anchor::LeaseUntilMs { unix_ms } => Some(*unix_ms),
                        _ => None,
                    })
                    .min()
            {
                self.lease_expiries.push((doc_id, min_u));
            }
            let cd = credit_feedback_delta_rank(&atom.credit, atom.tier);
            if cd != 0 {
                self.credit_deltas.push((doc_id, cd));
            }
            if (f & SOA_FLAG_GLOBAL_SCOPE) == 0 {
                if let Some(&sidx) = scope_idx_map.get(&atom.scope) {
                    self.non_global_scopes.push((doc_id, sidx));
                } else if let Ok(sidx) = u16::try_from(self.scope_table.len()) {
                    self.scope_table.push(atom.scope.clone());
                    scope_idx_map.insert(atom.scope.clone(), sidx);
                    self.non_global_scopes.push((doc_id, sidx));
                }
            }
            if !self.has_credit_feedback {
                let (a0, b0) = prior_credit_for_tier(atom.tier);
                if atom.credit.citations > 0
                    || atom.credit.alpha_milli != a0
                    || atom.credit.beta_milli != b0
                {
                    self.has_credit_feedback = true;
                }
            }
            if (f & SOA_FLAG_ACTIVE) != 0 && skip_exemplar(atom) {
                exemplar_cnt += 1;
            }
            if atom.status == LifecycleState::Active
                && let Some(ref sk) = atom.slot_key
            {
                slot_to_live_doc.insert(sk.clone(), doc_id);
            }
            if is_live
                && (f & (SOA_FLAG_GUARD | SOA_FLAG_OPERATOR)) != 0
                && let Some(trig) = build_trigger_entry(doc_id, atom)
            {
                let tidx = self.triggers.len() as u32;
                index_trigger_tokens(tidx, &trig, &mut triggers_by_tok, &mut scratch);
                self.triggers.push(trig);
            }
            if is_live {
                extract_alias_edges_from_atom(atom, &mut alias_edges);
            }
        }

        if has_inactive && !slot_to_live_doc.is_empty() {
            for idx in 0..doc_count {
                let doc_id = idx as u32;
                let f = get_flag(idx);
                if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE)) != 0 {
                    continue;
                }
                let Some(atom) = get_aid(doc_id).and_then(|aid| ep.get_atom(aid)) else {
                    continue;
                };
                if atom.status != LifecycleState::Superseded {
                    continue;
                }
                let Some(ref sk) = atom.slot_key else {
                    continue;
                };
                let Some(&live_doc) = slot_to_live_doc.get(sk) else {
                    continue;
                };
                let mut val_text = String::new();
                match &atom.kind {
                    AtomKind::State { value, .. } => append_value_text(value, &mut val_text),
                    AtomKind::Operator { domain, .. } => val_text.push_str(domain),
                    AtomKind::Guard { target, rule, .. } => {
                        val_text.push_str(target);
                        val_text.push(' ');
                        val_text.push_str(rule);
                    }
                }
                if !val_text.trim().is_empty() {
                    tokenize_query_into(&val_text, &mut scratch);
                    for qt in scratch.terms() {
                        let list = redirect_map.entry(qt.hash).or_default();
                        if list.last().copied() != Some(live_doc) {
                            list.push(live_doc);
                        }
                    }
                }
            }
        }

        let (tk, tp, tv) = build_csr_from_map(triggers_by_tok);
        self.trig_tok_keys = tk;
        self.trig_tok_ptr = tp;
        self.trig_tok_vals = tv;
        let (rk, rp, rd) = build_csr_from_map(redirect_map);
        self.redirect_keys = rk;
        self.redirect_ptr = rp;
        self.redirect_docs = rd;
        self.aliases = build_alias_graph(alias_edges);
        self.has_potential_exemplars = exemplar_cnt > 0;
        self.is_exemplar_bank = exemplar_cnt >= 4 && exemplar_cnt.saturating_mul(2) >= active_cnt;
        self.dirty = false;
    }
}
