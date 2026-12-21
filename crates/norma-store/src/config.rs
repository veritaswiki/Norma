use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use norma_core::{
    BitemporalAblationConfig, DecisionEngineConfig, MultiHopSubEngineConfig,
    NarrativeSliceAblationConfig, RedactMode,
};
use norma_engine::EngineDurabilityMode;

fn env_flag(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => {
            let t = v.trim().to_ascii_lowercase();
            !matches!(t.as_str(), "0" | "false" | "off" | "no")
        }
        Err(_) => default,
    }
}

#[must_use]
pub fn multihop_config_from_env() -> MultiHopSubEngineConfig {
    if !env_flag("NORMA_MULTIHOP_SUBENGINE", true) {
        return MultiHopSubEngineConfig::all_disabled();
    }
    MultiHopSubEngineConfig {
        enabled: true,
        enable_subquery_routing: env_flag("NORMA_MULTIHOP_SUBQUERY", true),
        enable_rm3_feedback: env_flag("NORMA_MULTIHOP_RM3", true),
        enable_quad_hypergraph_ppr: env_flag("NORMA_MULTIHOP_PPR", true),
        enable_entity_state_table: env_flag("NORMA_MULTIHOP_ENTITY_TABLE", true),
        enable_celf_leg_quota_and_dedup: env_flag("NORMA_MULTIHOP_CELF_QUOTA", true),
    }
}

#[must_use]
pub fn decision_engine_config_from_env() -> DecisionEngineConfig {
    if !env_flag("NORMA_DECISION_ENGINE", true) {
        return DecisionEngineConfig::disabled();
    }
    DecisionEngineConfig {
        enabled: true,
        enable_write_arbitration: env_flag("NORMA_DECISION2_WRITE_ARBITRATION", true),
        enable_intent_and_profile_gate: env_flag("NORMA_DECISION2_INTENT_PROFILE", true),
        enable_candidate_rubric_rerank: env_flag("NORMA_DECISION2_CANDIDATE_RUBRIC", true),
        enable_abstention_guard: env_flag("NORMA_DECISION2_ABSTENTION_GUARD", true),
        enable_ttl_choice_calibration: env_flag("NORMA_DECISION2_TTL_CHOICE", true),
        enable_tile_rubric_scoring: env_flag("NORMA_DECISION2_TILE_RUBRIC", true),
    }
}

pub const NMG1_SEGMENT_FILE: &str = "nmg1.seg";
pub const NMG1_WAL_FILE: &str = "nmg1.wal";
pub const NMG1_BLOBS_FILE: &str = "nmg1.blobs";
pub const NMG1_META_FILE: &str = "nmg1.meta";
pub const NMG1_AUX_FILE: &str = "nmg1.aux";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DurabilityMode {
    #[default]
    Normal,
    Full,
    StrictDurable,
    HostDurable,
    BulkIngest,
}

impl DurabilityMode {
    #[must_use]
    pub const fn pragma_str(self) -> &'static str {
        match self {
            Self::Normal | Self::HostDurable => "HOST_DURABLE",
            Self::Full | Self::StrictDurable => "STRICT_DURABLE",
            Self::BulkIngest => "BULK_INGEST",
        }
    }

    #[must_use]
    pub const fn to_engine_mode(self) -> EngineDurabilityMode {
        match self {
            Self::Normal | Self::HostDurable => EngineDurabilityMode::HostDurable,
            Self::Full | Self::StrictDurable => EngineDurabilityMode::StrictDurable,
            Self::BulkIngest => EngineDurabilityMode::BulkIngest,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreConfig {
    pub data_dir: PathBuf,
    pub durability: DurabilityMode,
    pub redact_mode: RedactMode,
    pub read_pool_size: usize,
    pub multihop: MultiHopSubEngineConfig,
    pub bitemporal: BitemporalAblationConfig,
    pub narrative_slice: NarrativeSliceAblationConfig,
    pub decision_engine: DecisionEngineConfig,
}

impl StoreConfig {
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            durability: DurabilityMode::Normal,
            redact_mode: RedactMode::Redact,
            read_pool_size: std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 4)),
            multihop: multihop_config_from_env(),
            bitemporal: BitemporalAblationConfig::from_env(),
            narrative_slice: NarrativeSliceAblationConfig::from_env(),
            decision_engine: decision_engine_config_from_env(),
        }
    }

    #[must_use]
    pub const fn with_multihop(mut self, multihop: MultiHopSubEngineConfig) -> Self {
        self.multihop = multihop;
        self
    }

    #[must_use]
    pub const fn with_bitemporal(mut self, bitemporal: BitemporalAblationConfig) -> Self {
        self.bitemporal = bitemporal;
        self
    }

    #[must_use]
    pub const fn with_narrative_slice(
        mut self,
        narrative_slice: NarrativeSliceAblationConfig,
    ) -> Self {
        self.narrative_slice = narrative_slice;
        self
    }

    #[must_use]
    pub const fn with_decision_engine(mut self, decision_engine: DecisionEngineConfig) -> Self {
        self.decision_engine = decision_engine;
        self
    }

    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join(NMG1_SEGMENT_FILE)
    }

    #[must_use]
    pub const fn with_durability(mut self, durability: DurabilityMode) -> Self {
        self.durability = durability;
        self
    }

    #[must_use]
    pub const fn with_redact_mode(mut self, redact_mode: RedactMode) -> Self {
        self.redact_mode = redact_mode;
        self
    }

    #[must_use]
    pub fn with_read_pool_size(mut self, read_pool_size: usize) -> Self {
        self.read_pool_size = read_pool_size.max(1);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotStats {
    pub catalog_epoch: u64,
    pub global_head_seq: u64,
    pub spaces_count: usize,
    pub total_active_atoms: usize,
    pub total_delta_entries: usize,
    pub total_blobs_indexed: usize,
}

#[must_use]
pub(crate) fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
