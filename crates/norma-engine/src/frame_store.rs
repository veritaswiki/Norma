use std::collections::{BTreeMap, VecDeque};

use norma_core::compact_codec::{compress_frame, decompress_frame};

use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{BinaryReader, BinaryWriter};

const FRAME_STORE_MAGIC: [u8; 4] = *b"NMF1";
const FRAME_STORE_VERSION: u16 = 1;
pub const DEFAULT_MAX_FRAMES_PER_SESSION: usize = 64;
pub const DEFAULT_MAX_TOTAL_FRAMES: usize = 4_096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRecord {
    pub frame_id: String,
    pub space_id: String,
    pub session_id: String,
    pub epoch_num: u32,
    pub epoch_base_seq: u64,
    pub read_seq: u64,
    pub prefix_hash: String,
    pub pinned_atoms: Vec<(String, u64)>,
    pub delta_exposed: Vec<String>,
    pub used_tokens: u32,
    pub budget_tokens: u32,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochRotateReason {
    NoPreviousFrame,
    LeaseExpired,
    PrefixHashChanged,
    PinnedAtomMutated,
    MonotonicSeqRegression,
    BudgetExceeded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EpochReuseDecision {
    Reuse {
        frame_id: String,
        epoch_num: u32,
        epoch_base_seq: u64,
        prefix_hash: String,
    },
    Rotate {
        next_epoch_num: u32,
        reason: EpochRotateReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FrameEntry {
    record: FrameRecord,
    last_used_tick: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameStore {
    frames: BTreeMap<String, FrameEntry>,
    session_order: BTreeMap<(String, String), VecDeque<String>>,
    max_per_session: usize,
    max_total: usize,
    tick: u64,
}

impl Default for FrameStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAMES_PER_SESSION, DEFAULT_MAX_TOTAL_FRAMES)
    }
}

impl FrameStore {
    #[must_use]
    pub fn new(max_per_session: usize, max_total: usize) -> Self {
        Self {
            frames: BTreeMap::new(),
            session_order: BTreeMap::new(),
            max_per_session: max_per_session.max(1),
            max_total: max_total.max(1),
            tick: 0,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    #[must_use]
    pub fn max_per_session(&self) -> usize {
        self.max_per_session
    }

    #[must_use]
    pub fn max_total(&self) -> usize {
        self.max_total
    }

    pub fn insert(&mut self, record: FrameRecord) -> EngineResult<()> {
        if record.frame_id.trim().is_empty() {
            return Err(EngineError::Codec("frame_id must not be empty".into()));
        }
        if record.space_id.trim().is_empty() {
            return Err(EngineError::Codec(
                "frame space_id must not be empty".into(),
            ));
        }
        if record.session_id.trim().is_empty() {
            return Err(EngineError::Codec(
                "frame session_id must not be empty".into(),
            ));
        }
        if record.read_seq < record.epoch_base_seq {
            return Err(EngineError::Codec(
                "frame read_seq cannot be less than epoch_base_seq".into(),
            ));
        }
        if record.budget_tokens > 0 && record.used_tokens > record.budget_tokens {
            return Err(EngineError::Codec(
                "frame used_tokens exceeds budget_tokens".into(),
            ));
        }
        self.remove(&record.frame_id);
        self.tick = self.tick.saturating_add(1);
        let fid = record.frame_id.clone();
        let skey = (record.space_id.clone(), record.session_id.clone());
        self.frames.insert(
            fid.clone(),
            FrameEntry {
                record,
                last_used_tick: self.tick,
            },
        );
        let queue = self.session_order.entry(skey.clone()).or_default();
        queue.push_back(fid);
        while queue.len() > self.max_per_session {
            if let Some(evicted_id) = queue.pop_front() {
                self.frames.remove(&evicted_id);
            }
        }
        if queue.is_empty() {
            self.session_order.remove(&skey);
        }
        self.enforce_global_cap();
        Ok(())
    }

    pub fn get(&mut self, frame_id: &str) -> Option<&FrameRecord> {
        let skey = {
            let entry = self.frames.get_mut(frame_id)?;
            self.tick = self.tick.saturating_add(1);
            entry.last_used_tick = self.tick;
            (
                entry.record.space_id.clone(),
                entry.record.session_id.clone(),
            )
        };
        if let Some(queue) = self.session_order.get_mut(&skey) {
            queue.retain(|id| id != frame_id);
            queue.push_back(frame_id.to_owned());
        }
        self.frames.get(frame_id).map(|e| &e.record)
    }

    #[must_use]
    pub fn peek(&self, frame_id: &str) -> Option<&FrameRecord> {
        self.frames.get(frame_id).map(|e| &e.record)
    }

    pub fn remove(&mut self, frame_id: &str) -> Option<FrameRecord> {
        let removed = self.frames.remove(frame_id)?;
        let skey = (
            removed.record.space_id.clone(),
            removed.record.session_id.clone(),
        );
        if let Some(queue) = self.session_order.get_mut(&skey) {
            queue.retain(|id| id != frame_id);
            if queue.is_empty() {
                self.session_order.remove(&skey);
            }
        }
        Some(removed.record)
    }

    #[must_use]
    pub fn latest_for_session(&self, space_id: &str, session_id: &str) -> Option<&FrameRecord> {
        let queue = self
            .session_order
            .get(&(space_id.to_owned(), session_id.to_owned()))?;
        queue
            .iter()
            .rev()
            .find_map(|id| self.frames.get(id).map(|e| &e.record))
    }

    #[must_use]
    pub fn frames_for_session_before(
        &self,
        space_id: &str,
        session_id: &str,
        max_read_seq: u64,
        max_created_at_ms: i64,
    ) -> Vec<&FrameRecord> {
        let Some(queue) = self
            .session_order
            .get(&(space_id.to_owned(), session_id.to_owned()))
        else {
            return Vec::new();
        };
        queue
            .iter()
            .filter_map(|id| self.frames.get(id).map(|e| &e.record))
            .filter(|f| f.read_seq <= max_read_seq && f.created_at_ms <= max_created_at_ms)
            .collect()
    }

    #[must_use]
    pub fn frames_for_space(&self, space_id: &str) -> Vec<&FrameRecord> {
        self.frames
            .values()
            .filter(|e| e.record.space_id == space_id)
            .map(|e| &e.record)
            .collect()
    }

    #[must_use]
    pub fn all_frames(&self) -> Vec<&FrameRecord> {
        self.frames.values().map(|e| &e.record).collect()
    }

    pub fn evict_expired(&mut self, now_ms: i64) -> usize {
        let expired: Vec<String> = self
            .frames
            .values()
            .filter(|e| e.record.expires_at_ms > 0 && e.record.expires_at_ms <= now_ms)
            .map(|e| e.record.frame_id.clone())
            .collect();
        let count = expired.len();
        for id in expired {
            self.remove(&id);
        }
        count
    }

    #[must_use]
    pub fn check_epoch_reuse(
        &self,
        space_id: &str,
        session_id: &str,
        current_head_seq: u64,
        current_prefix_hash: &str,
        active_pinned_revs: &[(String, u64)],
        now_ms: i64,
    ) -> EpochReuseDecision {
        let Some(prev) = self.latest_for_session(space_id, session_id) else {
            return EpochReuseDecision::Rotate {
                next_epoch_num: 1,
                reason: EpochRotateReason::NoPreviousFrame,
            };
        };
        let next_epoch = prev.epoch_num.saturating_add(1);
        if prev.expires_at_ms > 0 && now_ms >= prev.expires_at_ms {
            return EpochReuseDecision::Rotate {
                next_epoch_num: next_epoch,
                reason: EpochRotateReason::LeaseExpired,
            };
        }
        if current_head_seq < prev.epoch_base_seq || current_head_seq < prev.read_seq {
            return EpochReuseDecision::Rotate {
                next_epoch_num: next_epoch,
                reason: EpochRotateReason::MonotonicSeqRegression,
            };
        }
        if prev.prefix_hash != current_prefix_hash {
            return EpochReuseDecision::Rotate {
                next_epoch_num: next_epoch,
                reason: EpochRotateReason::PrefixHashChanged,
            };
        }
        if !pinned_sets_equal(&prev.pinned_atoms, active_pinned_revs) {
            return EpochReuseDecision::Rotate {
                next_epoch_num: next_epoch,
                reason: EpochRotateReason::PinnedAtomMutated,
            };
        }
        if prev.budget_tokens > 0 && prev.used_tokens > prev.budget_tokens {
            return EpochReuseDecision::Rotate {
                next_epoch_num: next_epoch,
                reason: EpochRotateReason::BudgetExceeded,
            };
        }
        EpochReuseDecision::Reuse {
            frame_id: prev.frame_id.clone(),
            epoch_num: prev.epoch_num,
            epoch_base_seq: prev.epoch_base_seq,
            prefix_hash: prev.prefix_hash.clone(),
        }
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(self.frames.len().saturating_mul(96));
        w.write_len(self.max_per_session)?;
        w.write_len(self.max_total)?;
        let mut ordered: Vec<&FrameEntry> = self.frames.values().collect();
        ordered.sort_by_key(|e| (e.last_used_tick, &e.record.frame_id));
        w.write_len(ordered.len())?;
        for entry in ordered {
            write_frame_record(&mut w, &entry.record)?;
        }
        let compressed = compress_frame(&w.into_bytes());
        let mut out = Vec::with_capacity(6 + compressed.len());
        out.extend_from_slice(&FRAME_STORE_MAGIC);
        out.extend_from_slice(&FRAME_STORE_VERSION.to_le_bytes());
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        let magic: [u8; 4] = bytes
            .get(0..4)
            .ok_or(EngineError::TruncatedInput {
                expected: 6,
                actual: bytes.len(),
            })?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid frame store magic".into()))?;
        if magic != FRAME_STORE_MAGIC {
            return Err(EngineError::InvalidMagic(magic));
        }
        let ver: [u8; 2] = bytes
            .get(4..6)
            .ok_or(EngineError::TruncatedInput {
                expected: 6,
                actual: bytes.len(),
            })?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid frame store version".into()))?;
        let version = u16::from_le_bytes(ver);
        if version != FRAME_STORE_VERSION {
            return Err(EngineError::UnsupportedVersion(version));
        }
        let raw = decompress_frame(bytes.get(6..).unwrap_or_default())
            .map_err(|e| EngineError::Codec(e.to_string()))?;
        let mut r = BinaryReader::new(&raw);
        let max_per_session = r.read_len(0)?;
        let max_total = r.read_len(0)?;
        let count = r.read_len(4)?;
        let mut store = Self::new(max_per_session, max_total);
        for _ in 0..count {
            let rec = read_frame_record(&mut r)?;
            store.insert(rec)?;
        }
        r.finish()?;
        Ok(store)
    }

    fn enforce_global_cap(&mut self) {
        while self.frames.len() > self.max_total {
            let victim = self
                .frames
                .values()
                .min_by_key(|e| (e.last_used_tick, &e.record.frame_id))
                .map(|e| e.record.frame_id.clone());
            let Some(id) = victim else {
                break;
            };
            self.remove(&id);
        }
    }
}

fn pinned_sets_equal(a: &[(String, u64)], b: &[(String, u64)]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut sa: Vec<(&str, u64)> = a.iter().map(|(id, rev)| (id.as_str(), *rev)).collect();
    let mut sb: Vec<(&str, u64)> = b.iter().map(|(id, rev)| (id.as_str(), *rev)).collect();
    sa.sort_unstable();
    sb.sort_unstable();
    sa == sb
}

pub(crate) fn write_frame_record(w: &mut BinaryWriter, f: &FrameRecord) -> EngineResult<()> {
    w.write_str(&f.frame_id)?;
    w.write_str(&f.space_id)?;
    w.write_str(&f.session_id)?;
    w.write_u32(f.epoch_num);
    w.write_u64(f.epoch_base_seq);
    w.write_u64(f.read_seq);
    w.write_str(&f.prefix_hash)?;
    w.write_len(f.pinned_atoms.len())?;
    for (aid, rev) in &f.pinned_atoms {
        w.write_str(aid)?;
        w.write_u64(*rev);
    }
    w.write_str_vec(&f.delta_exposed)?;
    w.write_u32(f.used_tokens);
    w.write_u32(f.budget_tokens);
    w.write_i64(f.created_at_ms);
    w.write_i64(f.expires_at_ms);
    Ok(())
}

pub(crate) fn read_frame_record(r: &mut BinaryReader<'_>) -> EngineResult<FrameRecord> {
    let frame_id = r.read_str()?;
    let space_id = r.read_str()?;
    let session_id = r.read_str()?;
    let epoch_num = r.read_u32()?;
    let epoch_base_seq = r.read_u64()?;
    let read_seq = r.read_u64()?;
    let prefix_hash = r.read_str()?;
    let pin_count = r.read_len(2)?;
    let mut pinned_atoms = Vec::with_capacity(pin_count);
    for _ in 0..pin_count {
        pinned_atoms.push((r.read_str()?, r.read_u64()?));
    }
    let delta_exposed = r.read_str_vec()?;
    let used_tokens = r.read_u32()?;
    let budget_tokens = r.read_u32()?;
    let created_at_ms = r.read_i64()?;
    let expires_at_ms = r.read_i64()?;
    Ok(FrameRecord {
        frame_id,
        space_id,
        session_id,
        epoch_num,
        epoch_base_seq,
        read_seq,
        prefix_hash,
        pinned_atoms,
        delta_exposed,
        used_tokens,
        budget_tokens,
        created_at_ms,
        expires_at_ms,
    })
}
