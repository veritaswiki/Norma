use crate::causal_chain::{MAX_CHAIN_HOPS, ParsedChainQuery};
use crate::causal_extract::canonicalize_relation;
use crate::causal_extract::filter::{
    strip_appositive_clauses, strip_entity_type_modifier, strip_object_wrapper,
};
use crate::geo_hierarchy::HierarchyLevel;
use crate::knowledge_pack::{DEFAULT_KNOWLEDGE_PACK, KnowledgePack};

#[path = "causal_chain_rel.rs"]
pub(crate) mod rel;

use rel::{ENTITY_TITLE_HEADS, parse_extended_wh_query, parse_tail_relative_clause};

const QUERY_TRIM_CHARS: &[char] = &['?', '？', '.', '。', '!', '！'];

const ZH_GEO_SUFFIXES: &[(&str, HierarchyLevel)] = &[
    ("位于哪个国家", HierarchyLevel::Country),
    ("在哪个国家", HierarchyLevel::Country),
    ("属于哪个国家", HierarchyLevel::Country),
    ("来自哪个国家", HierarchyLevel::Country),
    ("位于哪个大洲", HierarchyLevel::Continent),
    ("在哪个大洲", HierarchyLevel::Continent),
    ("属于哪个大洲", HierarchyLevel::Continent),
    ("位于哪个城市", HierarchyLevel::City),
    ("在哪个城市", HierarchyLevel::City),
    ("位于哪个省", HierarchyLevel::AdminRegion),
    ("位于哪个州", HierarchyLevel::AdminRegion),
];

const EN_GEO_PREFIXES: &[(&str, HierarchyLevel)] = &[
    ("on which continent was ", HierarchyLevel::Continent),
    ("on which continent is ", HierarchyLevel::Continent),
    ("on which continent were ", HierarchyLevel::Continent),
    ("on which continent are ", HierarchyLevel::Continent),
    ("on what continent was ", HierarchyLevel::Continent),
    ("on what continent is ", HierarchyLevel::Continent),
    ("to which continent does ", HierarchyLevel::Continent),
    ("to which continent did ", HierarchyLevel::Continent),
    ("to what continent does ", HierarchyLevel::Continent),
    ("which country serves as ", HierarchyLevel::Country),
    ("what country serves as ", HierarchyLevel::Country),
    ("which country is ", HierarchyLevel::Country),
    ("what country is ", HierarchyLevel::Country),
    ("which country was ", HierarchyLevel::Country),
    ("what country was ", HierarchyLevel::Country),
    ("which continent is ", HierarchyLevel::Continent),
    ("what continent is ", HierarchyLevel::Continent),
    ("which continent was ", HierarchyLevel::Continent),
    ("what continent was ", HierarchyLevel::Continent),
    ("which state is ", HierarchyLevel::AdminRegion),
    ("what state is ", HierarchyLevel::AdminRegion),
    ("which province is ", HierarchyLevel::AdminRegion),
    ("which city serves as ", HierarchyLevel::City),
    ("what city serves as ", HierarchyLevel::City),
    ("which city served as ", HierarchyLevel::City),
    ("what city served as ", HierarchyLevel::City),
    ("which city is ", HierarchyLevel::City),
    ("what city is ", HierarchyLevel::City),
    ("which city was ", HierarchyLevel::City),
    ("what city was ", HierarchyLevel::City),
];

const EN_WHERE_PREFIXES: &[(&str, Option<HierarchyLevel>)] = &[
    ("in which country did ", Some(HierarchyLevel::Country)),
    ("in which country was ", Some(HierarchyLevel::Country)),
    ("in which country were ", Some(HierarchyLevel::Country)),
    ("in which country is ", Some(HierarchyLevel::Country)),
    ("in which country does ", Some(HierarchyLevel::Country)),
    ("in what country did ", Some(HierarchyLevel::Country)),
    ("in what country was ", Some(HierarchyLevel::Country)),
    ("in which city did ", Some(HierarchyLevel::City)),
    ("in which city was ", Some(HierarchyLevel::City)),
    ("in which city were ", Some(HierarchyLevel::City)),
    ("in which city is ", Some(HierarchyLevel::City)),
    ("in which city does ", Some(HierarchyLevel::City)),
    ("in what city did ", Some(HierarchyLevel::City)),
    ("in what city was ", Some(HierarchyLevel::City)),
    ("in which state did ", Some(HierarchyLevel::AdminRegion)),
    ("in which state was ", Some(HierarchyLevel::AdminRegion)),
    ("in which province did ", Some(HierarchyLevel::AdminRegion)),
    ("in which continent did ", Some(HierarchyLevel::Continent)),
    ("in which continent was ", Some(HierarchyLevel::Continent)),
    ("in which location did ", None),
    ("in which location was ", None),
    ("in which location were ", None),
    ("in which location is ", None),
    ("in which location does ", None),
    ("in what location did ", None),
    ("in what location was ", None),
    ("in which place did ", None),
    ("in which place was ", None),
    ("in what place did ", None),
    ("where was ", None),
    ("where is ", None),
    ("where were ", None),
    ("where does ", None),
    ("where did ", None),
];

const EN_WHERE_SUFFIXES: &[(&str, &str)] = &[
    (" pass away", "death_place"),
    (" passed away", "death_place"),
    (" die", "death_place"),
    (" died", "death_place"),
    (" get born", "birthplace"),
    (" born", "birthplace"),
    (" get educated", "education"),
    (" educated", "education"),
    (" attend school", "education"),
    (" go to school", "education"),
    (" study", "education"),
    (" graduate", "education"),
    (" located", "location"),
    (" based", "location"),
    (" headquartered", "location"),
    (" hold the citizenship", "nationality"),
    (" hold a citizenship", "nationality"),
    (" hold citizenship", "nationality"),
    (" held the citizenship", "nationality"),
    (" held a citizenship", "nationality"),
    (" held citizenship", "nationality"),
    (" originate from", "country_of_origin"),
    (" originate", "country_of_origin"),
    (" come from", "country_of_origin"),
    (" created", "country_of_origin"),
    (" invented", "country_of_origin"),
    (" live", "location"),
    (" reside", "location"),
    (" work", "employer"),
];

const COMPOUND_QUERY_PREFIXES: &[(&str, &str)] = &[
    ("current head of state in ", "head_of_state"),
    ("head of state in ", "head_of_state"),
    ("current head of state of ", "head_of_state"),
    ("head of state of ", "head_of_state"),
    ("current head of government in ", "head_of_government"),
    ("head of government in ", "head_of_government"),
    ("head of government of ", "head_of_government"),
    ("country of citizenship of ", "nationality"),
    ("country of origin of ", "country_of_origin"),
    ("location of headquarters of ", "headquarters"),
    ("headquarters location of ", "headquarters"),
    ("location of work of ", "work_location"),
    ("place of work of ", "work_location"),
    ("work location of ", "work_location"),
    ("place of birth of ", "birthplace"),
    ("place of death of ", "death_place"),
    ("location of death of ", "death_place"),
    ("religious affiliation of ", "religion"),
    ("chief executive officer of ", "ceo"),
    ("field of work of ", "occupation"),
    ("job title of ", "occupation"),
    ("capital city of ", "capital"),
    ("type of music of ", "music_genre"),
    ("music genre of ", "music_genre"),
    ("genre of music of ", "music_genre"),
    ("sport associated with ", "sport"),
    ("position played by ", "position"),
];

fn clean_start_subject(raw: &str) -> String {
    let unwrapped = strip_object_wrapper(raw);
    let demod = strip_entity_type_modifier(unwrapped);
    strip_leading_article(demod)
        .trim_end_matches([',', ';', ':'])
        .trim()
        .to_string()
}

#[must_use]
pub fn parse_compositional_query(query: &str) -> Option<ParsedChainQuery> {
    parse_compositional_query_with_pack(query, &DEFAULT_KNOWLEDGE_PACK)
}

#[must_use]
pub fn parse_compositional_query_with_pack(
    query: &str,
    pack: &dyn KnowledgePack,
) -> Option<ParsedChainQuery> {
    let trimmed = query.trim().trim_end_matches(QUERY_TRIM_CHARS).trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned_owned = strip_appositive_clauses(trimmed);
    let cleaned = cleaned_owned
        .trim()
        .trim_end_matches(QUERY_TRIM_CHARS)
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    let known_rels = pack.known_relations();
    let chain_parser = |expr: &str| parse_mixed_chain_expr_with_rels(expr, known_rels);
    let mut parsed = parse_zh_chain_query(cleaned)
        .or_else(|| parse_extended_wh_query(cleaned, &chain_parser))
        .or_else(|| parse_en_where_query_with_rels(cleaned, known_rels))
        .or_else(|| parse_en_geo_query_with_rels(cleaned, known_rels))
        .or_else(|| parse_en_verb_wh_query_with_rels(cleaned, known_rels))
        .or_else(|| parse_en_chain_query_with_rels(cleaned, known_rels))?;
    parsed.start_subject = clean_start_subject(&parsed.start_subject);
    if parsed.start_subject.is_empty() {
        return None;
    }
    Some(parsed)
}

fn parse_zh_chain_query(trimmed: &str) -> Option<ParsedChainQuery> {
    if !trimmed.contains('的') {
        return None;
    }
    let mut geo_target = None;
    let mut core = trimmed;
    for &(suf, lvl) in ZH_GEO_SUFFIXES {
        if let Some(head) = core.strip_suffix(suf) {
            geo_target = Some(lvl);
            core = head.trim();
            break;
        }
    }
    if geo_target.is_none() {
        for suf in ["是什么", "是谁", "在哪里", "在哪", "在何处"] {
            if let Some(head) = core.strip_suffix(suf) {
                core = head.trim();
                break;
            }
        }
    }
    let parts: Vec<&str> = core
        .split('的')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 || parts.len() > MAX_CHAIN_HOPS + 1 {
        return None;
    }
    let start_subject = parts.first()?.to_string();
    let relations: Vec<String> = parts
        .get(1..)?
        .iter()
        .map(|r| canonicalize_relation(r))
        .filter(|r| !r.is_empty())
        .collect();
    if relations.is_empty() || relations.len() > MAX_CHAIN_HOPS {
        return None;
    }
    Some(ParsedChainQuery {
        start_subject,
        relations,
        geo_target,
    })
}

fn parse_en_where_query_with_rels(trimmed: &str, known_rels: &[&str]) -> Option<ParsedChainQuery> {
    let lower = trimmed.to_ascii_lowercase();
    let (rest, geo_target) = EN_WHERE_PREFIXES.iter().find_map(|&(p, lvl)| {
        lower
            .starts_with(p)
            .then(|| trimmed.get(p.len()..).map(|r| (r.trim(), lvl)))
            .flatten()
    })?;
    let r_low = rest.to_ascii_lowercase();
    let (expr, final_rel) = EN_WHERE_SUFFIXES.iter().find_map(|&(suf, rel)| {
        r_low
            .ends_with(suf)
            .then(|| {
                rest.get(..rest.len().saturating_sub(suf.len()))
                    .map(|h| (h.trim(), rel))
            })
            .flatten()
    })?;
    if let Some((subj, mut rels)) = parse_mixed_chain_expr_with_rels(expr, known_rels) {
        let redundant = final_rel == "location"
            && rels.last().is_some_and(|r| {
                matches!(
                    r.as_str(),
                    "location"
                        | "headquarters"
                        | "work_location"
                        | "birthplace"
                        | "death_place"
                        | "capital"
                        | "country_of_origin"
                        | "nationality"
                        | "country"
                        | "continent"
                )
            });
        if !redundant {
            if rels.len() >= MAX_CHAIN_HOPS {
                return None;
            }
            rels.push(final_rel.to_string());
        }
        return Some(ParsedChainQuery {
            start_subject: subj,
            relations: rels,
            geo_target,
        });
    }
    let clean_subj = strip_leading_article(expr);
    if !clean_subj.is_empty() {
        return Some(ParsedChainQuery {
            start_subject: clean_subj.to_string(),
            relations: vec![final_rel.to_string()],
            geo_target,
        });
    }
    None
}

fn parse_en_geo_query_with_rels(trimmed: &str, known_rels: &[&str]) -> Option<ParsedChainQuery> {
    let lower = trimmed.to_ascii_lowercase();
    for &(prefix, lvl) in EN_GEO_PREFIXES {
        if !lower.starts_with(prefix) {
            continue;
        }
        let rest = trimmed.get(prefix.len()..)?.trim();
        let mut entity_expr = rest;
        for suf in [
            " located in",
            " based in",
            " situated in",
            " headquartered in",
            " located",
            " situated",
            " based",
            " headquartered",
            " pertain",
            " belong",
            " found",
            " from",
            " in",
        ] {
            let e_low = entity_expr.to_ascii_lowercase();
            if e_low.ends_with(suf)
                && let Some(head) = entity_expr.get(..entity_expr.len().saturating_sub(suf.len()))
            {
                entity_expr = head.trim();
                break;
            }
        }
        if let Some((subj, rels)) = parse_mixed_chain_expr_with_rels(entity_expr, known_rels) {
            return Some(ParsedChainQuery {
                start_subject: subj,
                relations: rels,
                geo_target: Some(lvl),
            });
        }
        if !entity_expr.is_empty() {
            return Some(ParsedChainQuery {
                start_subject: strip_leading_article(entity_expr).to_string(),
                relations: vec!["location".to_string()],
                geo_target: Some(lvl),
            });
        }
    }
    None
}

fn parse_en_verb_wh_query_with_rels(
    trimmed: &str,
    known_rels: &[&str],
) -> Option<ParsedChainQuery> {
    let lower = trimmed.to_ascii_lowercase();
    for (pfx, suf, rel) in [
        ("what sport does ", " play", "sport"),
        ("what sport did ", " play", "sport"),
        ("which sport does ", " play", "sport"),
        ("which sport did ", " play", "sport"),
        ("what sport is ", " associated with", "sport"),
        ("which sport is ", " associated with", "sport"),
        ("what position does ", " play", "position"),
        ("what position did ", " play", "position"),
        ("which position does ", " play", "position"),
        ("which position did ", " play", "position"),
    ] {
        if lower.starts_with(pfx) && lower.ends_with(suf) && trimmed.len() > pfx.len() + suf.len() {
            let expr = trimmed
                .get(pfx.len()..trimmed.len().saturating_sub(suf.len()))?
                .trim();
            if let Some((subj, mut rels)) = parse_mixed_chain_expr_with_rels(expr, known_rels)
                && rels.len() < MAX_CHAIN_HOPS
            {
                rels.push(rel.to_string());
                return Some(ParsedChainQuery {
                    start_subject: subj,
                    relations: rels,
                    geo_target: None,
                });
            }
            let subj = strip_leading_article(expr);
            if !subj.is_empty() {
                return Some(ParsedChainQuery {
                    start_subject: subj.to_string(),
                    relations: vec![rel.to_string()],
                    geo_target: None,
                });
            }
        }
    }
    for (pfx, rel) in [
        ("who authored ", "author"),
        ("who wrote ", "author"),
        ("who founded ", "founder"),
        ("who created ", "founder"),
        ("who developed ", "developer"),
        ("who directed ", "director"),
        ("who performed ", "performer"),
        ("who chairs ", "chairperson"),
        ("who leads ", "chairperson"),
        ("who heads ", "chairperson"),
    ] {
        if lower.starts_with(pfx)
            && let Some(expr) = trimmed.get(pfx.len()..).map(str::trim)
            && !expr.is_empty()
        {
            if let Some((subj, mut rels)) = parse_mixed_chain_expr_with_rels(expr, known_rels)
                && rels.len() < MAX_CHAIN_HOPS
            {
                rels.push(rel.to_string());
                return Some(ParsedChainQuery {
                    start_subject: subj,
                    relations: rels,
                    geo_target: None,
                });
            }
            return Some(ParsedChainQuery {
                start_subject: strip_leading_article(expr).to_string(),
                relations: vec![rel.to_string()],
                geo_target: None,
            });
        }
    }
    None
}

fn parse_en_chain_query_with_rels(trimmed: &str, known_rels: &[&str]) -> Option<ParsedChainQuery> {
    let rest = strip_wh_prefix(trimmed);
    let (start_subject, relations) = parse_mixed_chain_expr_with_rels(rest, known_rels)?;
    Some(ParsedChainQuery {
        start_subject,
        relations,
        geo_target: None,
    })
}

fn strip_wh_prefix(trimmed: &str) -> &str {
    let mut s = trimmed;
    let lower = s.to_ascii_lowercase();
    for p in [
        "what is ",
        "what was ",
        "what are ",
        "what were ",
        "who is ",
        "who was ",
        "who are ",
        "who were ",
        "where is ",
        "where was ",
        "which is ",
        "which was ",
    ] {
        if lower.starts_with(p)
            && let Some(rest) = s.get(p.len()..)
        {
            s = rest.trim();
            break;
        }
    }
    let low2 = s.to_ascii_lowercase();
    for p in ["the name of ", "name of "] {
        if low2.starts_with(p)
            && let Some(rest) = s.get(p.len()..)
        {
            return rest.trim();
        }
    }
    s
}

fn has_leading_article(s: &str) -> bool {
    let lower = s.trim_start().to_ascii_lowercase();
    lower.starts_with("the ") || lower.starts_with("a ") || lower.starts_with("an ")
}

fn strip_leading_article(s: &str) -> &str {
    let mut t = s.trim();
    loop {
        let lower = t.to_ascii_lowercase();
        let next = ["the ", "a ", "an ", "current ", "present "]
            .iter()
            .find_map(|a| lower.starts_with(a).then(|| t.get(a.len()..)).flatten());
        match next {
            Some(rest) => t = rest.trim(),
            None => return t,
        }
    }
}

fn find_earliest_sep(s: &str) -> Option<(&str, &str)> {
    let lower = s.to_ascii_lowercase();
    if lower.len() != s.len() {
        return s
            .split_once(" of ")
            .or_else(|| s.split_once(" associated with "));
    }
    let mut best: Option<(usize, usize)> = None;
    for sep in [" of ", " associated with "] {
        if let Some(idx) = lower.find(sep)
            && best.is_none_or(|(b_idx, _)| idx < b_idx)
        {
            best = Some((idx, sep.len()));
        }
    }
    let (idx, sep_len) = best?;
    Some((s.get(..idx)?, s.get(idx + sep_len..)?))
}

fn should_continue_of_split(cur_raw: &str, rel_raw: &str, known_rels: &[&str]) -> bool {
    let r_low = rel_raw.to_ascii_lowercase();
    if ENTITY_TITLE_HEADS.contains(&r_low.as_str()) {
        return false;
    }
    if has_leading_article(cur_raw) {
        return true;
    }
    let canon = canonicalize_relation(rel_raw);
    if known_rels.contains(&canon.as_str()) {
        return true;
    }
    rel_raw
        .chars()
        .next()
        .is_some_and(|c| !c.is_ascii_uppercase())
}

fn parse_mixed_chain_expr_with_rels(
    expr: &str,
    known_rels: &[&str],
) -> Option<(String, Vec<String>)> {
    parse_of_chain_expr_with_rels(expr, known_rels).or_else(|| parse_possessive_chain_expr(expr))
}

fn parse_of_chain_expr_with_rels(expr: &str, known_rels: &[&str]) -> Option<(String, Vec<String>)> {
    let mut outer_rels: Vec<String> = Vec::new();
    let mut owned_cur = expr.trim().to_string();

    while outer_rels.len() < MAX_CHAIN_HOPS {
        let next_step: Option<(String, String)> = {
            let cur = owned_cur.as_str();
            let stripped = strip_leading_article(cur);
            let s_low = stripped.to_ascii_lowercase();
            let compound = COMPOUND_QUERY_PREFIXES.iter().find_map(|&(pfx, canon)| {
                if s_low.starts_with(pfx)
                    && let Some(rest) = stripped.get(pfx.len()..).map(str::trim)
                    && !rest.is_empty()
                {
                    Some((canon.to_string(), rest.to_string()))
                } else {
                    None
                }
            });
            compound
                .or_else(|| parse_tail_relative_clause(cur))
                .or_else(|| {
                    let (rel_raw, rest) = find_earliest_sep(stripped)?;
                    let (rel_t, rest_t) = (rel_raw.trim(), rest.trim());
                    let can_split = !rel_t.is_empty()
                        && !rest_t.is_empty()
                        && rel_t.split_whitespace().count() <= 4
                        && (outer_rels.is_empty()
                            || should_continue_of_split(cur, rel_t, known_rels));
                    if !can_split {
                        return None;
                    }
                    let canon = canonicalize_relation(rel_t);
                    (!canon.is_empty()).then(|| (canon, rest_t.to_string()))
                })
        };
        let Some((rel, next_cur)) = next_step else {
            break;
        };
        outer_rels.push(rel);
        owned_cur = next_cur;
    }

    if outer_rels.is_empty() {
        return None;
    }

    if let Some((poss_subj, mut poss_rels)) = parse_possessive_chain_expr(&owned_cur) {
        if poss_rels.len() + outer_rels.len() > MAX_CHAIN_HOPS {
            return None;
        }
        poss_rels.extend(outer_rels.into_iter().rev());
        return Some((poss_subj, poss_rels));
    }

    let start_subject = strip_leading_article(&owned_cur).to_string();
    if start_subject.is_empty() {
        return None;
    }
    outer_rels.reverse();
    Some((start_subject, outer_rels))
}

fn parse_possessive_chain_expr(expr: &str) -> Option<(String, Vec<String>)> {
    let normalized = expr.replace("’s ", "'s ");
    if !normalized.contains("'s ") {
        return None;
    }
    let parts: Vec<&str> = normalized
        .split("'s ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 || parts.len() > MAX_CHAIN_HOPS + 1 {
        return None;
    }
    let start_subject = strip_leading_article(parts.first()?).to_string();
    if start_subject.is_empty() {
        return None;
    }
    let relations: Vec<String> = parts
        .get(1..)?
        .iter()
        .map(|r| canonicalize_relation(strip_leading_article(r)))
        .filter(|r| !r.is_empty())
        .collect();
    if relations.is_empty() || relations.len() > MAX_CHAIN_HOPS {
        return None;
    }
    Some((start_subject, relations))
}
