use std::fmt;
use std::process::ExitCode;

#[derive(Debug)]
pub enum CliError {
    InvalidArgument(String),
    Store(norma_store::StoreError),
    Server(norma_server::ServerError),
    Core(norma_core::CoreError),
    Io(std::io::Error),
    Json(norma_core::JsonError),
    CheckFailed(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::Store(e) => write!(f, "storage error: {e}"),
            Self::Server(e) => write!(f, "server error: {e}"),
            Self::Core(e) => write!(f, "core error: {e}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Json(e) => write!(f, "JSON serialization error: {e}"),
            Self::CheckFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            Self::Server(e) => Some(e),
            Self::Core(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Json(e) => Some(e),
            Self::InvalidArgument(_) | Self::CheckFailed(_) => None,
        }
    }
}

impl From<norma_store::StoreError> for CliError {
    fn from(e: norma_store::StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<norma_server::ServerError> for CliError {
    fn from(e: norma_server::ServerError) -> Self {
        Self::Server(e)
    }
}

impl From<norma_core::CoreError> for CliError {
    fn from(e: norma_core::CoreError) -> Self {
        Self::Core(e)
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<norma_core::JsonError> for CliError {
    fn from(e: norma_core::JsonError) -> Self {
        Self::Json(e)
    }
}

impl CliError {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::InvalidArgument(_) => ExitCode::from(2),
            _ => ExitCode::FAILURE,
        }
    }

    #[must_use]
    pub const fn already_reported(&self) -> bool {
        matches!(self, Self::CheckFailed(_))
    }
}
