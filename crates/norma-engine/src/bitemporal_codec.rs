use norma_core::ScopeKey;
use norma_core::eav_extract::SupersededSourceSpan;
use norma_core::fxhash::FxHashMap;

use super::{BitemporalBounds, BitemporalIntervalTree, EntityStateEntry, SupersededSlotEntry};
use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{BinaryReader, BinaryWriter};

const BITEMP_CODEC_VERSION: u8 = 1;

fn write_scope_key(w: &mut BinaryWriter, scope: &ScopeKey) -> EngineResult<()> {
    w.write_opt_str(scope.workspace.as_deref())?;
    w.write_opt_str(scope.repo.as_deref())?;
    w.write_opt_str(scope.task.as_deref())?;
    w.write_opt_str(scope.session.as_deref())
}

fn read_scope_key(r: &mut BinaryReader<'_>) -> EngineResult<ScopeKey> {
    Ok(ScopeKey {
        workspace: r.read_opt_str()?,
        repo: r.read_opt_str()?,
        task: r.read_opt_str()?,
        session: r.read_opt_str()?,
    })
}

fn write_i32_le(w: &mut BinaryWriter, v: i32) {
    w.write_i64(i64::from(v));
}

fn read_i32_le(r: &mut BinaryReader<'_>) -> EngineResult<i32> {
    let raw = r.read_i64()?;
    i32::try_from(raw).map_err(|_| EngineError::Codec("i32 out of range in bitemporal".into()))
}

impl BitemporalIntervalTree {
    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(64);
        w.write_u8(BITEMP_CODEC_VERSION);
        w.write_bool(self.dirty);
        w.write_bool(self.has_explicit_intervals);
        w.write_len(self.nodes.len())?;
        for n in &self.nodes {
            write_i32_le(&mut w, n.valid_from_day);
            write_i32_le(&mut w, n.valid_until_day);
            write_i32_le(&mut w, n.event_end_day);
            write_i32_le(&mut w, n.max_subtree_end);
            w.write_u32(n.doc_id);
            w.write_u64(n.tx_created_seq);
            w.write_u64(n.tx_superseded_seq);
        }

        let mut slots: Vec<&SupersededSlotEntry> = self.superseded_slots.values().collect();
        slots.sort_by(|a, b| {
            a.canonical_subject
                .cmp(&b.canonical_subject)
                .then_with(|| a.canonical_slot.cmp(&b.canonical_slot))
                .then_with(|| a.scope.cmp(&b.scope))
        });
        w.write_len(slots.len())?;
        for e in slots {
            w.write_str(&e.canonical_subject)?;
            w.write_str(&e.canonical_slot)?;
            write_scope_key(&mut w, &e.scope)?;
            w.write_str(&e.current_value)?;
            w.write_u32(e.current_doc_id);
            w.write_u16_le(e.current_byte_start);
            w.write_u16_le(e.current_byte_end);
            w.write_bool(e.current_full_turn);
            w.write_u32(e.rev);
            w.write_len(e.superseded_spans.len())?;
            for sp in &e.superseded_spans {
                w.write_u32(sp.turn_doc_id);
                w.write_u16_le(sp.byte_start);
                w.write_u16_le(sp.byte_end);
            }
        }

        let mut entities: Vec<(&str, &[EntityStateEntry])> = self
            .entity_state_table
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();
        entities.sort_unstable_by_key(|&(k, _)| k);
        w.write_len(entities.len())?;
        for (subj, entries) in entities {
            w.write_str(subj)?;
            w.write_len(entries.len())?;
            for st in entries {
                w.write_str(&st.slot)?;
                w.write_str(&st.value)?;
                write_i32_le(&mut w, st.valid_from_day);
                w.write_u32(st.doc_id);
                write_scope_key(&mut w, &st.scope)?;
            }
        }
        Ok(w.into_bytes())
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.is_empty() {
            return Ok(Self::new());
        }
        let mut r = BinaryReader::new(bytes);
        let ver = r.read_u8()?;
        if ver != BITEMP_CODEC_VERSION {
            return Err(EngineError::Codec(format!(
                "unsupported bitemporal codec version {ver}"
            )));
        }
        let dirty = r.read_bool()?;
        let has_explicit_intervals = r.read_bool()?;
        let node_count = r.read_len(7)?;
        let mut nodes = Vec::with_capacity(node_count);
        let mut doc_to_pos = FxHashMap::with_capacity_and_hasher(node_count, Default::default());
        let mut superseded_doc_count = 0usize;
        for i in 0..node_count {
            let valid_from_day = read_i32_le(&mut r)?;
            let valid_until_day = read_i32_le(&mut r)?;
            let event_end_day = read_i32_le(&mut r)?;
            let max_subtree_end = read_i32_le(&mut r)?;
            let doc_id = r.read_u32()?;
            let tx_created_seq = r.read_u64()?;
            let tx_superseded_seq = r.read_u64()?;
            let bounds = BitemporalBounds {
                valid_from_day,
                valid_until_day,
                event_end_day,
                max_subtree_end,
                doc_id,
                tx_created_seq,
                tx_superseded_seq,
            };
            if tx_superseded_seq != u64::MAX {
                superseded_doc_count = superseded_doc_count.saturating_add(1);
            }
            doc_to_pos.insert(doc_id, i);
            nodes.push(bounds);
        }

        let slot_count = r.read_len(4)?;
        let mut superseded_slots =
            FxHashMap::with_capacity_and_hasher(slot_count, Default::default());
        let mut superseded_slot_count = 0usize;
        for _ in 0..slot_count {
            let canonical_subject = r.read_str()?;
            let canonical_slot = r.read_str()?;
            let scope = read_scope_key(&mut r)?;
            let current_value = r.read_str()?;
            let current_doc_id = r.read_u32()?;
            let current_byte_start = r.read_u16_le()?;
            let current_byte_end = r.read_u16_le()?;
            let current_full_turn = r.read_bool()?;
            let rev = r.read_u32()?;
            let span_count = r.read_len(5)?;
            let mut superseded_spans = Vec::with_capacity(span_count);
            for _ in 0..span_count {
                let turn_doc_id = r.read_u32()?;
                let byte_start = r.read_u16_le()?;
                let byte_end = r.read_u16_le()?;
                superseded_spans.push(SupersededSourceSpan {
                    turn_doc_id,
                    byte_start,
                    byte_end,
                });
            }
            if rev > 1 {
                superseded_slot_count = superseded_slot_count.saturating_add(1);
            }
            let key = (
                canonical_subject.clone(),
                canonical_slot.clone(),
                scope.clone(),
            );
            superseded_slots.insert(
                key,
                SupersededSlotEntry {
                    canonical_subject,
                    canonical_slot,
                    scope,
                    current_value,
                    current_doc_id,
                    current_byte_start,
                    current_byte_end,
                    current_full_turn,
                    rev,
                    superseded_spans,
                },
            );
        }

        let ent_count = r.read_len(2)?;
        let mut entity_state_table =
            FxHashMap::with_capacity_and_hasher(ent_count, Default::default());
        for _ in 0..ent_count {
            let subj = r.read_str()?;
            let entry_count = r.read_len(4)?;
            let mut entries = Vec::with_capacity(entry_count);
            for _ in 0..entry_count {
                let slot = r.read_str()?;
                let value = r.read_str()?;
                let valid_from_day = read_i32_le(&mut r)?;
                let doc_id = r.read_u32()?;
                let scope = read_scope_key(&mut r)?;
                entries.push(EntityStateEntry {
                    slot,
                    value,
                    valid_from_day,
                    doc_id,
                    scope,
                });
            }
            entity_state_table.insert(subj, entries);
        }
        r.finish()?;

        let mut tree = Self {
            nodes,
            doc_to_pos,
            dirty,
            has_explicit_intervals,
            superseded_doc_count,
            superseded_slot_count,
            superseded_slots,
            entity_state_table,
        };
        if tree.dirty {
            tree.finalize();
        }
        Ok(tree)
    }
}
