pub mod auth_policy;
mod blob_bridge;
mod distill_http;
pub mod distill_worker;
mod drilldown_s2;
mod drilldown_s2_text;
pub mod embed_spi;
pub mod error;
pub mod firewall;
pub mod http_bridge;
mod iterative_planner;
pub mod jev_consolidator;
pub mod jev_rerank;
pub mod mcp_dispatch;
mod query_view;
pub mod schemas;
mod service;
pub mod stdio;
#[cfg(test)]
mod sync_delta;
pub mod systemone_client;
pub mod uds;
mod uds_frame;

pub const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

pub use auth_policy::{AuthPolicyTable, CallerContext, ScopedKeyRecord, SpacePermission};
pub use distill_worker::{
    DistillEventPage, DistillTickReport, DistillWorker, DistillWorkerConfig, DistillWorkerHandle,
    EventCursorSource, StoreEventCursor, maybe_spawn_from_env, parse_sync_delta_page,
    spawn_distill_worker,
};
pub use embed_spi::{
    DEFAULT_EMBED_MODEL, DEFAULT_EMBED_TIMEOUT_MS, ENV_EMBED_API_KEY, ENV_EMBED_MODEL,
    ENV_EMBED_TIMEOUT_MS, ENV_EMBED_URL, EmbedEndpoint, EmbedSpiClient, EmbedSpiConfig,
    HEADER_RECALL_MODE, RecallMode,
};
pub use error::ServerError;
pub use http_bridge::{
    ENV_ALLOWED_HOSTS, HEADER_MCP_SESSION_ID, HttpBridgeConfig, HttpBridgeHandle, is_allowed_host,
    is_allowed_origin, is_loopback_host, is_valid_host_entry, parse_allowed_hosts,
    serve_http_bridge, spawn_http_bridge,
};
pub use jev_consolidator::{
    JEV_CONSOLIDATOR_ACTOR, JEV_FACET_MIN_PROB_MILLI, JEV_LEDGER_MIN_CONF_MILLI,
    JEV_PLOT_PIVOT_MIN_SCORE_MILLI, JevConsolidationSummary, JevSessionConsolidator,
};
pub use jev_rerank::{
    AbstentionVerdict, DEFAULT_EPOCH_CACHE_CAPACITY, DEFAULT_FORCE_ABSTAIN_THRESHOLD_MILLI,
    DEFAULT_FORCE_ANSWER_THRESHOLD_MILLI, EpochCacheKey, EpochCacheStats, EpochVerdictCache,
    JEV_Q_ANSWERABLE, JEV_Q_CATEGORY, JEV_RERANK_MAX_CANDIDATES, JEV_RERANK_SNIPPET_MAX_CHARS,
    JevRankedCandidate, JevRerankCandidate, JevRerankRequest, JevRerankResult, JevRerankSource,
    JevWidePoolReranker,
};
pub use mcp_dispatch::McpDispatcher;
pub use stdio::{StdioConfig, run_stdio, run_stdio_io, run_stdio_io_with_embed_spi};
pub use systemone_client::{
    DEFAULT_CIRCUIT_BREAKER_COOLDOWN_MS, DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
    DEFAULT_JEV_DECISION_MODEL, DEFAULT_SYSTEMONE_MAX_RETRIES, DEFAULT_SYSTEMONE_RETRY_BASE_MS,
    DEFAULT_SYSTEMONE_TIMEOUT_MS, ENV_NORMA_DECISION_BEARER, ENV_NORMA_DECISION_MODEL,
    ENV_NORMA_DECISION_URL, ENV_NORMA_JEV_RUNTIME, JevRuntimeMode, SystemOneCallOutcome,
    SystemOneClient, SystemOneClientConfig, SystemOneClientError, SystemOneClientStats,
};
pub use uds::{
    DEFAULT_UDS_MAX_IN_FLIGHT, MAX_UDS_FRAME_BYTES, NRM2_FLAG_COMPRESSED, NRM2_FLAG_ERROR,
    NRM2_HEADER_LEN, NRM2_MAGIC, NRM2_VERSION, Nrm2Header, STATUS_BAD_REQUEST, STATUS_FORBIDDEN,
    STATUS_INTERNAL, STATUS_OK, STATUS_PAYLOAD_TOO_LARGE, STATUS_SECRET_REJECTED, UDS_IO_TIMEOUT,
    UdsConfig, UdsHandle, UdsOpcode, read_nrm2_frame, serve_uds, serve_uds_with_embed_spi,
    spawn_uds, spawn_uds_with_embed_spi, write_nrm2_frame,
};

#[cfg(test)]
mod http_bridge_test;
#[cfg(test)]
mod security_firewall_test;
#[cfg(test)]
mod tests;
