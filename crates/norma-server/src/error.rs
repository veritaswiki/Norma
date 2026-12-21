use std::fmt;

#[derive(Debug)]
pub enum ServerError {
    InvalidUdsPath {
        path: String,
        reason: String,
    },
    NonLoopbackRejected {
        addr: String,
    },
    InvalidAllowedHost {
        host: String,
    },
    Bind {
        addr: String,
        source: std::io::Error,
    },
    Io(std::io::Error),
    Store(norma_store::StoreError),
    Json(norma_core::JsonError),
    Runtime(String),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUdsPath { path, reason } => {
                write!(f, "invalid UDS socket path '{path}': {reason}")
            }
            Self::NonLoopbackRejected { addr } => {
                write!(
                    f,
                    "refusing to bind non-loopback address {addr} without explicit allow_non_loopback and auth"
                )
            }
            Self::InvalidAllowedHost { host } => {
                write!(f, "invalid NORMA_ALLOWED_HOSTS entry '{host}'")
            }
            Self::Bind { addr, source } => {
                write!(f, "failed to bind listener on {addr}: {source}")
            }
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Json(e) => write!(f, "json error: {e}"),
            Self::Runtime(msg) => write!(f, "server runtime error: {msg}"),
        }
    }
}

impl std::error::Error for ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bind { source, .. } => Some(source),
            Self::Io(e) => Some(e),
            Self::Store(e) => Some(e),
            Self::Json(e) => Some(e),
            Self::InvalidUdsPath { .. }
            | Self::NonLoopbackRejected { .. }
            | Self::InvalidAllowedHost { .. }
            | Self::Runtime(_) => None,
        }
    }
}

impl From<std::io::Error> for ServerError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<norma_store::StoreError> for ServerError {
    fn from(e: norma_store::StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<norma_core::JsonError> for ServerError {
    fn from(e: norma_core::JsonError) -> Self {
        Self::Json(e)
    }
}
