use crate::causal_chain::{MAX_CHAIN_HOPS, ParsedChainQuery};
use crate::causal_extract::canonicalize_relation;
use crate::geo_hierarchy::HierarchyLevel;

#[path = "causal_chain_rel_tables.rs"]
pub(crate) mod tables;

pub(crate) use tables::{ENTITY_TITLE_HEADS, KNOWN_RELATIONS};
use tables::{
    FROM_WHICH_SLOTS, FROM_WHICH_SUFFIXES, NOTABLE_WORK_ACTIVE_SUFFIXES,
    NOTABLE_WORK_PASSIVE_PREFIXES, SPORT_PLAY_SUFFIXES, SPORT_PLAY_VERBS, WHERE_REL_VERBS,
    WHO_AGENT_VERBS,
};

pub(super) type ChainParserFn<'a> = &'a dyn Fn(&str) -> Option<(String, Vec<String>)>;

#[must_use]
pub fn is_known_relation_with_pack(
    rel: &str,
    pack: &dyn crate::knowledge_pack::KnowledgePack,
) -> bool {
    let canon = canonicalize_relation(rel);
    pack.known_relations().contains(&canon.as_str())
}

fn split_ci<'a>(haystack: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
    let lower = haystack.to_ascii_lowercase();
    if lower.len() != haystack.len() {
        return haystack.split_once(needle);
    }
    let idx = lower.find(needle)?;
    Some((haystack.get(..idx)?, haystack.get(idx + needle.len()..)?))
}

fn strip_article_and_current(s: &str) -> &str {
    let mut t = s.trim();
    loop {
        let lower = t.to_ascii_lowercase();
        let next = ["the ", "a ", "an ", "current ", "present "]
            .iter()
            .find_map(|p| lower.starts_with(p).then(|| t.get(p.len()..)).flatten());
        match next {
            Some(rest) => t = rest.trim_start(),
            None => return t,
        }
    }
}

fn geo_level_from_noun(noun_low: &str) -> Option<HierarchyLevel> {
    if noun_low.contains("continent") {
        Some(HierarchyLevel::Continent)
    } else if noun_low.contains("country") || noun_low.contains("nation") {
        Some(HierarchyLevel::Country)
    } else if noun_low.contains("state") || noun_low.contains("province") {
        Some(HierarchyLevel::AdminRegion)
    } else if noun_low.contains("city") || noun_low.contains("town") {
        Some(HierarchyLevel::City)
    } else {
        None
    }
}

fn is_place_relation(rel: &str) -> bool {
    matches!(
        rel,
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
}

fn finish_chain_with_rels(
    expr: &str,
    final_rels: &[&str],
    geo_target: Option<HierarchyLevel>,
    parse_chain: ChainParserFn<'_>,
) -> Option<ParsedChainQuery> {
    let expr_clean = expr.trim().trim_end_matches(',').trim();
    if let Some((subj, mut rels)) = parse_chain(expr_clean) {
        for &final_rel in final_rels {
            let redundant = final_rel == "location"
                && rels.last().is_some_and(|r| is_place_relation(r.as_str()));
            if !redundant {
                if rels.len() >= MAX_CHAIN_HOPS {
                    return None;
                }
                rels.push(final_rel.to_string());
            }
        }
        return Some(ParsedChainQuery {
            start_subject: subj,
            relations: rels,
            geo_target,
        });
    }
    let clean_subj = strip_article_and_current(expr_clean);
    if clean_subj.is_empty() || final_rels.is_empty() || final_rels.len() > MAX_CHAIN_HOPS {
        return None;
    }
    Some(ParsedChainQuery {
        start_subject: clean_subj.to_string(),
        relations: final_rels.iter().map(|&r| r.to_string()).collect(),
        geo_target,
    })
}

fn finish_chain_with_rel(
    expr: &str,
    final_rel: &str,
    geo_target: Option<HierarchyLevel>,
    parse_chain: ChainParserFn<'_>,
) -> Option<ParsedChainQuery> {
    finish_chain_with_rels(expr, &[final_rel], geo_target, parse_chain)
}

fn is_org_head_noun(head_low: &str) -> bool {
    [
        "company",
        "organization",
        "firm",
        "institution",
        "university",
        "school",
        "college",
        "employer",
    ]
    .iter()
    .any(|w| head_low.ends_with(w))
}

fn is_simple_rel_head(head: &str) -> bool {
    let low = head
        .trim()
        .trim_end_matches(',')
        .trim()
        .to_ascii_lowercase();
    if low.is_empty() || low.split_whitespace().count() > 5 {
        return false;
    }
    if !low.contains(" of ") && !low.contains(" associated with ") && !low.contains(" in ") {
        return true;
    }
    matches!(
        canonicalize_relation(&low).as_str(),
        "music_genre" | "nationality" | "country_of_origin"
    )
}

fn match_from_which_slot(
    trimmed: &str,
    parse_chain: ChainParserFn<'_>,
) -> Option<ParsedChainQuery> {
    let lower = trimmed.to_ascii_lowercase();
    let after_pfx = ["from which ", "from what "].iter().find_map(|p| {
        lower
            .starts_with(p)
            .then(|| trimmed.get(p.len()..))
            .flatten()
    })?;
    let a_low = after_pfx.to_ascii_lowercase();
    let (rest_after_noun, rels, geo) = FROM_WHICH_SLOTS.iter().find_map(|&(noun, r, g)| {
        a_low
            .starts_with(noun)
            .then(|| after_pfx.get(noun.len()..).map(|rest| (rest, r, g)))
            .flatten()
    })?;
    let r_low = rest_after_noun.to_ascii_lowercase();
    let aux_rest = ["does ", "did ", "is ", "was "].iter().find_map(|aux| {
        r_low
            .starts_with(aux)
            .then(|| rest_after_noun.get(aux.len()..))
            .flatten()
    })?;
    let ar_low = aux_rest.to_ascii_lowercase();
    for &suf in FROM_WHICH_SUFFIXES {
        if ar_low.ends_with(suf)
            && let Some(expr) = aux_rest
                .get(..aux_rest.len().saturating_sub(suf.len()))
                .map(str::trim)
            && !expr.is_empty()
        {
            return finish_chain_with_rels(expr, rels, geo, parse_chain);
        }
    }
    None
}

fn match_which_what_slot(
    trimmed: &str,
    parse_chain: ChainParserFn<'_>,
) -> Option<ParsedChainQuery> {
    let lower = trimmed.to_ascii_lowercase();
    let after_wh = ["which ", "what "].iter().find_map(|p| {
        lower
            .starts_with(p)
            .then(|| trimmed.get(p.len()..))
            .flatten()
    })?;
    let a_low = after_wh.to_ascii_lowercase();
    let (noun_len, rel, geo, suffixes): (usize, &str, Option<HierarchyLevel>, &[&str]) = [
        (
            "country ",
            "nationality",
            Some(HierarchyLevel::Country),
            &[
                " hold the citizenship of",
                " hold a citizenship of",
                " hold citizenship of",
                " held the citizenship of",
                " held a citizenship of",
                " held citizenship of",
                " a citizen of",
            ][..],
        ),
        (
            "country ",
            "country_of_origin",
            Some(HierarchyLevel::Country),
            &[
                " originate from",
                " originate",
                " have its origin in",
                " come from",
                " come",
                " from",
            ][..],
        ),
        (
            "religion ",
            "religion",
            None,
            &[
                " belong to",
                " adhere to",
                " practice",
                " associated with",
                " affiliated with",
            ][..],
        ),
        (
            "faith ",
            "religion",
            None,
            &[
                " belong to",
                " adhere to",
                " practice",
                " associated with",
                " affiliated with",
            ][..],
        ),
        (
            "denomination ",
            "religion",
            None,
            &[" belong to", " associated with", " affiliated with"][..],
        ),
        ("field ", "occupation", None, &[" work in"][..]),
        (
            "type of music ",
            "music_genre",
            None,
            &[" play", " perform"][..],
        ),
        (
            "genre of music ",
            "music_genre",
            None,
            &[" play", " perform"][..],
        ),
    ]
    .iter()
    .find_map(|&(noun, r, g, sufs)| {
        if !a_low.starts_with(noun) {
            return None;
        }
        let rest_after_noun = after_wh.get(noun.len()..)?;
        let r_low = rest_after_noun.to_ascii_lowercase();
        let aux_rest = ["does ", "did ", "is ", "was "].iter().find_map(|aux| {
            r_low
                .starts_with(aux)
                .then(|| rest_after_noun.get(aux.len()..))
                .flatten()
        })?;
        let ar_low = aux_rest.to_ascii_lowercase();
        sufs.iter()
            .any(|s| ar_low.ends_with(s))
            .then_some((noun.len(), r, g, sufs))
    })?;
    let rest_after_noun = after_wh.get(noun_len..)?;
    let r_low = rest_after_noun.to_ascii_lowercase();
    let aux_rest = ["does ", "did ", "is ", "was "].iter().find_map(|aux| {
        r_low
            .starts_with(aux)
            .then(|| rest_after_noun.get(aux.len()..))
            .flatten()
    })?;
    let ar_low = aux_rest.to_ascii_lowercase();
    for &suf in suffixes {
        if ar_low.ends_with(suf)
            && let Some(expr) = aux_rest
                .get(..aux_rest.len().saturating_sub(suf.len()))
                .map(str::trim)
            && !expr.is_empty()
        {
            return finish_chain_with_rel(expr, rel, geo, parse_chain);
        }
    }
    None
}

pub(super) fn parse_extended_wh_query(
    trimmed: &str,
    parse_chain: ChainParserFn<'_>,
) -> Option<ParsedChainQuery> {
    if let Some(hit) = match_from_which_slot(trimmed, parse_chain)
        .or_else(|| match_which_what_slot(trimmed, parse_chain))
    {
        return Some(hit);
    }

    let mut body = trimmed;
    let b_low = body.to_ascii_lowercase();
    for pfx in ["what is ", "what was ", "which is ", "which was ", "name "] {
        if b_low.starts_with(pfx)
            && let Some(rest) = body.get(pfx.len()..).map(str::trim)
        {
            body = rest;
            break;
        }
    }
    let b_low2 = body.to_ascii_lowercase();
    for pfx in ["the name of ", "name of "] {
        if b_low2.starts_with(pfx)
            && let Some(rest) = body.get(pfx.len()..).map(str::trim)
        {
            body = rest;
            break;
        }
    }

    let (head_noun, tail) = [" where ", " in which ", " at which "]
        .iter()
        .find_map(|sep| split_ci(body, sep))?;
    let head_low = head_noun
        .trim()
        .trim_end_matches(',')
        .trim()
        .to_ascii_lowercase();
    if head_low.is_empty()
        || head_low.split_whitespace().count() > 6
        || head_low.contains(" of ")
        || head_low.contains(" in ")
    {
        return None;
    }
    let tail_t = tail.trim().trim_end_matches(',').trim();
    let tail_low = tail_t.to_ascii_lowercase();
    let geo_target = geo_level_from_noun(&head_low);
    let is_org_noun = is_org_head_noun(&head_low);

    for &(suf, raw_rel) in WHERE_REL_VERBS {
        if tail_low.ends_with(suf)
            && let Some(expr) = tail_t
                .get(..tail_t.len().saturating_sub(suf.len()))
                .map(str::trim)
            && !expr.is_empty()
        {
            let rel = if raw_rel == "work" {
                if is_org_noun {
                    "employer"
                } else {
                    "work_location"
                }
            } else {
                raw_rel
            };
            return finish_chain_with_rel(expr, rel, geo_target, parse_chain);
        }
    }
    None
}

pub(super) fn parse_tail_relative_clause(cur: &str) -> Option<(String, String)> {
    let trimmed = cur.trim().trim_end_matches(',').trim();
    if let Some((head, tail)) = [" where ", " in which ", " at which "]
        .iter()
        .find_map(|sep| split_ci(trimmed, sep))
        && is_simple_rel_head(head)
    {
        let head_low = head
            .trim()
            .trim_end_matches(',')
            .trim()
            .to_ascii_lowercase();
        let is_org = is_org_head_noun(&head_low);
        let t_trim = tail.trim().trim_end_matches(',').trim();
        let t_low = t_trim.to_ascii_lowercase();
        for &(suf, raw_rel) in WHERE_REL_VERBS {
            if t_low.ends_with(suf)
                && let Some(inner) = t_trim
                    .get(..t_trim.len().saturating_sub(suf.len()))
                    .map(str::trim)
                && !inner.is_empty()
            {
                let rel = if raw_rel == "work" {
                    if is_org { "employer" } else { "work_location" }
                } else {
                    raw_rel
                };
                return Some((rel.to_string(), inner.to_string()));
            }
        }
    }

    if let Some((head, tail)) = split_ci(trimmed, " to which ")
        && is_simple_rel_head(head)
    {
        let head_clean = head.trim().trim_end_matches(',').trim();
        let t_trim = tail.trim().trim_end_matches(',').trim();
        let t_low = t_trim.to_ascii_lowercase();
        for suf in [
            " belongs",
            " belonged",
            " belong",
            " pertains",
            " pertained",
            " pertain",
        ] {
            if t_low.ends_with(suf)
                && let Some(inner) = t_trim
                    .get(..t_trim.len().saturating_sub(suf.len()))
                    .map(str::trim)
                && !inner.is_empty()
            {
                let rel = canonicalize_relation(head_clean);
                if !rel.is_empty() {
                    return Some((rel, inner.to_string()));
                }
            }
        }
    }

    if let Some((head, tail)) = split_ci(trimmed, " with which ")
        && is_simple_rel_head(head)
    {
        let head_clean = head.trim().trim_end_matches(',').trim();
        let t_trim = tail.trim().trim_end_matches(',').trim();
        let t_low = t_trim.to_ascii_lowercase();
        for suf in [
            " is associated",
            " was associated",
            " is affiliated",
            " was affiliated",
        ] {
            if t_low.ends_with(suf)
                && let Some(inner) = t_trim
                    .get(..t_trim.len().saturating_sub(suf.len()))
                    .map(str::trim)
                && !inner.is_empty()
            {
                let rel = canonicalize_relation(head_clean);
                if !rel.is_empty() {
                    return Some((rel, inner.to_string()));
                }
            }
        }
    }

    if let Some((head, tail)) = split_ci(trimmed, " who ")
        && is_simple_rel_head(head)
    {
        let h_clean = strip_article_and_current(head.trim_end_matches(',')).to_ascii_lowercase();
        let is_agent = matches!(
            h_clean.as_str(),
            "person"
                | "one"
                | "individual"
                | "man"
                | "woman"
                | "author"
                | "writer"
                | "founder"
                | "creator"
                | "director"
                | "leader"
                | "chairperson"
                | "developer"
                | "performer"
        );
        if is_agent {
            let t_trim = tail.trim();
            let t_low = t_trim.to_ascii_lowercase();
            for &(verb, rel) in WHO_AGENT_VERBS {
                if t_low.starts_with(verb)
                    && let Some(inner) = t_trim.get(verb.len()..).map(str::trim)
                    && !inner.is_empty()
                {
                    return Some((rel.to_string(), inner.to_string()));
                }
            }
        }
    }

    for sep in [" created by ", " written by ", " authored by "] {
        if let Some((head, tail)) = split_ci(trimmed, sep)
            && is_simple_rel_head(head)
            && canonicalize_relation(head) == "notable_work"
            && !tail.trim().is_empty()
        {
            return Some(("notable_work".to_string(), tail.trim().to_string()));
        }
    }

    for pron in [" that ", " which "] {
        let Some((head, tail)) = split_ci(trimmed, pron) else {
            continue;
        };
        if !is_simple_rel_head(head) {
            continue;
        }
        let rel = canonicalize_relation(head.trim().trim_end_matches(','));
        let t_trim = tail.trim().trim_end_matches(',').trim();
        let t_low = t_trim.to_ascii_lowercase();
        if rel == "notable_work" {
            for &pfx in NOTABLE_WORK_PASSIVE_PREFIXES {
                if t_low.starts_with(pfx)
                    && let Some(inner) = t_trim.get(pfx.len()..).map(str::trim)
                    && !inner.is_empty()
                {
                    return Some((rel, inner.to_string()));
                }
            }
            for &suf in NOTABLE_WORK_ACTIVE_SUFFIXES {
                if t_low.ends_with(suf)
                    && let Some(inner) = t_trim
                        .get(..t_trim.len().saturating_sub(suf.len()))
                        .map(str::trim)
                    && !inner.is_empty()
                {
                    return Some((rel, inner.to_string()));
                }
            }
        }
        for suf in [
            " belongs to",
            " belonged to",
            " belong to",
            " is associated with",
            " was associated with",
            " is affiliated with",
            " was affiliated with",
        ] {
            if t_low.ends_with(suf)
                && let Some(inner) = t_trim
                    .get(..t_trim.len().saturating_sub(suf.len()))
                    .map(str::trim)
                && !inner.is_empty()
                && !rel.is_empty()
            {
                return Some((rel, inner.to_string()));
            }
        }
        if matches!(rel.as_str(), "sport" | "position" | "music_genre") {
            for &verb in SPORT_PLAY_VERBS {
                if let Some((inner, _)) = split_ci(t_trim, verb) {
                    let inner_t = inner.trim();
                    if !inner_t.is_empty() {
                        return Some((rel, inner_t.to_string()));
                    }
                }
            }
            for &suf in SPORT_PLAY_SUFFIXES {
                if t_low.ends_with(suf)
                    && let Some(inner) = t_trim
                        .get(..t_trim.len().saturating_sub(suf.len()))
                        .map(str::trim)
                    && !inner.is_empty()
                {
                    return Some((rel, inner.to_string()));
                }
            }
        }
    }
    None
}
