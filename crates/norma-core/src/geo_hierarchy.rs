use std::collections::HashSet;

use crate::causal_state::CausalSlotLedger;
use crate::knowledge_pack::{DEFAULT_KNOWLEDGE_PACK, KnowledgePack};
use crate::tier0_solver::norm_key;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HierarchyLevel {
    City,
    AdminRegion,
    Country,
    Continent,
    CloudZone,
    Category,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeoHop {
    pub from: String,
    pub relation: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeoResolveResult {
    pub answer: String,
    pub hops: Vec<GeoHop>,
}

pub const GEO_MAX_HOPS: usize = 4;

#[path = "geo_hierarchy_table.rs"]
mod geo_hierarchy_table;

pub use geo_hierarchy_table::GEO_HIERARCHY_EDGES;

const GEO_QUERY_MARKERS: &[&str] = &[
    "which country",
    "what country",
    "which state",
    "what state",
    "which province",
    "what province",
    "which continent",
    "what continent",
    "which city",
    "what city",
    "where does",
    "where is",
    "currently live",
    "live in",
    "lives in",
    "located in",
    "headquartered in",
    "work at",
    "works at",
    "what kind of",
    "what type of",
    "category",
    "哪个国家",
    "哪个州",
    "哪个省",
    "哪个大洲",
    "哪个城市",
    "住在哪里",
    "位于哪里",
    "现在在",
];

const LOCATION_SLOTS: &[&str] = &[
    "lives in",
    "city",
    "location",
    "located in",
    "headquartered in",
    "hq",
    "office",
    "region",
    "hosted on",
];

const ORG_SLOTS: &[&str] = &["works at", "employer", "company"];

const CATEGORY_SLOTS: &[&str] = &["pet", "drink", "language", "database", "uses"];

#[must_use]
pub fn static_table_bytes() -> usize {
    let entries_bytes = std::mem::size_of_val(GEO_HIERARCHY_EDGES);
    let text_bytes: usize = GEO_HIERARCHY_EDGES
        .iter()
        .map(|(child, parent, _)| child.len() + parent.len())
        .sum();
    entries_bytes + text_bytes
}

#[must_use]
pub fn static_parent(entity: &str) -> Option<(&'static str, HierarchyLevel)> {
    static_parent_in_edges(entity, GEO_HIERARCHY_EDGES)
}

#[must_use]
pub fn static_parent_with_pack<'a>(
    entity: &str,
    pack: &'a dyn KnowledgePack,
) -> Option<(&'a str, HierarchyLevel)> {
    static_parent_in_edges(entity, pack.geo_edges())
}

fn static_parent_in_edges<'a>(
    entity: &str,
    edges: &'a [(&'a str, &'a str, HierarchyLevel)],
) -> Option<(&'a str, HierarchyLevel)> {
    let trimmed = entity.trim().to_ascii_lowercase();
    let normalized = norm_key(entity);
    if trimmed.is_empty() && normalized.is_empty() {
        return None;
    }
    for &(child, parent, level) in edges {
        if child == trimmed
            || child == normalized
            || keys_equiv(child, &trimmed)
            || keys_equiv(child, &normalized)
        {
            return Some((parent, level));
        }
    }
    None
}

#[must_use]
pub fn ascend_to_level(
    start: &str,
    target: HierarchyLevel,
    max_hops: usize,
) -> Option<GeoResolveResult> {
    ascend_to_level_with_pack(start, target, max_hops, &DEFAULT_KNOWLEDGE_PACK)
}

#[must_use]
pub fn ascend_to_level_with_pack(
    start: &str,
    target: HierarchyLevel,
    max_hops: usize,
    pack: &dyn KnowledgePack,
) -> Option<GeoResolveResult> {
    let edges = pack.geo_edges();
    let limit = max_hops.min(GEO_MAX_HOPS);
    let mut cur = canonical_static_key_in_edges(start, edges);
    if cur.is_empty() {
        return None;
    }
    if node_matches_level_in_edges(&cur, target, edges) {
        return Some(GeoResolveResult {
            answer: display_name(&cur),
            hops: Vec::new(),
        });
    }
    let mut visited = HashSet::new();
    visited.insert(cur.clone());
    let mut hops = Vec::new();
    for _ in 0..limit {
        let (parent, level) = static_parent_in_edges(&cur, edges)?;
        if !visited.insert(parent.to_string()) {
            return None;
        }
        hops.push(GeoHop {
            from: display_name(&cur),
            relation: level_relation(level).to_string(),
            to: display_name(parent),
        });
        if level == target {
            return Some(GeoResolveResult {
                answer: display_name(parent),
                hops,
            });
        }
        cur = parent.to_string();
    }
    None
}

#[must_use]
pub fn is_geo_or_causal_query(query: &str) -> bool {
    let lowered = query.to_lowercase();
    GEO_QUERY_MARKERS.iter().any(|m| lowered.contains(m))
}

#[must_use]
pub fn resolve_geo_hierarchy_query(
    ledger: &CausalSlotLedger,
    query: &str,
    max_hops: usize,
) -> Option<GeoResolveResult> {
    resolve_geo_hierarchy_query_with_pack(ledger, query, max_hops, &DEFAULT_KNOWLEDGE_PACK)
}

#[must_use]
pub fn resolve_geo_hierarchy_query_with_pack(
    ledger: &CausalSlotLedger,
    query: &str,
    max_hops: usize,
    pack: &dyn KnowledgePack,
) -> Option<GeoResolveResult> {
    let edges = pack.geo_edges();
    let limit = max_hops.min(GEO_MAX_HOPS);
    if limit == 0 {
        return None;
    }
    let lowered_query = query.to_lowercase();
    let normalized_query = norm_key(query);
    let target_level = detect_target_level(&lowered_query);
    let subjects: Vec<String> = ledger.subjects().into_iter().map(str::to_owned).collect();
    let Some(mut cur) = best_matching_subject(&subjects, &lowered_query, &normalized_query) else {
        let target = target_level?;
        let static_key =
            best_matching_static_key_in_edges(&lowered_query, &normalized_query, edges)?;
        return ascend_to_level_with_pack(static_key, target, limit, pack);
    };
    let mut visited = HashSet::new();
    visited.insert(norm_key(&cur));
    let mut hops = Vec::new();
    let mut resolved_dynamic = false;
    let asks_work = lowered_query.contains("work at")
        || lowered_query.contains("works at")
        || lowered_query.contains("employer")
        || lowered_query.contains("company");

    while hops.len() < limit {
        let mut entries = ledger.active_entries_for_subject(&cur);
        if entries.is_empty() {
            let cur_norm = norm_key(&cur);
            if cur_norm != cur {
                entries = ledger.active_entries_for_subject(&cur_norm);
            }
        }
        let mut best: Option<(i32, String, String)> = None;
        for entry in entries {
            let slot_str = entry.slot.as_str();
            let val_str = entry.value.as_str();
            let extracted = extract_entity_value_in_edges(val_str, &subjects, edges);
            let next_norm = norm_key(&extracted);
            if next_norm.is_empty() || visited.contains(&next_norm) {
                continue;
            }
            let score = score_dynamic_edge_in_edges(
                slot_str,
                &extracted,
                &DynamicScoreCtx {
                    lowered_query: &lowered_query,
                    normalized_query: &normalized_query,
                    target_level,
                    asks_work,
                    subjects: &subjects,
                    edges,
                },
            );
            if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
                best = Some((score, slot_str.to_string(), extracted));
            }
        }
        let Some((_, slot, next_val)) = best else {
            break;
        };
        visited.insert(norm_key(&next_val));
        hops.push(GeoHop {
            from: display_name(&cur),
            relation: slot.clone(),
            to: display_name(&next_val),
        });
        cur = next_val;
        resolved_dynamic = true;
        if let Some(target) = target_level {
            if node_matches_level_in_edges(&cur, target, edges) {
                return Some(GeoResolveResult {
                    answer: display_name(&cur),
                    hops,
                });
            }
        } else if (asks_work && ORG_SLOTS.contains(&norm_key(&slot).as_str()))
            || (LOCATION_SLOTS.contains(&norm_key(&slot).as_str())
                && static_parent_in_edges(&cur, edges).is_some())
        {
            return Some(GeoResolveResult {
                answer: display_name(&cur),
                hops,
            });
        }
    }

    if let Some(target) = target_level {
        if resolved_dynamic && node_matches_level_in_edges(&cur, target, edges) {
            return Some(GeoResolveResult {
                answer: display_name(&cur),
                hops,
            });
        }
        let mut static_cur = canonical_static_key_in_edges(&cur, edges);
        while hops.len() < limit {
            let (parent, level) = static_parent_in_edges(&static_cur, edges)?;
            if !visited.insert(norm_key(parent)) {
                return None;
            }
            hops.push(GeoHop {
                from: display_name(&static_cur),
                relation: level_relation(level).to_string(),
                to: display_name(parent),
            });
            if level == target {
                return Some(GeoResolveResult {
                    answer: display_name(parent),
                    hops,
                });
            }
            static_cur = parent.to_string();
        }
        return None;
    }

    resolved_dynamic.then(|| GeoResolveResult {
        answer: display_name(&cur),
        hops,
    })
}

fn detect_target_level(lowered_query: &str) -> Option<HierarchyLevel> {
    if lowered_query.contains("continent") || lowered_query.contains("大洲") {
        Some(HierarchyLevel::Continent)
    } else if lowered_query.contains("country") || lowered_query.contains("国家") {
        Some(HierarchyLevel::Country)
    } else if lowered_query.contains("state")
        || lowered_query.contains("province")
        || lowered_query.contains("州")
        || lowered_query.contains("省")
    {
        Some(HierarchyLevel::AdminRegion)
    } else if lowered_query.contains("city") || lowered_query.contains("城市") {
        Some(HierarchyLevel::City)
    } else if lowered_query.contains("category")
        || lowered_query.contains("kind of")
        || lowered_query.contains("type of")
    {
        Some(HierarchyLevel::Category)
    } else {
        None
    }
}

struct DynamicScoreCtx<'a> {
    lowered_query: &'a str,
    normalized_query: &'a str,
    target_level: Option<HierarchyLevel>,
    asks_work: bool,
    subjects: &'a [String],
    edges: &'a [(&'a str, &'a str, HierarchyLevel)],
}

fn score_dynamic_edge_in_edges(slot: &str, extracted: &str, ctx: &DynamicScoreCtx<'_>) -> i32 {
    let slot_norm = norm_key(slot);
    let mut score: i32 = 0;
    if !slot_norm.is_empty()
        && (contains_whole_phrase(ctx.normalized_query, &slot_norm)
            || contains_whole_phrase(ctx.lowered_query, &slot_norm))
    {
        score += 40;
    }
    if ctx.target_level == Some(HierarchyLevel::Category) {
        if CATEGORY_SLOTS.contains(&slot_norm.as_str()) {
            score += 35;
        }
    } else if ctx.asks_work {
        if ORG_SLOTS.contains(&slot_norm.as_str()) {
            score += 35;
        }
        if LOCATION_SLOTS.contains(&slot_norm.as_str()) {
            score += 15;
        }
    } else {
        if LOCATION_SLOTS.contains(&slot_norm.as_str()) {
            score += 35;
        }
        if ORG_SLOTS.contains(&slot_norm.as_str()) {
            score += 20;
        }
        if CATEGORY_SLOTS.contains(&slot_norm.as_str()) {
            score += 10;
        }
    }
    if static_parent_in_edges(extracted, ctx.edges).is_some() {
        score += 12;
    }
    let ext_norm = norm_key(extracted);
    if ctx.subjects.iter().any(|s| norm_key(s) == ext_norm) {
        score += 10;
    }
    score
}

fn best_matching_subject(
    subjects: &[String],
    lowered_query: &str,
    normalized_query: &str,
) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for subject in subjects {
        let sub_lower = subject.trim().to_lowercase();
        let sub_norm = norm_key(subject);
        let matched = (!sub_norm.is_empty() && contains_whole_phrase(normalized_query, &sub_norm))
            || (!sub_lower.is_empty() && contains_whole_phrase(lowered_query, &sub_lower));
        if matched {
            let len = sub_norm.len().max(sub_lower.len());
            if best.as_ref().is_none_or(|(best_len, _)| len > *best_len) {
                best = Some((len, subject.clone()));
            }
        }
    }
    best.map(|(_, s)| s)
}

fn best_matching_static_key_in_edges<'a>(
    lowered_query: &str,
    normalized_query: &str,
    edges: &'a [(&'a str, &'a str, HierarchyLevel)],
) -> Option<&'a str> {
    let mut best: Option<(usize, &'a str)> = None;
    for &(child, _, _) in edges {
        let child_spaced = child.replace('-', " ");
        let matched = contains_whole_phrase(lowered_query, child)
            || contains_whole_phrase(normalized_query, child)
            || contains_whole_phrase(normalized_query, &child_spaced);
        if matched
            && best
                .as_ref()
                .is_none_or(|(best_len, _)| child.len() > *best_len)
        {
            best = Some((child.len(), child));
        }
    }
    best.map(|(_, k)| k)
}

fn extract_entity_value_in_edges(
    raw_value: &str,
    subjects: &[String],
    edges: &[(&str, &str, HierarchyLevel)],
) -> String {
    let trimmed = raw_value.trim();
    if static_parent_in_edges(trimmed, edges).is_some() {
        return canonical_static_key_in_edges(trimmed, edges);
    }
    let lowered = trimmed.to_lowercase();
    let normalized = norm_key(trimmed);
    if let Some(matched_sub) = best_matching_subject(subjects, &lowered, &normalized) {
        return matched_sub;
    }
    if let Some(matched_static) = best_matching_static_key_in_edges(&lowered, &normalized, edges) {
        return matched_static.to_string();
    }
    trimmed.to_string()
}

fn canonical_static_key_in_edges(entity: &str, edges: &[(&str, &str, HierarchyLevel)]) -> String {
    let trimmed = entity.trim().to_ascii_lowercase();
    let normalized = norm_key(entity);
    for &(child, _, _) in edges {
        if child == trimmed
            || child == normalized
            || keys_equiv(child, &trimmed)
            || keys_equiv(child, &normalized)
        {
            return child.to_string();
        }
    }
    if !trimmed.is_empty() {
        trimmed
    } else {
        normalized
    }
}

pub(crate) fn node_matches_level(node: &str, target: HierarchyLevel) -> bool {
    node_matches_level_in_edges(node, target, DEFAULT_KNOWLEDGE_PACK.geo_edges())
}

pub(crate) fn node_matches_level_in_edges(
    node: &str,
    target: HierarchyLevel,
    edges: &[(&str, &str, HierarchyLevel)],
) -> bool {
    let key = canonical_static_key_in_edges(node, edges);
    match target {
        HierarchyLevel::Continent => matches!(
            key.as_str(),
            "africa"
                | "asia"
                | "europe"
                | "north america"
                | "south america"
                | "oceania"
                | "antarctica"
        ),
        HierarchyLevel::Country => static_parent_in_edges(&key, edges)
            .is_some_and(|(_, lvl)| lvl == HierarchyLevel::Continent),
        HierarchyLevel::AdminRegion => edges.iter().any(|&(_, parent, lvl)| {
            lvl == HierarchyLevel::AdminRegion && keys_equiv(parent, &key)
        }),
        HierarchyLevel::City => {
            static_parent_in_edges(&key, edges).is_some_and(|(_, lvl)| {
                matches!(lvl, HierarchyLevel::AdminRegion | HierarchyLevel::Country)
            }) && !node_matches_level_in_edges(&key, HierarchyLevel::AdminRegion, edges)
                && !node_matches_level_in_edges(&key, HierarchyLevel::Country, edges)
        }
        HierarchyLevel::CloudZone => {
            static_parent_in_edges(&key, edges).is_some()
                && key.contains('-')
                && key.bytes().any(|b| b.is_ascii_digit())
        }
        HierarchyLevel::Category => {
            static_parent_in_edges(&key, edges).is_none()
                && edges.iter().any(|&(_, parent, lvl)| {
                    lvl == HierarchyLevel::Category && keys_equiv(parent, &key)
                })
        }
    }
}

pub(crate) fn level_relation(level: HierarchyLevel) -> &'static str {
    match level {
        HierarchyLevel::City => "in_city",
        HierarchyLevel::AdminRegion => "in_region",
        HierarchyLevel::Country => "in_country",
        HierarchyLevel::Continent => "in_continent",
        HierarchyLevel::CloudZone => "in_cloud_zone",
        HierarchyLevel::Category => "is_a",
    }
}

pub(crate) fn display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "uae" => return "UAE".to_string(),
        "usa" => return "USA".to_string(),
        "washington dc" => return "Washington DC".to_string(),
        "rio de janeiro" => return "Rio de Janeiro".to_string(),
        _ => {}
    }
    if lower.contains('-') && lower.bytes().any(|b| b.is_ascii_digit()) {
        return lower;
    }
    let mut out = String::with_capacity(trimmed.len());
    for (idx, word) in trimmed.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for up in first.to_uppercase() {
                out.push(up);
            }
            for ch in chars {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        }
    }
    out
}

fn keys_equiv(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes().zip(b.bytes()).all(|(x, y)| {
        let nx = if x == b'-' { b' ' } else { x };
        let ny = if y == b'-' { b' ' } else { y };
        nx == ny
    })
}

fn contains_whole_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rest) = haystack.get(start..) {
        let Some(rel) = rest.find(needle) else {
            return false;
        };
        let abs_start = start + rel;
        let abs_end = abs_start + needle.len();
        let left_ok = haystack
            .get(..abs_start)
            .and_then(|s| s.chars().next_back())
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let right_ok = haystack
            .get(abs_end..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        let step = haystack
            .get(abs_start..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        start = abs_start + step;
    }
    false
}
