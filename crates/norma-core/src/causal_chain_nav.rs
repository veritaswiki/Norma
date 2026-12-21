use std::collections::VecDeque;

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::causal_chain::{
    CausalChainHop, CausalChainState, MAX_CHAIN_HOPS, direct_rel_for_level, last_rel_matches_level,
    normalize_entity, parse_compositional_query,
};
use crate::causal_extract::canonicalize_relation;
use crate::geo_hierarchy::{
    HierarchyLevel, display_name, level_relation, node_matches_level, static_parent,
};
use crate::tier0_solver::norm_key;

const GEO_STEP_RELS: &[&str] = &[
    "country",
    "state",
    "location",
    "headquarters",
    "work_location",
    "birthplace",
    "nationality",
    "country_of_origin",
];

const QUERY_REL_HINTS: &[(&str, &str)] = &[
    ("capital", "capital"),
    ("religion", "religion"),
    ("religious", "religion"),
    ("faith", "religion"),
    ("denomination", "religion"),
    ("founder", "founder"),
    ("founded", "founder"),
    ("creator", "founder"),
    ("created", "founder"),
    ("spouse", "spouse"),
    ("partner", "spouse"),
    ("married", "spouse"),
    ("wife", "spouse"),
    ("husband", "spouse"),
    ("citizen", "nationality"),
    ("citizenship", "nationality"),
    ("nationality", "nationality"),
    ("head of state", "head_of_state"),
    ("head of government", "head_of_government"),
    ("ceo", "ceo"),
    ("chief executive", "ceo"),
    ("developer", "developer"),
    ("developed", "developer"),
    ("chairperson", "chairperson"),
    ("chairman", "chairperson"),
    ("chairwoman", "chairperson"),
    ("occupation", "occupation"),
    ("job", "occupation"),
    ("profession", "occupation"),
    ("field", "occupation"),
    ("sport", "sport"),
    ("position", "position"),
    ("origin", "country_of_origin"),
    ("originated", "country_of_origin"),
    ("come from", "country_of_origin"),
    ("language", "language"),
    ("notable work", "notable_work"),
    ("famous", "notable_work"),
    ("known for", "notable_work"),
    ("work created", "notable_work"),
    ("work that was created", "notable_work"),
    ("continent", "continent"),
    ("country", "country"),
    ("headquarters", "headquarters"),
    ("headquartered", "headquarters"),
    ("birthplace", "birthplace"),
    ("born", "birthplace"),
    ("death", "death_place"),
    ("died", "death_place"),
    ("passed away", "death_place"),
    ("work", "work_location"),
    ("employer", "employer"),
    ("educated", "education"),
    ("education", "education"),
    ("graduated", "education"),
    ("director", "director"),
    ("directed", "director"),
    ("author", "author"),
    ("wrote", "author"),
    ("performer", "performer"),
    ("performed", "performer"),
    ("music", "music_genre"),
    ("genre", "music_genre"),
];

pub(super) fn lookup_with_fallback<'a>(
    state: &'a CausalChainState,
    subject: &str,
    rel: &str,
) -> Option<(&'a CausalChainHop, Option<&'a CausalChainHop>)> {
    let canon = canonicalize_relation(rel);
    if let Some(hit) = state.active_fact(subject, &canon) {
        return Some((hit, None));
    }
    if canon == "country_of_origin"
        && let Some(sport_hop) = state.active_fact(subject, "sport")
        && let Some(origin_hop) = state.active_fact(&sport_hop.object, "country_of_origin")
    {
        return Some((sport_hop, Some(origin_hop)));
    }
    let fallbacks: &[&str] = match canon.as_str() {
        "location" => &[
            "headquarters",
            "work_location",
            "birthplace",
            "death_place",
            "country",
            "country_of_origin",
            "nationality",
            "state",
            "continent",
        ],
        "continent" => &[
            "location",
            "headquarters",
            "work_location",
            "birthplace",
            "death_place",
            "country",
            "country_of_origin",
            "nationality",
            "state",
        ],
        "work_location" => &["location", "employer"],
        "employer" => &["work_location"],
        "birthplace" => &["country_of_origin", "nationality", "location"],
        "country_of_origin" => &["birthplace", "nationality", "country", "location"],
        "nationality" => &["country", "country_of_origin", "birthplace"],
        "country" => &[
            "nationality",
            "country_of_origin",
            "birthplace",
            "headquarters",
            "location",
        ],
        "death_place" => &["location"],
        "chairperson" => &["ceo", "director", "founder"],
        "founder" => &["author", "director"],
        "author" => &["founder"],
        "headquarters" => &["location"],
        "religion" => &["member_of"],
        _ => &[],
    };
    for &alt in fallbacks {
        if let Some(hit) = state.active_fact(subject, alt) {
            return Some((hit, None));
        }
    }
    None
}

pub(super) fn record_hop(
    hop: &CausalChainHop,
    seen_ids: &mut FxHashSet<String>,
    supporting_atom_ids: &mut Vec<String>,
    audit_trail: &mut Vec<String>,
) {
    if !hop.source_id.is_empty() && seen_ids.insert(hop.source_id.clone()) {
        supporting_atom_ids.push(hop.source_id.clone());
    }
    audit_trail.push(format!(
        "hop({}:{} -> {}, atom={}, tx_seq={})",
        hop.subject, hop.relation, hop.object, hop.source_id, hop.tx_seq
    ));
}

pub(super) struct GeoWalkCtx<'a> {
    pub(super) cur: &'a mut String,
    pub(super) last_hop_rel: &'a mut Option<String>,
    pub(super) visited: &'a mut FxHashSet<String>,
    pub(super) seen_ids: &'a mut FxHashSet<String>,
    pub(super) supporting_atom_ids: &'a mut Vec<String>,
    pub(super) audit_trail: &'a mut Vec<String>,
}

pub(super) fn resolve_geo_target(
    state: &CausalChainState,
    level: HierarchyLevel,
    ctx: &mut GeoWalkCtx<'_>,
) -> bool {
    let mut geo_anchor = ctx.cur.clone();
    let mut resolved = false;
    for _ in 0..3 {
        let already_city = level == HierarchyLevel::City
            && (last_rel_matches_level(ctx.last_hop_rel.as_deref(), HierarchyLevel::City)
                || node_matches_level(&geo_anchor, HierarchyLevel::City));
        if let Some(direct_hop) = state.lookup_direct_geo_hop(&geo_anchor, level, already_city) {
            record_hop(
                direct_hop,
                ctx.seen_ids,
                ctx.supporting_atom_ids,
                ctx.audit_trail,
            );
            *ctx.cur = direct_hop.object.clone();
            resolved = true;
            break;
        }
        if last_rel_matches_level(ctx.last_hop_rel.as_deref(), level)
            || node_matches_level(&geo_anchor, level)
        {
            resolved = true;
            break;
        }
        let mut stepped = false;
        for &loc_rel in GEO_STEP_RELS {
            if let Some(loc_hop) = state.active_fact(&geo_anchor, loc_rel) {
                let next_k = normalize_entity(&loc_hop.object);
                if next_k.is_empty() || !ctx.visited.insert(next_k) {
                    continue;
                }
                record_hop(
                    loc_hop,
                    ctx.seen_ids,
                    ctx.supporting_atom_ids,
                    ctx.audit_trail,
                );
                *ctx.last_hop_rel = Some(loc_hop.relation.clone());
                geo_anchor = loc_hop.object.clone();
                *ctx.cur = geo_anchor.clone();
                stepped = true;
                break;
            }
        }
        if !stepped {
            break;
        }
    }
    if resolved {
        return true;
    }

    let mut static_cur = geo_anchor;
    let mut static_visited: FxHashSet<String> = FxHashSet::default();
    static_visited.insert(normalize_entity(&static_cur));
    let mut pending_geo: Vec<String> = Vec::new();
    for _ in 0..4 {
        let Some((parent, p_level)) = static_parent(&static_cur) else {
            break;
        };
        let parent_norm = normalize_entity(parent);
        if parent_norm.is_empty() || !static_visited.insert(parent_norm) {
            break;
        }
        let from_disp = display_name(&static_cur);
        let to_disp = display_name(parent);
        pending_geo.push(format!(
            "geo({}:{} -> {})",
            from_disp,
            level_relation(p_level),
            to_disp
        ));
        if p_level == level {
            ctx.audit_trail.extend(pending_geo);
            if let Some(override_hop) = state.lookup_direct_geo_hop(parent, level, false) {
                record_hop(
                    override_hop,
                    ctx.seen_ids,
                    ctx.supporting_atom_ids,
                    ctx.audit_trail,
                );
                *ctx.cur = override_hop.object.clone();
            } else {
                *ctx.cur = to_disp;
            }
            return true;
        }
        if let Some(override_hop) = state.lookup_direct_geo_hop(parent, level, false) {
            ctx.audit_trail.extend(pending_geo);
            record_hop(
                override_hop,
                ctx.seen_ids,
                ctx.supporting_atom_ids,
                ctx.audit_trail,
            );
            *ctx.cur = override_hop.object.clone();
            return true;
        }
        static_cur = parent.to_string();
    }
    false
}

pub(super) fn collect_geo_atom_ids(
    state: &CausalChainState,
    level: HierarchyLevel,
    start: &str,
    last_hop_rel: Option<&str>,
    visited: &mut FxHashSet<String>,
    seen_ids: &mut FxHashSet<String>,
    atom_ids: &mut Vec<String>,
) {
    let mut cur = start.to_string();
    let mut cur_rel = last_hop_rel.map(str::to_string);
    for _ in 0..3 {
        let already_city = level == HierarchyLevel::City
            && (last_rel_matches_level(cur_rel.as_deref(), HierarchyLevel::City)
                || node_matches_level(&cur, HierarchyLevel::City));
        if let Some(direct_hop) = state.lookup_direct_geo_hop(&cur, level, already_city) {
            if !direct_hop.source_id.is_empty() && seen_ids.insert(direct_hop.source_id.clone()) {
                atom_ids.push(direct_hop.source_id.clone());
            }
            return;
        }
        if last_rel_matches_level(cur_rel.as_deref(), level) || node_matches_level(&cur, level) {
            return;
        }
        let mut stepped = false;
        for &loc_rel in GEO_STEP_RELS {
            if let Some(loc_hop) = state.active_fact(&cur, loc_rel) {
                let next_k = normalize_entity(&loc_hop.object);
                if next_k.is_empty() || !visited.insert(next_k) {
                    continue;
                }
                if !loc_hop.source_id.is_empty() && seen_ids.insert(loc_hop.source_id.clone()) {
                    atom_ids.push(loc_hop.source_id.clone());
                }
                cur_rel = Some(loc_hop.relation.clone());
                cur = loc_hop.object.clone();
                stepped = true;
                break;
            }
        }
        if !stepped {
            break;
        }
    }
    let mut static_cur = cur;
    for _ in 0..4 {
        let Some((parent, p_level)) = static_parent(&static_cur) else {
            break;
        };
        if let Some(override_hop) = state.lookup_direct_geo_hop(parent, level, false) {
            if !override_hop.source_id.is_empty() && seen_ids.insert(override_hop.source_id.clone())
            {
                atom_ids.push(override_hop.source_id.clone());
            }
            return;
        }
        if p_level == level {
            return;
        }
        static_cur = parent.to_string();
    }
}

fn collect_hinted_relations(
    q_norm: &str,
    parsed: Option<&crate::causal_chain::ParsedChainQuery>,
) -> (Vec<String>, FxHashSet<String>) {
    let mut ordered: Vec<String> = Vec::new();
    let mut hinted: FxHashSet<String> = FxHashSet::default();
    if let Some(p) = parsed {
        for r in &p.relations {
            ordered.push(r.clone());
            hinted.insert(r.clone());
        }
        if let Some(lvl) = p.geo_target
            && let Some(d) = direct_rel_for_level(lvl)
        {
            hinted.insert(d.to_string());
        }
    }
    for &(kw, rel) in QUERY_REL_HINTS {
        if q_norm.contains(kw) {
            hinted.insert(rel.to_string());
        }
    }
    if hinted.contains("country_of_origin") {
        hinted.insert("sport".to_string());
    }
    (ordered, hinted)
}

fn hop_priority(
    hop: &CausalChainHop,
    depth: usize,
    ordered_rels: &[String],
    hinted_rels: &FxHashSet<String>,
) -> u8 {
    if ordered_rels
        .get(depth)
        .is_some_and(|r| r.as_str() == hop.relation.as_str())
    {
        0
    } else if hinted_rels.contains(&hop.relation) {
        1
    } else {
        2
    }
}

pub(super) fn render_neighborhood_bfs(
    facts: &FxHashMap<(String, String), CausalChainHop>,
    query: &str,
    max_hops: usize,
    max_lines: usize,
    contains_whole_phrase: fn(&str, &str) -> bool,
) -> Vec<String> {
    if max_hops == 0 || max_lines == 0 || query.trim().is_empty() || facts.is_empty() {
        return Vec::new();
    }
    let hop_limit = max_hops.clamp(1, MAX_CHAIN_HOPS);
    let q_norm = norm_key(query);
    if q_norm.is_empty() {
        return Vec::new();
    }
    let parsed = parse_compositional_query(query);
    let (ordered_rels, hinted_rels) = collect_hinted_relations(&q_norm, parsed.as_ref());

    let mut outgoing: FxHashMap<String, Vec<&CausalChainHop>> = FxHashMap::default();
    let mut incoming: FxHashMap<String, Vec<&CausalChainHop>> = FxHashMap::default();
    let mut entities: FxHashSet<String> = FxHashSet::default();
    for hop in facts.values() {
        let sk = normalize_entity(&hop.subject);
        let ok = normalize_entity(&hop.object);
        if !sk.is_empty() {
            entities.insert(sk.clone());
            outgoing.entry(sk).or_default().push(hop);
        }
        if !ok.is_empty() {
            entities.insert(ok.clone());
            incoming.entry(ok).or_default().push(hop);
        }
    }
    for hops in outgoing.values_mut().chain(incoming.values_mut()) {
        hops.sort_by(|a, b| {
            let pa = u8::from(!hinted_rels.contains(&a.relation));
            let pb = u8::from(!hinted_rels.contains(&b.relation));
            pa.cmp(&pb)
                .then_with(|| a.subject.cmp(&b.subject))
                .then_with(|| a.relation.cmp(&b.relation))
                .then_with(|| a.object.cmp(&b.object))
                .then_with(|| b.tx_seq.cmp(&a.tx_seq))
        });
    }

    let mut roots: Vec<String> = entities
        .into_iter()
        .filter(|ent| contains_whole_phrase(&q_norm, ent))
        .collect();
    if let Some(p) = parsed.as_ref() {
        let p_subj = normalize_entity(&p.start_subject);
        if !p_subj.is_empty()
            && (outgoing.contains_key(&p_subj) || incoming.contains_key(&p_subj))
            && !roots.contains(&p_subj)
        {
            roots.push(p_subj);
        }
    }
    roots.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut emitted: FxHashSet<(String, String, String)> = FxHashSet::default();
    let mut lines: Vec<String> = Vec::new();
    let phases: &[bool] = if hinted_rels.is_empty() {
        &[false]
    } else {
        &[true, false]
    };
    for &hinted_only in phases {
        if lines.len() >= max_lines {
            break;
        }
        let mut visited: FxHashSet<String> = FxHashSet::default();
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        for root in &roots {
            if visited.insert(root.clone()) {
                queue.push_back((root.clone(), 0));
            }
        }
        while let Some((node, depth)) = queue.pop_front() {
            if depth >= hop_limit || lines.len() >= max_lines {
                continue;
            }
            if let Some(hops) = outgoing.get(&node) {
                let mut ranked: Vec<&CausalChainHop> = hops
                    .iter()
                    .copied()
                    .filter(|h| !hinted_only || hinted_rels.contains(&h.relation))
                    .collect();
                ranked.sort_by_key(|h| hop_priority(h, depth, &ordered_rels, &hinted_rels));
                for hop in ranked {
                    let edge_k = (
                        normalize_entity(&hop.subject),
                        hop.relation.clone(),
                        normalize_entity(&hop.object),
                    );
                    if emitted.insert(edge_k) {
                        lines.push(format!(
                            "[ACTIVE_FACT] {} :: {} = {}",
                            hop.subject, hop.relation, hop.object
                        ));
                        if lines.len() >= max_lines {
                            return lines;
                        }
                    }
                    let next = normalize_entity(&hop.object);
                    if depth + 1 < hop_limit && !next.is_empty() && visited.insert(next.clone()) {
                        queue.push_back((next, depth + 1));
                    }
                }
            }
            if depth == 0
                && !hinted_only
                && let Some(in_hops) = incoming.get(&node)
            {
                for &hop in in_hops {
                    let edge_k = (
                        normalize_entity(&hop.subject),
                        hop.relation.clone(),
                        normalize_entity(&hop.object),
                    );
                    if emitted.insert(edge_k) {
                        lines.push(format!(
                            "[ACTIVE_FACT] {} :: {} = {}",
                            hop.subject, hop.relation, hop.object
                        ));
                        if lines.len() >= max_lines {
                            return lines;
                        }
                    }
                    let next = normalize_entity(&hop.subject);
                    if depth + 1 < hop_limit && !next.is_empty() && visited.insert(next.clone()) {
                        queue.push_back((next, depth + 1));
                    }
                }
            }
        }
    }
    lines
}
