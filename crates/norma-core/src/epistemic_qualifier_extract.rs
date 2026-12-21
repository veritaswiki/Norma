use crate::fxhash::FxHashSet;

pub(super) const MUTUALLY_EXCLUSIVE_ROLES: &[(&str, &str)] = &[
    ("sister", "brother"),
    ("mother", "father"),
    ("daughter", "son"),
    ("wife", "husband"),
    ("aunt", "uncle"),
    ("grandmother", "grandfather"),
    ("ceo", "cto"),
    ("cfo", "coo"),
    ("primary", "backup"),
    ("staging", "production"),
    ("previous", "current"),
    ("old", "new"),
    ("first", "second"),
    ("left", "right"),
    ("north", "south"),
    ("east", "west"),
];

const NON_ENTITY_TITLECASE: &str = "i a an the in on at for to of and or but nor so yet is are was were be been being do does did has have had can could will would shall should may might must what where when who whom whose which why how monday tuesday wednesday thursday friday saturday sunday january february march april june july august september october november december jan feb mar apr jun jul aug sep sept oct nov dec am pm utc gmt pst est cst mst yes no not true false ceo cto cfo coo";

pub(super) fn collect_normalized_words(lower_text: &str, out: &mut FxHashSet<String>) {
    for raw in lower_text
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '\'' | '_' | '-' | ':')))
        .filter(|s| !s.is_empty())
    {
        insert_word_variants(raw, out);
    }
}

fn insert_word_variants(raw: &str, out: &mut FxHashSet<String>) {
    let trimmed = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if trimmed.is_empty() {
        return;
    }
    out.insert(trimmed.to_owned());
    if let Some(stem) = trimmed.strip_suffix("'s")
        && !stem.is_empty()
    {
        out.insert(stem.to_owned());
    }
    if trimmed.len() >= 4
        && let Some(stem) = trimmed.strip_suffix('s')
        && !stem.ends_with('s')
    {
        out.insert(stem.to_owned());
    }
    if trimmed.contains(':') {
        out.extend(
            trimmed
                .split(':')
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
        );
    }
}

fn trim_token_punct(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            ',' | '.' | '?' | '!' | ';' | '(' | ')' | '[' | ']' | '"' | '\''
        )
    })
}

pub(super) fn extract_query_qualifiers(query: &str) -> Vec<String> {
    let mut qualifiers = Vec::new();
    let mut seen = FxHashSet::default();
    for raw in query.split_whitespace() {
        let cleaned = trim_token_punct(raw);
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.len() == 4 && cleaned.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(year) = cleaned.parse::<u32>()
                && (1900..=2100).contains(&year)
                && seen.insert(cleaned.to_owned())
            {
                qualifiers.push(cleaned.to_owned());
            }
            continue;
        }
        if let Some(rest) = cleaned.strip_prefix('#') {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                let q = cleaned.to_ascii_lowercase();
                if seen.insert(q.clone()) {
                    qualifiers.push(q);
                }
            }
            continue;
        }
        let lower = cleaned.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('v')
            && is_version_suffix(rest)
            && seen.insert(lower.clone())
        {
            qualifiers.push(lower);
        }
    }
    qualifiers
}

pub(super) fn is_version_suffix(s: &str) -> bool {
    let bytes = s.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut prev_dot = false;
    for &b in bytes {
        if b.is_ascii_digit() {
            prev_dot = false;
        } else if b == b'.' && !prev_dot {
            prev_dot = true;
        } else {
            return false;
        }
    }
    !prev_dot
}

pub(super) fn contains_qualifier_bounded(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let h_bytes = haystack.as_bytes();
    haystack.match_indices(needle).any(|(abs, _)| {
        let left_ok = !abs
            .checked_sub(1)
            .and_then(|i| h_bytes.get(i))
            .is_some_and(u8::is_ascii_alphanumeric);
        let right_ok = !h_bytes
            .get(abs + needle.len())
            .is_some_and(u8::is_ascii_alphanumeric);
        left_ok && right_ok
    })
}

pub(super) fn extract_query_entities(query: &str) -> Vec<String> {
    let mut entities = Vec::new();
    let mut seen = FxHashSet::default();
    for (idx, raw) in query.split_whitespace().enumerate() {
        let cleaned = trim_token_punct(raw);
        if cleaned.is_empty() {
            continue;
        }
        if is_prefixed_identifier(cleaned) {
            let lower = cleaned.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                entities.push(lower);
            }
            continue;
        }
        if idx == 0 {
            continue;
        }
        let base = cleaned.strip_suffix("'s").unwrap_or(cleaned);
        if is_titlecase_entity(base) {
            let lower = base.to_ascii_lowercase();
            if !NON_ENTITY_TITLECASE
                .split_ascii_whitespace()
                .any(|w| w == lower)
                && seen.insert(lower.clone())
            {
                entities.push(lower);
            }
        }
    }
    entities
}

fn is_prefixed_identifier(token: &str) -> bool {
    let Some((prefix, suffix)) = token.split_once(':') else {
        return false;
    };
    if prefix.len() < 2
        || suffix.is_empty()
        || !prefix.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')
    {
        return false;
    }
    if matches!(
        prefix.to_ascii_lowercase().as_str(),
        "http" | "https" | "ftp" | "mailto"
    ) {
        return false;
    }
    suffix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

fn is_titlecase_entity(token: &str) -> bool {
    let mut chars = token.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_uppercase()) {
        return false;
    }
    let mut has_lower = false;
    for ch in chars {
        if ch.is_ascii_lowercase() {
            has_lower = true;
        } else if !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_' {
            return false;
        }
    }
    has_lower
}
