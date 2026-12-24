use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use norma_core::compact_codec;

use crate::MAX_REQUEST_BODY_BYTES;
use crate::error::ServerError;

pub const NRM2_MAGIC: [u8; 4] = *b"NRM2";
pub const NRM2_VERSION: u16 = 1;
pub const NRM2_HEADER_LEN: usize = 24;
pub const NRM2_FLAG_COMPRESSED: u16 = 1 << 0;
pub const NRM2_FLAG_ERROR: u16 = 1 << 1;
pub const MAX_UDS_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_UDS_MAX_IN_FLIGHT: usize = 64;
pub const UDS_IO_TIMEOUT: Duration = Duration::from_secs(30);

pub const STATUS_OK: u16 = 0;
pub const STATUS_BAD_REQUEST: u16 = 400;
pub const STATUS_FORBIDDEN: u16 = 403;
pub const STATUS_PAYLOAD_TOO_LARGE: u16 = 413;
pub const STATUS_SECRET_REJECTED: u16 = 422;
pub const STATUS_INTERNAL: u16 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum UdsOpcode {
    Ping = 1,
    Initialize = 2,
    ToolsList = 3,
    ToolCall = 4,
    Compile = 5,
    Recall = 6,
    Deref = 7,
    AssertBatch = 8,
    Status = 9,
    PrefixHash = 10,
    Shutdown = 11,
    IngestSessions = 12,
}

impl UdsOpcode {
    #[must_use]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Ping),
            2 => Some(Self::Initialize),
            3 => Some(Self::ToolsList),
            4 => Some(Self::ToolCall),
            5 => Some(Self::Compile),
            6 => Some(Self::Recall),
            7 => Some(Self::Deref),
            8 => Some(Self::AssertBatch),
            9 => Some(Self::Status),
            10 => Some(Self::PrefixHash),
            11 => Some(Self::Shutdown),
            12 => Some(Self::IngestSessions),
            _ => None,
        }
    }

    #[must_use]
    pub const fn max_payload_bytes(self) -> usize {
        match self {
            Self::AssertBatch | Self::IngestSessions => MAX_UDS_FRAME_BYTES,
            _ => MAX_REQUEST_BODY_BYTES,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nrm2Header {
    pub magic: [u8; 4],
    pub version: u16,
    pub flags: u16,
    pub opcode: u16,
    pub status_code: u16,
    pub payload_len: u32,
    pub request_id: u64,
}

impl Nrm2Header {
    #[must_use]
    pub fn new(
        opcode: u16,
        status_code: u16,
        flags: u16,
        payload_len: u32,
        request_id: u64,
    ) -> Self {
        Self {
            magic: NRM2_MAGIC,
            version: NRM2_VERSION,
            flags,
            opcode,
            status_code,
            payload_len,
            request_id,
        }
    }

    #[must_use]
    pub fn encode(&self) -> [u8; NRM2_HEADER_LEN] {
        let mut out = [0u8; NRM2_HEADER_LEN];
        let mut put = |range: std::ops::Range<usize>, src: &[u8]| {
            if let Some(dst) = out.get_mut(range) {
                dst.copy_from_slice(src);
            }
        };
        put(0..4, &self.magic);
        put(4..6, &self.version.to_le_bytes());
        put(6..8, &self.flags.to_le_bytes());
        put(8..10, &self.opcode.to_le_bytes());
        put(10..12, &self.status_code.to_le_bytes());
        put(12..16, &self.payload_len.to_le_bytes());
        put(16..24, &self.request_id.to_le_bytes());
        out
    }

    pub fn decode(buf: &[u8; NRM2_HEADER_LEN]) -> Result<Self, String> {
        let magic = [buf[0], buf[1], buf[2], buf[3]];
        if magic != NRM2_MAGIC {
            return Err(format!("invalid NRM2 magic: {magic:?}"));
        }
        let version = u16::from_le_bytes([buf[4], buf[5]]);
        if version != NRM2_VERSION {
            return Err(format!("unsupported NRM2 version: {version}"));
        }
        Ok(Self {
            magic,
            version,
            flags: u16::from_le_bytes([buf[6], buf[7]]),
            opcode: u16::from_le_bytes([buf[8], buf[9]]),
            status_code: u16::from_le_bytes([buf[10], buf[11]]),
            payload_len: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
            request_id: u64::from_le_bytes([
                buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23],
            ]),
        })
    }
}

pub fn write_nrm2_frame<W: Write>(
    writer: &mut W,
    opcode: u16,
    status_code: u16,
    mut flags: u16,
    request_id: u64,
    payload: &[u8],
) -> Result<(), ServerError> {
    let wire_bytes: std::borrow::Cow<'_, [u8]> = if (flags & NRM2_FLAG_COMPRESSED) != 0 {
        std::borrow::Cow::Owned(compact_codec::compress_frame(payload))
    } else {
        std::borrow::Cow::Borrowed(payload)
    };
    let Ok(payload_len) = u32::try_from(wire_bytes.len()) else {
        return Err(ServerError::Runtime("UDS frame exceeds u32 length".into()));
    };
    if payload_len as usize > MAX_UDS_FRAME_BYTES {
        flags |= NRM2_FLAG_ERROR;
    }
    let hdr = Nrm2Header::new(opcode, status_code, flags, payload_len, request_id);
    writer.write_all(&hdr.encode())?;
    if !wire_bytes.is_empty() {
        writer.write_all(&wire_bytes)?;
    }
    writer.flush()?;
    Ok(())
}

pub fn read_nrm2_frame<R: Read>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<(Nrm2Header, Vec<u8>)>, ServerError> {
    let mut hdr_buf = [0u8; NRM2_HEADER_LEN];
    let mut read = 0usize;
    while read < NRM2_HEADER_LEN {
        let Some(dst) = hdr_buf.get_mut(read..) else {
            break;
        };
        match reader.read(dst) {
            Ok(0) => {
                if read == 0 {
                    return Ok(None);
                }
                return Err(ServerError::Io(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "truncated NRM2 header",
                )));
            }
            Ok(n) => read += n,
            Err(e) => return Err(ServerError::Io(e)),
        }
    }
    let hdr = Nrm2Header::decode(&hdr_buf).map_err(ServerError::Runtime)?;
    let len = hdr.payload_len as usize;
    if len > max_bytes {
        return Err(ServerError::Runtime(format!(
            "frame payload_len {len} exceeds maximum {max_bytes}"
        )));
    }
    let mut raw = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut raw)?;
    }
    let decoded = if (hdr.flags & NRM2_FLAG_COMPRESSED) != 0 {
        decompress_nrm2_payload(&raw, max_bytes).map_err(|e| match e {
            CompressedFrameBoundError::PayloadTooLarge(declared) => ServerError::Runtime(format!(
                "decompressed frame length {declared} exceeds maximum {max_bytes}"
            )),
            CompressedFrameBoundError::Malformed(detail) => {
                ServerError::Runtime(format!("NCZ2 decompress failed: {detail}"))
            }
        })?
    } else {
        raw
    };
    Ok(Some((hdr, decoded)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompressedFrameBoundError {
    PayloadTooLarge(u64),
    Malformed(String),
}

pub(crate) fn validate_compressed_bounds(
    raw: &[u8],
    max_bytes: usize,
) -> Result<(), CompressedFrameBoundError> {
    let is_v2 = raw.starts_with(&compact_codec::COMPACT_FRAME_V2_MAGIC);
    let is_v1 = !is_v2 && raw.starts_with(&compact_codec::COMPACT_FRAME_MAGIC);
    if !is_v1 && !is_v2 {
        return Ok(());
    }
    let flags = *raw.get(4).ok_or_else(|| {
        CompressedFrameBoundError::Malformed("truncated compact frame header".into())
    })?;
    let mut pos = 5usize;
    let raw_len_u64 = compact_codec::read_u64_leb128(raw, &mut pos).ok_or_else(|| {
        CompressedFrameBoundError::Malformed("invalid compact frame raw_len".into())
    })?;
    if raw_len_u64 > max_bytes as u64 {
        return Err(CompressedFrameBoundError::PayloadTooLarge(raw_len_u64));
    }
    if is_v1 && flags == 0x02 {
        let lz_len_u64 = compact_codec::read_u64_leb128(raw, &mut pos).ok_or_else(|| {
            CompressedFrameBoundError::Malformed("invalid huffman lz77_len".into())
        })?;
        let max_lz = (max_bytes as u64).saturating_mul(2).saturating_add(64);
        if lz_len_u64 > max_lz {
            return Err(CompressedFrameBoundError::PayloadTooLarge(lz_len_u64));
        }
    }
    Ok(())
}

pub(crate) fn decompress_nrm2_payload(
    raw: &[u8],
    max_bytes: usize,
) -> Result<Vec<u8>, CompressedFrameBoundError> {
    validate_compressed_bounds(raw, max_bytes)?;
    let dec = compact_codec::decompress_frame(raw)
        .map_err(|e| CompressedFrameBoundError::Malformed(e.to_string()))?;
    if dec.len() > max_bytes {
        return Err(CompressedFrameBoundError::PayloadTooLarge(dec.len() as u64));
    }
    Ok(dec.into_owned())
}

#[derive(Clone, Debug)]
pub struct UdsConfig {
    pub socket_path: PathBuf,
    pub max_in_flight: usize,
    pub strict_ingress_reject: bool,
}

impl UdsConfig {
    #[must_use]
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            max_in_flight: DEFAULT_UDS_MAX_IN_FLIGHT,
            strict_ingress_reject: false,
        }
    }

    #[must_use]
    pub const fn with_max_in_flight(mut self, max_in_flight: usize) -> Self {
        self.max_in_flight = max_in_flight;
        self
    }

    #[must_use]
    pub const fn with_strict_ingress_reject(mut self, strict: bool) -> Self {
        self.strict_ingress_reject = strict;
        self
    }
}

pub(crate) struct InFlightGate {
    max: usize,
    state: Mutex<usize>,
    cvar: Condvar,
}

impl InFlightGate {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            state: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    pub(crate) fn acquire(self: &Arc<Self>) -> InFlightPermit {
        let mut active = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active >= self.max {
            active = self
                .cvar
                .wait(active)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *active += 1;
        InFlightPermit {
            gate: Arc::clone(self),
        }
    }

    pub(crate) fn wait_idle(&self) {
        let mut active = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active > 0 {
            active = self
                .cvar
                .wait(active)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

pub(crate) struct InFlightPermit {
    gate: Arc<InFlightGate>,
}

impl Drop for InFlightPermit {
    fn drop(&mut self) {
        let mut active = self
            .gate
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = active.saturating_sub(1);
        self.gate.cvar.notify_all();
    }
}
