use crate::fxhash::{FxHashMap, FxHashSet};

use crate::causal_extract::{DeclarativeTriple, RelationPolarity, canonicalize_relation};
use crate::causal_state::CausalSlotLedger;
use crate::geo_hierarchy::{HierarchyLevel, node_matches_level};
use crate::tier0_solver::norm_key;

#[path = "causal_chain_nav.rs"]
mod nav;
#[path = "causal_chain_query.rs"]
mod query;
#[cfg(test)]
#[path = "causal_chain_test.rs"]
mod tests;

pub use query::rel::is_known_relation_with_pack;
pub use query::{parse_compositional_query, parse_compositional_query_with_pack};

pub(crate) const fn default_known_relations() -> &'static [&'static str] {
    query::rel::KNOWN_RELATIONS
}

pub(crate) const MAX_CHAIN_HOPS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tier0DirectAnswer {
    pub answer: String,
    pub confidence_milli: u32,
    pub supporting_atom_ids: Vec<String>,
    pub audit_trail: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CausalChainHop {
    pub subject: String,
    pub relation: String,
    pub object: String,
    pub source_id: String,
    pub tx_seq: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CausalChainState {
    facts: FxHashMap<(String, String), CausalChainHop>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedChainQuery {
    pub start_subject: String,
    pub relations: Vec<String>,
    pub geo_target: Option<HierarchyLevel>,
}

fn polarity_precedence(p: &RelationPolarity) -> u8 {
    match p {
        RelationPolarity::Assert => 0,
        RelationPolarity::Update => 1,
        RelationPolarity::Replace { .. } => 2,
        RelationPolarity::Negate => 3,
    }
}

fn hop_from_triple(triple: &DeclarativeTriple, rel_k: String, obj: &str) -> CausalChainHop {
    CausalChainHop {
        subject: triple.subject.trim().to_string(),
        relation: rel_k,
        object: obj.to_string(),
        source_id: triple.source_id.clone(),
        tx_seq: triple.tx_seq,
    }
}

pub(super) fn normalize_entity(raw: &str) -> String {
    let key = norm_key(raw);
    if let Some(rest) = key.strip_prefix("the ")
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    key
}

pub(super) fn last_rel_matches_level(rel: Option<&str>, level: HierarchyLevel) -> bool {
    matches!(
        (rel, level),
        (
            Some("country_of_origin" | "nationality" | "country"),
            HierarchyLevel::Country
        ) | (
            Some(
                "capital"
                    | "death_place"
                    | "birthplace"
                    | "location"
                    | "work_location"
                    | "headquarters"
            ),
            HierarchyLevel::City
        ) | (Some("state"), HierarchyLevel::AdminRegion)
            | (Some("continent"), HierarchyLevel::Continent)
    )
}

pub(super) fn direct_rel_for_level(level: HierarchyLevel) -> Option<&'static str> {
    match level {
        HierarchyLevel::Continent => Some("continent"),
        HierarchyLevel::Country => Some("country"),
        HierarchyLevel::AdminRegion => Some("state"),
        HierarchyLevel::City => Some("location"),
        HierarchyLevel::CloudZone | HierarchyLevel::Category => None,
    }
}

fn contains_whole_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    if !needle.is_ascii() {
        return haystack.contains(needle);
    }
    if needle.len() < 2 {
        return false;
    }
    let h_bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(rel_idx) = haystack.get(start..).and_then(|s| s.find(needle)) {
        let pos = start + rel_idx;
        let end = pos + needle.len();
        let left_ok = pos == 0 || h_bytes.get(pos - 1) == Some(&b' ');
        let right_ok = end == h_bytes.len() || h_bytes.get(end) == Some(&b' ');
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

impl CausalChainState {
    #[must_use]
    pub fn from_triples(triples: &[DeclarativeTriple]) -> Self {
        let mut ordered: Vec<(usize, &DeclarativeTriple)> = triples.iter().enumerate().collect();
        ordered.sort_by_key(|&(idx, t)| {
            (
                t.tx_seq,
                polarity_precedence(&t.polarity),
                norm_key(&t.source_id),
                idx,
            )
        });
        let mut facts: FxHashMap<(String, String), CausalChainHop> = FxHashMap::default();
        for (_, triple) in ordered {
            let subj_k = normalize_entity(&triple.subject);
            let rel_k = canonicalize_relation(&triple.relation);
            if subj_k.is_empty() || rel_k.is_empty() {
                continue;
            }
            let key = (subj_k, rel_k.clone());
            let obj_trimmed = triple.object.trim();
            match &triple.polarity {
                RelationPolarity::Assert | RelationPolarity::Update => {
                    if !obj_trimmed.is_empty() {
                        facts.insert(key, hop_from_triple(triple, rel_k, obj_trimmed));
                    }
                }
                RelationPolarity::Replace { old_value } => {
                    if obj_trimmed.is_empty() {
                        let old_k = normalize_entity(old_value);
                        if !old_k.is_empty()
                            && facts
                                .get(&key)
                                .is_some_and(|cur| normalize_entity(&cur.object) == old_k)
                        {
                            facts.remove(&key);
                        }
                    } else {
                        facts.insert(key, hop_from_triple(triple, rel_k, obj_trimmed));
                    }
                }
                RelationPolarity::Negate => {
                    let obj_k = normalize_entity(obj_trimmed);
                    let should_remove = facts.get(&key).is_some_and(|cur| {
                        obj_k.is_empty() || normalize_entity(&cur.object) == obj_k
                    });
                    if should_remove {
                        facts.remove(&key);
                    }
                }
            }
        }
        Self { facts }
    }

    #[must_use]
    pub fn from_ledger(ledger: &CausalSlotLedger) -> Self {
        let mut facts: FxHashMap<(String, String), CausalChainHop> = FxHashMap::default();
        for subject in ledger.subjects() {
            for entry in ledger.active_entries_for_subject(subject) {
                let subj_k = normalize_entity(&entry.subject);
                let rel_k = canonicalize_relation(&entry.slot);
                let obj = entry.value.trim();
                if subj_k.is_empty() || rel_k.is_empty() || obj.is_empty() {
                    continue;
                }
                let key = (subj_k, rel_k.clone());
                let replace = facts.get(&key).is_none_or(|cur| entry.seq >= cur.tx_seq);
                if replace {
                    facts.insert(
                        key,
                        CausalChainHop {
                            subject: entry.subject.clone(),
                            relation: rel_k,
                            object: obj.to_string(),
                            source_id: entry.source_id.clone(),
                            tx_seq: entry.seq,
                        },
                    );
                }
            }
        }
        Self { facts }
    }

    #[must_use]
    pub fn active_fact(&self, subject: &str, relation: &str) -> Option<&CausalChainHop> {
        let subj_k = normalize_entity(subject);
        let rel_k = canonicalize_relation(relation);
        self.facts.get(&(subj_k, rel_k))
    }

    #[must_use]
    pub fn resolve_hops(
        &self,
        start_subject: &str,
        relations: &[&str],
        geo_target: Option<HierarchyLevel>,
    ) -> Option<Tier0DirectAnswer> {
        if relations.is_empty() || relations.len() > MAX_CHAIN_HOPS {
            return None;
        }
        let mut cur = start_subject.trim().to_string();
        if cur.is_empty() {
            return None;
        }
        let mut visited: FxHashSet<String> = FxHashSet::default();
        visited.insert(normalize_entity(&cur));
        let mut supporting_atom_ids: Vec<String> = Vec::new();
        let mut seen_ids: FxHashSet<String> = FxHashSet::default();
        let mut audit_trail: Vec<String> = Vec::new();
        let mut last_hop_rel: Option<String> = None;

        for (hop_idx, &rel) in relations.iter().enumerate() {
            let (first_hop, bridge_hop) = if hop_idx + 1 == relations.len()
                && rel == "location"
                && let Some(level) = geo_target
                && let Some(direct) = self.lookup_direct_geo_hop(&cur, level, false)
            {
                (direct, None)
            } else {
                nav::lookup_with_fallback(self, &cur, rel)?
            };
            for hop in [Some(first_hop), bridge_hop].into_iter().flatten() {
                let next_norm = normalize_entity(&hop.object);
                if next_norm.is_empty() || !visited.insert(next_norm) {
                    return None;
                }
                nav::record_hop(
                    hop,
                    &mut seen_ids,
                    &mut supporting_atom_ids,
                    &mut audit_trail,
                );
                last_hop_rel = Some(hop.relation.clone());
                cur = hop.object.clone();
            }
        }

        if let Some(level) = geo_target {
            let mut geo_ctx = nav::GeoWalkCtx {
                cur: &mut cur,
                last_hop_rel: &mut last_hop_rel,
                visited: &mut visited,
                seen_ids: &mut seen_ids,
                supporting_atom_ids: &mut supporting_atom_ids,
                audit_trail: &mut audit_trail,
            };
            if !nav::resolve_geo_target(self, level, &mut geo_ctx) {
                return None;
            }
        }

        let confidence_milli = if relations.len() == 1 { 960 } else { 930 };
        Some(Tier0DirectAnswer {
            answer: cur,
            confidence_milli,
            supporting_atom_ids,
            audit_trail,
        })
    }

    pub(super) fn lookup_direct_geo_hop(
        &self,
        anchor: &str,
        level: HierarchyLevel,
        already_at_city: bool,
    ) -> Option<&CausalChainHop> {
        if level == HierarchyLevel::City && already_at_city {
            return None;
        }
        if let Some(d_rel) = direct_rel_for_level(level)
            && let Some(hop) = self.active_fact(anchor, d_rel)
        {
            return Some(hop);
        }
        if matches!(
            level,
            HierarchyLevel::Continent | HierarchyLevel::Country | HierarchyLevel::AdminRegion
        ) && let Some(loc_hop) = self.active_fact(anchor, "location")
            && node_matches_level(&loc_hop.object, level)
        {
            return Some(loc_hop);
        }
        if level == HierarchyLevel::Country {
            for alt in ["nationality", "country_of_origin"] {
                if let Some(hop) = self.active_fact(anchor, alt) {
                    return Some(hop);
                }
            }
        }
        if level == HierarchyLevel::City {
            for alt in ["headquarters", "capital", "work_location", "birthplace"] {
                if let Some(hop) = self.active_fact(anchor, alt) {
                    return Some(hop);
                }
            }
        }
        None
    }

    #[must_use]
    pub fn collect_chain_atom_ids(
        &self,
        start_subject: &str,
        relations: &[&str],
        geo_target: Option<HierarchyLevel>,
    ) -> Vec<String> {
        let mut cur = start_subject.trim().to_string();
        if cur.is_empty() || relations.is_empty() {
            return Vec::new();
        }
        let mut visited: FxHashSet<String> = FxHashSet::default();
        visited.insert(normalize_entity(&cur));
        let mut atom_ids: Vec<String> = Vec::new();
        let mut seen_ids: FxHashSet<String> = FxHashSet::default();
        let mut last_hop_rel: Option<String> = None;

        for (hop_idx, &rel) in relations.iter().take(MAX_CHAIN_HOPS).enumerate() {
            let hops_opt = if hop_idx + 1 == relations.len()
                && rel == "location"
                && let Some(level) = geo_target
                && let Some(direct) = self.lookup_direct_geo_hop(&cur, level, false)
            {
                Some((direct, None))
            } else {
                nav::lookup_with_fallback(self, &cur, rel)
            };
            let Some((first_hop, bridge_hop)) = hops_opt else {
                break;
            };
            let mut cycle_hit = false;
            for hop in [Some(first_hop), bridge_hop].into_iter().flatten() {
                let next_norm = normalize_entity(&hop.object);
                if next_norm.is_empty() || !visited.insert(next_norm) {
                    cycle_hit = true;
                    break;
                }
                if !hop.source_id.is_empty() && seen_ids.insert(hop.source_id.clone()) {
                    atom_ids.push(hop.source_id.clone());
                }
                last_hop_rel = Some(hop.relation.clone());
                cur = hop.object.clone();
            }
            if cycle_hit {
                break;
            }
        }

        if let Some(level) = geo_target {
            nav::collect_geo_atom_ids(
                self,
                level,
                &cur,
                last_hop_rel.as_deref(),
                &mut visited,
                &mut seen_ids,
                &mut atom_ids,
            );
        }
        atom_ids
    }

    #[must_use]
    pub fn solve_query(&self, query: &str) -> Option<Tier0DirectAnswer> {
        self.solve_query_with_pack(query, &crate::knowledge_pack::DEFAULT_KNOWLEDGE_PACK)
    }

    #[must_use]
    pub fn solve_query_with_pack(
        &self,
        query: &str,
        pack: &dyn crate::knowledge_pack::KnowledgePack,
    ) -> Option<Tier0DirectAnswer> {
        let parsed = parse_compositional_query_with_pack(query, pack)?;
        let rel_refs: Vec<&str> = parsed.relations.iter().map(String::as_str).collect();
        self.resolve_hops(&parsed.start_subject, &rel_refs, parsed.geo_target)
    }

    #[must_use]
    pub fn render_neighborhood_lines(
        &self,
        query: &str,
        max_hops: usize,
        max_lines: usize,
    ) -> Vec<String> {
        nav::render_neighborhood_bfs(
            &self.facts,
            query,
            max_hops,
            max_lines,
            contains_whole_phrase,
        )
    }
}

#[must_use]
pub fn solve_causal_chain_query(
    triples: &[DeclarativeTriple],
    query: &str,
) -> Option<Tier0DirectAnswer> {
    CausalChainState::from_triples(triples).solve_query(query)
}

#[must_use]
pub fn solve_causal_chain_query_with_pack(
    triples: &[DeclarativeTriple],
    query: &str,
    pack: &dyn crate::knowledge_pack::KnowledgePack,
) -> Option<Tier0DirectAnswer> {
    CausalChainState::from_triples(triples).solve_query_with_pack(query, pack)
}

#[must_use]
pub fn render_causal_neighborhood_lines(
    triples: &[DeclarativeTriple],
    query: &str,
    max_hops: usize,
    max_lines: usize,
) -> Vec<String> {
    CausalChainState::from_triples(triples).render_neighborhood_lines(query, max_hops, max_lines)
}

#[must_use]
pub fn collect_causal_chain_atom_ids(triples: &[DeclarativeTriple], query: &str) -> Vec<String> {
    let Some(parsed) = parse_compositional_query(query) else {
        return Vec::new();
    };
    let rel_refs: Vec<&str> = parsed.relations.iter().map(String::as_str).collect();
    CausalChainState::from_triples(triples).collect_chain_atom_ids(
        &parsed.start_subject,
        &rel_refs,
        parsed.geo_target,
    )
}
