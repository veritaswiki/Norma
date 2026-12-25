mod bitemporal_compile;
mod channels_sem_intent;
mod compile;
mod compile_delta_rewrite;
mod compile_evidence;
mod compile_prefix;
mod compile_synopsis;
mod compile_uncached;
mod decision_eval;
pub mod diagnose;
mod engine;
mod engine_bridge;
mod engine_channels;
mod engine_diversity;
mod engine_fuzzy;
mod engine_graph;
mod engine_helpers;
mod engine_temporal;
mod engine_tiles;
mod engine_view;
mod entity_state_table;
mod explain;
pub(crate) mod helpers_anchors;
mod multihop_apply;
mod multihop_blob;
mod multihop_blob_focus;
mod multihop_legs;
mod multihop_rm3;
mod multihop_subengine;
mod score_table;
mod state_slot_filter;
mod tier0;
mod tier0_active_facts;
mod tier0_causal;
mod tier0_temporal;
pub(crate) use engine_view::blob_docs_sig;
pub(crate) mod turn_role;
mod types;

#[cfg(test)]
mod bitemporal_compile_test;

#[cfg(test)]
mod m4_recall_test;
#[cfg(test)]
mod multihop_subengine_test;
#[cfg(test)]
mod w3b_compile_test;
#[cfg(test)]
mod w3c_compile_test;
#[cfg(test)]
mod w3d_compile_test;

pub use crate::config::decision_engine_config_from_env;
pub use compile::derive_epistemic_signal_for_query;
pub(crate) use decision_eval::rerank_blob_tile_hits_decision2;
pub use decision_eval::{
    TileRubricCandidate, TileRubricVerdict, score_blob_tile_candidates_decision2,
};
pub use diagnose::{
    DecisionVerdictSummary, DiagnoseReport, DiagnoseRequest, TokenBudgetBreakdown, WaterfallStage,
    diagnose_query,
};
pub(crate) use entity_state_table::EntityStateTable;
pub use explain::{ExcludedCandidate, ExclusionReason, ExplainReport, SelectedExplanation};
pub use helpers_anchors::{resolve_and_hash_file_anchor, validate_file_anchor_path_and_digest};
pub use multihop_subengine::{
    DefaultMultiHopSubEngine, LegRecallHits, MultiHopAppliedHints, MultiHopPrepared,
    MultiHopRecallSubEngine,
};
pub use norma_core::MultiHopSubEngineConfig;
pub use norma_core::decision_engine::DecisionEngineConfig;
pub use types::{
    CompileRequest, CompileResponse, DEFAULT_RECALL_LIMIT, MAX_RECALL_LIMIT, RecallHit,
    RecallRequest, RecallResponse,
};
