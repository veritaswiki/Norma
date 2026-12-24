use norma_core::QueryTerm;

#[inline]
pub(super) fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let nb = needle_lower.as_bytes();
    let nlen = nb.len();
    if nlen == 0 {
        return true;
    }
    let hb = haystack.as_bytes();
    if hb.len() < nlen {
        return false;
    }
    let b0 = nb[0];
    let b0_up = b0.to_ascii_uppercase();
    let tail = nb.get(1..).unwrap_or(&[]);
    let end = hb.len() - nlen;
    if b0 == b0_up {
        let mut i = 0usize;
        while i <= end {
            if hb[i] == b0
                && hb
                    .get(i + 1..i + nlen)
                    .is_some_and(|s| s.eq_ignore_ascii_case(tail))
            {
                return true;
            }
            i += 1;
        }
    } else {
        let mut i = 0usize;
        while i <= end {
            let c = hb[i];
            if (c == b0 || c == b0_up)
                && hb
                    .get(i + 1..i + nlen)
                    .is_some_and(|s| s.eq_ignore_ascii_case(tail))
            {
                return true;
            }
            i += 1;
        }
    }
    false
}

#[inline]
pub(super) fn is_facet_stop_word(s: &str) -> bool {
    const SORTED_STOPS: &[&str] = &[
        "about",
        "actually",
        "after",
        "also",
        "and",
        "any",
        "are",
        "asked",
        "back",
        "been",
        "before",
        "being",
        "between",
        "can",
        "conversation",
        "could",
        "did",
        "does",
        "done",
        "during",
        "even",
        "for",
        "from",
        "going",
        "had",
        "has",
        "have",
        "her",
        "him",
        "his",
        "how",
        "into",
        "its",
        "just",
        "looking",
        "many",
        "may",
        "maybe",
        "might",
        "more",
        "most",
        "much",
        "must",
        "onto",
        "other",
        "our",
        "out",
        "previous",
        "probably",
        "really",
        "remind",
        "said",
        "shall",
        "she",
        "should",
        "since",
        "some",
        "still",
        "suggest",
        "than",
        "that",
        "the",
        "their",
        "them",
        "then",
        "there",
        "these",
        "they",
        "this",
        "those",
        "told",
        "until",
        "very",
        "wanted",
        "was",
        "went",
        "were",
        "what",
        "when",
        "where",
        "which",
        "while",
        "who",
        "whom",
        "whose",
        "why",
        "will",
        "with",
        "would",
        "you",
        "your",
    ];
    if !(3..=12).contains(&s.len()) || !s.is_ascii() {
        return false;
    }
    let mut buf = [0u8; 12];
    for (dst, &b) in buf.iter_mut().zip(s.as_bytes()) {
        *dst = b.to_ascii_lowercase();
    }
    let lower = buf
        .get(..s.len())
        .and_then(|sl| std::str::from_utf8(sl).ok())
        .unwrap_or("");
    SORTED_STOPS.binary_search(&lower).is_ok()
}

#[inline]
fn contains_ascii_icase_q(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    !n.is_empty() && h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[inline]
fn is_four_digit_year(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 4 && b.iter().all(u8::is_ascii_digit) && matches!(b.get(..2), Some(b"19" | b"20"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QueryIntents {
    pub pref: bool,
    pub temp: bool,
    pub rule: bool,
    pub agg: bool,
}

#[inline]
fn is_pref_word(t: &str) -> bool {
    if t.len() < 3 || t.len() > 16 {
        return false;
    }
    let list: &[&str] = match t.as_bytes().first().map_or(0, u8::to_ascii_lowercase) {
        b'a' => &[
            "avoid",
            "allergy",
            "allergies",
            "allergic",
            "advice",
            "ambiance",
        ],
        b'b' => &["book", "books"],
        b'c' => &["constraint", "constraints", "cuisine"],
        b'd' => &[
            "dislike", "dislikes", "diet", "dietary", "dairy", "dinner", "dining",
        ],
        b'e' => &["enjoy", "enjoys", "eat"],
        b'f' => &["favorite", "favourite", "food"],
        b'g' => &["gluten", "gift", "gifts"],
        b'h' => &["hate", "halal", "habit", "habits", "hobby", "hobbies"],
        b'i' => &["intolerant", "ideas"],
        b'k' => &["kosher"],
        b'l' => &["like", "likes", "lunch"],
        b'm' => &["meal", "movie", "movies", "music"],
        b'p' => &[
            "prefer",
            "prefers",
            "preferred",
            "preference",
            "preferences",
            "present",
        ],
        b'r' => &[
            "recommend",
            "recommended",
            "recommendation",
            "recommendations",
            "restaurant",
            "restaurants",
        ],
        b's' => &[
            "suggest",
            "suggested",
            "suggestion",
            "suggestions",
            "style",
            "suitable",
        ],
        b't' => &["tone", "taste", "tips", "trip"],
        b'v' => &["vegetarian", "vegan", "vacation"],
        b'w' => &["weekend", "wear"],
        _ => return false,
    };
    list.iter().any(|&w| t.eq_ignore_ascii_case(w))
}

#[inline]
fn is_rule_word(t: &str) -> bool {
    if t.len() < 4 || t.len() > 16 {
        return false;
    }
    let list: &[&str] = match t.as_bytes().first().map_or(0, u8::to_ascii_lowercase) {
        b'a' => &["apply"],
        b'c' => &[
            "classify",
            "classification",
            "category",
            "categories",
            "convert",
        ],
        b'd' => &["demonstration", "directive"],
        b'e' => &["example", "examples"],
        b'f' => &["format", "follow", "fewshot"],
        b'g' => &["guideline", "guidelines"],
        b'i' => &["instruction", "instructions"],
        b'l' => &["label", "labels"],
        b'm' => &["mapping"],
        b'o' => &["output"],
        b'p' => &["policy", "policies", "protocol"],
        b'r' => &["rule", "rules", "rubric"],
        b's' => &["schema", "spec"],
        b't' => &["template", "transform"],
        _ => return false,
    };
    list.iter().any(|&w| t.eq_ignore_ascii_case(w))
}

#[inline]
fn is_temp_word(t: &str) -> bool {
    if t.len() < 3 || t.len() > 14 {
        return false;
    }
    let list: &[&str] = match t.as_bytes().first().map_or(0, u8::to_ascii_lowercase) {
        b'a' => &["after", "ago", "april", "august"],
        b'b' => &["before"],
        b'c' => &["chronological", "chronology"],
        b'd' => &[
            "date",
            "dates",
            "deadline",
            "deadlines",
            "duration",
            "december",
            "dec",
        ],
        b'e' => &[
            "earliest",
            "expire",
            "expires",
            "expired",
            "expiration",
            "expiry",
            "earlier",
        ],
        b'f' => &["first", "february"],
        b'j' => &["january", "june", "july"],
        b'l' => &["last", "latest", "lease", "later"],
        b'm' => &["march", "may"],
        b'n' => &["november"],
        b'o' => &["october"],
        b'p' => &["prior", "previous", "previously"],
        b'r' => &["recent", "recently"],
        b's' => &[
            "sequence",
            "schedule",
            "scheduled",
            "superseded",
            "since",
            "september",
            "sept",
        ],
        b't' => &["timeline", "ttl", "today", "tomorrow"],
        b'u' => &["until"],
        b'v' => &["valid", "validity"],
        b'w' => &["when"],
        b'y' => &["yesterday"],
        _ => return false,
    };
    list.iter().any(|&w| t.eq_ignore_ascii_case(w))
}

pub(crate) fn detect_query_intents_full(
    query: &str,
    query_terms: &[QueryTerm],
    arena: &str,
) -> QueryIntents {
    const PREF_PHRASES: [&str; 10] = [
        "which should i",
        "what should i",
        "for me",
        "rather than",
        "instead of",
        "fit my",
        "match my",
        "would i like",
        "suitable for",
        "what would",
    ];
    const RULE_PHRASES: [&str; 4] = ["few-shot", "output format", "follow the", "json schema"];
    const AGG_PHRASES: [&str; 6] = [
        "how many",
        "number of",
        "list all",
        "all the",
        "which ones",
        "how much",
    ];
    let mut intents = QueryIntents::default();
    for qt in query_terms {
        let t = qt.text(arena);
        if t.len() < 3 {
            continue;
        }
        if !intents.pref
            && (is_pref_word(t)
                || (!t.is_ascii()
                    && matches!(t, "偏好" | "喜欢" | "推荐" | "忌口" | "过敏" | "习惯")))
        {
            intents.pref = true;
        }
        if !intents.rule
            && (is_rule_word(t)
                || (!t.is_ascii() && matches!(t, "规则" | "格式" | "模板" | "分类" | "示例")))
        {
            intents.rule = true;
        }
        if !intents.agg
            && (t.eq_ignore_ascii_case("count")
                || t.eq_ignore_ascii_case("total")
                || t.eq_ignore_ascii_case("enumerate"))
        {
            intents.agg = true;
        }
        if !intents.temp
            && (is_temp_word(t)
                || is_four_digit_year(t)
                || (!t.is_ascii()
                    && matches!(
                        t,
                        "何时"
                            | "之前"
                            | "之后"
                            | "最早"
                            | "最近"
                            | "过期"
                            | "有效"
                            | "先后"
                            | "顺序"
                    )))
        {
            intents.temp = true;
        }
        if intents.pref && intents.temp && intents.rule && intents.agg {
            break;
        }
    }
    if query.len() >= 6 && query.as_bytes().contains(&b' ') {
        if !intents.pref {
            intents.pref = PREF_PHRASES
                .iter()
                .any(|p| contains_ascii_icase_q(query, p));
        }
        if !intents.rule {
            intents.rule = RULE_PHRASES
                .iter()
                .any(|p| contains_ascii_icase_q(query, p));
        }
        if !intents.agg {
            intents.agg = AGG_PHRASES.iter().any(|p| contains_ascii_icase_q(query, p));
        }
    }
    if !intents.temp && query.len() >= 10 && query.as_bytes().iter().any(u8::is_ascii_digit) {
        intents.temp = norma_core::compiler::extract_date_marker(query).is_some();
    }
    intents
}
