use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::SalientEntity;

pub(super) const MAX_SALIENT_ENTITIES: usize = 15;

pub(super) const ENTITY_STOPWORDS: &[&str] = &[
    "the",
    "this",
    "that",
    "these",
    "those",
    "there",
    "then",
    "than",
    "when",
    "where",
    "what",
    "which",
    "while",
    "with",
    "from",
    "into",
    "over",
    "under",
    "after",
    "before",
    "between",
    "through",
    "during",
    "about",
    "above",
    "below",
    "chapter",
    "section",
    "session",
    "part",
    "book",
    "volume",
    "page",
    "scene",
    "act",
    "step",
    "phase",
    "note",
    "summary",
    "overview",
    "user",
    "assistant",
    "system",
    "however",
    "therefore",
    "because",
    "although",
    "though",
    "unless",
    "until",
    "whether",
    "since",
    "also",
    "next",
    "first",
    "second",
    "third",
    "finally",
    "suddenly",
    "some",
    "many",
    "most",
    "each",
    "every",
    "other",
    "such",
    "here",
    "he",
    "she",
    "it",
    "we",
    "you",
    "they",
    "them",
    "their",
    "my",
    "his",
    "her",
    "our",
    "its",
    "your",
    "him",
    "me",
    "us",
    "am",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "do",
    "did",
    "does",
    "done",
    "go",
    "has",
    "had",
    "have",
    "can",
    "may",
    "let",
    "see",
    "say",
    "will",
    "would",
    "could",
    "should",
    "must",
    "shall",
    "might",
    "no",
    "yes",
    "not",
    "nor",
    "in",
    "on",
    "at",
    "to",
    "of",
    "by",
    "as",
    "if",
    "so",
    "or",
    "up",
    "an",
    "oh",
    "ah",
    "ha",
    "hi",
    "eh",
    "now",
    "all",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "who",
    "why",
    "how",
    "yet",
    "out",
    "off",
    "too",
    "but",
    "and",
    "for",
    "man",
    "old",
    "new",
    "day",
    "way",
    "sir",
    "god",
    "well",
    "good",
    "never",
    "always",
    "just",
    "only",
    "very",
    "more",
    "much",
    "even",
    "back",
    "still",
    "none",
    "true",
    "false",
    "come",
    "came",
    "said",
    "told",
    "asked",
    "replied",
    "looked",
    "went",
    "made",
    "took",
    "gave",
    "know",
    "knew",
    "think",
    "thought",
    "mr",
    "mrs",
    "ms",
    "dr",
    "miss",
    "st",
    "perhaps",
    "maybe",
    "indeed",
    "surely",
    "really",
    "truly",
    "alas",
    "please",
    "thank",
    "thanks",
    "sorry",
    "hello",
    "nothing",
    "something",
    "everything",
    "anything",
    "someone",
    "everyone",
    "anyone",
    "nobody",
    "already",
    "almost",
    "again",
    "another",
    "around",
    "without",
    "within",
    "against",
    "toward",
    "towards",
    "across",
    "behind",
    "beside",
    "beyond",
    "except",
    "instead",
    "meanwhile",
    "otherwise",
    "furthermore",
    "moreover",
    "nevertheless",
    "either",
    "neither",
    "rather",
    "quite",
    "enough",
    "little",
    "great",
    "long",
    "right",
    "left",
    "down",
    "away",
    "soon",
    "once",
    "twice",
    "today",
    "tomorrow",
    "yesterday",
    "morning",
    "evening",
    "night",
    "dear",
    "poor",
    "sure",
    "certainly",
    "naturally",
    "presently",
    "immediately",
    "actually",
    "probably",
    "possibly",
    "clearly",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "january",
    "february",
    "march",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

pub(super) const HONORIFICS: &[&str] = &[
    "mr",
    "mrs",
    "ms",
    "miss",
    "dr",
    "prof",
    "sir",
    "lady",
    "lord",
    "captain",
    "capt",
    "admiral",
    "general",
    "colonel",
    "major",
    "king",
    "queen",
    "prince",
    "princess",
    "duke",
    "duchess",
    "count",
    "baron",
    "father",
    "mother",
    "uncle",
    "aunt",
    "brother",
    "sister",
    "doctor",
    "professor",
    "inspector",
    "detective",
    "sergeant",
    "lieutenant",
    "saint",
    "st",
];

pub(super) const ACTION_VERBS: &[&str] = &[
    "decided",
    "discovered",
    "revealed",
    "escaped",
    "arrived",
    "married",
    "defeated",
    "founded",
    "changed",
    "became",
    "resolved",
    "returned",
    "betrayed",
    "promised",
    "realized",
    "confronted",
    "killed",
    "died",
    "fled",
    "confessed",
    "agreed",
    "refused",
    "attacked",
    "rescued",
    "warned",
    "learned",
    "left",
    "traveled",
    "journeyed",
    "entered",
    "found",
    "lost",
    "saved",
    "destroyed",
    "built",
    "created",
    "joined",
    "met",
    "explained",
    "planned",
    "began",
    "concluded",
    "docked",
    "launched",
    "intercepted",
    "arrested",
    "inherited",
    "stole",
    "survived",
    "disappeared",
    "recognized",
    "accused",
    "departed",
    "recovered",
    "uncovered",
    "决定",
    "发现",
    "揭示",
    "改变",
    "解决",
    "返回",
    "逃离",
    "击败",
    "背叛",
    "承诺",
];

#[derive(Default)]
struct MentionStats {
    mentions: usize,
    mid_sentence: usize,
    honorific: bool,
}

#[derive(Default)]
struct GlobalStats {
    mentions: usize,
    spread: usize,
    mid_sentence: usize,
    honorific: bool,
}

pub(super) fn clean_word_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '\'' && c != '’')
}

fn strip_possessive(w: &str) -> &str {
    w.strip_suffix("'s")
        .or_else(|| w.strip_suffix("’s"))
        .unwrap_or(w)
}

fn is_title_word(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    let mut has_lower = false;
    let mut alpha_count = 1usize;
    for ch in chars {
        if ch.is_ascii_lowercase() {
            has_lower = true;
            alpha_count += 1;
        } else if ch.is_ascii_uppercase() || ch == '\'' || ch == '-' || ch == '’' {
            alpha_count += 1;
        } else {
            return false;
        }
    }
    has_lower && alpha_count >= 2
}

fn token_starts_quote(raw: &str) -> bool {
    raw.starts_with(['"', '“', '\'', '‘', '(', '[', '—', '–'])
}

fn token_ends_sentence(raw: &str, low: &str) -> bool {
    let trimmed = raw.trim_end_matches(['"', '”', '\'', '’', ')', ']']);
    trimmed.ends_with(['.', '!', '?']) && !HONORIFICS.contains(&low)
}

fn token_breaks_phrase(raw: &str, low: &str) -> bool {
    if raw.ends_with([',', ';', ':', '!', '?', '"', '”', ')', ']', '—', '–']) {
        return true;
    }
    raw.ends_with('.') && !HONORIFICS.contains(&low)
}

fn extract_segment_proper_nouns(slice: &str) -> BTreeMap<String, MentionStats> {
    let mut counts: BTreeMap<String, MentionStats> = BTreeMap::new();
    for line in slice.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let mut i = 0usize;
        let mut at_sentence_start = true;
        while i < tokens.len() {
            let raw = tokens[i];
            let cleaned = strip_possessive(clean_word_token(raw));
            let low = cleaned.to_ascii_lowercase();
            let ends_sent = token_ends_sentence(raw, &low);
            let is_hon = HONORIFICS.contains(&low.as_str());
            let is_stop = ENTITY_STOPWORDS.contains(&low.as_str());
            let valid_start = is_title_word(cleaned)
                && ((!is_stop)
                    || (is_hon && i + 1 < tokens.len() && !token_breaks_phrase(raw, &low)));
            if valid_start {
                let is_sent_init = at_sentence_start || token_starts_quote(raw);
                let mut phrase_words: Vec<&str> = vec![cleaned];
                let mut j = i + 1;
                let mut prev_ends = ends_sent;
                let mut prev_breaks = token_breaks_phrase(raw, &low);
                while j < tokens.len() && phrase_words.len() < 3 && !prev_ends && !prev_breaks {
                    let next_raw = tokens[j];
                    if token_starts_quote(next_raw) {
                        break;
                    }
                    let next_clean = strip_possessive(clean_word_token(next_raw));
                    let next_low = next_clean.to_ascii_lowercase();
                    if is_title_word(next_clean)
                        && !ENTITY_STOPWORDS.contains(&next_low.as_str())
                        && !HONORIFICS.contains(&next_low.as_str())
                    {
                        phrase_words.push(next_clean);
                        prev_ends = token_ends_sentence(next_raw, &next_low);
                        prev_breaks = token_breaks_phrase(next_raw, &next_low);
                        j += 1;
                    } else {
                        break;
                    }
                }
                let valid_single =
                    phrase_words.len() == 1 && cleaned.chars().count() >= 3 && !is_hon && !is_stop;
                let valid_multi = phrase_words.len() >= 2;
                if valid_single || valid_multi {
                    let phrase = phrase_words.join(" ");
                    let entry = counts.entry(phrase).or_default();
                    entry.mentions = entry.mentions.saturating_add(1);
                    if !is_sent_init {
                        entry.mid_sentence = entry.mid_sentence.saturating_add(1);
                    }
                    if valid_multi && is_hon {
                        entry.honorific = true;
                    }
                }
                at_sentence_start = prev_ends;
                i = j;
                continue;
            }
            at_sentence_start = ends_sent;
            i += 1;
        }
    }
    counts
}

pub(super) fn compute_salient_entities(
    cleaned: &str,
    ranges: &[(usize, usize)],
) -> (Vec<SalientEntity>, Vec<Vec<String>>) {
    let mut global: BTreeMap<String, GlobalStats> = BTreeMap::new();
    let mut per_seg_top: Vec<Vec<String>> = Vec::with_capacity(ranges.len());

    for &(start, end) in ranges {
        let slice = cleaned.get(start..end).unwrap_or("");
        let seg_counts = extract_segment_proper_nouns(slice);
        let mut seg_ranked: Vec<(String, usize)> = Vec::with_capacity(seg_counts.len());
        for (name, stats) in seg_counts {
            let entry = global.entry(name.clone()).or_default();
            entry.mentions = entry.mentions.saturating_add(stats.mentions);
            entry.spread = entry.spread.saturating_add(1);
            entry.mid_sentence = entry.mid_sentence.saturating_add(stats.mid_sentence);
            entry.honorific = entry.honorific || stats.honorific;
            seg_ranked.push((name, stats.mentions));
        }
        seg_ranked.sort_by(|a, b| Reverse(a.1).cmp(&Reverse(b.1)).then_with(|| a.0.cmp(&b.0)));
        per_seg_top.push(
            seg_ranked
                .into_iter()
                .take(8)
                .map(|(name, _)| name)
                .collect(),
        );
    }

    let min_spread = if ranges.len() >= 4 { 2 } else { 1 };
    let strict_mid = ranges.len() >= 4;
    let build_ranked = |spread_floor: usize| -> Vec<SalientEntity> {
        let mut list: Vec<SalientEntity> = global
            .iter()
            .filter(|(name, st)| {
                st.spread >= spread_floor
                    && (st.mid_sentence > 0
                        || st.honorific
                        || name.contains(' ')
                        || (!strict_mid && st.mentions >= 3))
            })
            .map(|(name, st)| {
                let s64 = st.spread as u64;
                let base = s64
                    .saturating_mul(s64)
                    .saturating_mul(12)
                    .saturating_add(st.mentions as u64);
                let mid_boost = (st.mid_sentence as u64).saturating_mul(8);
                let hon_boost = if st.honorific {
                    s64.saturating_mul(24)
                        .saturating_add((st.mentions as u64).saturating_mul(6))
                } else {
                    0
                };
                let multi_boost = if name.contains(' ') {
                    s64.saturating_mul(14)
                } else {
                    0
                };
                let salience_score = base
                    .saturating_add(mid_boost)
                    .saturating_add(hon_boost)
                    .saturating_add(multi_boost);
                SalientEntity {
                    name: name.clone(),
                    mentions: st.mentions,
                    section_spread: st.spread,
                    salience_score,
                }
            })
            .collect();
        list.sort_by(|a, b| {
            Reverse(a.salience_score)
                .cmp(&Reverse(b.salience_score))
                .then_with(|| Reverse(a.section_spread).cmp(&Reverse(b.section_spread)))
                .then_with(|| Reverse(a.mentions).cmp(&Reverse(b.mentions)))
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    };

    let mut ranked = build_ranked(min_spread);
    if ranked.len() < 5 && min_spread > 1 {
        ranked = build_ranked(1);
    }

    let mut deduped: Vec<SalientEntity> = Vec::with_capacity(MAX_SALIENT_ENTITIES);
    for cand in ranked {
        let redundant = deduped.iter().any(|existing| {
            let e_low = existing.name.to_ascii_lowercase();
            let c_low = cand.name.to_ascii_lowercase();
            (e_low.contains(&c_low) && cand.section_spread <= existing.section_spread + 2)
                || (c_low.contains(&e_low) && existing.section_spread >= cand.section_spread)
        });
        if !redundant {
            deduped.push(cand);
            if deduped.len() >= MAX_SALIENT_ENTITIES {
                break;
            }
        }
    }
    (deduped, per_seg_top)
}
