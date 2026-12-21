use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{EngineError, EngineResult};
use crate::format::{read_array32, read_u16_le, read_u32_le, read_u64_le};
use crate::fs_perm::{ensure_file_0600, open_rw_file_0600, sync_parent_dir};

pub const WAL_MAGIC: [u8; 4] = *b"WALF";
pub const WAL_FRAME_HEADER_SIZE: usize = 52;
pub const WAL_CHECKPOINT_THRESHOLD_BYTES: u64 = 256 * 1024;
pub const MAX_WAL_FRAME_PAYLOAD: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalFrameHeader {
    pub magic: [u8; 4],
    pub seq: u64,
    pub len: u32,
    pub frame_kind: u16,
    pub flags: u16,
    pub blake3_hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalFrame {
    pub seq: u64,
    pub frame_kind: u16,
    pub flags: u16,
    pub payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalBatchItem<'a> {
    pub frame_kind: u16,
    pub flags: u16,
    pub payload: &'a [u8],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalRecovery {
    pub frames: Vec<WalFrame>,
    pub valid_bytes: u64,
    pub truncated_tail_bytes: u64,
    pub last_seq: u64,
}

pub fn compute_wal_frame_hash(
    seq: u64,
    len: u32,
    frame_kind: u16,
    flags: u16,
    payload: &[u8],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&WAL_MAGIC);
    hasher.update(&seq.to_le_bytes());
    hasher.update(&len.to_le_bytes());
    hasher.update(&frame_kind.to_le_bytes());
    hasher.update(&flags.to_le_bytes());
    hasher.update(payload);
    *hasher.finalize().as_bytes()
}

pub fn encode_wal_frame(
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
    let blake3_hash = compute_wal_frame_hash(seq, len, frame_kind, flags, payload);
    let total = WAL_FRAME_HEADER_SIZE
        .checked_add(payload.len())
        .ok_or(EngineError::CapacityOverflow("wal frame total"))?;
    out.try_reserve(total)
        .map_err(|_| EngineError::CapacityOverflow("wal frame reserve"))?;
    out.extend_from_slice(&WAL_MAGIC);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&frame_kind.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&blake3_hash);
    out.extend_from_slice(payload);
    Ok(())
}

pub fn decode_wal_frame_header(bytes: &[u8]) -> EngineResult<WalFrameHeader> {
    if bytes.len() < WAL_FRAME_HEADER_SIZE {
        return Err(EngineError::TruncatedInput {
            expected: WAL_FRAME_HEADER_SIZE,
            actual: bytes.len(),
        });
    }
    let magic_slice = bytes.get(0..4).ok_or(EngineError::TruncatedInput {
        expected: 4,
        actual: bytes.len(),
    })?;
    let magic = <[u8; 4]>::try_from(magic_slice).map_err(|_| EngineError::TruncatedInput {
        expected: 4,
        actual: bytes.len(),
    })?;
    if magic != WAL_MAGIC {
        return Err(EngineError::InvalidMagic(magic));
    }
    let seq = read_u64_le(bytes, 4)?;
    let len = read_u32_le(bytes, 12)?;
    let frame_kind = read_u16_le(bytes, 16)?;
    let flags = read_u16_le(bytes, 18)?;
    let blake3_hash = read_array32(bytes, 20)?;
    Ok(WalFrameHeader {
        magic,
        seq,
        len,
        frame_kind,
        flags,
        blake3_hash,
    })
}

pub fn recover_valid_frames(path: &Path) -> EngineResult<WalRecovery> {
    if !path.exists() {
        return Ok(WalRecovery::default());
    }
    let mut file = open_rw_file_0600(path)?;
    recover_from_open_file(&mut file, path)
}

fn recover_from_open_file(file: &mut File, path: &Path) -> EngineResult<WalRecovery> {
    file.seek(SeekFrom::Start(0))?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)?;
    let file_len =
        u64::try_from(raw.len()).map_err(|_| EngineError::CapacityOverflow("wal file length"))?;

    let mut frames = Vec::new();
    let mut offset = 0usize;
    let mut last_seq = 0u64;
    let mut has_prev = false;

    while offset < raw.len() {
        let Some(header_end) = offset.checked_add(WAL_FRAME_HEADER_SIZE) else {
            break;
        };
        let Some(header_slice) = raw.get(offset..header_end) else {
            break;
        };
        let Ok(header) = decode_wal_frame_header(header_slice) else {
            break;
        };
        if has_prev && Some(header.seq) != last_seq.checked_add(1) {
            break;
        }
        let Ok(payload_len) = usize::try_from(header.len) else {
            break;
        };
        if payload_len > MAX_WAL_FRAME_PAYLOAD {
            break;
        }
        let Some(frame_end) = header_end.checked_add(payload_len) else {
            break;
        };
        let Some(payload) = raw.get(header_end..frame_end) else {
            break;
        };
        let expected_hash = compute_wal_frame_hash(
            header.seq,
            header.len,
            header.frame_kind,
            header.flags,
            payload,
        );
        if expected_hash != header.blake3_hash {
            break;
        }
        frames.push(WalFrame {
            seq: header.seq,
            frame_kind: header.frame_kind,
            flags: header.flags,
            payload: payload.to_vec(),
        });
        last_seq = header.seq;
        has_prev = true;
        offset = frame_end;
    }

    let valid_bytes =
        u64::try_from(offset).map_err(|_| EngineError::CapacityOverflow("wal valid bytes"))?;
    let truncated_tail_bytes = file_len.saturating_sub(valid_bytes);
    if truncated_tail_bytes > 0 {
        file.set_len(valid_bytes)?;
        file.sync_all()?;
        sync_parent_dir(path)?;
    }
    file.seek(SeekFrom::Start(valid_bytes))?;
    ensure_file_0600(path)?;

    Ok(WalRecovery {
        frames,
        valid_bytes,
        truncated_tail_bytes,
        last_seq,
    })
}
