use std::collections::BTreeMap;

use norma_core::compact_codec::{compress_frame, decompress_frame};

use crate::error::{EngineError, EngineResult};
use crate::format::{RECORD_ALIGN, pad_to_align, read_array32, read_u32_le};

const HEADER_LEN: usize = 16;
const INDEX_ENTRY_LEN: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobHash(pub [u8; 32]);

impl BlobHash {
    pub fn compute(payload: &[u8]) -> Self {
        Self(*blake3::hash(payload).as_bytes())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlobEntry {
    raw_len: u32,
    compressed: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlobPack {
    entries: BTreeMap<BlobHash, BlobEntry>,
}

impl BlobPack {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub fn put(&mut self, payload: &[u8]) -> EngineResult<BlobHash> {
        let hash = BlobHash::compute(payload);
        if self.entries.contains_key(&hash) {
            return Ok(hash);
        }
        let raw_len = u32::try_from(payload.len())
            .map_err(|_| EngineError::Codec("blob payload exceeds u32 length".to_string()))?;
        let compressed = compress_frame(payload);
        self.entries.insert(
            hash,
            BlobEntry {
                raw_len,
                compressed,
            },
        );
        Ok(hash)
    }

    pub fn get(&self, hash: &BlobHash) -> EngineResult<Option<Vec<u8>>> {
        let Some(entry) = self.entries.get(hash) else {
            return Ok(None);
        };
        let raw = decompress_frame(&entry.compressed)
            .map_err(|err| EngineError::Codec(err.to_string()))?;
        if raw.len() != entry.raw_len as usize {
            return Err(EngineError::Codec("blob raw length mismatch".to_string()));
        }
        if blake3::hash(&raw).as_bytes() != &hash.0 {
            return Err(EngineError::Codec("blob blake3 mismatch".to_string()));
        }
        Ok(Some(raw.into_owned()))
    }

    pub fn contains(&self, hash: &BlobHash) -> bool {
        self.entries.contains_key(hash)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_raw_bytes(&self) -> usize {
        self.entries.values().fold(0usize, |acc, entry| {
            acc.saturating_add(entry.raw_len as usize)
        })
    }

    pub fn total_packed_bytes(&self) -> usize {
        self.entries.values().fold(0usize, |acc, entry| {
            acc.saturating_add(entry.compressed.len())
        })
    }

    pub fn hashes(&self) -> impl Iterator<Item = &BlobHash> {
        self.entries.keys()
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let blob_count = u32::try_from(self.entries.len())
            .map_err(|_| EngineError::Codec("blob count exceeds u32".to_string()))?;
        let total_raw = self.entries.values().try_fold(0usize, |acc, entry| {
            acc.checked_add(entry.raw_len as usize)
                .ok_or_else(|| EngineError::Codec("blob raw stream size overflow".to_string()))
        })?;
        let mut raw_stream = Vec::with_capacity(total_raw);
        for (hash, entry) in &self.entries {
            let raw = decompress_frame(&entry.compressed)
                .map_err(|err| EngineError::Codec(err.to_string()))?;
            if raw.len() != entry.raw_len as usize {
                return Err(EngineError::Codec("blob raw length mismatch".to_string()));
            }
            if blake3::hash(&raw).as_bytes() != &hash.0 {
                return Err(EngineError::Codec("blob blake3 mismatch".to_string()));
            }
            raw_stream.extend_from_slice(&raw);
        }
        let raw_stream_len = u32::try_from(raw_stream.len())
            .map_err(|_| EngineError::Codec("blob raw stream exceeds u32".to_string()))?;
        let compressed_stream = compress_frame(&raw_stream);
        let compressed_stream_len = u32::try_from(compressed_stream.len())
            .map_err(|_| EngineError::Codec("blob compressed stream exceeds u32".to_string()))?;

        let index_bytes = self
            .entries
            .len()
            .checked_mul(INDEX_ENTRY_LEN)
            .ok_or_else(|| EngineError::Codec("blob index size overflow".to_string()))?;
        let body_len = HEADER_LEN
            .checked_add(index_bytes)
            .and_then(|v| v.checked_add(compressed_stream.len()))
            .ok_or_else(|| EngineError::Codec("blob pack encoded size overflow".to_string()))?;

        let mut out = Vec::with_capacity(body_len.saturating_add(RECORD_ALIGN));
        out.extend_from_slice(&blob_count.to_le_bytes());
        out.extend_from_slice(&raw_stream_len.to_le_bytes());
        out.extend_from_slice(&compressed_stream_len.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());

        for (hash, entry) in &self.entries {
            out.extend_from_slice(&hash.0);
            out.extend_from_slice(&entry.raw_len.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }

        out.extend_from_slice(&compressed_stream);
        pad_to_align(&mut out, RECORD_ALIGN)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < HEADER_LEN {
            return Err(EngineError::TruncatedInput {
                expected: HEADER_LEN,
                actual: bytes.len(),
            });
        }

        let blob_count = read_u32_le(bytes, 0)? as usize;
        let raw_stream_len = read_u32_le(bytes, 4)? as usize;
        let compressed_stream_len = read_u32_le(bytes, 8)? as usize;
        let reserved = read_u32_le(bytes, 12)?;
        if reserved != 0 {
            return Err(EngineError::Codec(
                "blob pack non-zero reserved header".to_string(),
            ));
        }

        let index_bytes = blob_count
            .checked_mul(INDEX_ENTRY_LEN)
            .ok_or_else(|| EngineError::Codec("blob pack index overflow".to_string()))?;
        let stream_start = HEADER_LEN
            .checked_add(index_bytes)
            .ok_or_else(|| EngineError::Codec("blob pack stream offset overflow".to_string()))?;
        let stream_end = stream_start
            .checked_add(compressed_stream_len)
            .ok_or_else(|| EngineError::Codec("blob pack stream end overflow".to_string()))?;
        if stream_end > bytes.len() {
            return Err(EngineError::TruncatedInput {
                expected: stream_end,
                actual: bytes.len(),
            });
        }

        let mut index = Vec::with_capacity(blob_count);
        let mut prev_hash: Option<BlobHash> = None;
        let mut expected_raw_total: usize = 0;

        for idx in 0..blob_count {
            let entry_rel = idx
                .checked_mul(INDEX_ENTRY_LEN)
                .ok_or_else(|| EngineError::Codec("blob pack entry offset overflow".to_string()))?;
            let entry_offset = HEADER_LEN
                .checked_add(entry_rel)
                .ok_or_else(|| EngineError::Codec("blob pack entry offset overflow".to_string()))?;
            let raw_len_offset = entry_offset
                .checked_add(32)
                .ok_or_else(|| EngineError::Codec("blob pack entry offset overflow".to_string()))?;
            let reserved_offset = entry_offset
                .checked_add(36)
                .ok_or_else(|| EngineError::Codec("blob pack entry offset overflow".to_string()))?;

            let hash = BlobHash(read_array32(bytes, entry_offset)?);
            let raw_len = read_u32_le(bytes, raw_len_offset)?;
            let entry_reserved = read_u32_le(bytes, reserved_offset)?;
            if entry_reserved != 0 {
                return Err(EngineError::Codec(
                    "blob pack non-zero entry reserved".to_string(),
                ));
            }
            if prev_hash.is_some_and(|prev| hash <= prev) {
                return Err(EngineError::Codec(
                    "blob pack index not strictly canonical".to_string(),
                ));
            }
            prev_hash = Some(hash);

            expected_raw_total = expected_raw_total
                .checked_add(raw_len as usize)
                .ok_or_else(|| EngineError::Codec("blob pack raw length overflow".to_string()))?;
            index.push((hash, raw_len));
        }

        if expected_raw_total != raw_stream_len {
            return Err(EngineError::Codec(
                "blob pack raw stream length mismatch".to_string(),
            ));
        }

        let compressed_slice = bytes.get(stream_start..stream_end).ok_or_else(|| {
            EngineError::Codec("blob pack compressed stream out of bounds".to_string())
        })?;
        let raw_stream = decompress_frame(compressed_slice)
            .map_err(|err| EngineError::Codec(err.to_string()))?;
        if raw_stream.len() != raw_stream_len {
            return Err(EngineError::Codec(
                "blob pack decompressed length mismatch".to_string(),
            ));
        }

        let mut pack = Self::new();
        let mut cursor: usize = 0;

        for (expected_hash, raw_len) in index {
            let next_cursor = cursor
                .checked_add(raw_len as usize)
                .ok_or_else(|| EngineError::Codec("blob pack cursor overflow".to_string()))?;
            let slice = raw_stream
                .get(cursor..next_cursor)
                .ok_or_else(|| EngineError::Codec("blob pack slice out of bounds".to_string()))?;
            if BlobHash::compute(slice) != expected_hash {
                return Err(EngineError::Codec("blob blake3 mismatch".to_string()));
            }
            let compressed = compress_frame(slice);
            pack.entries.insert(
                expected_hash,
                BlobEntry {
                    raw_len,
                    compressed,
                },
            );
            cursor = next_cursor;
        }

        Ok(pack)
    }
}
