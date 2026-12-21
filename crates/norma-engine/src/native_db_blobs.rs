use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::blob_pack::{BlobHash, BlobPack};
use crate::epistemic::helpers::current_unix_ms;
use crate::epistemic::{EpistemicError, EpistemicResult};
use crate::error::EngineError;
use crate::fs_perm::atomic_write_0600;
use crate::ledger::codec::{BinaryReader, BinaryWriter, hex_decode_32, hex_encode};

#[path = "native_db_blobs_pack.rs"]
mod pack;

use pack::ChunkedBlobPack;

const BLOB_FILE_MAGIC: [u8; 4] = *b"NMB1";
const BLOB_FILE_VERSION_V1: u16 = 1;
const BLOB_FILE_VERSION_V2: u16 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobRecordMeta {
    pub blob_id: String,
    pub raw_len: u32,
    pub created_at_ms: i64,
    pub last_accessed_ms: i64,
    pub spaces: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobSlice {
    pub blob_id: String,
    pub offset: usize,
    pub total_len: usize,
    pub data: Vec<u8>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobSweepReport {
    pub total_before: usize,
    pub referenced_count: usize,
    pub swept_count: usize,
    pub bytes_reclaimed: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BlobStoreState {
    pack: ChunkedBlobPack,
    meta: BTreeMap<BlobHash, BlobRecordMeta>,
    dirty: bool,
    loaded: bool,
    lazy_path: Option<PathBuf>,
    cached_count: usize,
    cached_raw_bytes: usize,
    cached_packed_bytes: usize,
}

impl BlobStoreState {
    pub(crate) fn new() -> Self {
        Self {
            loaded: true,
            ..Self::default()
        }
    }

    pub(crate) fn lazy_from_path(
        path: PathBuf,
        cached_stats: Option<(usize, usize, usize)>,
    ) -> EpistemicResult<Self> {
        if let Some((cnt, raw, packed)) = cached_stats {
            return Ok(Self {
                pack: ChunkedBlobPack::new(),
                meta: BTreeMap::new(),
                dirty: false,
                loaded: cnt == 0,
                lazy_path: (cnt > 0).then_some(path),
                cached_count: cnt,
                cached_raw_bytes: raw,
                cached_packed_bytes: packed,
            });
        }
        if !path.exists() {
            return Ok(Self::new());
        }
        Ok(Self {
            pack: ChunkedBlobPack::new(),
            meta: BTreeMap::new(),
            dirty: false,
            loaded: false,
            lazy_path: Some(path),
            cached_count: 0,
            cached_raw_bytes: 0,
            cached_packed_bytes: 0,
        })
    }

    pub(crate) fn ensure_loaded(&mut self) -> EpistemicResult<()> {
        if self.loaded {
            return Ok(());
        }
        if let Some(path) = self.lazy_path.take() {
            let loaded = Self::load_from_path(&path)?;
            self.pack = loaded.pack;
            self.meta = loaded.meta;
            self.cached_count = self.pack.len();
            self.cached_raw_bytes = self.pack.total_raw_bytes();
            self.cached_packed_bytes = self.pack.total_packed_bytes();
        }
        self.loaded = true;
        Ok(())
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    pub(crate) fn len(&self) -> usize {
        if self.loaded {
            self.pack.len()
        } else {
            self.cached_count
        }
    }

    pub(crate) fn total_raw_bytes(&self) -> usize {
        if self.loaded {
            self.pack.total_raw_bytes()
        } else {
            self.cached_raw_bytes
        }
    }

    pub(crate) fn total_packed_bytes(&self) -> usize {
        if self.loaded {
            self.pack.total_packed_bytes()
        } else {
            self.cached_packed_bytes
        }
    }

    pub(crate) fn put_with_ts(
        &mut self,
        space_id: &str,
        payload: &[u8],
        now_ms: i64,
    ) -> EpistemicResult<(String, bool)> {
        let sp = space_id.trim();
        if sp.is_empty() {
            return Err(EpistemicError::InvalidInput(
                "space_id must not be empty for put_blob".into(),
            ));
        }
        self.ensure_loaded()?;
        let hash = self.pack.put(payload)?;
        let blob_id = format_blob_id(&hash);
        let raw_len = u32::try_from(payload.len())
            .map_err(|_| EngineError::CapacityOverflow("blob raw_len"))?;
        let mut changed = false;
        let entry = self.meta.entry(hash).or_insert_with(|| {
            changed = true;
            BlobRecordMeta {
                blob_id: blob_id.clone(),
                raw_len,
                created_at_ms: now_ms,
                last_accessed_ms: now_ms,
                spaces: BTreeSet::new(),
            }
        });
        entry.last_accessed_ms = entry.last_accessed_ms.max(now_ms);
        if entry.spaces.insert(sp.to_owned()) {
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
        Ok((blob_id, changed))
    }

    pub(crate) fn get_readonly(
        &self,
        space_id: Option<&str>,
        blob_id: &str,
    ) -> Option<EpistemicResult<Option<Vec<u8>>>> {
        if !self.loaded {
            return None;
        }
        let Some(hash) = parse_blob_id(blob_id) else {
            return Some(Ok(None));
        };
        if let Some(sp) = space_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(meta) = self.meta.get(&hash)
            && !meta.spaces.contains(sp)
        {
            return None;
        }
        Some(self.pack.get(&hash).map_err(Into::into))
    }

    pub(crate) fn get(
        &mut self,
        space_id: Option<&str>,
        blob_id: &str,
    ) -> EpistemicResult<Option<Vec<u8>>> {
        self.ensure_loaded()?;
        let Some(hash) = parse_blob_id(blob_id) else {
            return Ok(None);
        };
        let Some(data) = self.pack.get(&hash)? else {
            return Ok(None);
        };
        if let Some(meta) = self.meta.get_mut(&hash) {
            meta.last_accessed_ms = current_unix_ms();
            if let Some(sp) = space_id.map(str::trim).filter(|s| !s.is_empty()) {
                meta.spaces.insert(sp.to_owned());
            }
        }
        Ok(Some(data))
    }

    pub(crate) fn slice_raw(
        blob_id: &str,
        raw: &[u8],
        offset: usize,
        max_bytes: usize,
    ) -> BlobSlice {
        let total_len = raw.len();
        let start = offset.min(total_len);
        let end = start.saturating_add(max_bytes).min(total_len);
        let data = raw.get(start..end).unwrap_or_default().to_vec();
        let truncated = end < total_len;
        BlobSlice {
            blob_id: blob_id.trim().to_owned(),
            offset: start,
            total_len,
            data,
            truncated,
        }
    }

    pub(crate) fn get_slice(
        &mut self,
        space_id: Option<&str>,
        blob_id: &str,
        offset: usize,
        max_bytes: usize,
    ) -> EpistemicResult<Option<BlobSlice>> {
        let Some(raw) = self.get(space_id, blob_id)? else {
            return Ok(None);
        };
        Ok(Some(Self::slice_raw(blob_id, &raw, offset, max_bytes)))
    }

    pub(crate) fn exists_readonly(&self, blob_id: &str) -> Option<bool> {
        if !self.loaded {
            return None;
        }
        Some(parse_blob_id(blob_id).is_some_and(|h| self.pack.contains(&h)))
    }

    pub(crate) fn exists(&mut self, blob_id: &str) -> EpistemicResult<bool> {
        self.ensure_loaded()?;
        Ok(parse_blob_id(blob_id).is_some_and(|h| self.pack.contains(&h)))
    }

    pub(crate) fn meta_readonly(&self, blob_id: &str) -> Option<Option<BlobRecordMeta>> {
        if !self.loaded {
            return None;
        }
        Some(parse_blob_id(blob_id).and_then(|hash| self.meta.get(&hash).cloned()))
    }

    pub(crate) fn meta(&mut self, blob_id: &str) -> EpistemicResult<Option<BlobRecordMeta>> {
        self.ensure_loaded()?;
        Ok(parse_blob_id(blob_id).and_then(|hash| self.meta.get(&hash).cloned()))
    }

    pub(crate) fn remove_ids(&mut self, removed_ids: &[String]) -> EpistemicResult<(usize, usize)> {
        if removed_ids.is_empty() {
            return Ok((0, 0));
        }
        self.ensure_loaded()?;
        let remove_set: BTreeSet<BlobHash> = removed_ids
            .iter()
            .filter_map(|id| parse_blob_id(id))
            .collect();
        if remove_set.is_empty() {
            return Ok((0, 0));
        }
        let mut swept_count = 0usize;
        let mut bytes_reclaimed = 0usize;
        for hash in &remove_set {
            if self.pack.contains(hash) {
                swept_count = swept_count.saturating_add(1);
                if let Some(m) = self.meta.remove(hash) {
                    bytes_reclaimed = bytes_reclaimed.saturating_add(m.raw_len as usize);
                }
            }
        }
        if swept_count > 0 {
            self.pack = self.pack.rebuild_without(&remove_set)?;
            self.dirty = true;
        }
        Ok((swept_count, bytes_reclaimed))
    }

    pub(crate) fn collect_unreferenced_ids(
        &mut self,
        referenced: &BTreeSet<String>,
    ) -> EpistemicResult<Vec<String>> {
        self.ensure_loaded()?;
        Ok(self
            .pack
            .hashes()
            .map(format_blob_id)
            .filter(|id| !referenced.contains(id))
            .collect())
    }

    pub(crate) fn encode(&self) -> EpistemicResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(self.pack.total_packed_bytes().saturating_add(256));
        self.pack.write_v2(&mut w)?;
        w.write_len(self.meta.len())?;
        for (hash, m) in &self.meta {
            w.write_fixed32(hash.as_bytes());
            w.write_u32(m.raw_len);
            w.write_i64(m.created_at_ms);
            w.write_i64(m.last_accessed_ms);
            w.write_len(m.spaces.len())?;
            for sp in &m.spaces {
                w.write_str(sp)?;
            }
        }
        let body = w.into_bytes();
        let checksum = *blake3::hash(&body).as_bytes();
        let mut out = Vec::with_capacity(4 + 2 + body.len() + 32);
        out.extend_from_slice(&BLOB_FILE_MAGIC);
        out.extend_from_slice(&BLOB_FILE_VERSION_V2.to_le_bytes());
        out.extend_from_slice(&body);
        out.extend_from_slice(&checksum);
        Ok(out)
    }

    pub(crate) fn decode(bytes: &[u8]) -> EpistemicResult<Self> {
        if bytes.len() < 38 {
            return Err(EngineError::TruncatedInput {
                expected: 38,
                actual: bytes.len(),
            }
            .into());
        }
        let magic: [u8; 4] = bytes
            .get(0..4)
            .ok_or_else(|| EngineError::Codec("truncated blob file magic".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid blob file magic".into()))?;
        if magic != BLOB_FILE_MAGIC {
            return Err(EngineError::InvalidMagic(magic).into());
        }
        let ver_slice: [u8; 2] = bytes
            .get(4..6)
            .ok_or_else(|| EngineError::Codec("truncated blob file version".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid blob file version".into()))?;
        let version = u16::from_le_bytes(ver_slice);
        if version != BLOB_FILE_VERSION_V1 && version != BLOB_FILE_VERSION_V2 {
            return Err(EngineError::UnsupportedVersion(version).into());
        }
        let body_end = bytes
            .len()
            .checked_sub(32)
            .ok_or_else(|| EngineError::Codec("truncated blob file checksum".into()))?;
        let body = bytes
            .get(6..body_end)
            .ok_or_else(|| EngineError::Codec("invalid blob file body".into()))?;
        let expected_hash: [u8; 32] = bytes
            .get(body_end..)
            .ok_or_else(|| EngineError::Codec("invalid blob file checksum".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid blob file checksum".into()))?;
        if blake3::hash(body).as_bytes() != &expected_hash {
            return Err(EngineError::CorruptChecksum { page_id: 0 }.into());
        }

        let mut r = BinaryReader::new(body);
        let pack = if version == BLOB_FILE_VERSION_V2 {
            ChunkedBlobPack::read_v2(&mut r)?
        } else {
            let pack_bytes = r.read_bytes()?;
            let legacy = BlobPack::decode(&pack_bytes)?;
            ChunkedBlobPack::from_v1_pack(&legacy)?
        };
        let meta_count = r.read_len(32)?;
        let mut meta = BTreeMap::new();
        for _ in 0..meta_count {
            let hash = BlobHash(r.read_fixed32()?);
            let raw_len = r.read_u32()?;
            let created_at_ms = r.read_i64()?;
            let last_accessed_ms = r.read_i64()?;
            let sp_count = r.read_len(1)?;
            let mut spaces = BTreeSet::new();
            for _ in 0..sp_count {
                spaces.insert(r.read_str()?);
            }
            if pack.contains(&hash) {
                meta.insert(
                    hash,
                    BlobRecordMeta {
                        blob_id: format_blob_id(&hash),
                        raw_len,
                        created_at_ms,
                        last_accessed_ms,
                        spaces,
                    },
                );
            }
        }
        r.finish()?;
        let cached_count = pack.len();
        let cached_raw_bytes = pack.total_raw_bytes();
        let cached_packed_bytes = pack.total_packed_bytes();
        Ok(Self {
            pack,
            meta,
            dirty: false,
            loaded: true,
            lazy_path: None,
            cached_count,
            cached_raw_bytes,
            cached_packed_bytes,
        })
    }

    pub(crate) fn save_atomic(&self, path: &Path) -> EpistemicResult<u64> {
        let encoded = self.encode()?;
        atomic_write_0600(path, &encoded)?;
        Ok(encoded.len() as u64)
    }

    pub(crate) fn load_from_path(path: &Path) -> EpistemicResult<Self> {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(err) => return Err(err.into()),
        };
        if bytes.is_empty() {
            return Ok(Self::new());
        }
        Self::decode(&bytes)
    }
}

pub(crate) fn format_blob_id(hash: &BlobHash) -> String {
    hex_encode(hash.as_bytes())
}

pub(crate) fn parse_blob_id(blob_id: &str) -> Option<BlobHash> {
    let trimmed = blob_id.trim();
    let stripped = trimmed.strip_prefix("@blob:").unwrap_or(trimmed);
    hex_decode_32(stripped).ok().map(BlobHash)
}
