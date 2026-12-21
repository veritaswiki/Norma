mod builders;
mod consolidate;
mod extract;
mod pipeline;
mod rare_entities;
mod types;

#[cfg(test)]
mod distill_test;

pub use builders::parse_timestamp_ms;
pub use consolidate::{
    ConsolidationOptions, LONG_DOC_FOLD_MIN_BYTES, NarrativeChapterNode,
    extract_deterministic_consolidations, fold_long_document_chapters,
    fold_long_document_chapters_with_blob,
};
pub use extract::{build_blob_hint, extract_technical_literals, fit_atom_kind_to_budget};
pub use pipeline::{
    distill_document, distill_document_with_options, distill_session, distill_session_with_options,
};
pub use rare_entities::extract_high_idf_rare_entity_drafts;
pub use types::{
    DEFAULT_MAX_BLOB_BYTES, DocKind, DocLifecycle, DocumentInput, SessionInput, SessionTurn,
    cap_blob_text, collapse_whitespace, infer_space_id, normalize_space_name, short_hash12,
    short_slug, truncate_utf8_bytes,
};
