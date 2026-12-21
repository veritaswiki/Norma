use std::collections::{BTreeMap, BTreeSet};

use norma_core::compact_codec::{compress_frame_high, decompress_frame};

use crate::blob_pack::{BlobHash, BlobPack};
use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{BinaryReader, BinaryWriter};

const BLOB_BLOCK_TARGET_RAW: usize = 256 * 1024;
const TAIL_BLOCK_IDX: usize = usize::MAX;

#[derive(Clone, Debug)]
struct BlobBlock {
    entries: Vec<(BlobHash, u32)>,
    raw_len: usize,
    compressed: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct BlobLoc {
    block_idx: usize,
    offset: usize,
    raw_len: u32,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ChunkedBlobPack {
    blocks: Vec<BlobBlock>,
    tail_entries: Vec<(BlobHash, u32)>,
    tail_raw: Vec<u8>,
    loc: BTreeMap<BlobHash, BlobLoc>,
    total_raw: usize,
    sealed_packed: usize,
}

impl ChunkedBlobPack {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn len(&self) -> usize {
        self.loc.len()
    }

    pub(super) fn contains(&self, hash: &BlobHash) -> bool {
        self.loc.contains_key(hash)
    }

    pub(super) fn total_raw_bytes(&self) -> usize {
        self.total_raw
    }

    pub(super) fn total_packed_bytes(&self) -> usize {
        self.sealed_packed.saturating_add(self.tail_raw.len())
    }

    pub(super) fn hashes(&self) -> impl Iterator<Item = &BlobHash> {
        self.loc.keys()
    }

    pub(super) fn put(&mut self, payload: &[u8]) -> EngineResult<BlobHash> {
        let hash = BlobHash::compute(payload);
        if self.loc.contains_key(&hash) {
            return Ok(hash);
        }
        let raw_len = u32::try_from(payload.len())
            .map_err(|_| EngineError::CapacityOverflow("blob raw_len"))?;
        if !self.tail_raw.is_empty()
            && self.tail_raw.len().saturating_add(payload.len()) > BLOB_BLOCK_TARGET_RAW
        {
            self.seal_tail();
        }
        let offset = self.tail_raw.len();
        self.tail_raw.extend_from_slice(payload);
        self.tail_entries.push((hash, raw_len));
        self.loc.insert(
            hash,
            BlobLoc {
                block_idx: TAIL_BLOCK_IDX,
                offset,
                raw_len,
            },
        );
        self.total_raw = self.total_raw.saturating_add(payload.len());
        if self.tail_raw.len() >= BLOB_BLOCK_TARGET_RAW {
            self.seal_tail();
        }
        Ok(hash)
    }

    fn seal_tail(&mut self) {
        if self.tail_entries.is_empty() {
            return;
        }
        let block_idx = self.blocks.len();
        let compressed = compress_frame_high(&self.tail_raw);
        let packed_len = compressed.len();
        let raw_len = self.tail_raw.len();
        let entries = std::mem::take(&mut self.tail_entries);
        self.tail_raw.clear();
        let mut cursor = 0usize;
        for &(h, len) in &entries {
            if let Some(entry) = self.loc.get_mut(&h) {
                entry.block_idx = block_idx;
                entry.offset = cursor;
            }
            cursor = cursor.saturating_add(len as usize);
        }
        self.sealed_packed = self.sealed_packed.saturating_add(packed_len);
        self.blocks.push(BlobBlock {
            entries,
            raw_len,
            compressed,
        });
    }

    pub(super) fn get(&self, hash: &BlobHash) -> EngineResult<Option<Vec<u8>>> {
        let Some(&loc) = self.loc.get(hash) else {
            return Ok(None);
        };
        let end = loc
            .offset
            .checked_add(loc.raw_len as usize)
            .ok_or(EngineError::CapacityOverflow("blob slice end"))?;
        let data = if loc.block_idx == TAIL_BLOCK_IDX {
            self.tail_raw
                .get(loc.offset..end)
                .ok_or_else(|| EngineError::Codec("blob tail slice out of bounds".into()))?
                .to_vec()
        } else {
            let block = self
                .blocks
                .get(loc.block_idx)
                .ok_or_else(|| EngineError::Codec("blob block index out of bounds".into()))?;
            let raw = decompress_frame(&block.compressed)
                .map_err(|e| EngineError::Codec(e.to_string()))?;
            if raw.len() != block.raw_len {
                return Err(EngineError::Codec("blob block length mismatch".into()));
            }
            raw.get(loc.offset..end)
                .ok_or_else(|| EngineError::Codec("blob block slice out of bounds".into()))?
                .to_vec()
        };
        if BlobHash::compute(&data) != *hash {
            return Err(EngineError::Codec("blob blake3 mismatch".into()));
        }
        Ok(Some(data))
    }

    pub(super) fn rebuild_without(&self, remove_set: &BTreeSet<BlobHash>) -> EngineResult<Self> {
        let mut next = Self::new();
        for block in &self.blocks {
            let any_keep = block.entries.iter().any(|(h, _)| !remove_set.contains(h));
            if !any_keep {
                continue;
            }
            let raw = decompress_frame(&block.compressed)
                .map_err(|e| EngineError::Codec(e.to_string()))?;
            let mut cursor = 0usize;
            for &(h, len) in &block.entries {
                let end = cursor.saturating_add(len as usize);
                if !remove_set.contains(&h) {
                    let slice = raw
                        .get(cursor..end)
                        .ok_or_else(|| EngineError::Codec("blob sweep slice oob".into()))?;
                    let _ = next.put(slice)?;
                }
                cursor = end;
            }
        }
        let mut cursor = 0usize;
        for &(h, len) in &self.tail_entries {
            let end = cursor.saturating_add(len as usize);
            if !remove_set.contains(&h) {
                let slice = self
                    .tail_raw
                    .get(cursor..end)
                    .ok_or_else(|| EngineError::Codec("blob sweep tail oob".into()))?;
                let _ = next.put(slice)?;
            }
            cursor = end;
        }
        Ok(next)
    }

    pub(super) fn write_v2(&self, w: &mut BinaryWriter) -> EngineResult<()> {
        let tail_comp =
            (!self.tail_entries.is_empty()).then(|| compress_frame_high(&self.tail_raw));
        let block_count = self
            .blocks
            .len()
            .saturating_add(usize::from(tail_comp.is_some()));
        w.write_len(block_count)?;
        for block in &self.blocks {
            write_block_v2(w, &block.entries, block.raw_len, &block.compressed)?;
        }
        if let Some(comp) = tail_comp {
            write_block_v2(w, &self.tail_entries, self.tail_raw.len(), &comp)?;
        }
        Ok(())
    }

    pub(super) fn read_v2(r: &mut BinaryReader<'_>) -> EngineResult<Self> {
        let block_count = r.read_len(1)?;
        let mut pack = Self::new();
        for bidx in 0..block_count {
            let raw_len = r.read_len(0)?;
            let entry_count = r.read_len(1)?;
            let mut entries = Vec::with_capacity(entry_count);
            let mut cursor = 0usize;
            for _ in 0..entry_count {
                let hash = BlobHash(r.read_fixed32()?);
                let len = r.read_u32()?;
                entries.push((hash, len));
                pack.loc.insert(
                    hash,
                    BlobLoc {
                        block_idx: bidx,
                        offset: cursor,
                        raw_len: len,
                    },
                );
                cursor = cursor
                    .checked_add(len as usize)
                    .ok_or(EngineError::CapacityOverflow("blob block cursor"))?;
            }
            if cursor != raw_len {
                return Err(EngineError::Codec("blob v2 block raw_len mismatch".into()));
            }
            let compressed = r.read_bytes()?;
            pack.total_raw = pack.total_raw.saturating_add(raw_len);
            pack.sealed_packed = pack.sealed_packed.saturating_add(compressed.len());
            pack.blocks.push(BlobBlock {
                entries,
                raw_len,
                compressed,
            });
        }
        Ok(pack)
    }

    pub(super) fn from_v1_pack(legacy: &BlobPack) -> EngineResult<Self> {
        let mut out = Self::new();
        for hash in legacy.hashes() {
            if let Some(raw) = legacy.get(hash)? {
                let _ = out.put(&raw)?;
            }
        }
        Ok(out)
    }
}

fn write_block_v2(
    w: &mut BinaryWriter,
    entries: &[(BlobHash, u32)],
    raw_len: usize,
    compressed: &[u8],
) -> EngineResult<()> {
    w.write_len(raw_len)?;
    w.write_len(entries.len())?;
    for &(hash, len) in entries {
        w.write_fixed32(hash.as_bytes());
        w.write_u32(len);
    }
    w.write_bytes(compressed)?;
    Ok(())
}
