#[path = "canonical_alias.rs"]
mod alias;
#[path = "canonical_expand.rs"]
mod expand;
#[path = "canonical_hash.rs"]
mod hash;
#[path = "canonical_wire.rs"]
mod wire;

#[cfg(test)]
use crate::budget::estimate_tokens;
#[cfg(test)]
use crate::redact::{RedactMode, Redactor};
#[cfg(test)]
use crate::types::{Atom, AtomKind, AtomValue, BlobMeta, Cardinality, CompactStep, ScopeKey};

pub use alias::{
    ConceptFacet, concept_facet_mask, detect_concept_facets, facet_expansion_terms,
    normalize_entity_alias,
};
pub use expand::{
    EntityProfileCluster, ExtendedConceptFacet, cluster_entity_profiles,
    cluster_entity_profiles_with_pack, detect_extended_facets, detect_extended_facets_with_pack,
    expand_query_with_concepts, expand_query_with_concepts_with_pack, extended_facet_terms,
    lemmatize_english_token,
};
pub use hash::{
    canonicalize_json_payload_bytes, compute_body_hash, compute_conflict_group, compute_event_hash,
    compute_event_hash_v2, compute_payload_digest_v2_bin, compute_slot_key, constant_time_eq,
};
pub use wire::{
    PreformattedAtomMeta, WIRE_FORMAT, WIRE_PREFIX_HEADER_PREFIX, format_atom_clause,
    format_atom_handle, format_atom_meta_already_redacted, format_blob_handle,
    format_conflict_clause, format_pre_redacted_atom, format_pre_redacted_blob_handle,
    redact_atom_kind, slot_label_for_atom,
};

#[cfg(test)]
#[path = "canonical_test.rs"]
mod tests;

#[cfg(test)]
#[path = "canonical_proptest.rs"]
mod canonical_proptest;
