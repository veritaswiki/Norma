mod celf_pack;
mod core;
mod prefix;
mod signals;
mod temporal;
pub mod temporal_fsm;
mod temporal_resolve;
mod types;

#[cfg(test)]
mod compiler_core_test;
#[cfg(test)]
mod compiler_fast_test;
#[cfg(test)]
mod hard_pin_proptest;

pub use core::{
    compile_context, compile_context_pre_redacted, compile_context_preformatted,
    compile_context_preformatted_with_hints, compile_preformatted, gain_micro_with_utility,
    is_shadowed_by, single_state_key, validate_budget,
};
pub use prefix::{
    KV_PREFIX_BLOCK_TOKENS, NORMA_WIRE_SCHEMA_LINE, PackedPrefix, PrefixItem, base_envelope_tokens,
    converge_wire_header, count_tagged_block, emit_wire_blocks, fixed_envelope_tokens,
    format_aligned_frozen_prefix, format_block_from_iter, format_kv_phase_locked_output,
    is_prefix_eligible_atom, measure_wire_envelope, pack_prefix_pool, prefix_budget_tokens,
    shared_wire_prefix_bytes, wire_tag_counters,
};
pub use signals::{
    PinnedPartition, atom_session_anchor, atom_signal_boost_milli,
    atom_signal_boost_with_partition_milli, atom_signal_boost_with_rule_milli,
    atom_temporal_anchor, classify_pinned_partition, extract_date_marker, has_active_ttl_anchor,
    is_preference_atom, is_rule_schema_atom, is_temporal_or_ttl_atom,
};
pub use temporal::{
    PairwiseDateDiff, civil_from_days, compute_pairwise_day_diffs, days_between_iso,
    days_from_civil, extract_all_dates_with_anchor, extract_month_day_with_year,
    extract_or_resolve_iso_date, format_iso_date, parse_iso_date, resolve_relative_date_expr,
};
pub use temporal_fsm::{
    TemporalGranularity, TemporalInterval, TemporalOrdinal, detect_temporal_ordinal,
    epoch_day_to_iso, expand_interval_to_iso_tokens, extract_temporal_intervals, iso_to_epoch_day,
};
pub use temporal_resolve::{
    TemporalDurationAnswer, annotate_inline_temporal_dates, annotate_text_with_inline_dates,
    compute_temporal_duration_answer, expand_query_temporal_terms,
    extract_inline_temporal_search_tokens, parse_reference_date_iso,
    resolve_query_temporal_anchors, resolve_weekday_relative_date, solve_temporal_tier0_answer,
    weekday_index, weekday_name,
};
pub use types::{
    CandidateAtom, CompileInput, CompiledContext, DEFAULT_PREFIX_RATIO_MILLI,
    MAX_PREFIX_RATIO_MILLI, PinnedSingleState, PrecompiledPrefixRef, PreformattedAtomRef,
    PreformattedBlobRef, PreformattedCandidate, PreformattedCompileInput,
};
