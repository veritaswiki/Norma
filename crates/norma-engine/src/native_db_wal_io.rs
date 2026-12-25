use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use super::wal_recover::{recover_legacy_walf_into_ring, recover_ring_from_file};
use crate::error::{EngineError, EngineResult};
use crate::format::{read_array32, read_u16_le, read_u32_le, read_u64_le};
use crate::fs_perm::{ensure_file_0600, open_rw_file_0600, sync_parent_dir};
use crate::wal::{MAX_WAL_FRAME_PAYLOAD, WAL_MAGIC, WalFrame, WalRecovery, recover_valid_frames};

pub const WAL_RING_MAGIC: [u8; 4] = *b"WLR2";
pub const WAL_RING_VERSION: u16 = 2;
pub const WAL_RING_FILE_BYTES: u64 = 256 * 1024;
pub const WAL_RING_HEADER_SIZE: u64 = 64;
pub const WAL_RING_DATA_CAP: u64 = WAL_RING_FILE_BYTES - WAL_RING_HEADER_SIZE;
pub const WAL_RING_FRAME_HEADER_SIZE: usize = 64;
pub const WAL_RING_MIN_FILE_BYTES: u64 = 4096;
pub const WAL_RING_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const SPACE_WAL_DEFAULT_BYTES: u64 = 4 * 1024 * 1024;

const MAX_RETAINED_SCRATCH: usize = 64 * 1024;

#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingWalHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub flags: u16,
    pub ring_gen: u64,
    pub checkpointed_seq: u64,
    pub active_start_off: u64,
    pub active_len: u64,
    pub ring_capacity: u64,
    pub header_blake3_16: [u8; 16],
}

impl RingWalHeader {
    pub(super) fn new_empty_with_cap(
        ring_gen: u64,
        checkpointed_seq: u64,
        ring_capacity: u64,
    ) -> Self {
        let mut hdr = Self {
            magic: WAL_RING_MAGIC,
            version: WAL_RING_VERSION,
            flags: 0,
            ring_gen: ring_gen.max(1),
            checkpointed_seq,
            active_start_off: WAL_RING_HEADER_SIZE,
            active_len: 0,
            ring_capacity,
            header_blake3_16: [0u8; 16],
        };
        hdr.refresh_checksum();
        hdr
    }

    fn compute_checksum_prefix(buf: &[u8; 64]) -> [u8; 16] {
        let prefix = buf.get(0..48).unwrap_or(&[]);
        let full = blake3::hash(prefix);
        let mut out = [0u8; 16];
        if let Some(src) = full.as_bytes().get(0..16) {
            out.copy_from_slice(src);
        }
        out
    }

    fn refresh_checksum(&mut self) {
        let mut buf = self.encode_raw();
        let sum = Self::compute_checksum_prefix(&buf);
        self.header_blake3_16 = sum;
        if let Some(slot) = buf.get_mut(48..64) {
            slot.copy_from_slice(&sum);
        }
    }

    fn encode_raw(&self) -> [u8; 64] {
        let mut buf = [0u8; 64];
        let parts: [(usize, &[u8]); 9] = [
            (0, &self.magic),
            (4, &self.version.to_le_bytes()),
            (6, &self.flags.to_le_bytes()),
            (8, &self.ring_gen.to_le_bytes()),
            (16, &self.checkpointed_seq.to_le_bytes()),
            (24, &self.active_start_off.to_le_bytes()),
            (32, &self.active_len.to_le_bytes()),
            (40, &self.ring_capacity.to_le_bytes()),
            (48, &self.header_blake3_16),
        ];
        for (off, src) in parts {
            if let Some(dst) = buf.get_mut(off..off + src.len()) {
                dst.copy_from_slice(src);
            }
        }
        buf
    }

    pub(super) fn encode(&mut self) -> [u8; 64] {
        self.refresh_checksum();
        self.encode_raw()
    }

    pub(super) fn decode(buf: &[u8; 64]) -> Option<Self> {
        let magic_slice = buf.get(0..4)?;
        let magic = <[u8; 4]>::try_from(magic_slice).ok()?;
        if magic != WAL_RING_MAGIC {
            return None;
        }
        let version = read_u16_le(buf, 4).ok()?;
        if version != WAL_RING_VERSION {
            return None;
        }
        let flags = read_u16_le(buf, 6).ok()?;
        let ring_gen = read_u64_le(buf, 8).ok()?;
        let checkpointed_seq = read_u64_le(buf, 16).ok()?;
        let active_start_off = read_u64_le(buf, 24).ok()?;
        let active_len = read_u64_le(buf, 32).ok()?;
        let ring_capacity = read_u64_le(buf, 40).ok()?;
        let sum_slice = buf.get(48..64)?;
        let header_blake3_16 = <[u8; 16]>::try_from(sum_slice).ok()?;
        let min_cap = WAL_RING_MIN_FILE_BYTES - WAL_RING_HEADER_SIZE;
        let max_cap = WAL_RING_MAX_FILE_BYTES - WAL_RING_HEADER_SIZE;
        if ring_gen == 0 || ring_capacity < min_cap || ring_capacity > max_cap {
            return None;
        }
        let file_cap = WAL_RING_HEADER_SIZE.saturating_add(ring_capacity);
        if !(WAL_RING_HEADER_SIZE..file_cap).contains(&active_start_off) {
            return None;
        }
        if Self::compute_checksum_prefix(buf) != header_blake3_16 {
            return None;
        }
        Some(Self {
            magic,
            version,
            flags,
            ring_gen,
            checkpointed_seq,
            active_start_off,
            active_len,
            ring_capacity,
            header_blake3_16,
        })
    }
}

pub fn compute_ring_frame_hash(
    frame_kind: u16,
    flags: u16,
    ring_gen: u64,
    seq: u64,
    len: u32,
    reserved: u32,
    payload: &[u8],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&WAL_MAGIC);
    hasher.update(&frame_kind.to_le_bytes());
    hasher.update(&flags.to_le_bytes());
    hasher.update(&ring_gen.to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&len.to_le_bytes());
    hasher.update(&reserved.to_le_bytes());
    hasher.update(payload);
    *hasher.finalize().as_bytes()
}

pub fn encoded_frame_bytes(payload_len: usize) -> EngineResult<u64> {
    if payload_len > MAX_WAL_FRAME_PAYLOAD {
        return Err(EngineError::CapacityOverflow("wal frame payload"));
    }
    let _ =
        u32::try_from(payload_len).map_err(|_| EngineError::CapacityOverflow("wal frame len"))?;
    (WAL_RING_FRAME_HEADER_SIZE as u64)
        .checked_add(payload_len as u64)
        .ok_or(EngineError::CapacityOverflow("wal frame total"))
}

pub fn encoded_batch_bytes(items: &[(u16, u16, &[u8])]) -> EngineResult<u64> {
    let mut total = 0u64;
    for &(_, _, payload) in items {
        let fb = encoded_frame_bytes(payload.len())?;
        total = total
            .checked_add(fb)
            .ok_or(EngineError::CapacityOverflow("wal batch total"))?;
    }
    Ok(total)
}

pub(super) fn encode_ring_frame(
    ring_gen: u64,
    seq: u64,
    frame_kind: u16,
    flags: u16,
    payload: &[u8],
    out: &mut Vec<u8>,
) -> EngineResult<()> {
    if payload.len() > MAX_WAL_FRAME_PAYLOAD {
        return Err(EngineError::CapacityOverflow("wal frame payload"));
    }
    let len =
        u32::try_from(payload.len()).map_err(|_| EngineError::CapacityOverflow("wal frame len"))?;
    let reserved = 0u32;
    let hash = compute_ring_frame_hash(frame_kind, flags, ring_gen, seq, len, reserved, payload);
    let total = WAL_RING_FRAME_HEADER_SIZE
        .checked_add(payload.len())
        .ok_or(EngineError::CapacityOverflow("wal frame total"))?;
    out.try_reserve(total)
        .map_err(|_| EngineError::CapacityOverflow("wal frame reserve"))?;
    out.extend_from_slice(&WAL_MAGIC);
    out.extend_from_slice(&frame_kind.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&ring_gen.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&reserved.to_le_bytes());
    out.extend_from_slice(&hash);
    out.extend_from_slice(payload);
    Ok(())
}

#[cfg(unix)]
pub(super) fn pwrite_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> EngineResult<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        match file.write_at(buf, offset) {
            Ok(0) => {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "wal write_at zero").into());
            }
            Ok(n) => {
                let delta =
                    u64::try_from(n).map_err(|_| EngineError::CapacityOverflow("pwrite offset"))?;
                offset = offset
                    .checked_add(delta)
                    .ok_or(EngineError::CapacityOverflow("pwrite offset"))?;
                buf = buf
                    .get(n..)
                    .ok_or(EngineError::CapacityOverflow("pwrite slice"))?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn pwrite_all_at(file: &File, buf: &[u8], offset: u64) -> EngineResult<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.write_all(buf)?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn pread_all_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> EngineResult<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        match file.read_at(buf, offset) {
            Ok(0) => {
                return Err(EngineError::TruncatedInput {
                    expected: buf.len(),
                    actual: 0,
                });
            }
            Ok(n) => {
                let delta =
                    u64::try_from(n).map_err(|_| EngineError::CapacityOverflow("pread offset"))?;
                offset = offset
                    .checked_add(delta)
                    .ok_or(EngineError::CapacityOverflow("pread offset"))?;
                buf = buf
                    .get_mut(n..)
                    .ok_or(EngineError::CapacityOverflow("pread slice"))?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn pread_all_at(file: &File, buf: &mut [u8], offset: u64) -> EngineResult<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.read_exact(buf)?;
    Ok(())
}

pub(super) fn ring_write_bytes(
    file: &File,
    ring_start_off: u64,
    active_len: u64,
    data_cap: u64,
    data: &[u8],
) -> EngineResult<()> {
    let data_len =
        u64::try_from(data.len()).map_err(|_| EngineError::CapacityOverflow("ring write len"))?;
    let total_active = active_len
        .checked_add(data_len)
        .ok_or(EngineError::CapacityOverflow("ring active_len"))?;
    if total_active > data_cap {
        if ring_start_off != WAL_RING_HEADER_SIZE {
            return Err(EngineError::CapacityOverflow("wal ring full"));
        }
        let abs_off = WAL_RING_HEADER_SIZE
            .checked_add(active_len)
            .ok_or(EngineError::CapacityOverflow("wal ext offset"))?;
        return pwrite_all_at(file, data, abs_off);
    }

    let rel_start = ring_start_off
        .saturating_sub(WAL_RING_HEADER_SIZE)
        .saturating_add(active_len)
        % data_cap;
    let first_avail = data_cap.saturating_sub(rel_start);
    if data_len <= first_avail {
        pwrite_all_at(file, data, WAL_RING_HEADER_SIZE + rel_start)
    } else {
        let split = usize::try_from(first_avail)
            .map_err(|_| EngineError::CapacityOverflow("ring split"))?;
        let head = data
            .get(..split)
            .ok_or(EngineError::CapacityOverflow("ring head"))?;
        let tail = data
            .get(split..)
            .ok_or(EngineError::CapacityOverflow("ring tail"))?;
        pwrite_all_at(file, head, WAL_RING_HEADER_SIZE + rel_start)?;
        pwrite_all_at(file, tail, WAL_RING_HEADER_SIZE)
    }
}

pub(super) fn ring_read_bytes(
    file: &File,
    ring_start_off: u64,
    len: u64,
    file_len: u64,
    data_cap: u64,
) -> EngineResult<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let len_usize =
        usize::try_from(len).map_err(|_| EngineError::CapacityOverflow("ring read len"))?;
    let mut out = vec![0u8; len_usize];
    if ring_start_off == WAL_RING_HEADER_SIZE && len > data_cap {
        let avail = file_len.saturating_sub(WAL_RING_HEADER_SIZE).min(len);
        let avail_usize =
            usize::try_from(avail).map_err(|_| EngineError::CapacityOverflow("ring avail"))?;
        if let Some(dst) = out.get_mut(..avail_usize) {
            pread_all_at(file, dst, WAL_RING_HEADER_SIZE)?;
        }
        return Ok(out);
    }

    let rel_start = ring_start_off.saturating_sub(WAL_RING_HEADER_SIZE) % data_cap;
    let first_avail = data_cap.saturating_sub(rel_start);
    if len <= first_avail {
        pread_all_at(file, &mut out, WAL_RING_HEADER_SIZE + rel_start)?;
    } else {
        let split = usize::try_from(first_avail)
            .map_err(|_| EngineError::CapacityOverflow("ring read split"))?;
        if let Some(head) = out.get_mut(..split) {
            pread_all_at(file, head, WAL_RING_HEADER_SIZE + rel_start)?;
        }
        if let Some(tail) = out.get_mut(split..) {
            pread_all_at(file, tail, WAL_RING_HEADER_SIZE)?;
        }
    }
    Ok(out)
}

pub struct RingWal {
    path: PathBuf,
    file: File,
    header: RingWalHeader,
    next_seq: u64,
    checkpoint_threshold: u64,
    sync_on_commit: bool,
    preallocate: bool,
    scratch: Vec<u8>,
}

impl RingWal {
    pub fn scan_readonly(path: impl AsRef<Path>) -> EngineResult<(u64, u64, WalRecovery)> {
        let path_ref = path.as_ref();
        let file = match File::open(path_ref) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok((0, 0, WalRecovery::default()));
            }
            Err(e) => return Err(e.into()),
        };
        let file_len = file.metadata()?.len();
        if file_len == 0 {
            return Ok((0, 0, WalRecovery::default()));
        }
        let mut magic_prefix = [0u8; 4];
        if file_len >= 4 {
            pread_all_at(&file, &mut magic_prefix, 0)?;
        }
        if file_len >= 4 && magic_prefix == WAL_RING_MAGIC {
            if file_len < WAL_RING_HEADER_SIZE {
                return Ok((
                    0,
                    0,
                    WalRecovery {
                        frames: Vec::new(),
                        valid_bytes: 0,
                        truncated_tail_bytes: file_len,
                        last_seq: 0,
                    },
                ));
            }
            let mut hdr_buf = [0u8; 64];
            pread_all_at(&file, &mut hdr_buf, 0)?;
            let Some(header) = RingWalHeader::decode(&hdr_buf) else {
                return Ok((
                    0,
                    0,
                    WalRecovery {
                        frames: Vec::new(),
                        valid_bytes: 0,
                        truncated_tail_bytes: file_len,
                        last_seq: 0,
                    },
                ));
            };
            let data_cap = header.ring_capacity;
            let ring_file_bytes = WAL_RING_HEADER_SIZE.saturating_add(data_cap);
            let active_len = header.active_len;
            let is_ext_mode =
                header.active_start_off == WAL_RING_HEADER_SIZE && active_len > data_cap;
            if !is_ext_mode && active_len > data_cap {
                return Ok((
                    0,
                    header.checkpointed_seq,
                    WalRecovery {
                        frames: Vec::new(),
                        valid_bytes: 0,
                        truncated_tail_bytes: file_len,
                        last_seq: header.checkpointed_seq,
                    },
                ));
            }
            let expected_file_len = if is_ext_mode {
                WAL_RING_HEADER_SIZE.saturating_add(active_len)
            } else {
                ring_file_bytes
            };
            let readable_len = if file_len < expected_file_len {
                file_len
                    .saturating_sub(WAL_RING_HEADER_SIZE)
                    .min(active_len)
            } else {
                active_len
            };
            let raw = ring_read_bytes(
                &file,
                header.active_start_off,
                readable_len,
                file_len,
                data_cap,
            )?;
            let mut frames = Vec::new();
            let mut offset = 0usize;
            let mut last_seq = header.checkpointed_seq;
            let mut has_prev = false;
            while offset < raw.len() {
                let Some(hdr_end) = offset.checked_add(WAL_RING_FRAME_HEADER_SIZE) else {
                    break;
                };
                let Some(fhdr) = raw.get(offset..hdr_end) else {
                    break;
                };
                if fhdr.get(0..4) != Some(WAL_MAGIC.as_slice()) {
                    break;
                }
                let Ok(frame_kind) = read_u16_le(fhdr, 4) else {
                    break;
                };
                let Ok(flags) = read_u16_le(fhdr, 6) else {
                    break;
                };
                let Ok(frame_ring_gen) = read_u64_le(fhdr, 8) else {
                    break;
                };
                if frame_ring_gen != header.ring_gen {
                    break;
                }
                let Ok(seq) = read_u64_le(fhdr, 16) else {
                    break;
                };
                if has_prev {
                    if Some(seq) != last_seq.checked_add(1) {
                        break;
                    }
                } else if header.checkpointed_seq > 0 && seq <= header.checkpointed_seq {
                    break;
                }
                let Ok(len_u32) = read_u32_le(fhdr, 24) else {
                    break;
                };
                let Ok(reserved) = read_u32_le(fhdr, 28) else {
                    break;
                };
                let Ok(stored_hash) = read_array32(fhdr, 32) else {
                    break;
                };
                let Ok(payload_len) = usize::try_from(len_u32) else {
                    break;
                };
                if payload_len > MAX_WAL_FRAME_PAYLOAD {
                    break;
                }
                let Some(frame_end) = hdr_end.checked_add(payload_len) else {
                    break;
                };
                let Some(payload) = raw.get(hdr_end..frame_end) else {
                    break;
                };
                let computed = compute_ring_frame_hash(
                    frame_kind,
                    flags,
                    frame_ring_gen,
                    seq,
                    len_u32,
                    reserved,
                    payload,
                );
                if computed != stored_hash {
                    break;
                }
                frames.push(WalFrame {
                    frame_kind,
                    flags,
                    seq,
                    payload: payload.to_vec(),
                });
                last_seq = seq;
                has_prev = true;
                offset = frame_end;
            }
            let valid_bytes = u64::try_from(offset).unwrap_or(u64::MAX);
            let ring_corrupt = active_len.saturating_sub(valid_bytes);
            let eof_stray = file_len.saturating_sub(expected_file_len);
            let truncated_tail_bytes = ring_corrupt.saturating_add(eof_stray);
            Ok((
                valid_bytes,
                header.checkpointed_seq,
                WalRecovery {
                    frames,
                    valid_bytes,
                    truncated_tail_bytes,
                    last_seq,
                },
            ))
        } else if file_len >= 4 && magic_prefix == WAL_MAGIC {
            let rec = recover_valid_frames(path_ref)?;
            let valid_bytes = rec.valid_bytes;
            Ok((valid_bytes, 0, rec))
        } else {
            Ok((
                0,
                0,
                WalRecovery {
                    frames: Vec::new(),
                    valid_bytes: 0,
                    truncated_tail_bytes: file_len,
                    last_seq: 0,
                },
            ))
        }
    }

    pub fn open(path: impl AsRef<Path>) -> EngineResult<(Self, WalRecovery)> {
        Self::open_with_capacity(path, WAL_RING_FILE_BYTES, WAL_RING_DATA_CAP, false)
    }

    pub fn open_with_threshold(
        path: impl AsRef<Path>,
        checkpoint_threshold: u64,
        sync_on_commit: bool,
    ) -> EngineResult<(Self, WalRecovery)> {
        Self::open_with_capacity(
            path,
            WAL_RING_FILE_BYTES,
            checkpoint_threshold,
            sync_on_commit,
        )
    }

    pub fn open_with_capacity(
        path: impl AsRef<Path>,
        ring_file_bytes: u64,
        checkpoint_threshold: u64,
        sync_on_commit: bool,
    ) -> EngineResult<(Self, WalRecovery)> {
        Self::open_with_capacity_opts(
            path,
            ring_file_bytes,
            checkpoint_threshold,
            sync_on_commit,
            true,
        )
    }

    pub fn open_sparse_with_capacity(
        path: impl AsRef<Path>,
        ring_file_bytes: u64,
        checkpoint_threshold: u64,
        sync_on_commit: bool,
    ) -> EngineResult<(Self, WalRecovery)> {
        Self::open_with_capacity_opts(
            path,
            ring_file_bytes,
            checkpoint_threshold,
            sync_on_commit,
            false,
        )
    }

    fn open_with_capacity_opts(
        path: impl AsRef<Path>,
        ring_file_bytes: u64,
        checkpoint_threshold: u64,
        sync_on_commit: bool,
        preallocate: bool,
    ) -> EngineResult<(Self, WalRecovery)> {
        let clamped_file_bytes =
            ring_file_bytes.clamp(WAL_RING_MIN_FILE_BYTES, WAL_RING_MAX_FILE_BYTES);
        let default_data_cap = clamped_file_bytes.saturating_sub(WAL_RING_HEADER_SIZE);
        let path_buf = path.as_ref().to_path_buf();
        let mut file = open_rw_file_0600(&path_buf)?;
        let file_len = file.metadata()?.len();

        let (header, recovery) = if file_len == 0 {
            let hdr = init_empty_ring_with_opts(
                &file,
                &path_buf,
                1,
                0,
                default_data_cap,
                preallocate,
                sync_on_commit,
            )?;
            (hdr, WalRecovery::default())
        } else {
            let mut magic_prefix = [0u8; 4];
            let probe_len = file_len.min(4) as usize;
            if probe_len == 4 {
                pread_all_at(&file, &mut magic_prefix, 0)?;
            }
            if probe_len == 4 && magic_prefix == WAL_RING_MAGIC {
                recover_ring_from_file(&file, &path_buf, file_len, default_data_cap)?
            } else if probe_len == 4 && magic_prefix == WAL_MAGIC {
                recover_legacy_walf_into_ring(&mut file, &path_buf, file_len, default_data_cap)?
            } else {
                let hdr = init_empty_ring_with_opts(
                    &file,
                    &path_buf,
                    1,
                    0,
                    default_data_cap,
                    preallocate,
                    sync_on_commit,
                )?;
                let rec = WalRecovery {
                    frames: Vec::new(),
                    valid_bytes: 0,
                    truncated_tail_bytes: file_len,
                    last_seq: 0,
                };
                (hdr, rec)
            }
        };

        let next_seq = recovery
            .last_seq
            .max(header.checkpointed_seq)
            .saturating_add(1);
        let safe_cap = header.ring_capacity.max(1);
        let effective_threshold = checkpoint_threshold.clamp(1, safe_cap);
        let wal = Self {
            path: path_buf,
            file,
            header,
            next_seq,
            checkpoint_threshold: effective_threshold,
            sync_on_commit,
            preallocate,
            scratch: Vec::with_capacity(512),
        };
        Ok((wal, recovery))
    }

    #[must_use]
    pub fn safe_write_capacity_for_ring(ring_file_bytes: u64) -> u64 {
        ring_file_bytes
            .clamp(WAL_RING_MIN_FILE_BYTES, WAL_RING_MAX_FILE_BYTES)
            .saturating_sub(WAL_RING_HEADER_SIZE)
            .max(1)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn ring_data_cap(&self) -> u64 {
        self.header.ring_capacity
    }

    pub fn safe_write_capacity(&self) -> u64 {
        self.header.ring_capacity
    }

    pub fn checkpoint_threshold(&self) -> u64 {
        self.checkpoint_threshold
    }

    pub fn remaining_ring_capacity(&self) -> u64 {
        self.header
            .ring_capacity
            .saturating_sub(self.header.active_len)
    }

    pub fn header(&self) -> RingWalHeader {
        self.header
    }

    pub fn ring_gen(&self) -> u64 {
        self.header.ring_gen
    }

    pub fn active_start_off(&self) -> u64 {
        self.header.active_start_off
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn set_min_next_seq(&mut self, next_seq: u64) {
        if self.next_seq < next_seq {
            self.next_seq = next_seq;
        }
    }

    pub fn current_bytes(&self) -> u64 {
        self.header.active_len
    }

    pub fn needs_checkpoint(&self) -> bool {
        self.header.active_len >= self.checkpoint_threshold
            || self.header.active_len >= self.header.ring_capacity
    }

    pub fn would_overflow_bytes(&self, encoded_bytes: u64) -> bool {
        self.header
            .active_len
            .checked_add(encoded_bytes)
            .is_none_or(|total| total > self.header.ring_capacity)
    }

    pub fn would_overflow(&self, payload_len: usize) -> bool {
        match encoded_frame_bytes(payload_len) {
            Ok(frame_bytes) => self.would_overflow_bytes(frame_bytes),
            Err(_) => true,
        }
    }

    pub fn would_overflow_batch(&self, items: &[(u16, u16, &[u8])]) -> bool {
        match encoded_batch_bytes(items) {
            Ok(batch_bytes) => self.would_overflow_bytes(batch_bytes),
            Err(_) => true,
        }
    }

    pub fn can_append_bytes(&self, encoded_bytes: u64) -> bool {
        let Some(total_active) = self.header.active_len.checked_add(encoded_bytes) else {
            return false;
        };
        if total_active <= self.header.ring_capacity {
            return true;
        }
        self.header.active_start_off == WAL_RING_HEADER_SIZE || self.header.active_len == 0
    }

    pub fn set_sync_on_commit(&mut self, enabled: bool) {
        self.sync_on_commit = enabled;
    }

    pub fn advance_min_seq(&mut self, checkpointed_seq: u64) {
        let min_next = checkpointed_seq.saturating_add(1);
        if self.next_seq < min_next {
            self.next_seq = min_next;
        }
        if self.header.checkpointed_seq < checkpointed_seq {
            self.header.checkpointed_seq = checkpointed_seq;
        }
    }

    pub fn sync(&mut self) -> EngineResult<()> {
        self.file.sync_data()?;
        Ok(())
    }

    pub fn append(&mut self, frame_kind: u16, flags: u16, payload: &[u8]) -> EngineResult<u64> {
        let seqs =
            self.append_batch_frames(&[(frame_kind, flags, payload)], self.sync_on_commit)?;
        seqs.first()
            .copied()
            .ok_or(EngineError::CapacityOverflow("wal append empty"))
    }

    pub fn append_batch_frames(
        &mut self,
        items: &[(u16, u16, &[u8])],
        sync_now: bool,
    ) -> EngineResult<Vec<u64>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let batch_bytes = encoded_batch_bytes(items)?;
        let item_count = u64::try_from(items.len())
            .map_err(|_| EngineError::CapacityOverflow("wal sequence overflow"))?;
        let _ = self
            .next_seq
            .checked_add(item_count)
            .ok_or(EngineError::CapacityOverflow("wal sequence overflow"))?;
        let data_cap = self.header.ring_capacity;
        let total_active = self
            .header
            .active_len
            .checked_add(batch_bytes)
            .ok_or(EngineError::CapacityOverflow("wal current_bytes"))?;
        let rebase_empty_for_ext = if total_active > data_cap {
            if self.header.active_start_off == WAL_RING_HEADER_SIZE {
                false
            } else if self.header.active_len == 0 {
                true
            } else {
                return Err(EngineError::CapacityOverflow("wal ring full"));
            }
        } else {
            false
        };

        self.scratch.clear();
        let mut seqs = Vec::with_capacity(items.len());
        let mut seq = self.next_seq;
        for &(frame_kind, flags, payload) in items {
            let next = seq
                .checked_add(1)
                .ok_or(EngineError::CapacityOverflow("wal sequence overflow"))?;
            encode_ring_frame(
                self.header.ring_gen,
                seq,
                frame_kind,
                flags,
                payload,
                &mut self.scratch,
            )?;
            seqs.push(seq);
            seq = next;
        }
        let written = u64::try_from(self.scratch.len())
            .map_err(|_| EngineError::CapacityOverflow("wal written bytes"))?;
        if written != batch_bytes {
            return Err(EngineError::Codec(
                "wal batch encoded length mismatch".into(),
            ));
        }
        if sync_now && !self.preallocate {
            let target = WAL_RING_HEADER_SIZE.saturating_add(data_cap);
            let mut pos = self.file.metadata()?.len();
            if pos < target {
                let zeros = vec![0u8; 64 * 1024];
                while pos < target {
                    let chunk =
                        usize::try_from((target - pos).min(zeros.len() as u64)).unwrap_or(0);
                    if chunk == 0 {
                        break;
                    }
                    if let Some(slice) = zeros.get(..chunk) {
                        pwrite_all_at(&self.file, slice, pos)?;
                    }
                    pos = pos.saturating_add(chunk as u64);
                }
            }
            self.preallocate = true;
        }
        let write_start_off = if rebase_empty_for_ext {
            WAL_RING_HEADER_SIZE
        } else {
            self.header.active_start_off
        };
        ring_write_bytes(
            &self.file,
            write_start_off,
            self.header.active_len,
            data_cap,
            &self.scratch,
        )?;
        self.header.active_start_off = write_start_off;
        self.header.active_len = total_active;
        let hdr_bytes = self.header.encode();
        pwrite_all_at(&self.file, &hdr_bytes, 0)?;
        if sync_now {
            self.file.sync_data()?;
        }
        self.next_seq = seq;
        if self.scratch.capacity() > MAX_RETAINED_SCRATCH {
            self.scratch = Vec::with_capacity(512);
        }
        Ok(seqs)
    }

    pub fn reset_after_checkpoint(&mut self, checkpointed_seq: u64) -> EngineResult<()> {
        let cap = self.header.ring_capacity.max(1);
        let rel_end = self
            .header
            .active_start_off
            .saturating_sub(WAL_RING_HEADER_SIZE)
            .saturating_add(self.header.active_len)
            % cap;
        self.header.ring_gen = self.header.ring_gen.saturating_add(1).max(1);
        self.header.checkpointed_seq = self.header.checkpointed_seq.max(checkpointed_seq);
        self.header.active_start_off = WAL_RING_HEADER_SIZE.saturating_add(rel_end);
        self.header.active_len = 0;
        let target_file_len = if self.preallocate {
            WAL_RING_HEADER_SIZE.saturating_add(cap)
        } else {
            WAL_RING_HEADER_SIZE
        };
        let len_changed = self.file.metadata()?.len() != target_file_len;
        if len_changed {
            self.file.set_len(target_file_len)?;
            self.header.active_start_off = WAL_RING_HEADER_SIZE;
        }
        let hdr_bytes = self.header.encode();
        pwrite_all_at(&self.file, &hdr_bytes, 0)?;
        if self.sync_on_commit || len_changed {
            self.file.sync_data()?;
        }
        self.advance_min_seq(checkpointed_seq);
        if self.scratch.capacity() > MAX_RETAINED_SCRATCH {
            self.scratch = Vec::with_capacity(512);
        }
        Ok(())
    }
}

pub(super) fn init_empty_ring_with_cap(
    file: &File,
    path: &Path,
    ring_gen: u64,
    checkpointed_seq: u64,
    data_cap: u64,
) -> EngineResult<RingWalHeader> {
    init_empty_ring_with_opts(file, path, ring_gen, checkpointed_seq, data_cap, true, true)
}

pub(super) fn init_empty_ring_with_opts(
    file: &File,
    path: &Path,
    ring_gen: u64,
    checkpointed_seq: u64,
    data_cap: u64,
    preallocate: bool,
    sync_on_commit: bool,
) -> EngineResult<RingWalHeader> {
    let mut hdr = RingWalHeader::new_empty_with_cap(ring_gen, checkpointed_seq, data_cap);
    let bytes = hdr.encode();
    let target_len = if preallocate {
        WAL_RING_HEADER_SIZE.saturating_add(data_cap)
    } else {
        WAL_RING_HEADER_SIZE
    };
    file.set_len(target_len)?;
    pwrite_all_at(file, &bytes, 0)?;
    ensure_file_0600(path)?;
    if sync_on_commit {
        file.sync_data()?;
        sync_parent_dir(path)?;
    }
    Ok(hdr)
}

pub(crate) fn probe_ring_wal_empty_header(path: &Path) -> Option<RingWalHeader> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let mut buf = [0u8; 64];
    pread_all_at(&file, &mut buf, 0).ok()?;
    let hdr = RingWalHeader::decode(&buf)?;
    let expected_len = WAL_RING_HEADER_SIZE.saturating_add(hdr.ring_capacity);
    if meta.len() != expected_len && meta.len() != WAL_RING_HEADER_SIZE {
        return None;
    }
    (hdr.active_len == 0).then_some(hdr)
}

#[cfg(test)]
mod scan_readonly_tests {
    use super::RingWal;
    use std::fs::OpenOptions;
    use std::io::Write;

    #[test]
    fn scan_readonly_accounts_for_eof_stray_bytes_matching_recovery() {
        let dir = crate::TempDirGuard::new("wal_scan_eof_stray").expect("tempdir");
        let path = dir.path().join("ring.wal");
        {
            let (mut wal, _) =
                RingWal::open_with_capacity(&path, 4096 + 64 * 1024, 32 * 1024, false)
                    .expect("open wal");
            wal.append(1, 0, b"payload-1").expect("append");
        }
        let stray = [0xABu8; 37];
        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("open append");
            f.write_all(&stray).expect("write stray eof bytes");
        }
        let (valid_ro, _, rec_ro) = RingWal::scan_readonly(&path).expect("scan_readonly");
        let (_, rec_rw) = RingWal::open_with_capacity(&path, 4096 + 64 * 1024, 32 * 1024, false)
            .expect("recover rw");
        assert_eq!(rec_ro.frames.len(), 1);
        assert_eq!(valid_ro, rec_rw.valid_bytes);
        assert_eq!(
            rec_ro.truncated_tail_bytes,
            stray.len() as u64,
            "scan_readonly must account for eof_stray bytes"
        );
        assert_eq!(
            rec_ro.truncated_tail_bytes, rec_rw.truncated_tail_bytes,
            "scan_readonly truncated_tail_bytes must match recover_ring_from_file"
        );
    }
}
