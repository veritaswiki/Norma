use std::fmt;
use std::path::PathBuf;

use norma_core::{JsonValue, parse_json_slice};
use norma_store::NormaStore;

pub const ENV_EMBED_URL: &str = "NORMA_EMBED_URL";
pub const ENV_EMBED_MODEL: &str = "NORMA_EMBED_MODEL";
pub const ENV_EMBED_TIMEOUT_MS: &str = "NORMA_EMBED_TIMEOUT_MS";
pub const ENV_EMBED_API_KEY: &str = "NORMA_EMBED_API_KEY";
pub const ENV_EMBED_AUTO_INDEX: &str = "NORMA_EMBED_AUTO_INDEX";
pub const HEADER_RECALL_MODE: &str = "x-norma-recall-mode";
pub const DEFAULT_EMBED_MODEL: &str = "disabled-zero-vector";
pub const DEFAULT_EMBED_TIMEOUT_MS: u64 = 60;

const MIN_EMBED_TIMEOUT_MS: u64 = 1;
const MAX_EMBED_TIMEOUT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallMode {
    Hybrid,
    DeterministicFallback,
}

impl RecallMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "deterministic-fallback",
            Self::DeterministicFallback => "deterministic-fallback",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedEndpoint {
    Tcp {
        host: String,
        port: u16,
        path: String,
        host_header: String,
    },
    #[cfg(unix)]
    Unix {
        socket_path: PathBuf,
        path: String,
        host_header: String,
    },
}

#[derive(Clone)]
pub struct EmbedSpiConfig {
    pub endpoint: EmbedEndpoint,
    pub model: String,
    pub timeout_ms: u64,
    pub api_key: Option<String>,
    pub auto_index: bool,
}

impl fmt::Debug for EmbedSpiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbedSpiConfig")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("timeout_ms", &self.timeout_ms)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("auto_index", &self.auto_index)
            .finish()
    }
}

impl EmbedSpiConfig {
    #[must_use]
    pub fn from_url(url: &str, model: impl Into<String>, timeout_ms: u64) -> Option<Self> {
        let endpoint = parse_embed_endpoint(url)?;
        let raw_model = model.into();
        let trimmed = raw_model.trim();
        let resolved_model = if trimmed.is_empty() {
            DEFAULT_EMBED_MODEL.to_owned()
        } else {
            trimmed.to_owned()
        };
        Some(Self {
            endpoint,
            model: resolved_model,
            timeout_ms: timeout_ms.clamp(MIN_EMBED_TIMEOUT_MS, MAX_EMBED_TIMEOUT_MS),
            api_key: None,
            auto_index: false,
        })
    }

    #[must_use]
    pub fn with_api_key(mut self, api_key: Option<String>) -> Self {
        self.api_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty() && !k.bytes().any(|b| b == b'\r' || b == b'\n'));
        self
    }

    #[must_use]
    pub const fn with_auto_index(mut self, _auto_index: bool) -> Self {
        self.auto_index = false;
        self
    }

    #[must_use]
    pub fn from_env() -> Option<Self> {
        None
    }
}

#[derive(Clone, Debug, Default)]
pub struct EmbedSpiClient {
    _retired: bool,
}

impl EmbedSpiClient {
    #[must_use]
    pub fn new(_config: Option<EmbedSpiConfig>) -> Self {
        Self { _retired: true }
    }

    #[must_use]
    pub fn disabled() -> Self {
        Self { _retired: true }
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self::disabled()
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn model(&self) -> &str {
        DEFAULT_EMBED_MODEL
    }

    pub fn embed_texts(&self, _texts: &[&str]) -> Option<Vec<Vec<f32>>> {
        None
    }

    pub fn resolve_query_seeds(
        &self,
        _store: &NormaStore,
        _space_id: &str,
        _query: &str,
    ) -> (Vec<(String, u64)>, RecallMode) {
        (Vec::new(), RecallMode::DeterministicFallback)
    }

    pub fn index_missing_atoms_chunked(
        &self,
        _store: &NormaStore,
        _space_id: &str,
        _max_total: usize,
        _chunk_size: usize,
    ) -> usize {
        0
    }

    pub fn index_missing_atoms(
        &self,
        _store: &NormaStore,
        _space_id: &str,
        _limit: usize,
    ) -> usize {
        0
    }
}

pub(crate) struct EmbedQueryPeek;

impl EmbedQueryPeek {
    pub(crate) fn from_slice(body: &[u8]) -> Option<(String, String)> {
        let val = parse_json_slice(body).ok()?;
        Self::from_value(&val)
    }

    pub(crate) fn from_value(args: &JsonValue) -> Option<(String, String)> {
        let obj = args.as_object()?;
        let q = obj.get("query")?.as_str()?.trim().to_owned();
        if q.is_empty() {
            return None;
        }
        let sp = obj
            .get("space_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("global")
            .to_owned();
        Some((sp, q))
    }
}

fn normalize_embed_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == b' ')
    {
        return None;
    }
    if trimmed.is_empty() || trimmed == "/" {
        Some("/v1/embeddings".to_owned())
    } else if trimmed.starts_with('/') {
        Some(trimmed.to_owned())
    } else {
        Some(format!("/{trimmed}"))
    }
}

#[cfg(unix)]
fn percent_decode_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = *bytes.get(i)?;
        if b == b'%' {
            let hi = bytes.get(i + 1).copied()?;
            let lo = bytes.get(i + 2).copied()?;
            let hex_val = |c: u8| -> Option<u8> {
                match c {
                    b'0'..=b'9' => Some(c - b'0'),
                    b'a'..=b'f' => Some(c - b'a' + 10),
                    b'A'..=b'F' => Some(c - b'A' + 10),
                    _ => None,
                }
            };
            out.push((hex_val(hi)? << 4) | hex_val(lo)?);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn parse_embed_endpoint(raw: &str) -> Option<EmbedEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b == b'\r' || b == b'\n') {
        return None;
    }
    #[cfg(unix)]
    if let Some(rest) = trimmed.strip_prefix("unix://") {
        let (sock, raw_path) = match rest.split_once('|') {
            Some((s, p)) => (s.trim(), p),
            None => (rest.trim(), "/v1/embeddings"),
        };
        if sock.is_empty() {
            return None;
        }
        let path = normalize_embed_path(raw_path)?;
        return Some(EmbedEndpoint::Unix {
            socket_path: PathBuf::from(sock),
            path,
            host_header: "localhost".to_owned(),
        });
    }
    #[cfg(unix)]
    if let Some(rest) = trimmed.strip_prefix("http+unix://") {
        let (enc_sock, raw_path) = match rest.split_once('/') {
            Some((s, p)) => (s, format!("/{p}")),
            None => (rest, "/v1/embeddings".to_owned()),
        };
        let sock = percent_decode_path(enc_sock)?;
        if sock.is_empty() {
            return None;
        }
        let path = normalize_embed_path(&raw_path)?;
        return Some(EmbedEndpoint::Unix {
            socket_path: PathBuf::from(sock),
            path,
            host_header: "localhost".to_owned(),
        });
    }
    let rest = trimmed.strip_prefix("http://")?;
    let (authority, raw_path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/v1/embeddings".to_owned()),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let (h, tail) = after_open.split_once(']')?;
        let port = if let Some(p_str) = tail.strip_prefix(':') {
            p_str.parse::<u16>().ok()?
        } else if tail.is_empty() {
            80
        } else {
            return None;
        };
        (h.to_owned(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        (h.to_owned(), p_str.parse::<u16>().ok()?)
    } else {
        (authority.to_owned(), 80)
    };
    if host.is_empty() || port == 0 {
        return None;
    }
    let path = normalize_embed_path(&raw_path)?;
    Some(EmbedEndpoint::Tcp {
        host,
        port,
        path,
        host_header: authority.to_owned(),
    })
}

#[cfg(test)]
#[path = "embed_spi_test.rs"]
mod tests;
