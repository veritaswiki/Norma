use crate::canonical::{ExtendedConceptFacet, extended_facet_terms};
use crate::causal_chain::default_known_relations;
use crate::causal_extract::rules::{EN_VERB_RULES, ZH_VERB_RULES};
use crate::geo_hierarchy::{GEO_HIERARCHY_EDGES, HierarchyLevel};

pub trait KnowledgePack: Send + Sync {
    fn geo_edges(&self) -> &[(&str, &str, HierarchyLevel)];
    fn extended_facet_terms(&self, facet: ExtendedConceptFacet) -> &[&str];
    fn en_verb_rules(&self) -> &[(&str, &str, u8, bool)];
    fn zh_verb_rules(&self) -> &[(&str, &str, u8)];
    fn known_relations(&self) -> &[&str];
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultKnowledgePack;

pub static DEFAULT_KNOWLEDGE_PACK: DefaultKnowledgePack = DefaultKnowledgePack;

impl KnowledgePack for DefaultKnowledgePack {
    fn geo_edges(&self) -> &[(&str, &str, HierarchyLevel)] {
        GEO_HIERARCHY_EDGES
    }

    fn extended_facet_terms(&self, facet: ExtendedConceptFacet) -> &[&str] {
        extended_facet_terms(facet)
    }

    fn en_verb_rules(&self) -> &[(&str, &str, u8, bool)] {
        EN_VERB_RULES
    }

    fn zh_verb_rules(&self) -> &[(&str, &str, u8)] {
        ZH_VERB_RULES
    }

    fn known_relations(&self) -> &[&str] {
        default_known_relations()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EmptyKnowledgePack;

pub static EMPTY_KNOWLEDGE_PACK: EmptyKnowledgePack = EmptyKnowledgePack;

impl KnowledgePack for EmptyKnowledgePack {
    fn geo_edges(&self) -> &[(&str, &str, HierarchyLevel)] {
        &[]
    }

    fn extended_facet_terms(&self, _facet: ExtendedConceptFacet) -> &[&str] {
        &[]
    }

    fn en_verb_rules(&self) -> &[(&str, &str, u8, bool)] {
        &[]
    }

    fn zh_verb_rules(&self) -> &[(&str, &str, u8)] {
        &[]
    }

    fn known_relations(&self) -> &[&str] {
        &[]
    }
}
