use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::epistemic::EpistemicResult;
use crate::error::{EngineError, EngineResult};
use crate::fs_perm::{
    FILE_MODE_0600, atomic_write_0600, check_permissions, ensure_dir_0700, ensure_file_0600,
    sync_parent_dir,
};
use crate::ledger::codec::{BinaryReader, BinaryWriter, hex_encode};
use crate::native_db::space::SpaceSummary;
use crate::segment::Nmg1SegmentReader;

pub(crate) const SPACES_DIR_NAME: &str = "spaces";
pub(crate) const ROOT_CATALOG_SPACE_KEY: &str = "\0nmgs_root_catalog_v1";
const ROOT_CATALOG_MAGIC: [u8; 4] = *b"NMGC";
const ROOT_CATALOG_VERSION: u16 = 1;

static SPACE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatalogSpaceEntry {
    pub(crate) space_id: String,
    pub(crate) file_name: String,
    pub(crate) file_len: u32,
    pub(crate) raw_len: u32,
    pub(crate) file_blake3: [u8; 32],
    pub(crate) summary: SpaceSummary,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RootCatalog {
    pub(crate) spaces: BTreeMap<String, CatalogSpaceEntry>,
    pub(crate) frame_spaces: BTreeMap<String, String>,
    pub(crate) blob_count: usize,
    pub(crate) blob_raw_bytes: usize,
    pub(crate) blob_packed_bytes: usize,
}

impl RootCatalog {
    pub(crate) fn encode(&self) -> EpistemicResult<Vec<u8>> {
        let cap =
            self.spaces.len().saturating_mul(96) + self.frame_spaces.len().saturating_mul(48) + 64;
        let mut w = BinaryWriter::with_capacity(cap);
        w.write_len(self.blob_count)?;
        w.write_len(self.blob_raw_bytes)?;
        w.write_len(self.blob_packed_bytes)?;
        w.write_len(self.spaces.len())?;
        for entry in self.spaces.values() {
            w.write_str(&entry.space_id)?;
            w.write_str(&entry.file_name)?;
            w.write_u32(entry.file_len);
            w.write_u32(entry.raw_len);
            w.write_fixed32(&entry.file_blake3);
            w.write_u64(entry.summary.head_seq);
            w.write_len(entry.summary.atom_count)?;
            w.write_len(entry.summary.active_atom_count)?;
            w.write_u64(entry.summary.event_count);
            w.write_len(entry.summary.frame_count)?;
            w.write_i64(entry.summary.created_at_ms);
        }
        w.write_len(self.frame_spaces.len())?;
        for (fid, sid) in &self.frame_spaces {
            w.write_str(fid)?;
            w.write_str(sid)?;
        }
        let body = w.into_bytes();
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&ROOT_CATALOG_MAGIC);
        out.extend_from_slice(&ROOT_CATALOG_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub(crate) fn decode(bytes: &[u8]) -> EpistemicResult<Self> {
        if bytes.len() < 8 {
            return Err(EngineError::TruncatedInput {
                expected: 8,
                actual: bytes.len(),
            }
            .into());
        }
        let magic: [u8; 4] = bytes
            .get(0..4)
            .ok_or_else(|| EngineError::Codec("truncated catalog magic".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid catalog magic".into()))?;
        if magic != ROOT_CATALOG_MAGIC {
            return Err(EngineError::InvalidMagic(magic).into());
        }
        let ver: [u8; 2] = bytes
            .get(4..6)
            .ok_or_else(|| EngineError::Codec("truncated catalog version".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid catalog version".into()))?;
        let version = u16::from_le_bytes(ver);
        if version != ROOT_CATALOG_VERSION {
            return Err(EngineError::UnsupportedVersion(version).into());
        }
        let body = bytes.get(8..).unwrap_or_default();
        let mut r = BinaryReader::new(body);
        let blob_count = r.read_len(0)?;
        let blob_raw_bytes = r.read_len(0)?;
        let blob_packed_bytes = r.read_len(0)?;
        let sp_count = r.read_len(32)?;
        let mut spaces = BTreeMap::new();
        for _ in 0..sp_count {
            let space_id = r.read_str()?;
            let file_name = r.read_str()?;
            if file_name.is_empty()
                || file_name.contains('/')
                || file_name.contains('\\')
                || file_name.contains("..")
            {
                return Err(EngineError::Codec("invalid catalog space file name".into()).into());
            }
            let file_len = r.read_u32()?;
            let raw_len = r.read_u32()?;
            let file_blake3 = r.read_fixed32()?;
            let head_seq = r.read_u64()?;
            let atom_count = r.read_len(0)?;
            let active_atom_count = r.read_len(0)?;
            let event_count = r.read_u64()?;
            let frame_count = r.read_len(0)?;
            let created_at_ms = r.read_i64()?;
            let summary = SpaceSummary {
                space_id: space_id.clone(),
                head_seq,
                atom_count,
                active_atom_count,
                event_count,
                frame_count,
                created_at_ms,
            };
            spaces.insert(
                space_id.clone(),
                CatalogSpaceEntry {
                    space_id,
                    file_name,
                    file_len,
                    raw_len,
                    file_blake3,
                    summary,
                },
            );
        }
        let frame_count = r.read_len(2)?;
        let mut frame_spaces = BTreeMap::new();
        for _ in 0..frame_count {
            frame_spaces.insert(r.read_str()?, r.read_str()?);
        }
        r.finish()?;
        Ok(Self {
            spaces,
            frame_spaces,
            blob_count,
            blob_raw_bytes,
            blob_packed_bytes,
        })
    }

    pub(crate) fn try_load_from_segment(
        reader: &Nmg1SegmentReader,
    ) -> EpistemicResult<Option<Self>> {
        if reader.space_count() != 1 {
            return Ok(None);
        }
        let Some(raw) = reader.read_space(ROOT_CATALOG_SPACE_KEY)? else {
            return Ok(None);
        };
        if raw.get(0..4) != Some(&ROOT_CATALOG_MAGIC) {
            return Ok(None);
        }
        Ok(Some(Self::decode(&raw)?))
    }

    pub(crate) fn total_space_file_bytes(&self) -> u64 {
        self.spaces
            .values()
            .fold(0u64, |acc, e| acc.saturating_add(u64::from(e.file_len)))
    }
}

pub(crate) fn space_file_name_for_hash(
    file_blake3: &[u8; 32],
    used_names: &BTreeSet<String>,
) -> String {
    let prefix = hex_encode(file_blake3.get(..8).unwrap_or(file_blake3));
    let base = format!("{prefix}.nmgs");
    if !used_names.contains(&base) {
        return base;
    }
    let full = hex_encode(file_blake3.get(..16).unwrap_or(file_blake3));
    format!("{full}.nmgs")
}

pub(crate) fn atomic_write_space_file_opts(
    path: &Path,
    data: &[u8],
    sync: bool,
) -> EngineResult<()> {
    let tmp_path = unique_space_tmp(path)?;
    let res = (|| -> EngineResult<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(FILE_MODE_0600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(data)?;
        if sync {
            file.sync_all()?;
        }
        drop(file);
        ensure_file_0600(&tmp_path)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn unique_space_tmp(path: &Path) -> EngineResult<PathBuf> {
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid space path")
    })?;
    let seq = SPACE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    Ok(parent.join(format!(".{file_name}.{pid}.{seq}.tmp")))
}

pub(crate) fn sync_spaces_dir(spaces_dir: &Path) -> EngineResult<()> {
    sync_parent_dir(&spaces_dir.join(".sync"))
}

pub(crate) fn cleanup_orphan_space_files(spaces_dir: &Path, live_names: &BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(spaces_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if (name.ends_with(".nmgs") && !live_names.contains(name)) || name.ends_with(".tmp") {
            let _ = fs::remove_file(&path);
        }
    }
}

pub(crate) fn verify_catalog_space_files(
    data_dir: &Path,
    catalog: &RootCatalog,
    check_perms: bool,
) -> EpistemicResult<()> {
    let spaces_dir = data_dir.join(SPACES_DIR_NAME);
    if check_perms {
        check_permissions(&spaces_dir)?;
    }
    for entry in catalog.spaces.values() {
        let p = spaces_dir.join(&entry.file_name);
        if check_perms {
            check_permissions(&p)?;
        }
        let raw = fs::read(&p)?;
        if raw.len() != entry.file_len as usize {
            return Err(EngineError::Codec(format!(
                "space '{}' file length mismatch",
                entry.space_id
            ))
            .into());
        }
        if blake3::hash(&raw).as_bytes() != &entry.file_blake3 {
            return Err(EngineError::CorruptChecksum { page_id: 0 }.into());
        }
    }
    Ok(())
}

pub(crate) fn copy_catalog_space_files(
    src_dir: &Path,
    dst_dir: &Path,
    catalog: &RootCatalog,
) -> EpistemicResult<u64> {
    let src_spaces = src_dir.join(SPACES_DIR_NAME);
    let dst_spaces = dst_dir.join(SPACES_DIR_NAME);
    ensure_dir_0700(&dst_spaces)?;
    let mut total = 0u64;
    for entry in catalog.spaces.values() {
        let raw = fs::read(src_spaces.join(&entry.file_name))?;
        if raw.len() != entry.file_len as usize
            || blake3::hash(&raw).as_bytes() != &entry.file_blake3
        {
            return Err(EngineError::CorruptChecksum { page_id: 0 }.into());
        }
        atomic_write_0600(&dst_spaces.join(&entry.file_name), &raw)?;
        total = total.saturating_add(raw.len() as u64);
    }
    Ok(total)
}
