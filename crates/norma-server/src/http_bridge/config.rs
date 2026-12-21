use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::auth_policy::{AuthPolicyTable, ScopedKeyRecord, SpacePermission};
use crate::error::ServerError;
use crate::uds_frame::DEFAULT_UDS_MAX_IN_FLIGHT;

use super::wire::{is_valid_host_entry, parse_allowed_hosts};

pub const ENV_ALLOWED_HOSTS: &str = "NORMA_ALLOWED_HOSTS";

#[derive(Clone)]
pub struct HttpBridgeConfig {
    pub bind_addr: SocketAddr,
    pub uds_socket_path: PathBuf,
    pub allow_non_loopback: bool,
    pub auth_token: Option<String>,
    pub auth_policy: Option<Arc<AuthPolicyTable>>,
    pub allowed_hosts: Vec<String>,
    pub max_in_flight: usize,
}

impl fmt::Debug for HttpBridgeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tok = self.auth_token.as_ref().map(|_| "[REDACTED]");
        let nkeys = self.auth_policy.as_ref().map_or(0, |p| p.keys.len());
        f.debug_struct("HttpBridgeConfig")
            .field("bind_addr", &self.bind_addr)
            .field("uds_socket_path", &self.uds_socket_path)
            .field("allow_non_loopback", &self.allow_non_loopback)
            .field("auth_token", &tok)
            .field("auth_policy_key_count", &nkeys)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("max_in_flight", &self.max_in_flight)
            .finish()
    }
}

impl HttpBridgeConfig {
    #[must_use]
    pub fn new(bind_addr: SocketAddr, uds_socket_path: PathBuf) -> Self {
        Self {
            bind_addr,
            uds_socket_path,
            allow_non_loopback: false,
            auth_token: None,
            auth_policy: None,
            allowed_hosts: Vec::new(),
            max_in_flight: DEFAULT_UDS_MAX_IN_FLIGHT,
        }
    }

    #[must_use]
    pub fn with_allowed_hosts(mut self, hosts: impl IntoIterator<Item = String>) -> Self {
        self.allowed_hosts = hosts.into_iter().collect();
        self
    }

    #[must_use]
    pub fn with_auth_token(mut self, token: Option<String>) -> Self {
        self.auth_token = token;
        self
    }

    #[must_use]
    pub fn with_auth_policy(mut self, auth_policy: Option<Arc<AuthPolicyTable>>) -> Self {
        self.auth_policy = auth_policy;
        self
    }

    #[must_use]
    pub fn with_allow_non_loopback(mut self, allow: bool) -> Self {
        self.allow_non_loopback = allow;
        self
    }

    #[must_use]
    pub fn with_max_in_flight(mut self, max_in_flight: usize) -> Self {
        self.max_in_flight = max_in_flight.max(1);
        self
    }

    pub fn apply_env(mut self) -> Result<Self, ServerError> {
        if let Ok(raw) = std::env::var(ENV_ALLOWED_HOSTS) {
            for host in parse_allowed_hosts(&raw)? {
                if !self
                    .allowed_hosts
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&host))
                {
                    self.allowed_hosts.push(host);
                }
            }
        }
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), ServerError> {
        if let Some(policy) = &self.auth_policy {
            if policy.strict_ingress_reject_default {
                return Err(ServerError::Runtime(
                    "HTTP bridge cannot enforce per-policy strict rejection".into(),
                ));
            }
            let mut digests = std::collections::HashSet::new();
            for key in &policy.keys {
                if key.key_id.trim().is_empty()
                    || key.permissions.is_empty()
                    || key.allowed_spaces.is_empty()
                    || key.token_blake3_hex.len() != 64
                    || !key.token_blake3_hex.bytes().all(|b| b.is_ascii_hexdigit())
                    || !digests.insert(key.token_blake3_hex.to_ascii_lowercase())
                {
                    return Err(ServerError::Runtime(
                        "Invalid or ambiguous HTTP bridge identity".into(),
                    ));
                }
            }
        }
        let now_ms = current_unix_ms();
        let has_admin_pol = self.auth_policy.as_ref().is_some_and(|p| {
            p.keys
                .iter()
                .any(|k| k.is_active_at(now_ms) && is_unrestricted_admin_record(k))
        });
        if !self.bind_addr.ip().is_loopback()
            && !(self.allow_non_loopback && (self.active_auth_token().is_some() || has_admin_pol))
        {
            return Err(ServerError::NonLoopbackRejected {
                addr: self.bind_addr.to_string(),
            });
        }
        if self
            .auth_token
            .as_deref()
            .is_some_and(|t| t.trim().is_empty())
        {
            return Err(ServerError::Runtime(
                "http-uds bridge auth_token must not be empty or whitespace-only".into(),
            ));
        }
        for host in &self.allowed_hosts {
            if !is_valid_host_entry(host) {
                return Err(ServerError::InvalidAllowedHost { host: host.clone() });
            }
        }
        Ok(())
    }

    fn active_auth_token(&self) -> Option<&str> {
        self.auth_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
    }
}

pub(crate) fn is_unrestricted_admin_record(rec: &ScopedKeyRecord) -> bool {
    rec.permissions.contains(&SpacePermission::Admin)
        && rec.allowed_spaces.contains("*")
        && !rec.strict_ingress_reject
}

pub(crate) fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
