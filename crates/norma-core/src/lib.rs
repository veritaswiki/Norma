pub use blake3;

pub mod bitemporal_engine;
pub mod budget;
pub mod canonical;
pub mod causal_chain;
pub mod causal_extract;
pub mod causal_state;
pub mod compact_codec;
pub mod compiler;
pub mod coref_stack;
pub mod decision_engine;
pub mod distill_contract;
pub mod doctree_v3;
mod doctree_v3_lex;
mod doctree_v3_lex_tables;
mod doctree_v3_render;
pub mod eav_extract;
pub mod embedder;
pub mod entropy;
pub mod epistemic;
pub mod evolution;
pub mod evolution_verifier;
pub mod exemplar_knn;
pub mod folding;
pub mod fxhash;
pub mod g26_budget;
pub mod geo_hierarchy;
pub mod hex;
pub mod id;
pub mod jev_facets;
pub mod json;
pub mod json_dto;
pub mod json_parse;
pub mod knowledge_pack;
pub mod markdown_audit;
pub mod markdown_wiki;
pub mod messy_corpus;
pub mod narrative_slice_engine;
pub mod ncd;
pub mod query_planner;
pub mod redact;
pub mod subquery_decomposer;
pub mod tier0_solver;
pub mod tokenize;
pub mod types;

pub use bitemporal_engine::{
    BitemporalAblationConfig, BitemporalFactEngine, CounterfactualDecision,
    DefaultBitemporalEngine, SUPERSEDED_CLAUSE_PLACEHOLDER,
};
pub use budget::{
    CelfLegHint, KnapsackItem, MAX_ATOM_TOKENS, MAX_BUDGET_TOKENS, MAX_COMPILE_BYTES,
    MICRO_ATOM_MAX_TOKENS, MICRO_ATOM_MIN_TOKENS, MIN_BUDGET_TOKENS, SubmodularItem, TokenCounter,
    estimate_tokens, recommend_dynamic_budget, select_knapsack, select_submodular_celfpp,
    select_submodular_celfpp_with_legs,
};
pub use canonical::{
    ConceptFacet, EntityProfileCluster, ExtendedConceptFacet, PreformattedAtomMeta, WIRE_FORMAT,
    WIRE_PREFIX_HEADER_PREFIX, cluster_entity_profiles, cluster_entity_profiles_with_pack,
    compute_body_hash, compute_conflict_group, compute_event_hash, compute_event_hash_v2,
    compute_slot_key, concept_facet_mask, constant_time_eq, detect_concept_facets,
    detect_extended_facets, detect_extended_facets_with_pack, expand_query_with_concepts,
    expand_query_with_concepts_with_pack, extended_facet_terms, facet_expansion_terms,
    format_atom_clause, format_atom_handle, format_blob_handle, format_conflict_clause,
    format_pre_redacted_atom, format_pre_redacted_blob_handle, lemmatize_english_token,
    normalize_entity_alias, redact_atom_kind, slot_label_for_atom,
};
pub use causal_state::{
    CausalChainHop, CausalChainState, CausalEntry, CausalEvent, CausalOp, CausalSlotLedger,
    DeclarativeTriple, ParsedChainQuery, RelationPolarity, Tier0DirectAnswer,
    canonicalize_relation, classify_causal_op_from_text, collect_causal_chain_atom_ids,
    extract_declarative_triples, extract_declarative_triples_with_pack,
    is_known_relation_with_pack, parse_compositional_query, parse_compositional_query_with_pack,
    parse_effective_day, render_causal_neighborhood_lines, solve_causal_chain_query,
    solve_causal_chain_query_with_pack,
};
pub use compact_codec::{
    CAS_MANIFEST_MAGIC, COMPACT_FRAME_MAGIC, COMPACT_JSON_PREFIX, CasManifest, CdcChunk,
    FASTCDC_AVG_CHUNK, FASTCDC_MAX_CHUNK, FASTCDC_MIN_CHUNK, MAX_DECOMPRESS_BYTES, PACK_REF_MAGIC,
    PackRef, chunk_fastcdc, compress_frame, compress_frame_high, decode_cas_manifest,
    decode_compact_json, decode_pack_ref, decompress_frame, deserialize_compact_json,
    encode_cas_manifest, encode_compact_json, encode_pack_ref, is_cas_manifest, is_compact_frame,
    is_encoded_blob, is_pack_ref, read_u32_leb128, read_u64_leb128, write_u32_leb128,
    write_u64_leb128, zigzag_decode_i64, zigzag_encode_i64,
};
pub use compiler::{
    CandidateAtom, CompileInput, CompiledContext, DEFAULT_PREFIX_RATIO_MILLI,
    MAX_PREFIX_RATIO_MILLI, PairwiseDateDiff, PinnedPartition, PinnedSingleState,
    PrecompiledPrefixRef, PreformattedAtomRef, PreformattedBlobRef, PreformattedCandidate,
    PreformattedCompileInput, TemporalDurationAnswer, annotate_inline_temporal_dates,
    civil_from_days, classify_pinned_partition, compile_context, compile_context_pre_redacted,
    compile_context_preformatted, compile_context_preformatted_with_hints,
    compute_pairwise_day_diffs, compute_temporal_duration_answer, days_between_iso,
    days_from_civil, extract_all_dates_with_anchor, extract_month_day_with_year,
    extract_or_resolve_iso_date, format_iso_date, is_rule_schema_atom, parse_iso_date,
    resolve_relative_date_expr, resolve_weekday_relative_date, solve_temporal_tier0_answer,
    weekday_index, weekday_name,
};
pub use coref_stack::{
    ANIMACY_ANY, ANIMACY_HUMAN_F, ANIMACY_HUMAN_M, ANIMACY_INANIMATE_OR_ANIMAL, ANIMACY_PLURAL,
    SalienceStack, SalientEntity as CorefSalientEntity,
};
pub use decision_engine::{
    ChoiceOptionScore, DECISION2_MAX_BATCH_QUESTIONS, DECISION2_MAX_OPTIONS, DECISION2_MIN_OPTIONS,
    DecisionAnswer, DecisionBatchOutput, DecisionContext, DecisionEngine, DecisionEngineConfig,
    DecisionFeatureRow, DecisionQuestion, DecisionQuestionKind, DecisionTrace, DecisionVerdict,
    IngestOp, Q16_ONE, QueryRoutingSignals, SlotArbitrationInput, StackVerdict, WhTarget,
    arbitrate_slot_collision, evaluate_choice_options, evaluate_ingest_op, evaluate_noul_logit,
    evaluate_score_logits, exp_q16, expected_rubric_milli, margin_milli, score_abstention_guard,
    score_act_salience_5, score_completion_aspect_match, score_completion_aspect_match_fast,
    score_direct_evidence_match, score_evidence_rubric_5, score_evidence_rubric_5_fast,
    score_inject_user_profile, score_is_superseded_or_stale, score_is_superseded_or_stale_fast,
    score_query_intent, score_tile_answers_query, score_ttl_exemplar_class, score_wh_target,
    score_wh_target_fast, shannon_entropy_milli, shannon_entropy_milli_slice, sigmoid_milli,
    slot_arbitration_input_from_case, softmax_milli_into, softmax_stack_into,
    spread_confidence_milli, spread_confidence_milli_slice,
};
pub use distill_contract::{
    ArbitrationSource, DECISION_QUESTION_KEY_SUPERSEDE, DEFAULT_DECISION_MODEL,
    DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI, DISTILL_ACTOR_HARNESS, DISTILL_SYSTEM_PROMPT_V1,
    DistillCandidateInput, DistillSignalKind, DistilledAtomDraft, NoiseGateDecision,
    SlotArbitrationOutcome, SlotCollisionCase, build_decision_arbitration_payload,
    build_openai_distill_payload, detect_distill_signals, deterministic_slot_arbitration_fallback,
    draft_to_atom_kind, evaluate_noise_gate, frozen_distill_prefix_blake3,
    frozen_distill_system_prompt, is_diagnostic_log_dump, is_low_signal_chatter,
    is_system_injected_context, normalize_value_iso_dates, parse_decision_arbitration_response,
    parse_openai_distill_response, resolve_relative_date_bilingual, unix_ms_to_iso_date,
    validate_distill_model,
};
pub use eav_extract::{
    ExtractedEavFact, SupersededSourceSpan, canonicalize_eav_key, compute_eav_slot_key,
    detect_query_eav_focus, extract_eav_facts, extract_exemplar_pairs,
};
pub use embedder::{
    Embedder, EmbedderError, HashCharEmbedder, NoopEmbedder, QUANTIZED_DIM, QuantizedVec64,
    ZERO_EMBEDDING_RUNTIME_ENFORCED, assert_zero_neural_embedder, cosine_i8_milli,
    cosine_similarity_milli, dot_i8, pack_f32_le, quantize_f32_to_i8, unpack_f32_le,
};
pub use entropy::{find_high_entropy_spans, is_benign_token, shannon_entropy};
pub use epistemic::{
    ABSTENTION_MIN_SCORE_CAP, AUTHORITY_NEUTRAL_OFFSET, ChannelRoutingWeights, CorroborationSource,
    EpistemicPosture, EpistemicProjectionSignal, MAX_WEIGHT_STEP_MILLI, QualifierMismatchReport,
    QueryOutcomeKind, SET_CARDINALITY_DEFAULT_CAP, SET_CARDINALITY_MAX_CAP,
    SET_CARDINALITY_MIN_CAP, SlotCollisionResolution, WEIGHT_DEFAULT_MILLI, WEIGHT_MAX_MILLI,
    WEIGHT_MIN_MILLI, apply_attention_rent, apply_cited_feedback, apply_outcome_telemetry,
    beta_mean_milli, beta_std_milli, compute_epistemic_projection_signal,
    credit_feedback_delta_rank, credit_quality_mult_milli, ingest_policy, isqrt_u128,
    prior_credit_for_tier, recall_authority_milli, resolve_slot_collision, utility_milli,
    validate_corroboration, validate_lifecycle_transition, validate_shadow_weights,
    verify_query_evidence_alignment, verify_query_text_evidence_alignment,
};
pub use evolution::{
    ArithmeticHeaderSnapshot, BootstrapEvidenceKind, ClaimAssertion, EVOLUTION_LEDGER_SPACE_PREFIX,
    EvolutionReceipt, FORBIDDEN_NEURAL_CRATES, ShadowAliasCandidate, ShadowBootstrapConfig,
    ShadowStatus, SymbolicPartition, SymbolicWriteAudit, VerificationReport, VerifierIssue,
    VerifierIssueKind, audit_anti_cheat_source, audit_symbolic_write,
    audit_zero_embedding_manifest, classify_symbolic_partition, compute_pmi_milli,
    discover_shadow_candidates, is_isolated_evolution_space, recommended_cardinality,
    replay_evolution_ledger, serialize_evolution_ledger, verify_claims_against_evidence,
};
pub use exemplar_knn::{
    BoundaryExemplar, ExemplarKnnIndex, KnnNeighbor, KnnVoteResult, LabeledExemplar,
    MultiScaleClassification, MultiScaleSymbolicClassifier, SymbolicEnsembleDecision,
    extract_labeled_exemplars_from_texts,
};
pub use folding::{
    ChapterSynopsis, DEFAULT_SKELETON_SECTIONS, DEFAULT_SYNOPSIS_MAX_TOKENS, DocumentSynopsis,
    FoldSectionRange, LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS, MicroAtomSlice,
    NarrativeTile, SalientEntity, StructuralFoldIndex, SynopsisPhase, bm25_search_tiles,
    build_hierarchical_synopsis, fold_long_document, fold_long_document_dual_track,
    render_fold_map_summary, render_fold_skeleton_line, slice_text_micro_atoms,
    slice_text_micro_atoms_default, tile_document_lossless, tile_document_lossless_tokens,
};
pub use g26_budget::{
    EqualBudgetConfig, EqualBudgetPack, EqualBudgetTelemetry, EvidenceCandidate,
    EvidencePackingPlan, G26_DEFAULT_STATIC_HEADER, G26_EQUAL_BUDGET_TOKENS, G26QueryMode,
    QueryIntent, SelectedEvidence, build_frozen_prefix, classify_query_intent,
    collect_deterministic_frozen_anchors, distill_equal_budget_pack,
    extract_compact_evidence_snippet, infer_g26_query_mode, pack_planned_evidence,
    plan_evidence_packing,
};
pub use geo_hierarchy::{
    GEO_HIERARCHY_EDGES, GEO_MAX_HOPS, GeoHop, GeoResolveResult, HierarchyLevel, ascend_to_level,
    ascend_to_level_with_pack, is_geo_or_causal_query, resolve_geo_hierarchy_query,
    resolve_geo_hierarchy_query_with_pack, static_parent, static_parent_with_pack,
    static_table_bytes,
};
pub use jev_facets::{
    JEV_FACET_CATALOG, JEV_FACET_TOKEN_PREFIX, JevEntityEvent, JevFacetSpec, JevLedgerEntry,
    JevLifecycleOp, JevRetiredEntry, JevSemanticFacet, JevSemanticFacetMask, JevVerifiedLedger,
    SYSTEMONE_MAX_BATCH_QUESTIONS, SystemOneAnswer, SystemOneBatchResponse, SystemOneQuestionKind,
    SystemOneQuestionSpec, build_facet_probe_questions, build_systemone_batch_payload,
    detect_jev_semantic_facets, detect_query_implied_facets, facet_index_token,
    fold_verified_entity_ledger, parse_facet_index_token, parse_systemone_batch_response,
    parse_systemone_batch_response_for_specs,
};
pub use json::{
    FromJson, JsonError, JsonNumber, JsonValue, MAX_JSON_DEPTH, ToJson, from_json_str, parse_json,
    parse_json_slice, to_json_pretty, to_json_string, to_json_vec, write_json_escaped_str,
};
pub use knowledge_pack::{
    DEFAULT_KNOWLEDGE_PACK, DefaultKnowledgePack, EMPTY_KNOWLEDGE_PACK, EmptyKnowledgePack,
    KnowledgePack,
};
pub use markdown_audit::{
    MarkdownAuditEntry, MarkdownAuditView, parse_markdown_audit_view, render_markdown_audit_view,
};
pub use markdown_wiki::{
    MarkdownWikiBundle, MarkdownWikiPage, WikiSpaceInput, render_markdown_wiki_bundle,
};
pub use messy_corpus::{
    MessyCorpusSuite, MessyDocument, MessyQueryCase, MessySourceKind, build_messy_bilingual_corpus,
    score_messy_candidates,
};
pub use narrative_slice_engine::{
    BLOB_TILE_OVERLAP_TOKENS, BLOB_TILE_TARGET_TOKENS, BlobTileSpan, DOCTREE_L3_MAX_BYTES,
    DOCTREE_L3_MAX_TOKENS, DOCTREE_L3_PLUS_L2_MAX_BYTES, DOCTREE_L3_PLUS_L2_TARGET_MIN_BYTES,
    DOCTREE_MAX_DEREF_BYTES, DefaultNarrativeSlicingEngine, DocTreeOutlineEntry,
    DocTreeV3ChapterArc, DocTreeV3Pyramid, MAX_BLOB_TILES_4MIB, MAX_INDEXED_BLOB_BYTES,
    MAX_NEIGHBOR_TURN_RADIUS, NarrativeSliceAblationConfig, NarrativeSlicingSubEngine,
    RecommendedDeref, SubqueryLegCoverage, THREE_ACT_ACT1_BYTE_END_PCT, THREE_ACT_ACT1_QUOTA_PCT,
    THREE_ACT_ACT2_BYTE_END_PCT, THREE_ACT_ACT2_QUOTA_PCT, THREE_ACT_ACT3_QUOTA_PCT,
};
pub use ncd::{
    ncd_milli, ncd_milli_precomputed, ncd_similarity_milli, ncd_similarity_milli_precomputed,
    ncz2_compressed_len, symmetric_ncd_milli,
};
pub use redact::{RedactError, RedactHit, RedactMode, RedactOutcome, Redactor};
pub use subquery_decomposer::{
    DeterministicSubqueryDecomposer, MultiHopSubEngineConfig, SubqueryLeg, SubqueryMode,
    SubqueryPlan, SubqueryPlanner, decompose_subqueries, strip_prompt_metadata_wrapper,
};
pub use tier0_solver::{
    ActiveStateGraph, DatedEvidence, DeduplicatedCountAnswer, ExactDateDiffAnswer, GraphHopStep,
    GraphResolveResult, SvoFact, SymbolicClassification, SymbolicEnsembleClassifier,
    SymbolicSample, Tier0Decision, compute_deduplicated_count, compute_idf_filtered_date_diff,
};
pub use tokenize::{
    CHAR_TRIGRAM_HASH_TAG, LEXICAL_HASH_TAG, NO_PARENT_IDX, QueryTerm, QueryTokenScratch,
    TokenKind, TokenizedTerm, damerau_levenshtein_within, extract_char_trigrams,
    for_each_char_trigram, for_each_doc_token_hash, for_each_doc_token_hash_tf,
    for_each_embed_feature, for_each_query_token_hash, fts_index_text, fts_query_terms,
    hash_term_u64, hash_token_u64, is_cjk_char, is_within_edit_distance_1,
    normalize_fullwidth_char, stem_english_inflection, tokenize_document, tokenize_query,
    tokenize_query_into,
};
pub use types::{
    Anchor, Atom, AtomKind, AtomValue, AttributionVerdict, Blob, BlobKind, BlobMeta, Cardinality,
    CompactStep, CoreError, CreditStats, EpistemicTier, EventRecord, EventType, Frame,
    GuardPolarity, LearningEdge, LifecycleState, MAX_OPERATOR_STEPS, OutcomeVerdict, ScopeKey,
    WitnessKind, collect_atom_blob_refs, extract_subjects, has_visible_text,
    validate_attribution_write_gate, visit_value_blob_refs,
};
