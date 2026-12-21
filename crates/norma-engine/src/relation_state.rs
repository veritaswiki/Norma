use norma_core::compact_codec::{
    read_u32_leb128, read_u64_leb128, write_u32_leb128, write_u64_leb128, zigzag_decode_i64,
    zigzag_encode_i64,
};
use norma_core::fxhash::FxHashMap;

use crate::error::{EngineError, EngineResult};
use crate::format::{RECORD_ALIGN, pad_to_align, read_u32_le};
use crate::sym_table::SymId;

const RELATION_MAGIC: [u8; 4] = *b"NMRS";
const HEADER_BYTES: usize = 16;
const MAX_CHAIN_HOPS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatestRelationValue {
    pub obj_sym: SymId,
    pub atom_idx: u32,
    pub tx_seq: u64,
    pub tier: u8,
    pub valid_ts_day: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelationRevision {
    pub subj_sym: SymId,
    pub rel_sym: SymId,
    pub value: LatestRelationValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainHop {
    pub subj_sym: SymId,
    pub rel_sym: SymId,
    pub obj_sym: SymId,
    pub atom_idx: u32,
    pub tx_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainResolution {
    pub start_subj: SymId,
    pub final_obj: SymId,
    pub hops: Vec<ChainHop>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelationStateIndex {
    latest: FxHashMap<(SymId, SymId), LatestRelationValue>,
    by_subj: FxHashMap<SymId, Vec<SymId>>,
    by_rel_obj: FxHashMap<(SymId, SymId), Vec<SymId>>,
    revisions: Vec<RelationRevision>,
}

impl RelationStateIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.latest.len()
    }

    pub fn is_empty(&self) -> bool {
        self.latest.is_empty()
    }

    pub fn revision_count(&self) -> usize {
        self.revisions.len()
    }

    pub fn revisions(&self) -> &[RelationRevision] {
        &self.revisions
    }

    pub fn upsert(&mut self, subj_sym: SymId, rel_sym: SymId, value: LatestRelationValue) -> bool {
        self.revisions.push(RelationRevision {
            subj_sym,
            rel_sym,
            value,
        });

        let key = (subj_sym, rel_sym);
        if let Some(&existing) = self.latest.get(&key) {
            let supersedes = (value.tx_seq > existing.tx_seq && value.tier >= existing.tier)
                || (value.tx_seq == existing.tx_seq
                    && (value.tier > existing.tier
                        || (value.tier == existing.tier && value.atom_idx > existing.atom_idx)));
            if !supersedes {
                return false;
            }
            if existing.obj_sym != value.obj_sym {
                remove_from_bucket(&mut self.by_rel_obj, (rel_sym, existing.obj_sym), subj_sym);
                insert_into_bucket(&mut self.by_rel_obj, (rel_sym, value.obj_sym), subj_sym);
            }
            self.latest.insert(key, value);
            return true;
        }

        self.latest.insert(key, value);
        insert_sorted_unique(self.by_subj.entry(subj_sym).or_default(), rel_sym);
        insert_into_bucket(&mut self.by_rel_obj, (rel_sym, value.obj_sym), subj_sym);
        true
    }

    pub fn get(&self, subj_sym: SymId, rel_sym: SymId) -> Option<LatestRelationValue> {
        self.latest.get(&(subj_sym, rel_sym)).copied()
    }

    pub fn resolve_chain(&self, start_subj: SymId, rel_hops: &[SymId]) -> Option<ChainResolution> {
        if rel_hops.is_empty() || rel_hops.len() > MAX_CHAIN_HOPS {
            return None;
        }
        let mut hops = Vec::with_capacity(rel_hops.len());
        let mut curr = start_subj;
        for &rel_sym in rel_hops {
            let val = self.latest.get(&(curr, rel_sym)).copied()?;
            hops.push(ChainHop {
                subj_sym: curr,
                rel_sym,
                obj_sym: val.obj_sym,
                atom_idx: val.atom_idx,
                tx_seq: val.tx_seq,
            });
            curr = val.obj_sym;
        }
        Some(ChainResolution {
            start_subj,
            final_obj: curr,
            hops,
        })
    }

    pub fn subjects_with_relation_value(&self, rel_sym: SymId, obj_sym: SymId) -> &[SymId] {
        self.by_rel_obj
            .get(&(rel_sym, obj_sym))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_relations_of(&self, subj_sym: SymId) -> Vec<(SymId, LatestRelationValue)> {
        let mut out = Vec::new();
        self.active_relations_into(subj_sym, &mut out);
        out
    }

    pub fn active_relations_into(
        &self,
        subj_sym: SymId,
        out: &mut Vec<(SymId, LatestRelationValue)>,
    ) {
        out.clear();
        let Some(rels) = self.by_subj.get(&subj_sym) else {
            return;
        };
        for &rel_sym in rels {
            if let Some(&val) = self.latest.get(&(subj_sym, rel_sym)) {
                out.push((rel_sym, val));
            }
        }
    }

    pub fn revisions_of(&self, subj_sym: SymId, rel_sym: SymId) -> Vec<LatestRelationValue> {
        self.revisions
            .iter()
            .filter(|rev| rev.subj_sym == subj_sym && rev.rel_sym == rel_sym)
            .map(|rev| rev.value)
            .collect()
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let latest_count = u32::try_from(self.latest.len())
            .map_err(|_| EngineError::CapacityOverflow("relation latest count"))?;
        let rev_count = u32::try_from(self.revisions.len())
            .map_err(|_| EngineError::CapacityOverflow("relation revision count"))?;

        let mut ordered_latest: Vec<(SymId, SymId, LatestRelationValue)> = self
            .latest
            .iter()
            .map(|(&(subj, rel), &val)| (subj, rel, val))
            .collect();
        ordered_latest.sort_unstable_by_key(|&(subj, rel, _)| (subj.0, rel.0));

        let est_cap = HEADER_BYTES
            .saturating_add(ordered_latest.len().saturating_mul(12))
            .saturating_add(self.revisions.len().saturating_mul(12))
            .saturating_add(RECORD_ALIGN);
        let mut out = Vec::with_capacity(est_cap);

        out.extend_from_slice(&RELATION_MAGIC);
        out.extend_from_slice(&latest_count.to_le_bytes());
        out.extend_from_slice(&rev_count.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());

        for (subj, rel, val) in ordered_latest {
            encode_entry(&mut out, subj, rel, val);
        }
        for rev in &self.revisions {
            encode_entry(&mut out, rev.subj_sym, rev.rel_sym, rev.value);
        }

        pad_to_align(&mut out, RECORD_ALIGN)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < HEADER_BYTES {
            return Err(EngineError::TruncatedInput {
                expected: HEADER_BYTES,
                actual: bytes.len(),
            });
        }

        let magic = bytes.get(0..4).ok_or(EngineError::TruncatedInput {
            expected: 4,
            actual: bytes.len(),
        })?;
        if magic != RELATION_MAGIC {
            let mut found = [0u8; 4];
            found.copy_from_slice(magic);
            return Err(EngineError::InvalidMagic(found));
        }

        let latest_count = read_u32_le(bytes, 4)? as usize;
        let rev_count = read_u32_le(bytes, 8)? as usize;
        let reserved = read_u32_le(bytes, 12)?;
        if reserved != 0 {
            return Err(EngineError::Codec(
                "non-zero reserved field in relation state header".to_owned(),
            ));
        }

        let payload_len = bytes.len().saturating_sub(HEADER_BYTES);
        let min_bytes = latest_count.saturating_add(rev_count).saturating_mul(7);
        if min_bytes > payload_len {
            return Err(EngineError::Codec(
                "relation state header counts exceed payload length".to_owned(),
            ));
        }

        let mut pos = HEADER_BYTES;
        let mut latest = FxHashMap::with_capacity_and_hasher(latest_count, Default::default());
        let mut by_subj: FxHashMap<SymId, Vec<SymId>> = FxHashMap::default();
        let mut by_rel_obj: FxHashMap<(SymId, SymId), Vec<SymId>> = FxHashMap::default();

        for _ in 0..latest_count {
            let (subj_sym, rel_sym, val) = decode_entry(bytes, &mut pos)?;
            if latest.insert((subj_sym, rel_sym), val).is_some() {
                return Err(EngineError::Codec(
                    "duplicate active relation key in encoded state".to_owned(),
                ));
            }
            insert_sorted_unique(by_subj.entry(subj_sym).or_default(), rel_sym);
            insert_into_bucket(&mut by_rel_obj, (rel_sym, val.obj_sym), subj_sym);
        }

        let mut revisions = Vec::with_capacity(rev_count);
        for _ in 0..rev_count {
            let (subj_sym, rel_sym, value) = decode_entry(bytes, &mut pos)?;
            revisions.push(RelationRevision {
                subj_sym,
                rel_sym,
                value,
            });
        }

        let rem = pos % RECORD_ALIGN;
        let pad = if rem == 0 { 0 } else { RECORD_ALIGN - rem };
        let expected_len = pos
            .checked_add(pad)
            .ok_or(EngineError::CapacityOverflow("relation aligned len"))?;
        if bytes.len() != expected_len {
            return Err(EngineError::Codec(
                "relation state buffer length does not match aligned payload".to_owned(),
            ));
        }
        let padding = bytes
            .get(pos..expected_len)
            .ok_or_else(|| EngineError::Codec("invalid relation trailing padding".to_owned()))?;
        if padding.iter().any(|&b| b != 0) {
            return Err(EngineError::Codec(
                "non-zero trailing alignment padding in relation state".to_owned(),
            ));
        }

        Ok(Self {
            latest,
            by_subj,
            by_rel_obj,
            revisions,
        })
    }
}

fn encode_entry(out: &mut Vec<u8>, subj: SymId, rel: SymId, val: LatestRelationValue) {
    write_u32_leb128(out, subj.0);
    write_u32_leb128(out, rel.0);
    write_u32_leb128(out, val.obj_sym.0);
    write_u32_leb128(out, val.atom_idx);
    write_u64_leb128(out, val.tx_seq);
    write_u32_leb128(out, u32::from(val.tier));
    write_u64_leb128(out, zigzag_encode_i64(i64::from(val.valid_ts_day)));
}

fn decode_entry(
    bytes: &[u8],
    pos: &mut usize,
) -> EngineResult<(SymId, SymId, LatestRelationValue)> {
    let subj = read_u32_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation subj_sym".to_owned()))?;
    let rel = read_u32_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation rel_sym".to_owned()))?;
    let obj = read_u32_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation obj_sym".to_owned()))?;
    let atom_idx = read_u32_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation atom_idx".to_owned()))?;
    let tx_seq = read_u64_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation tx_seq".to_owned()))?;
    let tier_u32 = read_u32_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation tier".to_owned()))?;
    let tier = u8::try_from(tier_u32)
        .map_err(|_| EngineError::Codec("relation tier exceeds u8".to_owned()))?;
    let day_zz = read_u64_leb128(bytes, pos)
        .ok_or_else(|| EngineError::Codec("truncated relation valid_ts_day".to_owned()))?;
    let day_i64 = zigzag_decode_i64(day_zz);
    let valid_ts_day = i32::try_from(day_i64)
        .map_err(|_| EngineError::Codec("relation valid_ts_day exceeds i32".to_owned()))?;

    Ok((
        SymId(subj),
        SymId(rel),
        LatestRelationValue {
            obj_sym: SymId(obj),
            atom_idx,
            tx_seq,
            tier,
            valid_ts_day,
        },
    ))
}

fn insert_sorted_unique(vec: &mut Vec<SymId>, id: SymId) {
    if let Err(pos) = vec.binary_search(&id) {
        vec.insert(pos, id);
    }
}

fn insert_into_bucket(
    map: &mut FxHashMap<(SymId, SymId), Vec<SymId>>,
    key: (SymId, SymId),
    id: SymId,
) {
    insert_sorted_unique(map.entry(key).or_default(), id);
}

fn remove_from_bucket(
    map: &mut FxHashMap<(SymId, SymId), Vec<SymId>>,
    key: (SymId, SymId),
    id: SymId,
) {
    let mut should_remove = false;
    if let Some(bucket) = map.get_mut(&key) {
        if let Ok(pos) = bucket.binary_search(&id) {
            bucket.remove(pos);
        }
        should_remove = bucket.is_empty();
    }
    if should_remove {
        map.remove(&key);
    }
}
