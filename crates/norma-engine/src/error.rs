use std::fmt;

#[derive(Debug)]
pub enum EngineError {
    InvalidMagic([u8; 4]),
    UnsupportedVersion(u16),
    CorruptChecksum { page_id: u32 },
    TruncatedInput { expected: usize, actual: usize },
    UnalignedOffset { offset: usize, align: usize },
    InvalidUtf8,
    InvalidSectionTag(u16),
    OutOfBounds { index: usize, len: usize },
    CapacityOverflow(&'static str),
    Codec(String),
    Io(std::io::Error),
}

impl From<std::io::Error> for EngineError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic(m) => write!(
                f,
                "invalid NMG1 magic: {m:?} (incompatible storage format; rebuild required)"
            ),
            Self::UnsupportedVersion(v) => write!(
                f,
                "unsupported NMG1 version: {v} (incompatible storage format; rebuild required)"
            ),
            Self::CorruptChecksum { page_id } => {
                write!(
                    f,
                    "corrupt page checksum on page {page_id} (storage snapshot damaged; rebuild required)"
                )
            }
            Self::TruncatedInput { expected, actual } => {
                write!(
                    f,
                    "truncated input: expected {expected} bytes, got {actual} (incomplete storage snapshot; rebuild required)"
                )
            }
            Self::UnalignedOffset { offset, align } => {
                write!(
                    f,
                    "unaligned offset {offset} for alignment {align} (corrupt or truncated storage snapshot; rebuild required)"
                )
            }
            Self::InvalidUtf8 => f.write_str("invalid UTF-8"),
            Self::InvalidSectionTag(tag) => write!(f, "invalid section tag: {tag}"),
            Self::OutOfBounds { index, len } => {
                write!(f, "index {index} out of bounds for length {len}")
            }
            Self::CapacityOverflow(ctx) => write!(f, "capacity overflow: {ctx}"),
            Self::Codec(msg) => write!(f, "codec error: {msg}"),
            Self::Io(err) => write!(f, "io error: {err}"),
        }
    }
}

impl std::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

pub type EngineResult<T> = Result<T, EngineError>;
