use std::collections::{BTreeMap, BTreeSet, VecDeque};

use norma_core::canonical::{canonicalize_json_payload_bytes, compute_payload_digest_v2_bin};
use norma_core::compact_codec::{compress_frame, decompress_frame};
use norma_core::{
    BlobMeta, DocumentSynopsis, EventRecord as CoreEventRecord, compute_event_hash_v2,
};

#[path = "native_db_aux_codec.rs"]
mod aux_codec;

pub(crate) use aux_codec::{
    read_blob_meta, read_core_event, read_core_event_versioned, read_feedback_req_bin,
    read_idempotency_receipt, read_synopsis, read_transition_req_bin, write_blob_meta,
    write_core_event, write_feedback_req_bin, write_idempotency_receipt, write_synopsis,
    write_transition_req_bin,
};

use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{BinaryReader, BinaryWriter};

pub const AUX_MAGIC_V2: [u8; 4] = *b"NMA2";
pub const AUX_VERSION_V2: u16 = 2;
pub const AUX_VERSION_V3: u16 = 3;
pub const AUX_VERSION_V4: u16 = 4;
pub const MAX_IDEMPOTENCY_KEYS: usize = 4_096;
pub const MAX_SYNOPSES_PER_SPACE: usize = 16;
pub const MAX_RETAINED_GLOBAL_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuxIdempotencyReceipt {
    pub status_code: u16,
    pub atom_id: [u8; 16],
    pub rev: u64,
    pub body_digest: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuxBlobRecord {
    pub meta: BlobMeta,
    pub spaces: BTreeSet<String>,
    pub is_utf8: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalEventInput {
    pub space_id: String,
    pub atom_id: String,
    pub event_type: norma_core::EventType,
    pub actor_harness: String,
    pub actor_session: String,
    pub read_cut_seq: u64,
    pub causal_parents: Vec<u64>,
    pub witness_kind: norma_core::WitnessKind,
    pub witness_ref: String,
    pub expected_rev: Option<u64>,
    pub resulting_rev: u64,
    pub payload_json: String,
    pub created_at_ms: i64,
    pub engine_seq: u64,
    pub engine_event_count: u64,
}

#[derive(Clone, Debug, Default)]
pub struct AuxState {
    pub blobs: BTreeMap<String, AuxBlobRecord>,
    pub idempotency: BTreeMap<String, AuxIdempotencyReceipt>,
    pub space_prefixes: BTreeMap<String, (u32, String)>,
    pub synopses: BTreeMap<String, Vec<DocumentSynopsis>>,
    pub global_events: VecDeque<CoreEventRecord>,
    pub last_global_seq: u64,
    pub last_event_hash: [u8; 32],
    pub total_global_events: u64,
    pub space_event_stats: BTreeMap<String, (u64, u64)>,
    pub global_to_engine_seq: Vec<(u64, u64)>,
    pub space_seq_map: BTreeMap<String, Vec<(u64, u64)>>,
    pub engine_events_recorded: u64,
    pub catalog_epoch: u64,
    pub dirty: bool,
    pub(crate) pending_meta_load: Option<(std::path::PathBuf, u64, [u8; 32])>,
}

impl AuxState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            catalog_epoch: 1,
            ..Self::default()
        }
    }

    pub fn insert_blob(&mut self, space_id: &str, mut meta: BlobMeta, is_utf8: bool) -> BlobMeta {
        meta.blob_id = normalize_blob_id(&meta.blob_id);
        let bid = meta.blob_id.clone();
        let entry = self.blobs.entry(bid).or_insert_with(|| AuxBlobRecord {
            meta: meta.clone(),
            spaces: BTreeSet::new(),
            is_utf8,
        });
        entry.spaces.insert(space_id.to_owned());
        if meta.ref_count > entry.meta.ref_count {
            entry.meta.ref_count = meta.ref_count;
        }
        if !meta.hint.is_empty() && entry.meta.hint.is_empty() {
            entry.meta.hint = meta.hint;
        }
        self.dirty = true;
        entry.meta.clone()
    }

    pub fn remove_blobs(&mut self, removed_ids: &[String]) {
        for raw_id in removed_ids {
            let norm = normalize_blob_id(raw_id);
            self.blobs.remove(&norm);
        }
        if !removed_ids.is_empty() {
            self.dirty = true;
        }
    }

    #[must_use]
    pub fn get_blob_meta(&self, blob_id: &str) -> Option<BlobMeta> {
        let norm = normalize_blob_id(blob_id);
        self.blobs.get(&norm).map(|r| r.meta.clone())
    }

    #[must_use]
    pub fn get_blob_record(&self, blob_id: &str) -> Option<AuxBlobRecord> {
        let norm = normalize_blob_id(blob_id);
        self.blobs.get(&norm).cloned()
    }

    #[must_use]
    pub fn list_blob_ids(&self) -> Vec<String> {
        self.blobs.keys().cloned().collect()
    }

    #[must_use]
    pub fn resolve_blob_id_or_prefix(&self, id_or_prefix: &str) -> Option<String> {
        let norm = normalize_blob_id(id_or_prefix);
        if self.blobs.contains_key(&norm) {
            return Some(norm);
        }
        let mut matches = self.blobs.keys().filter(|k| {
            k.starts_with(&norm) || k.strip_prefix("b3:").is_some_and(|h| h.starts_with(&norm))
        });
        let first = matches.next()?.clone();
        if matches.next().is_some() {
            return None;
        }
        Some(first)
    }

    #[must_use]
    pub fn blob_accessible_in_spaces(&self, blob_id: &str, spaces: &[String]) -> bool {
        let norm = normalize_blob_id(blob_id);
        let Some(rec) = self.blobs.get(&norm) else {
            return false;
        };
        spaces.iter().any(|sp| rec.spaces.contains(sp))
    }

    #[must_use]
    pub fn check_idempotency(&self, key: &str) -> Option<AuxIdempotencyReceipt> {
        self.idempotency.get(key).copied()
    }

    pub fn record_idempotency(&mut self, key: &str, receipt: AuxIdempotencyReceipt) {
        if self.idempotency.len() >= MAX_IDEMPOTENCY_KEYS
            && !self.idempotency.contains_key(key)
            && let Some(oldest) = self.idempotency.keys().next().cloned()
        {
            self.idempotency.remove(&oldest);
        }
        self.idempotency.insert(key.to_owned(), receipt);
        self.dirty = true;
    }

    #[must_use]
    pub fn space_prefix_state(&self, space_id: &str) -> Option<(u32, String)> {
        self.space_prefixes.get(space_id).cloned()
    }

    pub fn update_space_prefix_state(&mut self, space_id: &str, epoch: u32, prefix_hash: &str) {
        self.space_prefixes
            .insert(space_id.to_owned(), (epoch, prefix_hash.to_owned()));
        self.dirty = true;
    }

    #[must_use]
    pub fn space_synopses(&self, space_id: &str) -> Vec<DocumentSynopsis> {
        self.synopses.get(space_id).cloned().unwrap_or_default()
    }

    pub fn upsert_space_synopsis(&mut self, space_id: &str, syn: DocumentSynopsis) {
        let list = self.synopses.entry(space_id.to_owned()).or_default();
        list.retain(|existing| existing.doc_id != syn.doc_id);
        list.insert(0, syn);
        list.truncate(MAX_SYNOPSES_PER_SPACE);
        self.dirty = true;
    }

    pub fn append_global_event(&mut self, inp: GlobalEventInput) -> (u64, CoreEventRecord) {
        let prev_hash = self.last_event_hash;
        let seq = self.last_global_seq.saturating_add(1);
        let canonical = canonicalize_json_payload_bytes(&inp.payload_json);
        let payload_digest = compute_payload_digest_v2_bin(
            canonical.as_deref().unwrap_or(inp.payload_json.as_bytes()),
        );
        let event_hash = compute_event_hash_v2(
            &prev_hash,
            seq,
            &inp.space_id,
            &inp.atom_id,
            inp.event_type.as_u8(),
            &payload_digest,
        );
        let event_id = format!("evg_{seq:016x}_{:08x}", inp.created_at_ms as u32);
        let rec = CoreEventRecord {
            seq,
            event_id,
            space_id: inp.space_id.clone(),
            atom_id: inp.atom_id,
            event_type: inp.event_type,
            actor_harness: inp.actor_harness,
            actor_session: inp.actor_session,
            read_cut_seq: inp.read_cut_seq,
            causal_parents: inp.causal_parents,
            witness_kind: inp.witness_kind,
            witness_ref: inp.witness_ref,
            expected_rev: inp.expected_rev,
            resulting_rev: inp.resulting_rev,
            payload_json: inp.payload_json,
            prev_hash,
            event_hash,
            hash_version: 2,
            payload_digest,
            created_at_ms: inp.created_at_ms,
        };
        self.push_global_record(rec.clone(), inp.engine_seq, inp.engine_event_count);
        (seq, rec)
    }

    pub fn apply_wal_global_event(
        &mut self,
        rec: CoreEventRecord,
        engine_seq: u64,
        engine_event_count: u64,
    ) {
        if rec.seq <= self.last_global_seq {
            return;
        }
        self.push_global_record(rec, engine_seq, engine_event_count);
    }

    fn push_global_record(
        &mut self,
        rec: CoreEventRecord,
        engine_seq: u64,
        engine_event_count: u64,
    ) {
        if self.global_events.len() >= MAX_RETAINED_GLOBAL_EVENTS {
            self.global_events.pop_front();
        }
        self.last_global_seq = rec.seq;
        self.last_event_hash = rec.event_hash;
        self.total_global_events = self.total_global_events.saturating_add(1);
        let st = self
            .space_event_stats
            .entry(rec.space_id.clone())
            .or_insert((0, 0));
        st.0 = st.0.max(rec.seq);
        st.1 = st.1.saturating_add(1);
        if engine_seq > 0 {
            self.global_to_engine_seq.push((rec.seq, engine_seq));
            self.space_seq_map
                .entry(rec.space_id.clone())
                .or_default()
                .push((rec.seq, engine_seq));
            self.engine_events_recorded = self
                .engine_events_recorded
                .saturating_add(engine_event_count.max(1));
        }
        self.global_events.push_back(rec);
        self.dirty = true;
    }

    #[must_use]
    pub fn global_events_after(&self, since_seq: u64, limit: usize) -> (u64, Vec<CoreEventRecord>) {
        let cap = limit.min(1_000);
        if cap == 0 || since_seq >= self.last_global_seq {
            return (self.last_global_seq, Vec::new());
        }
        let earliest = self.global_events.front().map_or(0, |r| r.seq);
        if since_seq.saturating_add(1) < earliest && earliest > 0 {
            return (self.last_global_seq, Vec::new());
        }
        let events = self
            .global_events
            .iter()
            .filter(|r| r.seq > since_seq)
            .take(cap)
            .cloned()
            .collect();
        (self.last_global_seq, events)
    }

    #[must_use]
    pub fn translate_engine_seq(&self, global_seq: u64) -> u64 {
        if global_seq == 0 || global_seq == u64::MAX {
            return global_seq;
        }
        self.global_to_engine_seq
            .binary_search_by_key(&global_seq, |&(gs, _)| gs)
            .ok()
            .and_then(|idx| self.global_to_engine_seq.get(idx).map(|&(_, es)| es))
            .unwrap_or(global_seq)
    }

    #[must_use]
    pub fn translate_read_cut_seq(&self, space_id: &str, global_cut: u64) -> u64 {
        if global_cut == 0 || global_cut == u64::MAX {
            return global_cut;
        }
        let Some(entries) = self.space_seq_map.get(space_id) else {
            return global_cut;
        };
        let pos = entries.partition_point(|&(gseq, _)| gseq <= global_cut);
        if pos == 0 {
            return 0;
        }
        entries
            .get(..pos)
            .unwrap_or_default()
            .iter()
            .map(|&(_, es)| es)
            .max()
            .unwrap_or(0)
    }

    pub fn hydrate_from_engine_events(&mut self, total_engine_events: u64) -> bool {
        let mut changed = false;
        if self.total_global_events < total_engine_events {
            self.total_global_events = total_engine_events;
            changed = true;
        }
        if self.last_global_seq < total_engine_events {
            self.last_global_seq = total_engine_events;
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
        changed
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(512);
        w.write_len(self.blobs.len())?;
        for (k, rec) in &self.blobs {
            w.write_str(k)?;
            write_blob_meta(&mut w, &rec.meta)?;
            w.write_len(rec.spaces.len())?;
            for sp in &rec.spaces {
                w.write_str(sp)?;
            }
            w.write_bool(rec.is_utf8);
        }
        w.write_len(self.idempotency.len())?;
        for (k, rec) in &self.idempotency {
            w.write_str(k)?;
            write_idempotency_receipt(&mut w, rec);
        }
        w.write_len(self.space_prefixes.len())?;
        for (sp, (ep, hash)) in &self.space_prefixes {
            w.write_str(sp)?;
            w.write_u32(*ep);
            w.write_str(hash)?;
        }
        w.write_len(self.synopses.len())?;
        for (sp, list) in &self.synopses {
            w.write_str(sp)?;
            w.write_len(list.len())?;
            for syn in list {
                write_synopsis(&mut w, syn)?;
            }
        }
        w.write_len(self.global_events.len())?;
        for ev in &self.global_events {
            write_core_event(&mut w, ev)?;
        }
        w.write_u64(self.last_global_seq);
        w.write_fixed32(&self.last_event_hash);
        w.write_u64(self.total_global_events);
        w.write_len(self.space_event_stats.len())?;
        for (sp, &(max_seq, cnt)) in &self.space_event_stats {
            w.write_str(sp)?;
            w.write_u64(max_seq);
            w.write_u64(cnt);
        }
        w.write_len(self.global_to_engine_seq.len())?;
        for &(gs, es) in &self.global_to_engine_seq {
            w.write_u64(gs);
            w.write_u64(es);
        }
        w.write_len(self.space_seq_map.len())?;
        for (sp, pairs) in &self.space_seq_map {
            w.write_str(sp)?;
            w.write_len(pairs.len())?;
            for &(gs, es) in pairs {
                w.write_u64(gs);
                w.write_u64(es);
            }
        }
        w.write_u64(self.engine_events_recorded);
        w.write_u64(self.catalog_epoch);

        let compressed = compress_frame(&w.into_bytes());
        let mut out = Vec::with_capacity(6 + compressed.len());
        out.extend_from_slice(&AUX_MAGIC_V2);
        out.extend_from_slice(&AUX_VERSION_V4.to_le_bytes());
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < 6 {
            return Err(EngineError::TruncatedInput {
                expected: 6,
                actual: bytes.len(),
            });
        }
        let magic: [u8; 4] = bytes
            .get(0..4)
            .ok_or_else(|| EngineError::Codec("truncated aux magic".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid aux magic".into()))?;
        if magic != AUX_MAGIC_V2 {
            return Err(EngineError::InvalidMagic(magic));
        }
        let ver_bytes: [u8; 2] = bytes
            .get(4..6)
            .ok_or_else(|| EngineError::Codec("truncated aux version".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid aux version".into()))?;
        let ver = u16::from_le_bytes(ver_bytes);
        if ver != AUX_VERSION_V2 && ver != AUX_VERSION_V3 && ver != AUX_VERSION_V4 {
            return Err(EngineError::UnsupportedVersion(ver));
        }
        let raw = decompress_frame(bytes.get(6..).unwrap_or_default())
            .map_err(|e| EngineError::Codec(format!("aux decompress: {e}")))?;
        let mut r = BinaryReader::new(&raw);
        let mut state = Self::new();

        let blob_count = r.read_len(16)?;
        for _ in 0..blob_count {
            let k = r.read_str()?;
            let meta = read_blob_meta(&mut r)?;
            let sp_count = r.read_len(1)?;
            let mut spaces = BTreeSet::new();
            for _ in 0..sp_count {
                spaces.insert(r.read_str()?);
            }
            let is_utf8 = r.read_bool()?;
            state.blobs.insert(
                k,
                AuxBlobRecord {
                    meta,
                    spaces,
                    is_utf8,
                },
            );
        }
        let idem_count = r.read_len(4)?;
        for _ in 0..idem_count {
            let k = r.read_str()?;
            let rec = if ver >= AUX_VERSION_V4 {
                read_idempotency_receipt(&mut r)?
            } else {
                let v = r.read_str()?;
                AuxIdempotencyReceipt {
                    status_code: 200,
                    atom_id: [0u8; 16],
                    rev: 0,
                    body_digest: *blake3::hash(v.as_bytes()).as_bytes(),
                }
            };
            state.idempotency.insert(k, rec);
        }
        let pref_count = r.read_len(3)?;
        for _ in 0..pref_count {
            let sp = r.read_str()?;
            let ep = r.read_u32()?;
            let hash = r.read_str()?;
            state.space_prefixes.insert(sp, (ep, hash));
        }
        let syn_spaces = r.read_len(2)?;
        for _ in 0..syn_spaces {
            let sp = r.read_str()?;
            let syn_count = r.read_len(4)?;
            let mut list = Vec::with_capacity(syn_count);
            for _ in 0..syn_count {
                list.push(read_synopsis(&mut r)?);
            }
            state.synopses.insert(sp, list);
        }
        let ev_count = r.read_len(16)?;
        for _ in 0..ev_count {
            state
                .global_events
                .push_back(read_core_event_versioned(&mut r, ver >= AUX_VERSION_V3)?);
        }
        state.last_global_seq = r.read_u64()?;
        state.last_event_hash = r.read_fixed32()?;
        state.total_global_events = r.read_u64()?;
        let stat_count = r.read_len(3)?;
        for _ in 0..stat_count {
            let sp = r.read_str()?;
            let max_seq = r.read_u64()?;
            let cnt = r.read_u64()?;
            state.space_event_stats.insert(sp, (max_seq, cnt));
        }
        let g2e_count = r.read_len(2)?;
        state.global_to_engine_seq.reserve(g2e_count);
        for _ in 0..g2e_count {
            state
                .global_to_engine_seq
                .push((r.read_u64()?, r.read_u64()?));
        }
        let ssm_count = r.read_len(2)?;
        for _ in 0..ssm_count {
            let sp = r.read_str()?;
            let pair_count = r.read_len(2)?;
            let mut pairs = Vec::with_capacity(pair_count);
            for _ in 0..pair_count {
                pairs.push((r.read_u64()?, r.read_u64()?));
            }
            state.space_seq_map.insert(sp, pairs);
        }
        state.engine_events_recorded = r.read_u64()?;
        state.catalog_epoch = r.read_u64()?.max(1);
        r.finish()?;
        state.dirty = false;
        Ok(state)
    }
}

#[must_use]
pub fn normalize_blob_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("blob://")
        .or_else(|| trimmed.strip_prefix("blob:"))
        .unwrap_or(trimmed);
    if stripped.starts_with("b3:") {
        stripped.to_owned()
    } else {
        format!("b3:{stripped}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use norma_core::{EventType, WitnessKind};

    #[test]
    fn append_global_event_verifies_canonical_payload_and_rejects_tamper() {
        let mut aux = AuxState::new();
        let (_seq, mut ev) = aux.append_global_event(GlobalEventInput {
            space_id: "__global__".into(),
            atom_id: String::new(),
            event_type: EventType::Assert,
            actor_harness: "norma".into(),
            actor_session: "s1".into(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            witness_kind: WitnessKind::ToolReceipt,
            witness_ref: String::new(),
            expected_rev: None,
            resulting_rev: 0,
            payload_json: r#"{ "b": 2, "a": 1 }"#.into(),
            created_at_ms: 1_000,
            engine_seq: 0,
            engine_event_count: 0,
        });
        assert!(ev.verify_hash());
        let expected_canonical = br#"{"a":1,"b":2}"#;
        assert!(ev.verify_hash_v2_with_payload(expected_canonical));
        assert_eq!(
            ev.payload_digest,
            compute_payload_digest_v2_bin(expected_canonical)
        );
        ev.payload_json = r#"{"a":1,"b":999}"#.into();
        assert!(!ev.verify_hash());
        ev.payload_json = "invalid".into();
        assert!(!ev.verify_hash());
    }
}
