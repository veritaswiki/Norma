#[path = "causal_extract_canon.rs"]
mod canon;

pub(super) use canon::canonicalize_relation_inner;

pub(super) const TRIM_PUNCT: &[char] = &[
    '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '。', '，', '；', '：', '！', '？',
];

pub(crate) const EN_VERB_RULES: &[(&str, &str, u8, bool)] = &[
    (" located on the continent of ", "continent", 0, false),
    (" located in the continent of ", "continent", 0, false),
    (" on the continent of ", "continent", 0, false),
    (" in the continent of ", "continent", 0, false),
    (
        " was created in the country of ",
        "country_of_origin",
        0,
        false,
    ),
    (" created in the country of ", "country_of_origin", 0, false),
    (
        " was invented in the country of ",
        "country_of_origin",
        0,
        false,
    ),
    (
        " invented in the country of ",
        "country_of_origin",
        0,
        false,
    ),
    (
        " originated in the country of ",
        "country_of_origin",
        0,
        false,
    ),
    (" was written in the language of ", "language", 0, false),
    (" written in the language of ", "language", 0, false),
    (" in the language of ", "language", 0, false),
    (" worked in the country of ", "work_location", 0, false),
    (" works in the country of ", "work_location", 0, false),
    (" located in the country of ", "country", 0, false),
    (" in the country of ", "country", 0, false),
    (" headquartered in ", "location", 0, false),
    (" located in ", "location", 0, false),
    (" situated in ", "location", 0, false),
    (" based in ", "location", 0, false),
    (" educated at ", "education", 0, false),
    (" graduated from ", "education", 0, false),
    (" studied at ", "education", 0, false),
    (" attended ", "education", 0, false),
    (" passed away in ", "death_place", 0, false),
    (" died in ", "death_place", 0, false),
    (" born in ", "birthplace", 0, false),
    (" has its origin in ", "country_of_origin", 0, false),
    (" had its origin in ", "country_of_origin", 0, false),
    (" originates from ", "country_of_origin", 0, false),
    (" originated from ", "country_of_origin", 0, false),
    (" originated in ", "country_of_origin", 0, false),
    (" married to ", "spouse", 0, false),
    (" co-founded by ", "founder", 0, false),
    (" founded by ", "founder", 0, false),
    (" created by ", "founder", 0, false),
    (" written by ", "author", 0, false),
    (" authored by ", "author", 0, false),
    (" directed by ", "director", 0, false),
    (" developed by ", "developer", 0, false),
    (" performed by ", "performer", 0, false),
    (" published by ", "publisher", 0, false),
    (" manufactured by ", "manufacturer", 0, false),
    (" owned by ", "owner", 0, false),
    (" plays the position of ", "position", 0, false),
    (" played the position of ", "position", 0, false),
    (" plays the sport of ", "sport", 0, false),
    (" played the sport of ", "sport", 0, false),
    (" plays as a ", "position", 0, false),
    (" plays as an ", "position", 0, false),
    (" plays as ", "position", 0, false),
    (" played as a ", "position", 0, false),
    (" played as an ", "position", 0, false),
    (" played as ", "position", 0, false),
    (" plays ", "sport", 0, false),
    (" played ", "sport", 0, false),
    (" is affiliated with the religion of ", "religion", 0, false),
    (
        " was affiliated with the religion of ",
        "religion",
        0,
        false,
    ),
    (" affiliated with the religion of ", "religion", 0, false),
    (" is affiliated with the faith of ", "religion", 0, false),
    (" was affiliated with the faith of ", "religion", 0, false),
    (" affiliated with the faith of ", "religion", 0, false),
    (" is associated with the religion of ", "religion", 0, false),
    (
        " was associated with the religion of ",
        "religion",
        0,
        false,
    ),
    (" associated with the religion of ", "religion", 0, false),
    (" is associated with the faith of ", "religion", 0, false),
    (" was associated with the faith of ", "religion", 0, false),
    (" associated with the faith of ", "religion", 0, false),
    (
        " is no longer associated with the sport of ",
        "sport",
        3,
        false,
    ),
    (
        " was no longer associated with the sport of ",
        "sport",
        3,
        false,
    ),
    (" is no longer associated with ", "sport", 3, false),
    (" is associated with the sport of ", "sport", 0, false),
    (" was associated with the sport of ", "sport", 0, false),
    (" associated with the sport of ", "sport", 0, false),
    (" is associated with ", "sport", 0, false),
    (" was associated with ", "sport", 0, false),
    (" holds the citizenship of ", "nationality", 0, false),
    (" holds a citizenship of ", "nationality", 0, false),
    (" holds citizenship of ", "nationality", 0, false),
    (" held the citizenship of ", "nationality", 0, false),
    (" held a citizenship of ", "nationality", 0, false),
    (" held citizenship of ", "nationality", 0, false),
    (" hold the citizenship of ", "nationality", 0, false),
    (" hold citizenship of ", "nationality", 0, false),
    (" has citizenship of ", "nationality", 0, false),
    (" a citizen of ", "nationality", 0, false),
    (" citizen of ", "nationality", 0, false),
    (" belongs to the religion of ", "religion", 0, false),
    (" belonged to the religion of ", "religion", 0, false),
    (" belong to the religion of ", "religion", 0, false),
    (" adheres to the religion of ", "religion", 0, false),
    (" practices the religion of ", "religion", 0, false),
    (" belongs to ", "religion", 0, false),
    (" belonged to ", "religion", 0, false),
    (" belong to ", "religion", 0, false),
    (" relocated to ", "location", 1, false),
    (" moved to ", "location", 1, false),
    (" lives in ", "location", 0, false),
    (" live in ", "location", 0, false),
    (" lived in ", "location", 0, false),
    (" resides in ", "location", 0, false),
    (" reside in ", "location", 0, false),
    (" works in the field of ", "occupation", 0, false),
    (" worked in the field of ", "occupation", 0, false),
    (" work in the field of ", "occupation", 0, false),
    (" worked in the city of ", "work_location", 0, false),
    (" works in the city of ", "work_location", 0, false),
    (" work in the city of ", "work_location", 0, false),
    (" worked in ", "work_location", 0, false),
    (" works in ", "work_location", 0, false),
    (" work in ", "work_location", 0, false),
    (" works at ", "employer", 0, false),
    (" work at ", "employer", 0, false),
    (" worked at ", "employer", 0, false),
    (" works for ", "employer", 0, false),
    (" work for ", "employer", 0, false),
    (" worked for ", "employer", 0, false),
    (" employed at ", "employer", 0, false),
    (" employed by ", "employer", 0, false),
    (" is famous for ", "notable_work", 0, false),
    (" was famous for ", "notable_work", 0, false),
    (" is known for ", "notable_work", 0, false),
    (" was known for ", "notable_work", 0, false),
    (" quit ", "employer", 3, false),
    (" left ", "employer", 3, false),
    (" authored ", "author", 0, true),
    (" wrote ", "author", 0, true),
    (" co-founded ", "founder", 0, true),
    (" founded ", "founder", 0, true),
    (" directed ", "director", 0, true),
];

pub(crate) const ZH_VERB_RULES: &[(&str, &str, u8)] = &[
    ("不再住在", "location", 3),
    ("总部位于", "location", 0),
    ("搬到了", "location", 1),
    ("搬到", "location", 1),
    ("毕业于", "education", 0),
    ("出生于", "birthplace", 0),
    ("去世于", "death_place", 0),
    ("逝世于", "death_place", 0),
    ("居住在", "location", 0),
    ("住在", "location", 0),
    ("创立了", "founder", 0),
    ("创立", "founder", 0),
    ("撰写了", "author", 0),
    ("撰写", "author", 0),
    ("位于", "location", 0),
];

pub(super) const EN_POSS_COPULAS: &[(&str, u8)] = &[
    (" is no longer ", 3),
    (" was no longer ", 3),
    (" is not ", 3),
    (" was not ", 3),
    (" was updated to ", 1),
    (" is updated to ", 1),
    (" updated to ", 1),
    (" is now ", 1),
    (" is currently ", 1),
    (" is actually ", 1),
    (" was actually ", 1),
    (" became ", 1),
    (" is ", 0),
    (" was ", 0),
    (" are ", 0),
    (" were ", 0),
];

pub(super) const ZH_POSS_COPULAS: &[(&str, u8)] = &[
    ("不再是", 3),
    ("已改为", 1),
    ("改为", 1),
    ("换成了", 1),
    ("换成", 1),
    ("现在是", 1),
    ("目前是", 1),
    ("其实是", 1),
    ("是", 0),
    ("为", 0),
];

pub(super) const EN_OF_COPULAS: &[(&str, u8)] = &[
    (" is no longer the ", 3),
    (" was no longer the ", 3),
    (" is now the ", 1),
    (" is currently the ", 1),
    (" is actually the ", 1),
    (" became the ", 1),
    (" serves as the ", 0),
    (" served as the ", 0),
    (" is the ", 0),
    (" was the ", 0),
];

pub(super) const COMPOUND_OF_RELATIONS: &[(&str, &str)] = &[
    ("the name of the current head of state in ", "head_of_state"),
    ("the name of the head of state in ", "head_of_state"),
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
    ("position of ", "position"),
];

pub(super) const NON_COPULA_RHS_PREFIXES: &[&str] = &[
    "located on the continent of ",
    "located in the continent of ",
    "located in the country of ",
    "born in ",
    "died in ",
    "passed away in ",
    "educated at ",
    "graduated from ",
    "studied at ",
    "married to ",
    "affiliated with ",
    "associated with ",
    "written by ",
    "written in ",
    "authored by ",
    "founded by ",
    "created by ",
    "created in ",
    "invented in ",
    "famous for ",
    "known for ",
    "directed by ",
    "developed by ",
    "performed by ",
    "published by ",
    "manufactured by ",
    "owned by ",
    "a citizen of ",
    "citizen of ",
];

const TITLE_HEADS: &[&str] = &[
    "republic",
    "kingdom",
    "united states",
    "university",
    "college",
    "bank",
    "lord",
    "tale",
    "story",
    "history",
    "battle",
    "treaty",
    "isle",
    "island",
    "house",
    "order",
    "ministry",
    "department",
    "institute",
    "academy",
    "museum",
    "duke",
    "prince",
    "king",
    "queen",
    "church",
    "cathedral",
    "palace",
];

pub(super) fn is_location_relation(canon: &str) -> bool {
    matches!(
        canon,
        "headquarters"
            | "location"
            | "work_location"
            | "birthplace"
            | "death_place"
            | "capital"
            | "country"
            | "country_of_origin"
            | "nationality"
            | "state"
            | "continent"
    )
}

pub(super) fn strip_location_verb_prefix(rhs: &str) -> Option<&str> {
    let trimmed = rhs.trim();
    let lower = trimmed.to_ascii_lowercase();
    for pfx in [
        "located in ",
        "situated in ",
        "headquartered in ",
        "based in ",
        "found in ",
        "in ",
    ] {
        if lower.starts_with(pfx)
            && let Some(rest) = trimmed.get(pfx.len()..).map(str::trim)
            && !rest.is_empty()
        {
            return Some(rest);
        }
    }
    None
}

pub(super) fn collapse_spaces(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn split_once_ci<'a>(haystack: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
    let (lower, n_low) = (haystack.to_lowercase(), needle.to_lowercase());
    if lower.len() != haystack.len() {
        return haystack.split_once(needle);
    }
    let idx = lower.find(&n_low)?;
    Some((haystack.get(..idx)?, haystack.get(idx + n_low.len()..)?))
}

pub(super) fn strip_leading_modifiers(clause: &str) -> &str {
    let mut s = clause.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        let next = [
            "actually,",
            "actually ",
            "currently,",
            "currently ",
            "however,",
            "however ",
            "now,",
            "now ",
            "in fact,",
            "in fact ",
            "recently,",
            "recently ",
            "update:",
            "correction:",
            "note that ",
        ]
        .iter()
        .find_map(|p| lower.starts_with(p).then(|| s.get(p.len()..)).flatten())
        .or_else(|| {
            [
                "其实，",
                "其实,",
                "其实",
                "现在，",
                "现在,",
                "现在",
                "目前，",
                "目前",
            ]
            .iter()
            .find_map(|p| s.strip_prefix(p))
        });
        match next {
            Some(rest) => s = rest.trim_start(),
            None => return s,
        }
    }
}

pub(super) fn strip_trailing_aux(left: &str) -> (&str, u8) {
    let mut s = left.trim();
    let mut code = 0u8;
    loop {
        let lower = s.to_ascii_lowercase();
        let matched = [
            (" is no longer", 3),
            (" was no longer", 3),
            (" no longer", 3),
            (" does not", 3),
            (" did not", 3),
            (" doesn't", 3),
            (" didn't", 3),
            (" is not", 3),
            (" was not", 3),
            (" is now", 1),
            (" is currently", 1),
            (" is actually", 1),
            (" was actually", 1),
            (" now", 1),
            (" currently", 1),
            (" is", 0),
            (" was", 0),
            (" are", 0),
            (" were", 0),
        ]
        .iter()
        .find_map(|&(suf, c)| {
            lower
                .ends_with(suf)
                .then(|| {
                    s.get(..s.len().saturating_sub(suf.len()))
                        .map(|h| (h.trim_end(), c))
                })
                .flatten()
        });
        match matched {
            Some((head, c)) if !head.is_empty() => {
                s = head;
                code = code.max(c);
            }
            _ => return (s, code),
        }
    }
}

pub(super) fn clean_entity(raw: &str) -> String {
    let mut s = raw.trim().trim_matches(TRIM_PUNCT).trim();
    for tail in [
        " anymore",
        " now",
        " currently",
        " recently",
        " yesterday",
        " today",
        " last year",
        " last month",
        " last week",
    ] {
        if let Some(head) =
            split_once_ci(s, tail).and_then(|(h, _)| (h.len() + tail.len() == s.len()).then_some(h))
        {
            s = head.trim();
        }
    }
    for (prep, exact_four) in [(" in ", true), (" on ", false)] {
        if let Some((head, tail)) = split_once_ci(s, prep) {
            let t = tail.trim();
            let is_date = if exact_four {
                t.len() == 4 && t.chars().all(|c| c.is_ascii_digit())
            } else {
                t.len() >= 8 && t.chars().take(4).all(|c| c.is_ascii_digit())
            };
            if is_date {
                s = head.trim();
            }
        }
    }
    collapse_spaces(s)
}

pub(super) fn split_of_relation_subject(expr: &str) -> Option<(String, &str)> {
    let mut s = expr.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        let next = [
            "the name of ",
            "name of ",
            "the ",
            "a ",
            "an ",
            "current ",
            "present ",
        ]
        .iter()
        .find_map(|p| lower.starts_with(p).then(|| s.get(p.len()..)).flatten());
        match next {
            Some(rest) => s = rest.trim_start(),
            None => break,
        }
    }
    let lower = s.to_ascii_lowercase();
    for &(pfx, canon) in COMPOUND_OF_RELATIONS {
        if lower.starts_with(pfx)
            && let Some(subj) = s.get(pfx.len()..)
        {
            let subj_t = subj.trim();
            if !subj_t.is_empty() {
                return Some((canon.to_string(), subj_t));
            }
        }
    }
    for sep in [" of ", " associated with "] {
        if let Some((rel, subj)) = split_once_ci(s, sep) {
            let r = rel.trim();
            let sub = subj.trim();
            let r_low = r.to_ascii_lowercase();
            if !r.is_empty()
                && !sub.is_empty()
                && r.split_whitespace().count() <= 4
                && !TITLE_HEADS.contains(&r_low.as_str())
            {
                return Some((r.to_string(), sub));
            }
        }
    }
    None
}
