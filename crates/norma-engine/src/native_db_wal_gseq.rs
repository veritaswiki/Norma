use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use norma_core::fxhash::FxHashMap;

use super::wal_io::pwrite_all_at;
use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::fs_perm::{ensure_file_0600, open_rw_file_0600};

const GSEQ_PREALLOC_CHUNK: u64 = 256 * 1024;

pub const GLOBAL_SEQ_FILE_NAME: &str = "global_seq.wal";
pub const GLOBAL_SEQ_MAGIC: [u8; 4] = *b"GSEQ";
pub const GLOBAL_SEQ_STUB_BYTES: usize = 80;

const MODE_STRICT: u8 = 0;
const MODE_HOST: u8 = 1;
const MODE_BULK: u8 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EngineDurabilityMode {
    StrictDurable,
    #[default]
    HostDurable,
    BulkIngest,
}

impl EngineDurabilityMode {
    pub(super) const fn to_u8(self) -> u8 {
        match self {
            Self::StrictDurable => MODE_STRICT,
            Self::HostDurable => MODE_HOST,
            Self::BulkIngest => MODE_BULK,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            MODE_STRICT => Self::StrictDurable,
            MODE_BULK => Self::BulkIngest,
            _ => Self::HostDurable,
        }
    }
}

#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalSeqStub {
    pub magic: [u8; 4],
    pub version: u16,
    pub op_kind: u16,
    pub global_seq: u64,
    pub space_hash: u64,
    pub space_wal_seq: u64,
    pub timestamp_ms: u64,
    pub payload_blake3: [u8; 32],
    pub stub_blake3_8: [u8; 8],
}

impl GlobalSeqStub {
    #[must_use]
    pub fn new(
        op_kind: u16,
        global_seq: u64,
        space_hash: u64,
        space_wal_seq: u64,
        timestamp_ms: u64,
        payload_blake3: [u8; 32],
    ) -> Self {
        let mut s = Self {
            magic: GLOBAL_SEQ_MAGIC,
            version: 1,
            op_kind,
            global_seq,
            space_hash,
            space_wal_seq,
            timestamp_ms,
            payload_blake3,
            stub_blake3_8: [0u8; 8],
        };
        let raw = s.encode_prefix();
        let h = blake3::hash(&raw);
        if let Some(src) = h.as_bytes().get(..8) {
            s.stub_blake3_8.copy_from_slice(src);
        }
        s
    }

    fn encode_prefix(&self) -> [u8; 72] {
        let mut out = [0u8; 72];
        out[0..4].copy_from_slice(&self.magic);
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        out[6..8].copy_from_slice(&self.op_kind.to_le_bytes());
        out[8..16].copy_from_slice(&self.global_seq.to_le_bytes());
        out[16..24].copy_from_slice(&self.space_hash.to_le_bytes());
        out[24..32].copy_from_slice(&self.space_wal_seq.to_le_bytes());
        out[32..40].copy_from_slice(&self.timestamp_ms.to_le_bytes());
        out[40..72].copy_from_slice(&self.payload_blake3);
        out
    }

    #[must_use]
    pub fn to_bytes(&self) -> [u8; GLOBAL_SEQ_STUB_BYTES] {
        let mut out = [0u8; GLOBAL_SEQ_STUB_BYTES];
        out[0..72].copy_from_slice(&self.encode_prefix());
        out[72..80].copy_from_slice(&self.stub_blake3_8);
        out
    }

    #[must_use]
    pub fn from_bytes(raw: &[u8; GLOBAL_SEQ_STUB_BYTES]) -> Option<Self> {
        if raw[0..4] != GLOBAL_SEQ_MAGIC {
            return None;
        }
        let version = u16::from_le_bytes([raw[4], raw[5]]);
        if version != 1 {
            return None;
        }
        let op_kind = u16::from_le_bytes([raw[6], raw[7]]);
        let global_seq = u64::from_le_bytes(raw[8..16].try_into().ok()?);
        let space_hash = u64::from_le_bytes(raw[16..24].try_into().ok()?);
        let space_wal_seq = u64::from_le_bytes(raw[24..32].try_into().ok()?);
        let timestamp_ms = u64::from_le_bytes(raw[32..40].try_into().ok()?);
        let mut payload_blake3 = [0u8; 32];
        payload_blake3.copy_from_slice(&raw[40..72]);
        let mut stub_blake3_8 = [0u8; 8];
        stub_blake3_8.copy_from_slice(&raw[72..80]);
        let h = blake3::hash(&raw[0..72]);
        if h.as_bytes().get(..8) != Some(stub_blake3_8.as_slice()) {
            return None;
        }
        Some(Self {
            magic: GLOBAL_SEQ_MAGIC,
            version,
            op_kind,
            global_seq,
            space_hash,
            space_wal_seq,
            timestamp_ms,
            payload_blake3,
            stub_blake3_8,
        })
    }
}

struct GlobalSeqQueue {
    pending: Vec<[u8; GLOBAL_SEQ_STUB_BYTES]>,
    flushing: bool,
    next_batch_id: u64,
    last_done_batch: u64,
    completed: BTreeMap<u64, usize>,
    last_err: Option<String>,
}

struct GlobalSeqFile {
    file: File,
    write_pos: u64,
    alloc_len: u64,
}

pub struct GlobalSeqLog {
    path: PathBuf,
    ticket: AtomicU64,
    durability: AtomicU8,
    inflight: AtomicUsize,
    current_bytes: AtomicU64,
    queue: Mutex<GlobalSeqQueue>,
    cv: Condvar,
    file: Mutex<GlobalSeqFile>,
}

struct GseqInflightGuard<'a>(&'a AtomicUsize);

impl Drop for GseqInflightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl GlobalSeqLog {
    pub fn open(
        data_dir: &Path,
        initial_seq: u64,
        mode: EngineDurabilityMode,
    ) -> EpistemicResult<Self> {
        let path = data_dir.join(GLOBAL_SEQ_FILE_NAME);
        let file = open_rw_file_0600(&path)?;
        if mode == EngineDurabilityMode::StrictDurable {
            ensure_file_0600(&path)?;
        }
        let len = file.metadata()?.len();
        let mut valid_count = 0u64;
        let mut max_stub_seq = 0u64;
        let mut write_pos = 0u64;
        if len > 0
            && let Ok(bytes) = std::fs::read(&path)
        {
            for (idx, chunk) in bytes
                .as_chunks::<GLOBAL_SEQ_STUB_BYTES>()
                .0
                .iter()
                .enumerate()
            {
                if let Some(stub) = GlobalSeqStub::from_bytes(chunk) {
                    valid_count = valid_count.saturating_add(1);
                    max_stub_seq = max_stub_seq.max(stub.global_seq);
                    write_pos = ((idx as u64).saturating_add(1))
                        .saturating_mul(GLOBAL_SEQ_STUB_BYTES as u64);
                } else {
                    break;
                }
            }
        }
        let max_ticket = initial_seq.max(valid_count).max(max_stub_seq);
        Ok(Self {
            path,
            ticket: AtomicU64::new(max_ticket),
            durability: AtomicU8::new(mode.to_u8()),
            inflight: AtomicUsize::new(0),
            current_bytes: AtomicU64::new(len.max(write_pos)),
            queue: Mutex::new(GlobalSeqQueue {
                pending: Vec::with_capacity(64),
                flushing: false,
                next_batch_id: 1,
                last_done_batch: 0,
                completed: BTreeMap::new(),
                last_err: None,
            }),
            cv: Condvar::new(),
            file: Mutex::new(GlobalSeqFile {
                file,
                write_pos,
                alloc_len: len,
            }),
        })
    }

    pub fn current_bytes(&self) -> u64 {
        self.current_bytes.load(Ordering::Acquire)
    }

    pub fn set_durability(&self, mode: EngineDurabilityMode) {
        self.durability.store(mode.to_u8(), Ordering::Release);
    }

    pub fn next_ticket(&self) -> u64 {
        self.ticket.fetch_add(1, Ordering::AcqRel).saturating_add(1)
    }

    pub fn current_ticket(&self) -> u64 {
        self.ticket.load(Ordering::Acquire)
    }

    pub fn append_stub(&self, stub: GlobalSeqStub) -> EpistemicResult<()> {
        let bytes = stub.to_bytes();
        let mode = EngineDurabilityMode::from_u8(self.durability.load(Ordering::Acquire));
        match mode {
            EngineDurabilityMode::HostDurable => self.write_batch(&[bytes], false),
            EngineDurabilityMode::BulkIngest => {
                let batch = {
                    let mut q = self
                        .queue
                        .lock()
                        .map_err(|_| EngineError::Codec("gseq queue lock".into()))?;
                    q.pending.push(bytes);
                    if q.pending.len() >= 64 {
                        Some(std::mem::take(&mut q.pending))
                    } else {
                        None
                    }
                };
                if let Some(items) = batch {
                    self.write_batch(&items, false)?;
                }
                Ok(())
            }
            EngineDurabilityMode::StrictDurable => {
                self.inflight.fetch_add(1, Ordering::AcqRel);
                let _inflight_guard = GseqInflightGuard(&self.inflight);
                let mut q = self
                    .queue
                    .lock()
                    .map_err(|_| EngineError::Codec("gseq queue lock".into()))?;
                if !q.flushing && q.pending.is_empty() && self.inflight.load(Ordering::Acquire) <= 1
                {
                    q.flushing = true;
                    let batch_id = q.next_batch_id;
                    q.next_batch_id = q.next_batch_id.saturating_add(1);
                    drop(q);
                    let res = self.write_batch(&[bytes], true);
                    let mut q2 = self
                        .queue
                        .lock()
                        .map_err(|_| EngineError::Codec("gseq queue lock".into()))?;
                    q2.flushing = false;
                    q2.last_done_batch = batch_id;
                    q2.last_err = res.as_ref().err().map(ToString::to_string);
                    self.cv.notify_all();
                    return res;
                }
                let my_batch = q.next_batch_id;
                q.pending.push(bytes);
                let count = q.completed.entry(my_batch).or_insert(0);
                *count = count.saturating_add(1);
                loop {
                    if q.last_done_batch >= my_batch {
                        let err = q.last_err.clone();
                        if let Some(rem) = q.completed.get_mut(&my_batch) {
                            *rem = rem.saturating_sub(1);
                            if *rem == 0 {
                                q.completed.remove(&my_batch);
                            }
                        }
                        return match err {
                            Some(msg) => Err(EngineError::Codec(msg).into()),
                            None => Ok(()),
                        };
                    }
                    if !q.flushing {
                        q.flushing = true;
                        if self.inflight.load(Ordering::Acquire) > 1 && q.pending.len() < 16 {
                            let deadline = std::time::Instant::now() + Duration::from_micros(250);
                            while q.pending.len() < 16 {
                                let rem =
                                    deadline.saturating_duration_since(std::time::Instant::now());
                                if rem.is_zero() {
                                    break;
                                }
                                let (next_q, timed) = self
                                    .cv
                                    .wait_timeout(q, rem)
                                    .map_err(|_| EngineError::Codec("gseq cv lock".into()))?;
                                q = next_q;
                                if timed.timed_out() {
                                    break;
                                }
                            }
                        }
                        let batch = std::mem::take(&mut q.pending);
                        let active_batch = q.next_batch_id;
                        q.next_batch_id = q.next_batch_id.saturating_add(1);
                        drop(q);
                        let res = self.write_batch(&batch, true);
                        let mut q2 = self
                            .queue
                            .lock()
                            .map_err(|_| EngineError::Codec("gseq queue lock".into()))?;
                        q2.flushing = false;
                        q2.last_done_batch = active_batch;
                        q2.last_err = res.as_ref().err().map(ToString::to_string);
                        self.cv.notify_all();
                        q = q2;
                        continue;
                    }
                    q = self
                        .cv
                        .wait(q)
                        .map_err(|_| EngineError::Codec("gseq cv lock".into()))?;
                }
            }
        }
    }

    pub fn sync(&self) -> EpistemicResult<()> {
        let pending = {
            let mut q = self
                .queue
                .lock()
                .map_err(|_| EngineError::Codec("gseq queue lock".into()))?;
            std::mem::take(&mut q.pending)
        };
        if !pending.is_empty() {
            return self.write_batch(&pending, true);
        }
        let f = self
            .file
            .lock()
            .map_err(|_| EngineError::Codec("gseq file lock".into()))?;
        f.file.sync_data()?;
        Ok(())
    }

    fn write_batch(
        &self,
        items: &[[u8; GLOBAL_SEQ_STUB_BYTES]],
        sync: bool,
    ) -> EpistemicResult<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut flat = Vec::with_capacity(items.len().saturating_mul(GLOBAL_SEQ_STUB_BYTES));
        for stub in items {
            flat.extend_from_slice(stub);
        }
        let need_bytes =
            u64::try_from(flat.len()).map_err(|_| EngineError::CapacityOverflow("gseq write"))?;
        let mut f = self
            .file
            .lock()
            .map_err(|_| EngineError::Codec("gseq file lock".into()))?;
        let end_pos = f
            .write_pos
            .checked_add(need_bytes)
            .ok_or(EngineError::CapacityOverflow("gseq offset"))?;
        if sync && end_pos > f.alloc_len {
            let new_alloc = end_pos.saturating_add(GSEQ_PREALLOC_CHUNK - 1) / GSEQ_PREALLOC_CHUNK
                * GSEQ_PREALLOC_CHUNK;
            let zeros = vec![0u8; 64 * 1024];
            let mut pos = f.alloc_len;
            while pos < new_alloc {
                let chunk = usize::try_from((new_alloc - pos).min(zeros.len() as u64)).unwrap_or(0);
                if chunk == 0 {
                    break;
                }
                if let Some(slice) = zeros.get(..chunk) {
                    pwrite_all_at(&f.file, slice, pos)?;
                }
                pos = pos.saturating_add(chunk as u64);
            }
            f.alloc_len = new_alloc;
        }
        pwrite_all_at(&f.file, &flat, f.write_pos)?;
        f.write_pos = end_pos;
        if end_pos > f.alloc_len {
            f.alloc_len = end_pos;
        }
        self.current_bytes
            .store(f.alloc_len.max(f.write_pos), Ordering::Release);
        if sync {
            f.file.sync_data()?;
        }
        Ok(())
    }

    pub fn reset_after_checkpoint(&self, checkpoint_seq: u64, sync: bool) -> EpistemicResult<u64> {
        let mut q = self
            .queue
            .lock()
            .map_err(|_| EngineError::Codec("gseq queue lock".into()))?;
        while q.flushing {
            q = self
                .cv
                .wait(q)
                .map_err(|_| EngineError::Codec("gseq cv lock".into()))?;
        }
        let pending = std::mem::take(&mut q.pending);
        let mut f = self
            .file
            .lock()
            .map_err(|_| EngineError::Codec("gseq file lock".into()))?;
        let old_bytes = f.alloc_len.max(f.write_pos);
        let mut retained: Vec<[u8; GLOBAL_SEQ_STUB_BYTES]> = Vec::new();
        if self.ticket.load(Ordering::Acquire) > checkpoint_seq
            && f.write_pos > 0
            && let Ok(bytes) = std::fs::read(&self.path)
        {
            let limit = usize::try_from(f.write_pos)
                .unwrap_or(bytes.len())
                .min(bytes.len());
            if let Some(prefix) = bytes.get(..limit) {
                for chunk in prefix.as_chunks::<GLOBAL_SEQ_STUB_BYTES>().0 {
                    if let Some(stub) = GlobalSeqStub::from_bytes(chunk) {
                        if stub.global_seq > checkpoint_seq {
                            retained.push(*chunk);
                        }
                    } else {
                        break;
                    }
                }
            }
        }
        for chunk in pending {
            if let Some(stub) = GlobalSeqStub::from_bytes(&chunk)
                && stub.global_seq > checkpoint_seq
            {
                retained.push(chunk);
            }
        }

        let new_bytes = if retained.is_empty() {
            if old_bytes > 0 {
                f.file.set_len(0)?;
                if sync {
                    f.file.sync_data()?;
                }
            }
            f.write_pos = 0;
            f.alloc_len = 0;
            0u64
        } else {
            let mut flat = Vec::with_capacity(retained.len().saturating_mul(GLOBAL_SEQ_STUB_BYTES));
            for chunk in &retained {
                flat.extend_from_slice(chunk);
            }
            let tmp_path = self.path.with_extension("wal.tmp");
            {
                let tmp_file = open_rw_file_0600(&tmp_path)?;
                ensure_file_0600(&tmp_path)?;
                tmp_file.set_len(0)?;
                pwrite_all_at(&tmp_file, &flat, 0)?;
                if sync {
                    tmp_file.sync_data()?;
                }
            }
            std::fs::rename(&tmp_path, &self.path)?;
            ensure_file_0600(&self.path)?;
            f.file = open_rw_file_0600(&self.path)?;
            let new_len = u64::try_from(flat.len())
                .map_err(|_| EngineError::CapacityOverflow("gseq reset len"))?;
            f.write_pos = new_len;
            f.alloc_len = new_len;
            new_len
        };

        self.current_bytes.store(new_bytes, Ordering::Release);
        self.ticket.fetch_max(checkpoint_seq, Ordering::AcqRel);
        drop(f);
        drop(q);
        Ok(old_bytes.saturating_sub(new_bytes))
    }

    pub fn load_stub_seq_map(path: &Path) -> FxHashMap<(u64, u64), u64> {
        let mut out = FxHashMap::default();
        let Ok(bytes) = std::fs::read(path) else {
            return out;
        };
        for chunk in bytes.as_chunks::<GLOBAL_SEQ_STUB_BYTES>().0 {
            if let Some(stub) = GlobalSeqStub::from_bytes(chunk) {
                out.insert((stub.space_hash, stub.space_wal_seq), stub.global_seq);
            }
        }
        out
    }
}
