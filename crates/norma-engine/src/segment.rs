use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::ops::Deref;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use norma_core::compact_codec::{compress_frame, decompress_frame};
use norma_sys::mmap_ro::{MmapAdvice, SealedMmapRo};
use norma_sys::uring::{IoUringPool, ReadReq};

use crate::error::{EngineError, EngineResult};
use crate::format::{
    PAGE_SIZE, align_up, pad_to_align, read_array32, read_u16_le, read_u32_le, read_u64_le,
};
use crate::fs_perm::{atomic_write_file_0600_opts, pread_exact};

pub const SEGMENT_MAGIC: [u8; 4] = *b"NMGS";
pub const SEGMENT_VERSION_V1: u16 = 1;
pub const SEGMENT_VERSION_V2: u16 = 2;
pub const SEGMENT_VERSION: u16 = SEGMENT_VERSION_V2;
pub const NMGS_FLAG_ALIGN64: u16 = 1 << 0;
pub const SEGMENT_HEADER_SIZE: usize = 128;
const HEADER_HASHED_LEN: usize = 96;
const DIR_RECORD_SIZE: usize = 64;
const INLINE_DIR_CAPACITY: usize = PAGE_SIZE - SEGMENT_HEADER_SIZE;
const MAX_SPACE_ID_LEN: usize = 1024;
const PAGE_U64: u64 = PAGE_SIZE as u64;

fn to_u32(v: usize) -> EngineResult<u32> {
    u32::try_from(v).map_err(|_| EngineError::CapacityOverflow("u32"))
}

fn to_u64(v: usize) -> EngineResult<u64> {
    u64::try_from(v).map_err(|_| EngineError::CapacityOverflow("u64"))
}

fn add_usize(a: usize, b: usize) -> EngineResult<usize> {
    a.checked_add(b)
        .ok_or(EngineError::CapacityOverflow("add_usize"))
}

fn trunc_u64(expected: u64, actual: u64) -> EngineError {
    EngineError::TruncatedInput {
        expected: usize::try_from(expected).unwrap_or(usize::MAX),
        actual: usize::try_from(actual).unwrap_or(usize::MAX),
    }
}

fn unaligned(offset: u64) -> EngineError {
    EngineError::UnalignedOffset {
        offset: usize::try_from(offset).unwrap_or(usize::MAX),
        align: PAGE_SIZE,
    }
}

fn slice_range(bytes: &[u8], start: usize, end: usize) -> EngineResult<&[u8]> {
    bytes
        .get(start..end)
        .ok_or_else(|| trunc_u64(end as u64, bytes.len() as u64))
}

pub fn space_id_hash(space_id: &str) -> u64 {
    let b = *blake3::hash(space_id.as_bytes()).as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

pub fn compute_spaces_merkle_root<'a, I>(spaces: I) -> [u8; 32]
where
    I: IntoIterator<Item = (&'a str, &'a [u8])>,
{
    let mut leaves: Vec<(&str, &[u8])> = spaces.into_iter().collect();
    if leaves.is_empty() {
        return *blake3::hash(b"NMGS_EMPTY_V1").as_bytes();
    }
    leaves.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut level: Vec<[u8; 32]> = Vec::with_capacity(leaves.len());
    for (id, p) in leaves {
        let mut h = blake3::Hasher::new();
        h.update(b"NMGS_LEAF_V1")
            .update(&(id.len() as u64).to_le_bytes());
        h.update(id.as_bytes())
            .update(&(p.len() as u64).to_le_bytes());
        h.update(blake3::hash(p).as_bytes());
        level.push(*h.finalize().as_bytes());
    }
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            if let Some(&left) = pair.first() {
                let right = pair.get(1).copied().unwrap_or(left);
                next.push(
                    *blake3::Hasher::new()
                        .update(b"NMGS_NODE_V1")
                        .update(&left)
                        .update(&right)
                        .finalize()
                        .as_bytes(),
                );
            }
        }
        level = next;
    }
    level.first().copied().unwrap_or([0u8; 32])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nmg1SegmentHeader {
    pub version: u16,
    pub flags: u16,
    pub space_count: u32,
    pub page_count: u32,
    pub checkpoint_seq: u64,
    pub dir_byte_len: u64,
    pub merkle_root: [u8; 32],
    pub dir_blake3: [u8; 32],
    pub header_blake3: [u8; 32],
}

impl Nmg1SegmentHeader {
    pub fn encode(&mut self) -> [u8; SEGMENT_HEADER_SIZE] {
        let mut buf = Vec::with_capacity(SEGMENT_HEADER_SIZE);
        buf.extend_from_slice(&SEGMENT_MAGIC);
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.extend_from_slice(&self.flags.to_le_bytes());
        buf.extend_from_slice(&self.space_count.to_le_bytes());
        buf.extend_from_slice(&self.page_count.to_le_bytes());
        buf.extend_from_slice(&self.checkpoint_seq.to_le_bytes());
        buf.extend_from_slice(&self.dir_byte_len.to_le_bytes());
        buf.extend_from_slice(&self.merkle_root);
        buf.extend_from_slice(&self.dir_blake3);
        self.header_blake3 = *blake3::hash(&buf).as_bytes();
        buf.extend_from_slice(&self.header_blake3);
        buf.try_into().unwrap_or([0u8; SEGMENT_HEADER_SIZE])
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        let hdr = slice_range(bytes, 0, SEGMENT_HEADER_SIZE)?;
        let magic = read_u32_le(hdr, 0)?.to_le_bytes();
        if magic != SEGMENT_MAGIC {
            return Err(EngineError::InvalidMagic(magic));
        }
        let version = read_u16_le(hdr, 4)?;
        if version != SEGMENT_VERSION_V1 && version != SEGMENT_VERSION_V2 {
            return Err(EngineError::UnsupportedVersion(version));
        }
        let header_blake3 = read_array32(hdr, HEADER_HASHED_LEN)?;
        if blake3::hash(slice_range(hdr, 0, HEADER_HASHED_LEN)?).as_bytes() != &header_blake3 {
            return Err(EngineError::CorruptChecksum { page_id: 0 });
        }
        Ok(Self {
            version,
            flags: read_u16_le(hdr, 6)?,
            space_count: read_u32_le(hdr, 8)?,
            page_count: read_u32_le(hdr, 12)?,
            checkpoint_seq: read_u64_le(hdr, 16)?,
            dir_byte_len: read_u64_le(hdr, 24)?,
            merkle_root: read_array32(hdr, 32)?,
            dir_blake3: read_array32(hdr, 64)?,
            header_blake3,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceDirEntry {
    pub space_id_hash: u64,
    pub space_id: String,
    pub section_offset: u64,
    pub section_len: u32,
    pub raw_len: u32,
    pub blake3_checksum: [u8; 32],
}

#[derive(Clone, Debug, Default)]
pub struct Nmg1SegmentWriter {
    checkpoint_seq: u64,
    spaces: BTreeMap<String, Vec<u8>>,
}

impl Nmg1SegmentWriter {
    pub fn new(checkpoint_seq: u64) -> Self {
        Self {
            checkpoint_seq,
            spaces: BTreeMap::new(),
        }
    }

    pub fn put_space(&mut self, space_id: &str, payload: &[u8]) -> EngineResult<()> {
        self.put_space_owned(space_id, payload.to_vec())
    }

    pub fn put_space_owned(&mut self, space_id: &str, payload: Vec<u8>) -> EngineResult<()> {
        if space_id.is_empty() || space_id.len() > MAX_SPACE_ID_LEN {
            return Err(EngineError::Codec("invalid space_id length".into()));
        }
        let _ = to_u32(payload.len())?;
        self.spaces.insert(space_id.to_owned(), payload);
        Ok(())
    }

    pub fn remove_space(&mut self, space_id: &str) -> bool {
        self.spaces.remove(space_id).is_some()
    }

    pub fn space_count(&self) -> usize {
        self.spaces.len()
    }

    pub fn merkle_root(&self) -> [u8; 32] {
        compute_spaces_merkle_root(self.spaces.iter().map(|(k, v)| (k.as_str(), v.as_slice())))
    }

    pub fn encode_to_bytes(&self) -> EngineResult<(Vec<u8>, Nmg1SegmentHeader)> {
        let mut ordered: Vec<(u64, &str, &[u8])> = self
            .spaces
            .iter()
            .map(|(k, v)| (space_id_hash(k), k.as_str(), v.as_slice()))
            .collect();
        ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

        let rec_len = ordered
            .len()
            .checked_mul(DIR_RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("dir_records"))?;
        let names_bytes: usize = ordered.iter().map(|(_, sid, _)| sid.len()).sum();
        let dir_byte_len = add_usize(rec_len, names_bytes)?;
        let data_start = align_up(add_usize(SEGMENT_HEADER_SIZE, dir_byte_len)?, PAGE_SIZE)?;

        let mut dir_bytes = Vec::with_capacity(dir_byte_len);
        let mut names_pool = Vec::with_capacity(names_bytes);
        let mut sections = Vec::new();
        let mut cursor = data_start;

        for &(id_hash, sid, raw) in &ordered {
            let compressed = compress_frame(raw);
            let padded = align_up(compressed.len(), PAGE_SIZE)?.max(PAGE_SIZE);
            dir_bytes.extend_from_slice(&id_hash.to_le_bytes());
            dir_bytes.extend_from_slice(&to_u64(cursor)?.to_le_bytes());
            dir_bytes.extend_from_slice(&to_u32(compressed.len())?.to_le_bytes());
            dir_bytes.extend_from_slice(&to_u32(raw.len())?.to_le_bytes());
            dir_bytes.extend_from_slice(&to_u32(names_pool.len())?.to_le_bytes());
            dir_bytes.extend_from_slice(&to_u32(sid.len())?.to_le_bytes());
            dir_bytes.extend_from_slice(blake3::hash(&compressed).as_bytes());
            names_pool.extend_from_slice(sid.as_bytes());
            let target = add_usize(sections.len(), padded)?;
            sections.extend_from_slice(&compressed);
            sections.resize(target, 0);
            cursor = add_usize(cursor, padded)?;
        }
        dir_bytes.extend_from_slice(&names_pool);

        let mut header = Nmg1SegmentHeader {
            version: SEGMENT_VERSION_V2,
            flags: NMGS_FLAG_ALIGN64,
            space_count: to_u32(ordered.len())?,
            page_count: to_u32(cursor / PAGE_SIZE)?,
            checkpoint_seq: self.checkpoint_seq,
            dir_byte_len: to_u64(dir_byte_len)?,
            merkle_root: self.merkle_root(),
            dir_blake3: *blake3::hash(&dir_bytes).as_bytes(),
            header_blake3: [0u8; 32],
        };
        let header_bytes = header.encode();

        let mut out = Vec::new();
        out.try_reserve_exact(cursor)
            .map_err(|_| EngineError::CapacityOverflow("segment buffer"))?;
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&dir_bytes);
        pad_to_align(&mut out, PAGE_SIZE)?;
        out.extend_from_slice(&sections);
        Ok((out, header))
    }

    pub fn write_to_path(&self, path: &Path) -> EngineResult<Nmg1SegmentHeader> {
        self.write_to_path_opts(path, true)
    }

    pub fn write_to_path_opts(&self, path: &Path, sync: bool) -> EngineResult<Nmg1SegmentHeader> {
        use std::io::{Seek, SeekFrom, Write};

        let mut ordered: Vec<(u64, &str, &[u8])> = self
            .spaces
            .iter()
            .map(|(k, v)| (space_id_hash(k), k.as_str(), v.as_slice()))
            .collect();
        ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

        let rec_len = ordered
            .len()
            .checked_mul(DIR_RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("dir_records"))?;
        let names_bytes: usize = ordered.iter().map(|(_, sid, _)| sid.len()).sum();
        let dir_byte_len = add_usize(rec_len, names_bytes)?;
        let data_start = align_up(add_usize(SEGMENT_HEADER_SIZE, dir_byte_len)?, PAGE_SIZE)?;
        let merkle_root = self.merkle_root();

        atomic_write_file_0600_opts(path, sync, |file| {
            let zero_page = [0u8; PAGE_SIZE];
            file.seek(SeekFrom::Start(data_start as u64))?;
            let mut dir_bytes = Vec::with_capacity(dir_byte_len);
            let mut names_pool = Vec::with_capacity(names_bytes);
            let mut cursor = data_start;

            for &(id_hash, sid, raw) in &ordered {
                let compressed = compress_frame(raw);
                let padded = align_up(compressed.len(), PAGE_SIZE)?.max(PAGE_SIZE);
                dir_bytes.extend_from_slice(&id_hash.to_le_bytes());
                dir_bytes.extend_from_slice(&to_u64(cursor)?.to_le_bytes());
                dir_bytes.extend_from_slice(&to_u32(compressed.len())?.to_le_bytes());
                dir_bytes.extend_from_slice(&to_u32(raw.len())?.to_le_bytes());
                dir_bytes.extend_from_slice(&to_u32(names_pool.len())?.to_le_bytes());
                dir_bytes.extend_from_slice(&to_u32(sid.len())?.to_le_bytes());
                dir_bytes.extend_from_slice(blake3::hash(&compressed).as_bytes());
                names_pool.extend_from_slice(sid.as_bytes());
                file.write_all(&compressed)?;
                let pad_rem = padded.saturating_sub(compressed.len());
                if let Some(pad) = zero_page.get(..pad_rem)
                    && !pad.is_empty()
                {
                    file.write_all(pad)?;
                }
                cursor = add_usize(cursor, padded)?;
            }
            dir_bytes.extend_from_slice(&names_pool);

            let mut header = Nmg1SegmentHeader {
                version: SEGMENT_VERSION_V2,
                flags: NMGS_FLAG_ALIGN64,
                space_count: to_u32(ordered.len())?,
                page_count: to_u32(cursor / PAGE_SIZE)?,
                checkpoint_seq: self.checkpoint_seq,
                dir_byte_len: to_u64(dir_byte_len)?,
                merkle_root,
                dir_blake3: *blake3::hash(&dir_bytes).as_bytes(),
                header_blake3: [0u8; 32],
            };
            let header_bytes = header.encode();
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header_bytes)?;
            file.write_all(&dir_bytes)?;
            let hdr_pad = data_start.saturating_sub(SEGMENT_HEADER_SIZE + dir_bytes.len());
            if let Some(pad) = zero_page.get(..hdr_pad)
                && !pad.is_empty()
            {
                file.write_all(pad)?;
            }
            Ok(header)
        })
    }
}

pub struct Nmg1SegmentReader {
    file: File,
    file_len: u64,
    data_start: u64,
    header: Nmg1SegmentHeader,
    dir: Vec<u8>,
    mmap: Option<SealedMmapRo>,
    uring: Mutex<IoUringPool>,
    bytes_read: AtomicU64,
}

fn mmap_enabled() -> bool {
    std::env::var_os("NORMA_MMAP").as_deref() != Some(OsStr::new("0"))
}

impl Nmg1SegmentReader {
    pub fn open(path: &Path) -> EngineResult<Self> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len < PAGE_U64 {
            return Err(trunc_u64(PAGE_U64, file_len));
        }
        if !file_len.is_multiple_of(PAGE_U64) {
            return Err(unaligned(file_len));
        }
        let mut page0 = [0u8; PAGE_SIZE];
        pread_exact(&file, &mut page0, 0)?;
        let mut total_read = PAGE_U64;

        let header = Nmg1SegmentHeader::decode(&page0)?;
        let expected_len = u64::from(header.page_count).saturating_mul(PAGE_U64);
        if expected_len != file_len {
            return Err(trunc_u64(expected_len, file_len));
        }
        let dir_len = usize::try_from(header.dir_byte_len)
            .map_err(|_| EngineError::CapacityOverflow("dir_len"))?;
        let hdr_dir = add_usize(SEGMENT_HEADER_SIZE, dir_len)?;
        let data_start = to_u64(align_up(hdr_dir, PAGE_SIZE)?)?;
        if data_start > file_len {
            return Err(trunc_u64(data_start, file_len));
        }
        if (header.space_count as usize).saturating_mul(DIR_RECORD_SIZE) > dir_len {
            return Err(EngineError::Codec("directory shorter than records".into()));
        }

        let mut dir = Vec::with_capacity(dir_len);
        let inline_end = hdr_dir.min(PAGE_SIZE);
        dir.extend_from_slice(slice_range(&page0, SEGMENT_HEADER_SIZE, inline_end)?);
        if dir_len > INLINE_DIR_CAPACITY {
            dir.resize(dir_len, 0);
            if let Some(tail) = dir.get_mut(INLINE_DIR_CAPACITY..dir_len) {
                pread_exact(&file, tail, PAGE_U64)?;
                total_read = total_read.saturating_add(to_u64(tail.len())?);
            }
        }
        if blake3::hash(&dir).as_bytes() != &header.dir_blake3 {
            return Err(EngineError::CorruptChecksum { page_id: 0 });
        }
        let mmap = if mmap_enabled() {
            SealedMmapRo::open(path, MmapAdvice::Random).ok()
        } else {
            None
        };
        let uring = IoUringPool::new(64, false);
        Ok(Self {
            file,
            file_len,
            data_start,
            header,
            dir,
            mmap,
            uring: Mutex::new(uring),
            bytes_read: AtomicU64::new(total_read),
        })
    }

    pub fn header(&self) -> &Nmg1SegmentHeader {
        &self.header
    }

    pub fn space_count(&self) -> usize {
        self.header.space_count as usize
    }

    pub fn merkle_root(&self) -> [u8; 32] {
        self.header.merkle_root
    }

    pub fn checkpoint_seq(&self) -> u64 {
        self.header.checkpoint_seq
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }

    pub fn lookup_space(&self, space_id: &str) -> EngineResult<Option<SpaceDirEntry>> {
        let (target_hash, target_bytes) = (space_id_hash(space_id), space_id.as_bytes());
        let (mut lo, mut hi) = (0usize, self.space_count());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (rec_hash, rec_name) = self.read_record_key(mid)?;
            match rec_hash
                .cmp(&target_hash)
                .then_with(|| rec_name.cmp(target_bytes))
            {
                CmpOrdering::Equal => return Ok(Some(self.decode_record(mid)?)),
                CmpOrdering::Less => lo = mid + 1,
                CmpOrdering::Greater => hi = mid,
            }
        }
        Ok(None)
    }

    pub fn list_spaces(&self) -> EngineResult<Vec<SpaceDirEntry>> {
        (0..self.space_count())
            .map(|idx| self.decode_record(idx))
            .collect()
    }

    pub fn read_space(&self, space_id: &str) -> EngineResult<Option<Vec<u8>>> {
        self.lookup_space(space_id)?
            .map(|entry| self.read_entry_payload(&entry))
            .transpose()
    }

    pub fn read_spaces_batch(&self, space_ids: &[&str]) -> EngineResult<Vec<Option<Vec<u8>>>> {
        let mut entries = Vec::with_capacity(space_ids.len());
        let mut to_fetch = Vec::new();
        for (idx, sid) in space_ids.iter().enumerate() {
            if let Some(entry) = self.lookup_space(sid)? {
                to_fetch.push((idx, entry));
                entries.push(None);
            } else {
                entries.push(None);
            }
        }
        if to_fetch.is_empty() {
            return Ok(entries);
        }
        let mut raw_bufs: Vec<Vec<u8>> = Vec::with_capacity(to_fetch.len());
        for (_, entry) in &to_fetch {
            if entry.section_offset < self.data_start
                || !entry.section_offset.is_multiple_of(PAGE_U64)
            {
                return Err(unaligned(entry.section_offset));
            }
            let section_end = entry
                .section_offset
                .checked_add(u64::from(entry.section_len))
                .ok_or(EngineError::CapacityOverflow("section_end"))?;
            if section_end > self.file_len {
                return Err(trunc_u64(section_end, self.file_len));
            }
            raw_bufs.push(vec![0u8; entry.section_len as usize]);
        }
        {
            let mut reqs: Vec<ReadReq<'_>> = to_fetch
                .iter()
                .zip(raw_bufs.iter_mut())
                .map(|((_, e), buf)| ReadReq {
                    offset: e.section_offset,
                    buf: buf.as_mut_slice(),
                })
                .collect();
            let mut pool = self
                .uring
                .lock()
                .map_err(|_| EngineError::Codec("uring lock".into()))?;
            pool.read_batch(self.file.as_raw_fd(), &mut reqs)?;
        }
        for ((idx, entry), compressed) in to_fetch.into_iter().zip(raw_bufs) {
            self.bytes_read
                .fetch_add(u64::from(entry.section_len), Ordering::Relaxed);
            let page_id = u32::try_from(entry.section_offset / PAGE_U64).unwrap_or(u32::MAX);
            if blake3::hash(&compressed).as_bytes() != &entry.blake3_checksum {
                return Err(EngineError::CorruptChecksum { page_id });
            }
            let raw =
                decompress_frame(&compressed).map_err(|err| EngineError::Codec(err.to_string()))?;
            if raw.len() != entry.raw_len as usize {
                return Err(EngineError::Codec("space raw length mismatch".into()));
            }
            if let Some(slot) = entries.get_mut(idx) {
                *slot = Some(raw.into_owned());
            }
        }
        Ok(entries)
    }

    pub fn is_mmap_active(&self) -> bool {
        self.mmap.is_some()
    }

    pub fn is_uring_active(&self) -> bool {
        self.uring
            .lock()
            .map(|p| p.is_uring_active())
            .unwrap_or(false)
    }

    pub fn verify_all(&self) -> EngineResult<()> {
        let entries = self.list_spaces()?;
        let decoded: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|e| Ok((e.space_id.as_str(), self.read_entry_payload(e)?)))
            .collect::<EngineResult<_>>()?;
        let root = compute_spaces_merkle_root(decoded.iter().map(|(id, p)| (*id, p.as_slice())));
        if root != self.header.merkle_root {
            return Err(EngineError::CorruptChecksum { page_id: 0 });
        }
        Ok(())
    }

    fn read_entry_payload(&self, entry: &SpaceDirEntry) -> EngineResult<Vec<u8>> {
        if entry.section_offset < self.data_start || !entry.section_offset.is_multiple_of(PAGE_U64)
        {
            return Err(unaligned(entry.section_offset));
        }
        let section_end = entry
            .section_offset
            .checked_add(u64::from(entry.section_len))
            .ok_or(EngineError::CapacityOverflow("section_end"))?;
        if section_end > self.file_len {
            return Err(trunc_u64(section_end, self.file_len));
        }
        let page_id = u32::try_from(entry.section_offset / PAGE_U64).unwrap_or(u32::MAX);
        if let Some(mmap) = self.mmap.as_ref()
            && let Ok(start) = usize::try_from(entry.section_offset)
            && let Ok(end) = usize::try_from(section_end)
            && let Some(compressed) = mmap.get(start..end)
        {
            self.bytes_read
                .fetch_add(u64::from(entry.section_len), Ordering::Relaxed);
            if blake3::hash(compressed).as_bytes() != &entry.blake3_checksum {
                return Err(EngineError::CorruptChecksum { page_id });
            }
            let raw =
                decompress_frame(compressed).map_err(|err| EngineError::Codec(err.to_string()))?;
            if raw.len() != entry.raw_len as usize {
                return Err(EngineError::Codec("space raw length mismatch".into()));
            }
            return Ok(raw.into_owned());
        }
        let mut compressed = vec![0u8; entry.section_len as usize];
        let mut req = [ReadReq {
            offset: entry.section_offset,
            buf: compressed.as_mut_slice(),
        }];
        let mut pool = self
            .uring
            .lock()
            .map_err(|_| EngineError::Codec("uring lock".into()))?;
        pool.read_batch(self.file.as_raw_fd(), &mut req)?;
        drop(pool);
        self.bytes_read
            .fetch_add(u64::from(entry.section_len), Ordering::Relaxed);
        if blake3::hash(&compressed).as_bytes() != &entry.blake3_checksum {
            return Err(EngineError::CorruptChecksum { page_id });
        }
        let raw =
            decompress_frame(&compressed).map_err(|err| EngineError::Codec(err.to_string()))?;
        if raw.len() != entry.raw_len as usize {
            return Err(EngineError::Codec("space raw length mismatch".into()));
        }
        Ok(raw.into_owned())
    }

    fn read_record_key(&self, idx: usize) -> EngineResult<(u64, &[u8])> {
        let off = idx * DIR_RECORD_SIZE;
        let start = add_usize(
            self.space_count() * DIR_RECORD_SIZE,
            read_u32_le(&self.dir, off + 24)? as usize,
        )?;
        let end = add_usize(start, read_u32_le(&self.dir, off + 28)? as usize)?;
        Ok((
            read_u64_le(&self.dir, off)?,
            slice_range(&self.dir, start, end)?,
        ))
    }

    fn decode_record(&self, idx: usize) -> EngineResult<SpaceDirEntry> {
        let off = idx * DIR_RECORD_SIZE;
        let (space_id_hash, name_bytes) = self.read_record_key(idx)?;
        Ok(SpaceDirEntry {
            space_id_hash,
            space_id: std::str::from_utf8(name_bytes)
                .map_err(|_| EngineError::InvalidUtf8)?
                .to_owned(),
            section_offset: read_u64_le(&self.dir, off + 8)?,
            section_len: read_u32_le(&self.dir, off + 16)?,
            raw_len: read_u32_le(&self.dir, off + 20)?,
            blake3_checksum: read_array32(&self.dir, off + 32)?,
        })
    }
}

pub struct Nmg1SegmentFile {
    path: PathBuf,
    reader: Nmg1SegmentReader,
}

impl Nmg1SegmentFile {
    pub fn open(path: impl AsRef<Path>) -> EngineResult<Self> {
        let path_buf = path.as_ref().to_path_buf();
        Ok(Self {
            reader: Nmg1SegmentReader::open(&path_buf)?,
            path: path_buf,
        })
    }

    pub fn write_atomic(
        path: impl AsRef<Path>,
        checkpoint_seq: u64,
        spaces: &[(&str, &[u8])],
    ) -> EngineResult<Self> {
        let mut writer = Nmg1SegmentWriter::new(checkpoint_seq);
        for &(space_id, payload) in spaces {
            writer.put_space(space_id, payload)?;
        }
        writer.write_to_path(path.as_ref())?;
        Self::open(path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn reader(&self) -> &Nmg1SegmentReader {
        &self.reader
    }
}

impl Deref for Nmg1SegmentFile {
    type Target = Nmg1SegmentReader;

    fn deref(&self) -> &Self::Target {
        &self.reader
    }
}
