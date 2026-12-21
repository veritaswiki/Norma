use std::fs::File;
use std::path::Path;

use crate::error::{EngineError, EngineResult};
use crate::format::{read_array32, read_u16_le, read_u32_le, read_u64_le};
use crate::fs_perm::{ensure_file_0600, sync_parent_dir};
use crate::wal::{MAX_WAL_FRAME_PAYLOAD, WAL_MAGIC, WalFrame, WalRecovery, recover_valid_frames};

use super::wal_io::{
    RingWalHeader, WAL_RING_FRAME_HEADER_SIZE, WAL_RING_HEADER_SIZE, compute_ring_frame_hash,
    encode_ring_frame, init_empty_ring_with_cap, pread_all_at, pwrite_all_at, ring_read_bytes,
    ring_write_bytes,
};

pub(super) fn recover_ring_from_file(
    file: &File,
    path: &Path,
    file_len: u64,
    default_data_cap: u64,
) -> EngineResult<(RingWalHeader, WalRecovery)> {
    if file_len < WAL_RING_HEADER_SIZE {
        let hdr = init_empty_ring_with_cap(file, path, 1, 0, default_data_cap)?;
        return Ok((
            hdr,
            WalRecovery {
                frames: Vec::new(),
                valid_bytes: 0,
                truncated_tail_bytes: file_len,
                last_seq: 0,
            },
        ));
    }

    let mut hdr_buf = [0u8; 64];
    pread_all_at(file, &mut hdr_buf, 0)?;
    let Some(mut header) = RingWalHeader::decode(&hdr_buf) else {
        let hdr = init_empty_ring_with_cap(file, path, 1, 0, default_data_cap)?;
        return Ok((
            hdr,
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
    let is_ext_mode = header.active_start_off == WAL_RING_HEADER_SIZE && active_len > data_cap;
    if !is_ext_mode && active_len > data_cap {
        let hdr = init_empty_ring_with_cap(
            file,
            path,
            header.ring_gen.saturating_add(1),
            header.checkpointed_seq,
            data_cap,
        )?;
        return Ok((
            hdr,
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
        file,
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
        let Some(magic_slice) = fhdr.get(0..4) else {
            break;
        };
        if magic_slice != WAL_MAGIC {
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
            seq,
            frame_kind,
            flags,
            payload: payload.to_vec(),
        });
        last_seq = seq;
        has_prev = true;
        offset = frame_end;
    }

    let valid_bytes =
        u64::try_from(offset).map_err(|_| EngineError::CapacityOverflow("wal valid bytes"))?;
    let ring_corrupt = active_len.saturating_sub(valid_bytes);
    let eof_stray = file_len.saturating_sub(expected_file_len);
    let file_short = expected_file_len.saturating_sub(file_len);
    let truncated_tail_bytes =
        ring_corrupt
            .saturating_add(eof_stray)
            .max(if file_short > 0 && valid_bytes < active_len {
                active_len.saturating_sub(valid_bytes)
            } else {
                0
            });

    if truncated_tail_bytes > 0 || file_len != expected_file_len {
        header.active_len = valid_bytes;
        let encoded = header.encode();
        pwrite_all_at(file, &encoded, 0)?;
        let target_len =
            if valid_bytes > data_cap && header.active_start_off == WAL_RING_HEADER_SIZE {
                WAL_RING_HEADER_SIZE.saturating_add(valid_bytes)
            } else {
                ring_file_bytes
            };
        if file_len != target_len {
            file.set_len(target_len)?;
        }
        file.sync_data()?;
        ensure_file_0600(path)?;
        sync_parent_dir(path)?;
    }

    Ok((
        header,
        WalRecovery {
            frames,
            valid_bytes,
            truncated_tail_bytes,
            last_seq,
        },
    ))
}

pub(super) fn recover_legacy_walf_into_ring(
    file: &mut File,
    path: &Path,
    _file_len: u64,
    default_data_cap: u64,
) -> EngineResult<(RingWalHeader, WalRecovery)> {
    let legacy = recover_valid_frames(path)?;
    let mut hdr = init_empty_ring_with_cap(file, path, 1, 0, default_data_cap)?;
    if legacy.frames.is_empty() {
        return Ok((hdr, legacy));
    }

    let mut scratch = Vec::with_capacity(512);
    let mut total_written = 0u64;
    for f in &legacy.frames {
        scratch.clear();
        encode_ring_frame(
            hdr.ring_gen,
            f.seq,
            f.frame_kind,
            f.flags,
            &f.payload,
            &mut scratch,
        )?;
        ring_write_bytes(
            file,
            hdr.active_start_off,
            total_written,
            hdr.ring_capacity,
            &scratch,
        )?;
        total_written = total_written
            .checked_add(scratch.len() as u64)
            .ok_or(EngineError::CapacityOverflow("legacy ring migrate"))?;
    }
    hdr.active_len = total_written;
    let encoded = hdr.encode();
    pwrite_all_at(file, &encoded, 0)?;
    file.sync_data()?;
    ensure_file_0600(path)?;

    Ok((
        hdr,
        WalRecovery {
            frames: legacy.frames,
            valid_bytes: total_written,
            truncated_tail_bytes: legacy.truncated_tail_bytes,
            last_seq: legacy.last_seq,
        },
    ))
}
