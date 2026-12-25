use std::collections::{BTreeMap, BTreeSet, VecDeque};

use norma_core::{Atom, EpistemicTier, LifecycleState, RedactMode, WitnessKind};

#[path = "epistemic_codec.rs"]
pub(crate) mod codec;
#[path = "epistemic_feedback.rs"]
mod feedback;
#[path = "epistemic_helpers.rs"]
pub(crate) mod helpers;
#[path = "epistemic_ops.rs"]
pub(crate) mod ops;
#[path = "epistemic_parity.rs"]
pub mod parity;
#[path = "epistemic_slot.rs"]
mod slot;
#[path = "epistemic_transition.rs"]
mod transition;
#[path = "epistemic_types.rs"]
pub mod types;

pub use types::{
    AssertRequest, AssertResponse, EpistemicError, EpistemicResult, FeedbackRequest,
    FeedbackResponse, SpaceMeta, SpaceSnapshot, SupersessionEdge, TombstoneEntry, TransitionAction,
    TransitionRequest, TransitionResponse,
};

use crate::frame_store::{FrameRecord, FrameStore};
use crate::ledger::atom_codec::write_atom;
use crate::ledger::codec::{BinaryWriter, hex_encode};
use crate::ledger::{EventLedger, LedgerOp, StreamingMerkleHasher};

pub(crate) type TombstoneKey = (String, String, Option<String>, String);

#[derive(Clone, Debug)]
pub struct EpistemicState {
    pub(crate) spaces: BTreeMap<String, SpaceMeta>,
    pub(crate) atoms: BTreeMap<String, Atom>,
    pub(crate) active_slot_index: BTreeMap<(String, String), String>,
    pub(crate) contested_slot_index: BTreeMap<(String, String), BTreeSet<String>>,
    pub(crate) supersession_dag: BTreeMap<String, BTreeSet<String>>,
    pub(crate) supersession_edges: BTreeMap<(String, String), SupersessionEdge>,
    pub(crate) idempotency_keys: BTreeMap<String, Vec<u8>>,
    pub(crate) tombstone_body_hashes: BTreeMap<TombstoneKey, (String, Option<String>)>,
    pub(crate) ledger: EventLedger,
    pub(crate) frames: FrameStore,
    pub(crate) redact_mode: RedactMode,
    pub(crate) id_counter: u64,
}

impl Default for EpistemicState {
    fn default() -> Self {
        Self::new()
    }
}

impl EpistemicState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            spaces: BTreeMap::new(),
            atoms: BTreeMap::new(),
            active_slot_index: BTreeMap::new(),
            contested_slot_index: BTreeMap::new(),
            supersession_dag: BTreeMap::new(),
            supersession_edges: BTreeMap::new(),
            idempotency_keys: BTreeMap::new(),
            tombstone_body_hashes: BTreeMap::new(),
            ledger: EventLedger::new(),
            frames: FrameStore::default(),
            redact_mode: RedactMode::Redact,
            id_counter: 0,
        }
    }

    #[must_use]
    pub fn with_redact_mode(mut self, mode: RedactMode) -> Self {
        self.redact_mode = mode;
        self
    }

    #[must_use]
    pub fn with_frame_store(mut self, frames: FrameStore) -> Self {
        self.frames = frames;
        self
    }

    #[must_use]
    pub fn spaces(&self) -> &BTreeMap<String, SpaceMeta> {
        &self.spaces
    }

    #[must_use]
    pub fn atoms(&self) -> &BTreeMap<String, Atom> {
        &self.atoms
    }

    pub fn atoms_mut(&mut self) -> &mut BTreeMap<String, Atom> {
        &mut self.atoms
    }

    #[must_use]
    pub fn get_atom(&self, atom_id: &str) -> Option<&Atom> {
        self.atoms.get(atom_id)
    }

    #[must_use]
    pub fn active_in_slot(&self, space_id: &str, slot_key: &str) -> Option<&Atom> {
        let aid = self
            .active_slot_index
            .get(&(space_id.to_owned(), slot_key.to_owned()))?;
        self.atoms.get(aid)
    }

    #[must_use]
    pub fn contested_in_slot(&self, space_id: &str, slot_key: &str) -> Vec<&Atom> {
        let Some(ids) = self
            .contested_slot_index
            .get(&(space_id.to_owned(), slot_key.to_owned()))
        else {
            return Vec::new();
        };
        let mut out: Vec<&Atom> = ids.iter().filter_map(|id| self.atoms.get(id)).collect();
        out.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then(a.atom_id.cmp(&b.atom_id))
        });
        out
    }

    #[must_use]
    pub fn contested_in_group(&self, space_id: &str, conflict_group: &str) -> Vec<&Atom> {
        let mut out: Vec<&Atom> = self
            .atoms
            .values()
            .filter(|a| {
                a.space_id == space_id
                    && a.status == LifecycleState::Contested
                    && a.conflict_group.as_deref() == Some(conflict_group)
            })
            .collect();
        out.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then(a.atom_id.cmp(&b.atom_id))
        });
        out
    }

    #[must_use]
    pub fn ledger(&self) -> &EventLedger {
        &self.ledger
    }

    pub fn ledger_mut(&mut self) -> &mut EventLedger {
        &mut self.ledger
    }

    #[must_use]
    pub fn frames(&self) -> &FrameStore {
        &self.frames
    }

    pub fn frames_mut(&mut self) -> &mut FrameStore {
        &mut self.frames
    }

    pub fn register_frame(&mut self, frame: FrameRecord) -> EpistemicResult<()> {
        self.ensure_space(&frame.space_id, frame.created_at_ms);
        self.frames.insert(frame)?;
        Ok(())
    }

    #[must_use]
    pub fn supersession_edges(&self) -> &BTreeMap<(String, String), SupersessionEdge> {
        &self.supersession_edges
    }

    #[must_use]
    pub fn tombstone_body_hashes(&self) -> &BTreeMap<TombstoneKey, (String, Option<String>)> {
        &self.tombstone_body_hashes
    }

    #[must_use]
    pub fn idempotency_keys(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.idempotency_keys
    }

    #[must_use]
    pub fn would_create_supersession_cycle(&self, old_id: &str, new_id: &str) -> bool {
        if old_id == new_id {
            return true;
        }
        let mut visited: BTreeSet<&str> = BTreeSet::from([new_id]);
        let mut queue: VecDeque<&str> = VecDeque::from([new_id]);
        while let Some(curr) = queue.pop_front() {
            if let Some(nexts) = self.supersession_dag.get(curr) {
                for next in nexts {
                    if next == old_id {
                        return true;
                    }
                    if visited.insert(next.as_str()) {
                        queue.push_back(next.as_str());
                    }
                }
            }
        }
        false
    }

    pub fn compute_corroboration_anc_e0(
        &self,
        src_seq: u64,
    ) -> EpistemicResult<(String, Vec<u64>)> {
        let root = self
            .ledger
            .get_by_seq(src_seq)
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "event",
                id: src_seq.to_string(),
            })?;
        let root_session = root.session_id.clone();
        let mut visited: BTreeSet<u64> = BTreeSet::from([root.event_seq]);
        let mut e0_ancestors: BTreeSet<u64> = BTreeSet::new();
        let mut queue: VecDeque<u64> = VecDeque::from([root.event_seq]);
        while let Some(seq) = queue.pop_front() {
            let Some(ev) = self.ledger.get_by_seq(seq) else {
                continue;
            };
            if ev.witness_kind == WitnessKind::ModelAssertion {
                e0_ancestors.insert(ev.event_seq);
            }
            self.record_e0_atom(&ev.atom_id, &mut e0_ancestors);
            if let Some(ref fid) = ev.payload.frame_id {
                self.record_frame_e0(fid, &mut e0_ancestors);
            }
            if ev.read_cut_seq > 0 {
                for frame in self.frames.frames_for_session_before(
                    &ev.space_id,
                    &ev.session_id,
                    ev.read_cut_seq,
                    ev.created_at_ms,
                ) {
                    self.record_frame_e0_from_record(frame, &mut e0_ancestors);
                }
            }
            for &parent in &ev.causal_parents {
                if parent > 0 && visited.insert(parent) {
                    queue.push_back(parent);
                }
            }
        }
        Ok((root_session, e0_ancestors.into_iter().collect()))
    }

    #[must_use]
    pub fn active_merkle_root(&self) -> [u8; 32] {
        let mut merkle = StreamingMerkleHasher::new();
        for atom in self.atoms.values() {
            if atom.status == LifecycleState::Active {
                let mut w = BinaryWriter::with_capacity(128);
                if write_atom(&mut w, atom).is_ok() {
                    let mut h = blake3::Hasher::new();
                    h.update(b"norma:active_atom:v1\0");
                    h.update(&w.into_bytes());
                    merkle.push(*h.finalize().as_bytes());
                }
            }
        }
        merkle.finalize()
    }

    #[must_use]
    pub fn state_merkle_root(&self) -> [u8; 32] {
        let mut merkle = StreamingMerkleHasher::new();
        for atom in self.atoms.values() {
            let mut w = BinaryWriter::with_capacity(128);
            if write_atom(&mut w, atom).is_ok() {
                let mut h = blake3::Hasher::new();
                h.update(b"norma:state_atom:v1\0");
                h.update(&w.into_bytes());
                merkle.push(*h.finalize().as_bytes());
            }
        }
        for edge in self.supersession_edges.values() {
            let mut h = blake3::Hasher::new();
            h.update(b"norma:state_edge:v1\0");
            h.update(edge.old_atom_id.as_bytes());
            h.update(&[0u8]);
            h.update(edge.new_atom_id.as_bytes());
            h.update(&[0u8]);
            h.update(edge.relation.as_bytes());
            merkle.push(*h.finalize().as_bytes());
        }
        merkle.finalize()
    }

    pub(crate) fn ensure_space(&mut self, space_id: &str, now_ms: i64) {
        self.spaces
            .entry(space_id.to_owned())
            .or_insert_with(|| SpaceMeta {
                space_id: space_id.to_owned(),
                head_seq: 0,
                prefix_epoch: 1,
                prefix_hash: String::new(),
                created_at_ms: now_ms,
            });
    }

    pub(crate) fn advance_space_head(&mut self, space_id: &str, seq: u64, now_ms: i64) {
        self.ensure_space(space_id, now_ms);
        if let Some(meta) = self.spaces.get_mut(space_id)
            && meta.head_seq < seq
        {
            meta.head_seq = seq;
        }
    }

    pub(crate) fn mint_atom_id(&mut self, space_id: &str, body_hash: &str, now_ms: i64) -> String {
        loop {
            self.id_counter = self.id_counter.saturating_add(1);
            let mut h = blake3::Hasher::new();
            h.update(b"norma:nmg1:atom_id:v1\0");
            h.update(&self.id_counter.to_le_bytes());
            h.update(&now_ms.to_le_bytes());
            h.update(space_id.as_bytes());
            h.update(&[0u8]);
            h.update(body_hash.as_bytes());
            let d = h.finalize();
            let candidate = hex_encode(d.as_bytes().get(..12).unwrap_or(d.as_bytes()));
            if !self.atoms.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn is_prefix_relevant(atom: &Atom) -> bool {
        matches!(
            atom.kind,
            norma_core::AtomKind::Guard { .. } | norma_core::AtomKind::Operator { .. }
        ) || atom.tier >= norma_core::EpistemicTier::E2Verified
    }

    fn mutation_affects_prefix(prev: Option<&Atom>, next: &Atom) -> bool {
        let prev_active = prev.is_some_and(|a| {
            Self::is_prefix_relevant(a)
                && matches!(a.status, LifecycleState::Active | LifecycleState::Contested)
        });
        let next_active = Self::is_prefix_relevant(next)
            && matches!(
                next.status,
                LifecycleState::Active | LifecycleState::Contested
            );
        if !prev_active && !next_active {
            return false;
        }
        match prev {
            None => true,
            Some(p) => {
                p.status != next.status
                    || p.tier != next.tier
                    || p.kind != next.kind
                    || p.scope != next.scope
                    || p.slot_key != next.slot_key
                    || p.body_hash != next.body_hash
                    || p.conflict_group != next.conflict_group
                    || (p.credit.citations >= 3) != (next.credit.citations >= 3)
                    || p.anchors != next.anchors
            }
        }
    }

    pub(crate) fn upsert_atom_state(&mut self, atom: Atom) {
        let bump_prefix = Self::mutation_affects_prefix(self.atoms.get(&atom.atom_id), &atom);
        let bump_space = bump_prefix.then(|| (atom.space_id.clone(), atom.created_at_ms));
        self.replace_atom_state_no_epoch(atom);
        if let Some((sid, created_ms)) = bump_space {
            self.ensure_space(&sid, created_ms);
            if let Some(meta) = self.spaces.get_mut(&sid) {
                meta.prefix_epoch = meta.prefix_epoch.saturating_add(1);
            }
        }
    }

    pub(crate) fn replace_atom_state_no_epoch(&mut self, atom: Atom) {
        if let Some(prev) = self.atoms.get(&atom.atom_id)
            && let Some(ref prev_sk) = prev.slot_key
        {
            let prev_key = (prev.space_id.clone(), prev_sk.clone());
            if self
                .active_slot_index
                .get(&prev_key)
                .is_some_and(|id| id == &prev.atom_id)
            {
                self.active_slot_index.remove(&prev_key);
            }
            if let Some(set) = self.contested_slot_index.get_mut(&prev_key) {
                set.remove(&prev.atom_id);
                if set.is_empty() {
                    self.contested_slot_index.remove(&prev_key);
                }
            }
        }
        self.insert_decoded_atom_fresh(atom);
    }

    pub(crate) fn insert_decoded_atom_fresh(&mut self, atom: Atom) {
        if let Some(ref sk) = atom.slot_key {
            let skey = (atom.space_id.clone(), sk.clone());
            match atom.status {
                LifecycleState::Active => {
                    self.active_slot_index.insert(skey, atom.atom_id.clone());
                }
                LifecycleState::Contested => {
                    self.contested_slot_index
                        .entry(skey)
                        .or_default()
                        .insert(atom.atom_id.clone());
                }
                LifecycleState::Quarantine
                | LifecycleState::Drifted
                | LifecycleState::Superseded
                | LifecycleState::Tombstone => {}
            }
        }
        if atom.status.is_absorbing() {
            let tb_key = (
                atom.space_id.clone(),
                atom.scope.canonical_str(),
                atom.slot_key.clone(),
                atom.body_hash.clone(),
            );
            self.tombstone_body_hashes
                .insert(tb_key, (atom.atom_id.clone(), atom.superseded_by.clone()));
        }
        self.atoms.insert(atom.atom_id.clone(), atom);
    }

    pub(crate) fn add_supersession_edge_state(&mut self, edge: SupersessionEdge) {
        self.supersession_dag
            .entry(edge.old_atom_id.clone())
            .or_default()
            .insert(edge.new_atom_id.clone());
        self.supersession_edges
            .insert((edge.old_atom_id.clone(), edge.new_atom_id.clone()), edge);
    }

    pub(crate) fn apply_replay_ops(
        &mut self,
        ops: &[LedgerOp],
        event_seq: u64,
        created_at_ms: i64,
    ) {
        for op in ops {
            match op {
                LedgerOp::UpsertAtom { atom } => {
                    self.ensure_space(&atom.space_id, atom.created_at_ms);
                    self.upsert_atom_state((**atom).clone());
                }
                LedgerOp::AddSupersessionEdge {
                    old_atom_id,
                    new_atom_id,
                    relation,
                } => {
                    self.add_supersession_edge_state(SupersessionEdge {
                        old_atom_id: old_atom_id.clone(),
                        new_atom_id: new_atom_id.clone(),
                        relation: relation.clone(),
                        event_seq,
                        created_at_ms,
                    });
                }
                LedgerOp::PathCompressSupersession {
                    atom_id,
                    terminal_id,
                    updated_at_ms,
                } => {
                    if let Some(mut atom) = self.atoms.get(atom_id).cloned() {
                        atom.superseded_by = Some(terminal_id.clone());
                        atom.updated_at_ms = *updated_at_ms;
                        self.upsert_atom_state(atom);
                    }
                }
                LedgerOp::UpsertAtomRef { .. } | LedgerOp::SpaceCheckpoint { .. } => {}
            }
        }
    }

    fn record_e0_atom(&self, atom_id: &str, out: &mut BTreeSet<u64>) {
        if let Some(atom) = self.atoms.get(atom_id) {
            let is_e0_origin = atom.tier == EpistemicTier::E0Hypothesis
                || self
                    .ledger
                    .get_by_seq(atom.origin_seq)
                    .is_some_and(|ev| ev.witness_kind == WitnessKind::ModelAssertion);
            if is_e0_origin && atom.origin_seq > 0 {
                out.insert(atom.origin_seq);
            }
        }
    }

    fn record_frame_e0(&self, frame_id: &str, out: &mut BTreeSet<u64>) {
        if let Some(frame) = self.frames.peek(frame_id) {
            self.record_frame_e0_from_record(frame, out);
        }
    }

    fn record_frame_e0_from_record(&self, frame: &FrameRecord, out: &mut BTreeSet<u64>) {
        for (aid, _) in &frame.pinned_atoms {
            self.record_e0_atom(aid, out);
        }
        for aid in &frame.delta_exposed {
            self.record_e0_atom(aid, out);
        }
    }
}
