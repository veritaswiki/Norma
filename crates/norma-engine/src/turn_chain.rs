use norma_core::fxhash::FxHashMap;

use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::sym_table::SymId;

const SENTINEL: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnSpan {
    pub turn_order: u32,
    pub atom_idx: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AtomTurnLoc {
    session_slot: u32,
    pos_in_session: u32,
    turn_order: u32,
}

#[derive(Clone, Debug, Default)]
pub struct RoundRobinScratch {
    candidates: Vec<(u32, u32)>,
    cand_next: Vec<u32>,
    session_to_bucket: Vec<u32>,
    session_marks: Vec<u32>,
    bucket_head: Vec<u32>,
    bucket_tail: Vec<u32>,
    bucket_cursor: Vec<u32>,
    generation: u32,
}

impl RoundRobinScratch {
    pub fn with_capacity(max_candidates: usize, max_sessions: usize) -> Self {
        let slots = max_sessions.saturating_add(1);
        Self {
            candidates: Vec::with_capacity(max_candidates),
            cand_next: Vec::with_capacity(max_candidates),
            session_to_bucket: vec![0; slots],
            session_marks: vec![0; slots],
            bucket_head: Vec::with_capacity(slots),
            bucket_tail: Vec::with_capacity(slots),
            bucket_cursor: Vec::with_capacity(slots),
            generation: 0,
        }
    }

    pub fn capacities(&self) -> (usize, usize, usize) {
        (
            self.candidates.capacity(),
            self.session_to_bucket.capacity(),
            self.bucket_head.capacity(),
        )
    }

    fn ensure_session_slots(&mut self, slots: usize) {
        if self.session_to_bucket.len() < slots {
            self.session_to_bucket.resize(slots, 0);
        }
        if self.session_marks.len() < slots {
            self.session_marks.resize(slots, 0);
        }
    }

    fn next_stamp(&mut self) -> u32 {
        if self.generation == u32::MAX {
            self.session_marks.fill(0);
            self.generation = 1;
        } else {
            self.generation += 1;
        }
        self.generation
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnAdjacencyIndex {
    session_to_slot: FxHashMap<SymId, u32>,
    slot_to_session: Vec<SymId>,
    session_turns: Vec<Vec<TurnSpan>>,
    atom_loc: FxHashMap<u32, AtomTurnLoc>,
}

impl TurnAdjacencyIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.atom_loc.is_empty()
    }

    pub fn len(&self) -> usize {
        self.atom_loc.len()
    }

    pub fn session_count(&self) -> usize {
        self.slot_to_session.len()
    }

    pub fn insert(
        &mut self,
        session_sym: SymId,
        turn_order: u32,
        atom_idx: u32,
    ) -> EngineResult<()> {
        if let Some(prev) = self.atom_loc.remove(&atom_idx) {
            self.remove_at_loc(prev);
        }

        let slot_u32 = if let Some(&slot) = self.session_to_slot.get(&session_sym) {
            slot
        } else {
            let next_slot = u32::try_from(self.slot_to_session.len())
                .map_err(|_| EngineError::CapacityOverflow("turn session_slot"))?;
            self.session_to_slot.insert(session_sym, next_slot);
            self.slot_to_session.push(session_sym);
            self.session_turns.push(Vec::new());
            next_slot
        };

        let slot_idx = slot_u32 as usize;
        let sessions_len = self.session_turns.len();
        let turns = self
            .session_turns
            .get_mut(slot_idx)
            .ok_or(EngineError::OutOfBounds {
                index: slot_idx,
                len: sessions_len,
            })?;

        let new_span = TurnSpan {
            turn_order,
            atom_idx,
        };

        if turns.last().is_none_or(|last| last.turn_order < turn_order) {
            let pos_u32 = u32::try_from(turns.len())
                .map_err(|_| EngineError::CapacityOverflow("turn pos_in_session"))?;
            turns.push(new_span);
            self.atom_loc.insert(
                atom_idx,
                AtomTurnLoc {
                    session_slot: slot_u32,
                    pos_in_session: pos_u32,
                    turn_order,
                },
            );
            return Ok(());
        }

        match turns.binary_search_by_key(&turn_order, |span| span.turn_order) {
            Ok(pos) => {
                if let Some(slot_ref) = turns.get_mut(pos) {
                    let displaced = slot_ref.atom_idx;
                    self.atom_loc.remove(&displaced);
                    *slot_ref = new_span;
                }
                let pos_u32 = u32::try_from(pos)
                    .map_err(|_| EngineError::CapacityOverflow("turn pos_in_session"))?;
                self.atom_loc.insert(
                    atom_idx,
                    AtomTurnLoc {
                        session_slot: slot_u32,
                        pos_in_session: pos_u32,
                        turn_order,
                    },
                );
            }
            Err(pos) => {
                turns.insert(pos, new_span);
                self.reindex_session_from(slot_u32, pos)?;
            }
        }

        Ok(())
    }

    pub fn session_of(&self, atom_idx: u32) -> Option<SymId> {
        let loc = self.atom_loc.get(&atom_idx)?;
        self.slot_to_session.get(loc.session_slot as usize).copied()
    }

    pub fn turn_order_of(&self, atom_idx: u32) -> Option<u32> {
        self.atom_loc.get(&atom_idx).map(|loc| loc.turn_order)
    }

    pub fn session_spans(&self, session_sym: SymId) -> &[TurnSpan] {
        let Some(&slot) = self.session_to_slot.get(&session_sym) else {
            return &[];
        };
        self.session_turns
            .get(slot as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn neighbors(&self, atom_idx: u32, window: usize) -> Vec<u32> {
        let mut out = Vec::with_capacity(window.saturating_mul(2));
        self.neighbors_into(atom_idx, window, &mut out);
        out
    }

    pub fn neighbors_into(&self, atom_idx: u32, window: usize, out: &mut Vec<u32>) {
        out.clear();
        if window == 0 {
            return;
        }
        let Some(&loc) = self.atom_loc.get(&atom_idx) else {
            return;
        };
        let Some(turns) = self.session_turns.get(loc.session_slot as usize) else {
            return;
        };
        let pos = loc.pos_in_session as usize;
        if pos >= turns.len() {
            return;
        }
        let start = pos.saturating_sub(window);
        let end_excl = pos
            .saturating_add(window)
            .saturating_add(1)
            .min(turns.len());
        if let Some(left) = turns.get(start..pos) {
            for span in left {
                out.push(span.atom_idx);
            }
        }
        let right_start = pos.saturating_add(1);
        if right_start < end_excl
            && let Some(right) = turns.get(right_start..end_excl)
        {
            for span in right {
                out.push(span.atom_idx);
            }
        }
    }

    pub fn round_robin_session_select(
        &self,
        scored_atoms: &[(u32, u32)],
        max_per_session: usize,
        limit: usize,
    ) -> Vec<(u32, u32)> {
        let mut scratch =
            RoundRobinScratch::with_capacity(scored_atoms.len(), self.session_count());
        let mut out = Vec::with_capacity(limit.min(scored_atoms.len()));
        self.round_robin_session_select_into(
            scored_atoms,
            max_per_session,
            limit,
            &mut scratch,
            &mut out,
        );
        out
    }

    pub fn round_robin_session_select_into(
        &self,
        scored_atoms: &[(u32, u32)],
        max_per_session: usize,
        limit: usize,
        scratch: &mut RoundRobinScratch,
        out: &mut Vec<(u32, u32)>,
    ) {
        out.clear();
        if scored_atoms.is_empty() || max_per_session == 0 || limit == 0 {
            return;
        }

        scratch.candidates.clear();
        scratch.candidates.extend_from_slice(scored_atoms);
        scratch
            .candidates
            .sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let unknown_slot = self.slot_to_session.len();
        let total_slots = unknown_slot.saturating_add(1);
        scratch.ensure_session_slots(total_slots);
        let stamp = scratch.next_stamp();

        scratch.cand_next.clear();
        scratch.cand_next.resize(scratch.candidates.len(), SENTINEL);
        scratch.bucket_head.clear();
        scratch.bucket_tail.clear();
        scratch.bucket_cursor.clear();

        for (cand_idx, &(atom_idx, _)) in scratch.candidates.iter().enumerate() {
            let Ok(cand_u32) = u32::try_from(cand_idx) else {
                break;
            };
            let slot = self
                .atom_loc
                .get(&atom_idx)
                .map_or(unknown_slot, |loc| loc.session_slot as usize);
            let bucket_idx = if let (Some(mark_slot), Some(map_slot)) = (
                scratch.session_marks.get_mut(slot),
                scratch.session_to_bucket.get_mut(slot),
            ) {
                if *mark_slot != stamp {
                    let new_bucket = scratch.bucket_head.len();
                    let Ok(new_bucket_u32) = u32::try_from(new_bucket) else {
                        break;
                    };
                    *mark_slot = stamp;
                    *map_slot = new_bucket_u32;
                    scratch.bucket_head.push(cand_u32);
                    scratch.bucket_tail.push(cand_u32);
                    scratch.bucket_cursor.push(cand_u32);
                    continue;
                }
                *map_slot as usize
            } else {
                continue;
            };

            if let Some(tail_ref) = scratch.bucket_tail.get_mut(bucket_idx) {
                let prev_tail = *tail_ref as usize;
                if let Some(next_ref) = scratch.cand_next.get_mut(prev_tail) {
                    *next_ref = cand_u32;
                }
                *tail_ref = cand_u32;
            }
        }

        let num_buckets = scratch.bucket_cursor.len();
        for _ in 0..max_per_session {
            let mut progressed = false;
            for bucket_idx in 0..num_buckets {
                if out.len() >= limit {
                    return;
                }
                let Some(cursor_ref) = scratch.bucket_cursor.get_mut(bucket_idx) else {
                    continue;
                };
                let cur = *cursor_ref;
                if cur == SENTINEL {
                    continue;
                }
                if let Some(&item) = scratch.candidates.get(cur as usize) {
                    out.push(item);
                    progressed = true;
                }
                let next = scratch
                    .cand_next
                    .get(cur as usize)
                    .copied()
                    .unwrap_or(SENTINEL);
                *cursor_ref = next;
            }
            if !progressed {
                break;
            }
        }
    }

    fn remove_at_loc(&mut self, loc: AtomTurnLoc) {
        let slot_idx = loc.session_slot as usize;
        let pos = loc.pos_in_session as usize;
        if let Some(turns) = self.session_turns.get_mut(slot_idx)
            && pos < turns.len()
        {
            turns.remove(pos);
            let _ = self.reindex_session_from(loc.session_slot, pos);
        }
    }

    fn reindex_session_from(&mut self, slot_u32: u32, start_pos: usize) -> EngineResult<()> {
        let slot_idx = slot_u32 as usize;
        let turns = self
            .session_turns
            .get(slot_idx)
            .ok_or(EngineError::OutOfBounds {
                index: slot_idx,
                len: self.session_turns.len(),
            })?;
        for (offset, span) in turns.get(start_pos..).unwrap_or(&[]).iter().enumerate() {
            let pos = start_pos.saturating_add(offset);
            let pos_u32 = u32::try_from(pos)
                .map_err(|_| EngineError::CapacityOverflow("turn pos_in_session"))?;
            self.atom_loc.insert(
                span.atom_idx,
                AtomTurnLoc {
                    session_slot: slot_u32,
                    pos_in_session: pos_u32,
                    turn_order: span.turn_order,
                },
            );
        }
        Ok(())
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(self.atom_loc.len().saturating_mul(12).max(32));
        w.write_len(self.slot_to_session.len())?;
        for &sym in &self.slot_to_session {
            w.write_u32(sym.0);
        }
        w.write_len(self.session_turns.len())?;
        for turns in &self.session_turns {
            w.write_len(turns.len())?;
            for span in turns {
                w.write_u32(span.turn_order);
                w.write_u32(span.atom_idx);
            }
        }
        Ok(w.into_bytes())
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        let mut r = BinaryReader::new(bytes);
        let sess_count = r.read_len(1)?;
        let mut slot_to_session = Vec::with_capacity(sess_count);
        let mut session_to_slot =
            FxHashMap::with_capacity_and_hasher(sess_count, Default::default());
        for slot in 0..sess_count {
            let sym = SymId(r.read_u32()?);
            session_to_slot.insert(sym, slot as u32);
            slot_to_session.push(sym);
        }
        let turns_count = r.read_len(1)?;
        if turns_count != sess_count {
            return Err(EngineError::Codec("turn_chain slot count mismatch".into()));
        }
        let mut session_turns = Vec::with_capacity(turns_count);
        let mut atom_loc = FxHashMap::default();
        for (slot_idx, _) in (0..turns_count).enumerate() {
            let len = r.read_len(2)?;
            let mut turns = Vec::with_capacity(len);
            for pos in 0..len {
                let turn_order = r.read_u32()?;
                let atom_idx = r.read_u32()?;
                turns.push(TurnSpan {
                    turn_order,
                    atom_idx,
                });
                atom_loc.insert(
                    atom_idx,
                    AtomTurnLoc {
                        session_slot: slot_idx as u32,
                        pos_in_session: pos as u32,
                        turn_order,
                    },
                );
            }
            session_turns.push(turns);
        }
        r.finish()?;
        Ok(Self {
            session_to_slot,
            slot_to_session,
            session_turns,
            atom_loc,
        })
    }
}
