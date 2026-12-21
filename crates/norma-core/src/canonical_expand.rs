use std::collections::BTreeSet;

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::canonical::normalize_entity_alias;
use crate::knowledge_pack::{DEFAULT_KNOWLEDGE_PACK, KnowledgePack};
use crate::tokenize::stem_english_inflection;

#[path = "canonical_expand_dict.rs"]
mod dict;

pub use dict::{ExtendedConceptFacet, extended_facet_terms};

fn lookup_irregular(word: &str) -> Option<&'static str> {
    match word {
        "went" | "gone" => Some("go"),
        "bought" => Some("buy"),
        "taught" => Some("teach"),
        "wrote" | "written" => Some("write"),
        "spoke" | "spoken" => Some("speak"),
        "drove" | "driven" => Some("drive"),
        "ran" => Some("run"),
        "swam" | "swum" => Some("swim"),
        "ate" | "eaten" => Some("eat"),
        "drank" | "drunk" => Some("drink"),
        "children" => Some("child"),
        "men" => Some("man"),
        "women" => Some("woman"),
        "people" => Some("person"),
        "mice" => Some("mouse"),
        "geese" => Some("goose"),
        "teeth" => Some("tooth"),
        "feet" => Some("foot"),
        "born" => Some("birth"),
        "married" => Some("marry"),
        "studied" => Some("study"),
        "carried" => Some("carry"),
        "tried" => Some("try"),
        "lived" => Some("live"),
        "moved" => Some("move"),
        "loved" => Some("love"),
        "liked" => Some("like"),
        "baked" | "baking" => Some("bake"),
        "hiked" | "hiking" => Some("hike"),
        "made" => Some("make"),
        "took" | "taken" => Some("take"),
        "gave" | "given" => Some("give"),
        "found" => Some("find"),
        "built" => Some("build"),
        "spent" => Some("spend"),
        "felt" => Some("feel"),
        "left" => Some("leave"),
        "met" => Some("meet"),
        "kept" => Some("keep"),
        "slept" => Some("sleep"),
        "grew" | "grown" => Some("grow"),
        "knew" | "known" => Some("know"),
        "began" | "begun" => Some("begin"),
        "chose" | "chosen" => Some("choose"),
        "wore" | "worn" => Some("wear"),
        "saw" | "seen" => Some("see"),
        "better" | "best" => Some("good"),
        "worse" | "worst" => Some("bad"),
        _ => None,
    }
}

fn normalize_derivational_suffix(word: &str) -> String {
    for suffix in ["ies", "ied"] {
        if let Some(stem) = word.strip_suffix(suffix)
            && stem.len() >= 2
        {
            return format!("{stem}y");
        }
    }
    for suffix in ["ingly", "edly", "ness", "ment", "tion", "ly"] {
        if let Some(stem) = word.strip_suffix(suffix)
            && stem.len() >= 4
        {
            if matches!(suffix, "ness" | "ly")
                && let Some(base) = stem.strip_suffix('i')
            {
                return format!("{base}y");
            }
            return stem.to_string();
        }
    }
    word.to_string()
}

#[must_use]
pub fn lemmatize_english_token(token: &str) -> String {
    let trimmed = token.trim_matches(|ch: char| !ch.is_alphanumeric());
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let base = lower
        .strip_suffix("'s")
        .or_else(|| lower.strip_suffix('\u{2019}'))
        .unwrap_or(&lower);
    if let Some(lemma) = lookup_irregular(base) {
        return lemma.to_string();
    }
    let derived = normalize_derivational_suffix(base);
    if derived != base {
        return lookup_irregular(&derived)
            .map(str::to_string)
            .unwrap_or(derived);
    }
    let mut stem_buf = [0u8; 40];
    let stem_ref: &str = stem_english_inflection(base, &mut stem_buf).unwrap_or(base);
    lookup_irregular(stem_ref)
        .map(str::to_string)
        .unwrap_or_else(|| normalize_derivational_suffix(stem_ref))
}

fn split_ascii_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '\'' && ch != '\u{2019}')
        .filter(|tok| !tok.is_empty())
}

#[must_use]
pub fn detect_extended_facets(text: &str) -> Vec<ExtendedConceptFacet> {
    detect_extended_facets_with_pack(text, &DEFAULT_KNOWLEDGE_PACK)
}

#[must_use]
pub fn detect_extended_facets_with_pack(
    text: &str,
    pack: &dyn KnowledgePack,
) -> Vec<ExtendedConceptFacet> {
    let mut tokens: FxHashSet<String> = FxHashSet::default();
    for word in split_ascii_words(text) {
        let trimmed = word.trim_matches(|ch: char| !ch.is_alphanumeric());
        if !trimmed.is_empty() {
            tokens.insert(trimmed.to_ascii_lowercase());
            let lemma = lemmatize_english_token(trimmed);
            if !lemma.is_empty() {
                tokens.insert(lemma);
            }
        }
    }
    let has_non_ascii = !text.is_ascii();
    ExtendedConceptFacet::ALL
        .into_iter()
        .filter(|&facet| {
            pack.extended_facet_terms(facet).iter().any(|t| {
                if t.is_ascii() {
                    tokens.contains(*t)
                } else {
                    has_non_ascii && text.contains(*t)
                }
            })
        })
        .collect()
}

#[must_use]
pub fn expand_query_with_concepts(query: &str, max_terms: usize) -> Vec<String> {
    expand_query_with_concepts_with_pack(query, max_terms, &DEFAULT_KNOWLEDGE_PACK)
}

#[must_use]
pub fn expand_query_with_concepts_with_pack(
    query: &str,
    max_terms: usize,
    pack: &dyn KnowledgePack,
) -> Vec<String> {
    if max_terms == 0 {
        return Vec::new();
    }
    let existing: FxHashSet<String> = split_ascii_words(query)
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let mut added: FxHashSet<String> = FxHashSet::default();
    let mut out = Vec::new();
    for word in split_ascii_words(query) {
        if out.len() >= max_terms {
            return out;
        }
        let lemma = lemmatize_english_token(word);
        if lemma.len() >= 2 && !existing.contains(&lemma) && added.insert(lemma.clone()) {
            out.push(lemma);
        }
    }
    for facet in detect_extended_facets_with_pack(query, pack) {
        for term in pack.extended_facet_terms(facet) {
            if out.len() >= max_terms {
                return out;
            }
            if (!term.is_ascii() && query.contains(*term))
                || existing.contains(*term)
                || added.contains(*term)
            {
                continue;
            }
            added.insert((*term).to_string());
            out.push((*term).to_string());
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityProfileCluster {
    pub canonical_entity: String,
    pub aliases: Vec<String>,
    pub item_ids: Vec<String>,
    pub facets: Vec<ExtendedConceptFacet>,
}

fn is_honorific(lower: &str) -> bool {
    matches!(
        lower,
        "dr." | "dr" | "mr." | "mr" | "mrs." | "mrs" | "ms." | "ms" | "prof." | "prof" | "sir"
    )
}

fn is_non_entity_word(lower: &str) -> bool {
    matches!(
        lower,
        "a" | "about"
            | "actually"
            | "after"
            | "all"
            | "also"
            | "always"
            | "an"
            | "and"
            | "answer"
            | "april"
            | "are"
            | "as"
            | "assistant"
            | "at"
            | "august"
            | "be"
            | "because"
            | "before"
            | "but"
            | "by"
            | "can"
            | "date"
            | "december"
            | "do"
            | "does"
            | "during"
            | "each"
            | "february"
            | "for"
            | "friday"
            | "from"
            | "had"
            | "has"
            | "have"
            | "he"
            | "hello"
            | "her"
            | "here"
            | "hey"
            | "hi"
            | "him"
            | "his"
            | "how"
            | "http"
            | "https"
            | "i"
            | "if"
            | "in"
            | "into"
            | "is"
            | "it"
            | "its"
            | "january"
            | "july"
            | "june"
            | "just"
            | "location"
            | "march"
            | "may"
            | "maybe"
            | "monday"
            | "more"
            | "most"
            | "my"
            | "no"
            | "not"
            | "note"
            | "november"
            | "now"
            | "october"
            | "of"
            | "on"
            | "one"
            | "only"
            | "or"
            | "our"
            | "out"
            | "please"
            | "question"
            | "really"
            | "saturday"
            | "september"
            | "she"
            | "should"
            | "since"
            | "so"
            | "some"
            | "speaker"
            | "status"
            | "subject"
            | "summary"
            | "sunday"
            | "system"
            | "than"
            | "thanks"
            | "that"
            | "the"
            | "their"
            | "them"
            | "then"
            | "there"
            | "these"
            | "they"
            | "this"
            | "those"
            | "thursday"
            | "time"
            | "to"
            | "today"
            | "tomorrow"
            | "too"
            | "topic"
            | "tuesday"
            | "user"
            | "very"
            | "was"
            | "we"
            | "wednesday"
            | "well"
            | "were"
            | "what"
            | "when"
            | "where"
            | "which"
            | "while"
            | "who"
            | "why"
            | "will"
            | "with"
            | "would"
            | "yes"
            | "yesterday"
            | "you"
            | "your"
    )
}

fn is_title_case(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && (chars.any(|c| c.is_ascii_alphabetic()) || token.len() >= 2)
}

fn canonicalize_mention(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '.' && ch != '\'');
    let base = cleaned
        .strip_suffix("'s")
        .or_else(|| cleaned.strip_suffix("\u{2019}s"))
        .or_else(|| cleaned.strip_suffix("'S"))
        .unwrap_or(cleaned);
    let normalized = normalize_entity_alias(base);
    let mut parts: Vec<&str> = Vec::new();
    for part in normalized.split_whitespace() {
        let clean = part.trim_matches(|ch: char| !ch.is_alphanumeric());
        if !clean.is_empty() && !(parts.is_empty() && is_honorific(clean)) {
            parts.push(clean);
        }
    }
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        let only = parts.first().copied().unwrap_or("");
        if only.len() < 2 || is_non_entity_word(only) || only.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    Some(parts.join(" "))
}

fn clean_token(word: &str) -> &str {
    word.trim_matches(|ch: char| {
        !ch.is_alphanumeric() && ch != '.' && ch != '\'' && ch != '\u{2019}'
    })
}

fn extract_entity_mentions(text: &str) -> Vec<(String, String)> {
    let mut mentions = Vec::new();
    for line in text.lines() {
        let tline = line.trim();
        if let Some(colon) = tline
            .find([':', '\u{ff1a}'])
            .filter(|&c| (1..=48).contains(&c))
            && let Some(prefix) = tline.get(..colon).map(str::trim)
        {
            let wc = prefix.split_whitespace().count();
            let num = prefix
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '-' | '/' | ' '));
            if (1..=4).contains(&wc)
                && !num
                && let Some(canonical) = canonicalize_mention(prefix)
            {
                mentions.push((canonical, prefix.to_string()));
            }
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let (mut idx, mut at_start) = (0usize, true);
        while let Some(raw_word) = words.get(idx) {
            let trimmed = clean_token(raw_word);
            let probe = trimmed.trim_end_matches('.');
            let lower = probe
                .strip_suffix("'s")
                .or_else(|| probe.strip_suffix("\u{2019}s"))
                .unwrap_or(probe)
                .to_ascii_lowercase();
            let head = is_honorific(&trimmed.to_ascii_lowercase())
                || (is_title_case(trimmed) && !(at_start && is_non_entity_word(&lower)));
            if head {
                let mut span = vec![trimmed.trim_end_matches([',', ';', ':', '!', '?'])];
                let mut next = idx + 1;
                while span.len() < 3 {
                    let done = words.get(next.saturating_sub(1)).is_some_and(|w| {
                        !is_honorific(&w.to_ascii_lowercase()) && w.ends_with(['.', '!', '?', ':'])
                    });
                    if done {
                        break;
                    }
                    let Some(nw) = words.get(next).map(|w| clean_token(w)) else {
                        break;
                    };
                    if !is_title_case(nw) {
                        break;
                    }
                    span.push(nw.trim_end_matches([',', ';', ':', '!', '?', '.']));
                    next += 1;
                }
                let surface = span.join(" ");
                if let Some(canonical) = canonicalize_mention(&surface) {
                    mentions.push((canonical, surface));
                }
                at_start = words
                    .get(next.saturating_sub(1))
                    .is_some_and(|w| w.ends_with(['.', '!', '?', ':']));
                idx = next;
            } else {
                at_start = raw_word.ends_with(['.', '!', '?', ':']);
                idx += 1;
            }
        }
    }
    mentions
}

struct ClusterAcc {
    aliases: BTreeSet<String>,
    item_ids: BTreeSet<String>,
    facets: BTreeSet<ExtendedConceptFacet>,
}

#[must_use]
pub fn cluster_entity_profiles(items: &[(String, String)]) -> Vec<EntityProfileCluster> {
    cluster_entity_profiles_with_pack(items, &DEFAULT_KNOWLEDGE_PACK)
}

#[must_use]
pub fn cluster_entity_profiles_with_pack(
    items: &[(String, String)],
    pack: &dyn KnowledgePack,
) -> Vec<EntityProfileCluster> {
    let mut raw: FxHashMap<String, ClusterAcc> = FxHashMap::default();
    for (item_id, text) in items {
        let item_facets = detect_extended_facets_with_pack(text, pack);
        for (canonical, surface) in extract_entity_mentions(text) {
            let entry = raw.entry(canonical).or_insert_with(|| ClusterAcc {
                aliases: BTreeSet::new(),
                item_ids: BTreeSet::new(),
                facets: BTreeSet::new(),
            });
            entry.aliases.insert(surface);
            entry.item_ids.insert(item_id.clone());
            entry.facets.extend(item_facets.iter().copied());
        }
    }
    let (multi, single): (Vec<String>, Vec<String>) =
        raw.keys().cloned().partition(|k| k.contains(' '));
    let mut merges = Vec::new();
    for s in &single {
        let mut ms = multi
            .iter()
            .filter(|f| f.split_whitespace().next() == Some(s.as_str()));
        if let (Some(first), None) = (ms.next(), ms.next()) {
            merges.push((s.clone(), first.clone()));
        }
    }
    for (src_key, dst_key) in merges {
        if let Some(src) = raw.remove(&src_key)
            && let Some(dst) = raw.get_mut(&dst_key)
        {
            dst.aliases.insert(src_key);
            dst.aliases.extend(src.aliases);
            dst.item_ids.extend(src.item_ids);
            dst.facets.extend(src.facets);
        }
    }
    let mut clusters: Vec<EntityProfileCluster> = raw
        .into_iter()
        .map(|(canonical_entity, acc)| EntityProfileCluster {
            canonical_entity,
            aliases: acc.aliases.into_iter().collect(),
            item_ids: acc.item_ids.into_iter().collect(),
            facets: acc.facets.into_iter().collect(),
        })
        .collect();
    clusters.sort_by(|a, b| {
        b.item_ids
            .len()
            .cmp(&a.item_ids.len())
            .then_with(|| a.canonical_entity.cmp(&b.canonical_entity))
    });
    clusters
}
