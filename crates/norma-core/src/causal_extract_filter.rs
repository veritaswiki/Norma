use crate::causal_extract::{RelationPolarity, canonicalize_relation};
use crate::causal_state::{CausalOp, classify_causal_op_from_text};
use crate::tier0_solver::norm_key;

use super::rules::{
    EN_POSS_COPULAS, clean_entity, collapse_spaces, split_once_ci, strip_location_verb_prefix,
};

const REJECTED_SUBJECTS: &[&str] = &[
    "what",
    "which",
    "who",
    "whom",
    "whose",
    "where",
    "when",
    "why",
    "how",
    "this",
    "that",
    "these",
    "those",
    "it",
    "he",
    "she",
    "they",
    "we",
    "i",
    "you",
    "there",
    "here",
    "some",
    "many",
    "most",
    "several",
    "all",
    "both",
    "each",
    "other",
    "another",
    "none",
    "one",
    "someone",
    "something",
    "people",
    "anyone",
];

const QUANTIFIER_PREFIXES: &[&str] = &["several ", "some ", "many ", "most "];

const INTERROGATIVE_WORDS: &[&str] = &[
    "what", "which", "who", "whom", "whose", "where", "when", "why", "how",
];

const INTERROGATIVE_PREFIXES: &[&str] = &[
    "what ", "which ", "who ", "whom ", "whose ", "where ", "when ", "why ", "how ",
];

const ENTITY_TYPE_MODIFIERS: &[&str] = &[
    "the political organization ",
    "the political party ",
    "the sports competition ",
    "the sports team ",
    "the sports club ",
    "the football club ",
    "the soccer club ",
    "the television series ",
    "the tv series ",
    "the video game ",
    "the music band ",
    "the rock band ",
    "the organization ",
    "the company ",
    "the corporation ",
    "the movement ",
    "the religion ",
    "the sport ",
    "the country ",
    "the city ",
    "the town ",
    "the village ",
    "the state ",
    "the province ",
    "the film ",
    "the movie ",
    "the novel ",
    "the book ",
    "the album ",
    "the song ",
    "the band ",
    "the person ",
    "political organization ",
    "political party ",
    "sports competition ",
    "sports team ",
    "sports club ",
    "football club ",
    "soccer club ",
    "television series ",
    "tv series ",
    "video game ",
    "music band ",
    "rock band ",
];

const MODIFIER_STOP_FOLLOWERS: &[&str] = &["of ", "in ", "for ", "at ", "on ", "and ", "to "];

const OBJECT_WRAPPERS: &[&str] = &[
    "the municipality of ",
    "the province of ",
    "the language of ",
    "the position of ",
    "the religion of ",
    "the continent of ",
    "the village of ",
    "the country of ",
    "the region of ",
    "the state of ",
    "the sport of ",
    "the faith of ",
    "the city of ",
    "the town of ",
];

pub(crate) fn strip_object_wrapper(raw: &str) -> &str {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for &pfx in OBJECT_WRAPPERS {
        if lower.starts_with(pfx)
            && let Some(rest) = trimmed.get(pfx.len()..)
        {
            let rest_t = rest.trim();
            if !rest_t.is_empty() {
                return rest_t;
            }
        }
    }
    trimmed
}

pub(crate) fn strip_entity_type_modifier(raw: &str) -> &str {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for &pfx in ENTITY_TYPE_MODIFIERS {
        if lower.starts_with(pfx)
            && let Some(rest) = trimmed.get(pfx.len()..).map(str::trim_start)
            && !rest.is_empty()
        {
            let rest_low = rest.to_ascii_lowercase();
            if !MODIFIER_STOP_FOLLOWERS
                .iter()
                .any(|s| rest_low.starts_with(s))
            {
                return rest;
            }
        }
    }
    trimmed
}

pub(crate) fn strip_appositive_clauses(input: &str) -> String {
    let trimmed = input.trim();
    if !trimmed.contains(", ") {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut cur = trimmed;
    while let Some(comma_idx) = cur.find(", ") {
        let Some(before) = cur.get(..comma_idx) else {
            break;
        };
        let Some(after_comma) = cur.get(comma_idx + 2..) else {
            break;
        };
        let after_low = after_comma.to_ascii_lowercase();
        let is_paired_det = ["a ", "an ", "the ", "who ", "which "]
            .iter()
            .any(|d| after_low.starts_with(d));
        if is_paired_det
            && let Some(close_idx) = after_comma.find(',')
            && let Some(inner) = after_comma.get(..close_idx)
        {
            let wc = inner.split_whitespace().count();
            if (1..=12).contains(&wc) && !inner.contains('?') {
                out.push_str(before.trim_end());
                let rest = after_comma.get(close_idx + 1..).unwrap_or("");
                if !rest.trim_start().is_empty() {
                    out.push(' ');
                }
                cur = rest.trim_start();
                continue;
            }
        }
        let is_trailing_det = ["a ", "an "].iter().any(|d| after_low.starts_with(d));
        if is_trailing_det && !after_comma.contains(',') {
            let wc = after_comma.split_whitespace().count();
            let has_clause_verb = [
                " is ", " was ", " are ", " were ", " has ", " have ", " had ",
            ]
            .iter()
            .any(|v| after_low.contains(v));
            if (1..=10).contains(&wc) && !has_clause_verb {
                out.push_str(before.trim_end());
                cur = "";
                break;
            }
        }
        out.push_str(before);
        out.push_str(", ");
        cur = after_comma;
    }
    out.push_str(cur);
    collapse_spaces(&out)
}

pub(super) fn is_valid_extracted_triple(subject: &str, relation: &str, object: &str) -> bool {
    if subject.is_empty() || relation.is_empty() || object.is_empty() {
        return false;
    }
    let subj_norm = norm_key(subject);
    if subj_norm.is_empty() || REJECTED_SUBJECTS.contains(&subj_norm.as_str()) {
        return false;
    }
    if QUANTIFIER_PREFIXES.iter().any(|p| subj_norm.starts_with(p))
        || INTERROGATIVE_PREFIXES
            .iter()
            .any(|p| subj_norm.starts_with(p))
    {
        return false;
    }
    if subject.split_whitespace().count() > 7 || subject.len() > 64 {
        return false;
    }
    let obj_norm = norm_key(object);
    if obj_norm.is_empty() || INTERROGATIVE_WORDS.contains(&obj_norm.as_str()) {
        return false;
    }
    if object.split_whitespace().count() > 10 || object.len() > 80 {
        return false;
    }
    if object.contains(". ") || object.contains("; ") {
        return false;
    }
    true
}

pub(super) fn has_unambiguous_negation(clause: &str, lower: &str) -> bool {
    [
        "no longer",
        "not anymore",
        "stopped ",
        "quit ",
        "cancelled",
        "canceled",
        "moved out of",
        "doesn't ",
        "don't ",
        "never ",
    ]
    .iter()
    .any(|k| lower.contains(k))
        || ["不再", "取消", "辞职", "停止"]
            .iter()
            .any(|k| clause.contains(k))
}

pub(super) fn detect_polarity(clause: &str) -> RelationPolarity {
    let lower = clause.to_ascii_lowercase();
    match classify_causal_op_from_text(clause) {
        CausalOp::Replace { old_value } => {
            return RelationPolarity::Replace {
                old_value: clean_entity(&old_value),
            };
        }
        CausalOp::Negate if has_unambiguous_negation(clause, &lower) => {
            return RelationPolarity::Negate;
        }
        CausalOp::Update => return RelationPolarity::Update,
        CausalOp::Assert | CausalOp::Negate => {}
    }
    if has_unambiguous_negation(clause, &lower) {
        return RelationPolarity::Negate;
    }
    if [
        "actually",
        " now ",
        "currently",
        "updated to",
        "moved to",
        "relocated to",
    ]
    .iter()
    .any(|k| lower.contains(k))
        || lower.starts_with("now ")
        || lower.starts_with("update:")
        || lower.starts_with("correction:")
        || ["其实", "现在", "改为", "换成", "搬到"]
            .iter()
            .any(|k| clause.contains(k))
    {
        return RelationPolarity::Update;
    }
    RelationPolarity::Assert
}

pub(super) fn parse_rel_that_clause_en(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
    resolve_subject: fn(&str, Option<&str>) -> String,
    polarity_from_code: fn(u8, &RelationPolarity) -> RelationPolarity,
) -> Option<(String, String, String, RelationPolarity)> {
    for &(cop, code) in EN_POSS_COPULAS {
        let Some((left, right)) = split_once_ci(body, cop) else {
            continue;
        };
        let obj = right.trim();
        if obj.is_empty() {
            continue;
        }
        for sep in [" to which ", " with which ", " that ", " which "] {
            let Some((head, tail)) = split_once_ci(left, sep) else {
                continue;
            };
            let rel = canonicalize_relation(head);
            let tail_t = tail.trim();
            let tail_low = tail_t.to_ascii_lowercase();
            let suffixes: &[&str] = match (sep, rel.as_str()) {
                (" to which ", "religion") => &[" belongs", " belonged", " belong"],
                (" with which ", "religion" | "sport") => &[
                    " is associated",
                    " was associated",
                    " is affiliated",
                    " was affiliated",
                ],
                (" that " | " which ", "music_genre") => {
                    &[" plays", " played", " performs", " performed"]
                }
                (" that " | " which ", "sport" | "position") => &[" plays", " played"],
                _ => &[],
            };
            if matches!(sep, " that " | " which ") && rel == "notable_work" {
                for pfx in [
                    "was created by ",
                    "is created by ",
                    "created by ",
                    "was written by ",
                    "is written by ",
                    "written by ",
                    "was authored by ",
                    "authored by ",
                ] {
                    if tail_low.starts_with(pfx)
                        && let Some(subj_raw) = tail_t.get(pfx.len()..).map(str::trim)
                        && !subj_raw.is_empty()
                    {
                        let subj = resolve_subject(subj_raw, speaker);
                        if !subj.is_empty() {
                            return Some((
                                subj,
                                rel,
                                obj.to_string(),
                                polarity_from_code(code, base_pol),
                            ));
                        }
                    }
                }
            }
            for &suf in suffixes {
                if tail_low.ends_with(suf)
                    && let Some(subj_raw) = tail_t
                        .get(..tail_t.len().saturating_sub(suf.len()))
                        .map(str::trim)
                    && !subj_raw.is_empty()
                {
                    let subj = resolve_subject(subj_raw, speaker);
                    if !subj.is_empty() {
                        return Some((
                            subj,
                            rel,
                            obj.to_string(),
                            polarity_from_code(code, base_pol),
                        ));
                    }
                }
            }
        }
    }
    None
}

pub(super) fn parse_where_relative_clause_en(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
    resolve_subject: fn(&str, Option<&str>) -> String,
    polarity_from_code: fn(u8, &RelationPolarity) -> RelationPolarity,
) -> Option<(String, String, String, RelationPolarity)> {
    let (head, tail) = [" where ", " in which ", " at which "]
        .iter()
        .find_map(|sep| split_once_ci(body, sep))?;
    let head_t = head.trim();
    if head_t.is_empty() || head_t.split_whitespace().count() > 6 {
        return None;
    }
    let head_low = head_t.to_ascii_lowercase();
    let is_org_head = [
        "company",
        "organization",
        "firm",
        "institution",
        "university",
        "school",
        "college",
        "corporation",
        "agency",
        "laboratory",
        "lab",
        "hospital",
        "employer",
    ]
    .iter()
    .any(|w| head_low.ends_with(w));
    for &(verb, raw_rel) in &[
        (" holds a citizenship", "nationality"),
        (" holds the citizenship", "nationality"),
        (" holds citizenship", "nationality"),
        (" held a citizenship", "nationality"),
        (" held the citizenship", "nationality"),
        (" held citizenship", "nationality"),
        (" was a citizen", "nationality"),
        (" is a citizen", "nationality"),
        (" has its origin", "country_of_origin"),
        (" had its origin", "country_of_origin"),
        (" originated", "country_of_origin"),
        (" was educated", "education"),
        (" is educated", "education"),
        (" got educated", "education"),
        (" educated", "education"),
        (" graduated", "education"),
        (" studied", "education"),
        (" was born", "birthplace"),
        (" got born", "birthplace"),
        (" born", "birthplace"),
        (" passed away", "death_place"),
        (" died", "death_place"),
        (" was employed", "work"),
        (" is employed", "work"),
        (" worked", "work"),
        (" works", "work"),
        (" lived", "location"),
        (" lives", "location"),
        (" resided", "location"),
        (" resides", "location"),
    ] {
        let Some((subj_raw, after_verb)) = split_once_ci(tail, verb) else {
            continue;
        };
        let after_low = after_verb.to_ascii_lowercase();
        for &(cop, code) in EN_POSS_COPULAS {
            if after_low.starts_with(cop)
                && let Some(obj_raw) = after_verb.get(cop.len()..).map(str::trim)
                && !obj_raw.is_empty()
            {
                let subj = resolve_subject(subj_raw, speaker);
                if subj.is_empty() {
                    continue;
                }
                let rel = if raw_rel == "work" {
                    if is_org_head {
                        "employer"
                    } else {
                        "work_location"
                    }
                } else {
                    raw_rel
                };
                let obj = strip_location_verb_prefix(obj_raw).unwrap_or(obj_raw);
                return Some((
                    subj,
                    rel.to_string(),
                    obj.to_string(),
                    polarity_from_code(code, base_pol),
                ));
            }
        }
    }
    None
}
