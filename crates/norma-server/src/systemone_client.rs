use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use norma_core::{
    Redactor, SystemOneBatchResponse, SystemOneQuestionSpec, build_systemone_batch_payload,
    parse_systemone_batch_response_for_specs,
};

use crate::distill_http::{
    DistillHttpError, HttpRetryPolicy, parse_http_endpoint, post_json_with_retry,
};

pub const DEFAULT_JEV_DECISION_MODEL: &str = "typesafe/jev-latest";
pub const ENV_NORMA_DECISION_URL: &str = "NORMA_DECISION_URL";
pub const ENV_NORMA_DECISION_MODEL: &str = "NORMA_DECISION_MODEL";
pub const ENV_NORMA_DECISION_BEARER: &str = "NORMA_DECISION_BEARER";
pub const ENV_NORMA_JEV_RUNTIME: &str = "NORMA_JEV_RUNTIME";
pub const ENV_NORMA_DECISION_TIMEOUT_MS: &str = "NORMA_DECISION_TIMEOUT_MS";
pub const DEFAULT_SYSTEMONE_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_SYSTEMONE_MAX_RETRIES: u8 = 1;
pub const DEFAULT_SYSTEMONE_RETRY_BASE_MS: u64 = 25;
pub const DEFAULT_CIRCUIT_BREAKER_THRESHOLD: u32 = 3;
pub const DEFAULT_CIRCUIT_BREAKER_COOLDOWN_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JevRuntimeMode {
    #[default]
    Off,
    Shadow,
    Auto,
    Active,
}

impl JevRuntimeMode {
    #[must_use]
    pub fn parse_flag(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" | "live" | "always" | "on" | "1" | "true" | "yes" => Self::Active,
            "auto" | "adaptive" | "hybrid" => Self::Auto,
            "shadow" | "dry" | "observe" => Self::Shadow,
            _ => Self::Off,
        }
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[derive(Clone)]
pub struct SystemOneClientConfig {
    pub runtime_mode: JevRuntimeMode,
    pub endpoint_url: Option<String>,
    pub model: String,
    pub bearer: Option<String>,
    pub timeout: Duration,
    pub max_retries: u8,
    pub retry_base_delay: Duration,
    pub breaker_failure_threshold: u32,
    pub breaker_cooldown: Duration,
}

impl fmt::Debug for SystemOneClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemOneClientConfig")
            .field("runtime_mode", &self.runtime_mode)
            .field("endpoint_url", &self.endpoint_url)
            .field("model", &self.model)
            .field("bearer", &self.bearer.as_ref().map(|_| "[REDACTED]"))
            .field("timeout", &self.timeout)
            .field("max_retries", &self.max_retries)
            .field("breaker_failure_threshold", &self.breaker_failure_threshold)
            .field("breaker_cooldown", &self.breaker_cooldown)
            .finish()
    }
}

impl SystemOneClientConfig {
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            runtime_mode: JevRuntimeMode::Off,
            endpoint_url: None,
            model: DEFAULT_JEV_DECISION_MODEL.to_string(),
            bearer: None,
            timeout: Duration::from_millis(DEFAULT_SYSTEMONE_TIMEOUT_MS),
            max_retries: DEFAULT_SYSTEMONE_MAX_RETRIES,
            retry_base_delay: Duration::from_millis(DEFAULT_SYSTEMONE_RETRY_BASE_MS),
            breaker_failure_threshold: DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
            breaker_cooldown: Duration::from_millis(DEFAULT_CIRCUIT_BREAKER_COOLDOWN_MS),
        }
    }

    #[must_use]
    pub fn new(endpoint_url: impl Into<String>) -> Self {
        let mut cfg = Self::disabled();
        let url = endpoint_url.into().trim().to_string();
        if !url.is_empty() {
            cfg.runtime_mode = JevRuntimeMode::Active;
            cfg.endpoint_url = Some(url);
        }
        cfg
    }

    #[must_use]
    pub fn from_env() -> Self {
        let endpoint_url = env_non_empty(ENV_NORMA_DECISION_URL);
        let strict_zero_llm = crate::distill_worker::zero_llm_strict_from_env();
        let runtime_mode = match env_non_empty(ENV_NORMA_JEV_RUNTIME) {
            Some(flag) => JevRuntimeMode::parse_flag(&flag),
            None if !strict_zero_llm && endpoint_url.is_some() => JevRuntimeMode::Auto,
            None => JevRuntimeMode::Off,
        };
        let model = env_non_empty(ENV_NORMA_DECISION_MODEL)
            .unwrap_or_else(|| DEFAULT_JEV_DECISION_MODEL.to_string());
        let bearer = env_non_empty(ENV_NORMA_DECISION_BEARER);
        let timeout_ms = env_non_empty(ENV_NORMA_DECISION_TIMEOUT_MS)
            .and_then(|s| s.parse::<u64>().ok())
            .map_or(DEFAULT_SYSTEMONE_TIMEOUT_MS, |n| n.clamp(100, 30_000));
        Self {
            runtime_mode,
            endpoint_url,
            model,
            bearer,
            timeout: Duration::from_millis(timeout_ms),
            max_retries: DEFAULT_SYSTEMONE_MAX_RETRIES,
            retry_base_delay: Duration::from_millis(DEFAULT_SYSTEMONE_RETRY_BASE_MS),
            breaker_failure_threshold: DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
            breaker_cooldown: Duration::from_millis(DEFAULT_CIRCUIT_BREAKER_COOLDOWN_MS),
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.runtime_mode != JevRuntimeMode::Off
            && self
                .endpoint_url
                .as_deref()
                .is_some_and(|u| parse_http_endpoint(u).is_ok())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemOneClientError {
    Disabled,
    CircuitOpen { remaining_ms: u64 },
    InvalidRequest(String),
    HttpStatus { status: u16, latency_ms: u64 },
    Transport(String),
    ParseError(String),
}

impl fmt::Display for SystemOneClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "systemone client is disabled"),
            Self::CircuitOpen { remaining_ms } => {
                write!(f, "systemone circuit open for {remaining_ms}ms")
            }
            Self::InvalidRequest(msg) => write!(f, "invalid systemone request: {msg}"),
            Self::HttpStatus { status, latency_ms } => {
                write!(
                    f,
                    "systemone returned http status {status} after {latency_ms}ms"
                )
            }
            Self::Transport(msg) => write!(f, "systemone transport error: {msg}"),
            Self::ParseError(msg) => write!(f, "systemone response parse error: {msg}"),
        }
    }
}

impl std::error::Error for SystemOneClientError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemOneCallOutcome {
    pub response: SystemOneBatchResponse,
    pub latency_ms: u64,
    pub attempts: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemOneClientStats {
    pub consecutive_failures: u32,
    pub is_open: bool,
    pub total_calls: u64,
    pub total_failures: u64,
    pub total_short_circuits: u64,
}

#[derive(Default)]
struct CircuitBreakerState {
    consecutive_failures: u32,
    open_until: Option<Instant>,
    total_calls: u64,
    total_failures: u64,
    total_short_circuits: u64,
}

pub struct SystemOneClient {
    config: SystemOneClientConfig,
    breaker: Mutex<CircuitBreakerState>,
}

impl fmt::Debug for SystemOneClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemOneClient")
            .field("config", &self.config)
            .field("stats", &self.stats())
            .finish()
    }
}

impl SystemOneClient {
    #[must_use]
    pub fn new(config: SystemOneClientConfig) -> Self {
        Self {
            config,
            breaker: Mutex::new(CircuitBreakerState::default()),
        }
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self::new(SystemOneClientConfig::from_env())
    }

    #[must_use]
    pub fn config(&self) -> &SystemOneClientConfig {
        &self.config
    }

    #[must_use]
    pub fn runtime_mode(&self) -> JevRuntimeMode {
        self.config.runtime_mode
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    #[must_use]
    pub fn stats(&self) -> SystemOneClientStats {
        let guard = self
            .breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let is_open = guard.open_until.is_some_and(|until| Instant::now() < until);
        SystemOneClientStats {
            consecutive_failures: guard.consecutive_failures,
            is_open,
            total_calls: guard.total_calls,
            total_failures: guard.total_failures,
            total_short_circuits: guard.total_short_circuits,
        }
    }

    fn check_breaker_open(&self) -> Result<(), SystemOneClientError> {
        let mut guard = self
            .breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(until) = guard.open_until {
            let now = Instant::now();
            if now < until {
                guard.total_short_circuits = guard.total_short_circuits.saturating_add(1);
                let remaining_ms = u64::try_from(until.saturating_duration_since(now).as_millis())
                    .unwrap_or(u64::MAX);
                return Err(SystemOneClientError::CircuitOpen { remaining_ms });
            }
            guard.open_until = None;
        }
        guard.total_calls = guard.total_calls.saturating_add(1);
        Ok(())
    }

    fn record_success(&self) {
        let mut guard = self
            .breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.consecutive_failures = 0;
        guard.open_until = None;
    }

    fn record_failure(&self) {
        let mut guard = self
            .breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
        guard.total_failures = guard.total_failures.saturating_add(1);
        let threshold = self.config.breaker_failure_threshold.max(1);
        if guard.consecutive_failures >= threshold {
            guard.open_until = Some(Instant::now() + self.config.breaker_cooldown);
        }
    }

    pub fn evaluate_batch(
        &self,
        state: &str,
        questions: &[SystemOneQuestionSpec],
    ) -> Result<SystemOneCallOutcome, SystemOneClientError> {
        if !self.is_enabled() {
            return Err(SystemOneClientError::Disabled);
        }
        let Some(endpoint_url) = self.config.endpoint_url.as_deref() else {
            return Err(SystemOneClientError::Disabled);
        };
        self.check_breaker_open()?;

        let payload = build_systemone_batch_payload(&self.config.model, state, questions)
            .map_err(|e| SystemOneClientError::InvalidRequest(e.to_string()))?;

        let policy = HttpRetryPolicy {
            timeout: self.config.timeout,
            max_retries: self.config.max_retries,
            retry_base_delay: self.config.retry_base_delay,
        };
        let http_resp = match post_json_with_retry(
            "systemone",
            endpoint_url,
            &payload,
            self.config.bearer.as_deref(),
            policy,
        ) {
            Ok(resp) => resp,
            Err(err) => {
                self.record_failure();
                return Err(map_http_err(err));
            }
        };

        if !(200..300).contains(&http_resp.status) {
            self.record_failure();
            return Err(SystemOneClientError::HttpStatus {
                status: http_resp.status,
                latency_ms: http_resp.latency_ms,
            });
        }

        let safe_body = Redactor::global().redact_cow(&http_resp.body);
        let parsed = match parse_systemone_batch_response_for_specs(safe_body.as_ref(), questions) {
            Ok(resp) => resp,
            Err(err) => {
                self.record_failure();
                let safe_msg = Redactor::global().redact_cow(&err.to_string()).into_owned();
                return Err(SystemOneClientError::ParseError(safe_msg));
            }
        };

        self.record_success();
        Ok(SystemOneCallOutcome {
            response: parsed,
            latency_ms: http_resp.latency_ms,
            attempts: http_resp.attempts,
        })
    }

    #[must_use]
    pub fn evaluate_batch_or_fallback(
        &self,
        state: &str,
        questions: &[SystemOneQuestionSpec],
    ) -> Option<SystemOneCallOutcome> {
        self.evaluate_batch(state, questions).ok()
    }
}

fn map_http_err(err: DistillHttpError) -> SystemOneClientError {
    let safe_msg = Redactor::global().redact_cow(&err.to_string()).into_owned();
    SystemOneClientError::Transport(safe_msg)
}
