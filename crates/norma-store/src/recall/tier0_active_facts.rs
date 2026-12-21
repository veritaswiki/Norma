use std::cmp::Reverse;
use std::collections::VecDeque;

use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::{
    DeclarativeTriple, ParsedChainQuery, RelationPolarity, canonicalize_relation,
    collect_causal_chain_atom_ids, parse_compositional_query,
};

const MAX_ACTIVE_FACT_LINES: usize = 10;
const MAX_ACTIVE_FACT_BFS_HOPS: u8 = 4;
const MAX_TRIPLE_SUBJ_WORDS: usize = 6;
const MAX_TRIPLE_OBJ_WORDS: usize = 8;
const MAX_TRIPLE_OBJ_BYTES: usize = 72;

struct ActiveTripleEntry {
    subj_key: String,
    subject: String,
    relation: String,
    object: String,
    source_id: String,
    tx_seq: u64,
}

pub(super) fn parse_compositional_query_normalized(query: &str) -> Option<ParsedChainQuery> {
    if let Some(parsed) = parse_compositional_query(query) {
        return Some(parsed);
    }
    let trimmed = query
        .trim()
        .trim_end_matches(['?', '？', '.', '。', '!', '！'])
        .trim();
    const TAIL_MODIFIERS: [&str; 6] = [
        " right now",
        " currently",
        " presently",
        " nowadays",
        " today",
        " now",
    ];
    for suf in TAIL_MODIFIERS {
        if trimmed.len() > suf.len()
            && trimmed
                .as_bytes()
                .get(trimmed.len() - suf.len()..)
                .is_some_and(|t| t.eq_ignore_ascii_case(suf.as_bytes()))
            && let Some(head) = trimmed.get(..trimmed.len() - suf.len())
            && let Some(parsed) = parse_compositional_query(head.trim())
        {
            return Some(parsed);
        }
    }
    None
}

fn contains_bounded_icase(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + nb.len() <= hb.len() {
        if let Some(win) = hb.get(i..i + nb.len())
            && win.eq_ignore_ascii_case(nb)
        {
            let left_ok = i == 0 || !hb[i - 1].is_ascii_alphanumeric();
            let right_ok = i + nb.len() == hb.len() || !hb[i + nb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn norm_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    out
}

fn normalize_entity(raw: &str) -> String {
    let key = norm_key(raw);
    if let Some(rest) = key.strip_prefix("the ")
        && !rest.is_empty()
    {
        return rest.to_owned();
    }
    key
}

fn polarity_precedence(p: &RelationPolarity) -> u8 {
    match p {
        RelationPolarity::Assert => 0,
        RelationPolarity::Update => 1,
        RelationPolarity::Replace { .. } => 2,
        RelationPolarity::Negate => 3,
    }
}

fn fold_latest_active_triples(triples: &[DeclarativeTriple]) -> Vec<ActiveTripleEntry> {
    let mut ordered: Vec<(usize, &DeclarativeTriple)> = triples.iter().enumerate().collect();
    ordered.sort_by_key(|&(idx, t)| {
        (
            t.tx_seq,
            polarity_precedence(&t.polarity),
            norm_key(&t.source_id),
            idx,
        )
    });
    let mut facts: FxHashMap<(String, String), ActiveTripleEntry> = FxHashMap::default();
    for (_, triple) in ordered {
        let subj_k = normalize_entity(&triple.subject);
        let rel_k = canonicalize_relation(&triple.relation);
        if subj_k.is_empty() || rel_k.is_empty() {
            continue;
        }
        let key = (subj_k.clone(), rel_k.clone());
        let obj_trimmed = triple.object.trim();
        match &triple.polarity {
            RelationPolarity::Assert | RelationPolarity::Update => {
                if !obj_trimmed.is_empty() {
                    facts.insert(
                        key,
                        ActiveTripleEntry {
                            subj_key: subj_k,
                            subject: triple.subject.trim().to_owned(),
                            relation: rel_k,
                            object: obj_trimmed.to_owned(),
                            source_id: triple.source_id.clone(),
                            tx_seq: triple.tx_seq,
                        },
                    );
                }
            }
            RelationPolarity::Replace { old_value } => {
                if obj_trimmed.is_empty() {
                    let old_k = normalize_entity(old_value);
                    if !old_k.is_empty()
                        && facts
                            .get(&key)
                            .is_some_and(|cur| normalize_entity(&cur.object) == old_k)
                    {
                        facts.remove(&key);
                    }
                } else {
                    facts.insert(
                        key,
                        ActiveTripleEntry {
                            subj_key: subj_k,
                            subject: triple.subject.trim().to_owned(),
                            relation: rel_k,
                            object: obj_trimmed.to_owned(),
                            source_id: triple.source_id.clone(),
                            tx_seq: triple.tx_seq,
                        },
                    );
                }
            }
            RelationPolarity::Negate => {
                let obj_k = normalize_entity(obj_trimmed);
                let should_remove = facts
                    .get(&key)
                    .is_some_and(|cur| obj_k.is_empty() || normalize_entity(&cur.object) == obj_k);
                if should_remove {
                    facts.remove(&key);
                }
            }
        }
    }
    facts.into_values().collect()
}

fn is_noisy_triple_subject(subj_key: &str) -> bool {
    matches!(
        subj_key,
        "i" | "me"
            | "my"
            | "mine"
            | "myself"
            | "you"
            | "your"
            | "yours"
            | "yourself"
            | "he"
            | "him"
            | "his"
            | "himself"
            | "she"
            | "her"
            | "hers"
            | "herself"
            | "it"
            | "its"
            | "itself"
            | "we"
            | "us"
            | "our"
            | "ours"
            | "ourselves"
            | "they"
            | "them"
            | "their"
            | "theirs"
            | "themselves"
            | "this"
            | "that"
            | "these"
            | "those"
            | "who"
            | "whom"
            | "whose"
            | "which"
            | "what"
            | "where"
            | "when"
            | "why"
            | "how"
            | "there"
            | "here"
            | "someone"
            | "somebody"
            | "something"
            | "anyone"
            | "anybody"
            | "anything"
            | "everyone"
            | "everybody"
            | "everything"
            | "nobody"
            | "nothing"
            | "none"
            | "all"
            | "some"
            | "one"
            | "ones"
            | "other"
            | "others"
            | "both"
            | "each"
            | "either"
            | "neither"
            | "such"
            | "the"
            | "a"
            | "an"
            | "and"
            | "or"
            | "but"
            | "if"
            | "then"
            | "so"
            | "because"
            | "however"
            | "also"
            | "not"
            | "user"
            | "assistant"
            | "system"
    )
}

fn is_clean_active_triple(entry: &ActiveTripleEntry) -> bool {
    if entry.subj_key.len() < 2
        || is_noisy_triple_subject(&entry.subj_key)
        || entry.object.is_empty()
        || entry.object.len() > MAX_TRIPLE_OBJ_BYTES
        || entry.subject.bytes().any(|b| b == b'\n' || b == b'\r')
        || entry.object.bytes().any(|b| b == b'\n' || b == b'\r')
    {
        return false;
    }
    let obj_low = entry.object.to_ascii_lowercase();
    if matches!(
        obj_low.as_str(),
        "dr" | "mr" | "ms" | "mrs" | "st" | "jr" | "sr" | "vs" | "etc" | "a" | "an" | "the"
    ) {
        return false;
    }
    entry.subject.split_whitespace().count() <= MAX_TRIPLE_SUBJ_WORDS
        && entry.object.split_whitespace().count() <= MAX_TRIPLE_OBJ_WORDS
}

pub(super) fn collect_active_fact_lines_and_ids(
    triples: &[DeclarativeTriple],
    query: &str,
) -> (Vec<String>, Vec<String>) {
    if triples.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut boost_ids = collect_causal_chain_atom_ids(triples, query);
    let active: Vec<ActiveTripleEntry> = fold_latest_active_triples(triples)
        .into_iter()
        .filter(is_clean_active_triple)
        .collect();
    if active.is_empty() {
        return (Vec::new(), boost_ids);
    }

    let obj_keys: Vec<String> = active.iter().map(|e| normalize_entity(&e.object)).collect();
    let mut outgoing: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    let mut incoming: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    for (idx, entry) in active.iter().enumerate() {
        outgoing
            .entry(entry.subj_key.as_str())
            .or_default()
            .push(idx);
        if let Some(ok) = obj_keys.get(idx)
            && ok.len() >= 2
            && !is_noisy_triple_subject(ok)
        {
            incoming.entry(ok.as_str()).or_default().push(idx);
        }
    }
    let cmp_idx = |a: &usize, b: &usize| {
        Reverse(active[*a].tx_seq)
            .cmp(&Reverse(active[*b].tx_seq))
            .then_with(|| active[*a].subj_key.cmp(&active[*b].subj_key))
            .then_with(|| active[*a].relation.cmp(&active[*b].relation))
    };
    for list in outgoing.values_mut() {
        list.sort_unstable_by(cmp_idx);
    }
    for list in incoming.values_mut() {
        list.sort_unstable_by(cmp_idx);
    }

    let mut roots: Vec<String> = Vec::new();
    if let Some(parsed) = parse_compositional_query_normalized(query) {
        let start_k = normalize_entity(&parsed.start_subject);
        if start_k.len() >= 2 && !is_noisy_triple_subject(&start_k) {
            roots.push(start_k);
        }
    }
    for (idx, entry) in active.iter().enumerate() {
        if entry.subj_key.len() >= 3
            && (contains_bounded_icase(query, &entry.subject)
                || contains_bounded_icase(query, &entry.subj_key))
        {
            roots.push(entry.subj_key.clone());
        }
        if let Some(ok) = obj_keys.get(idx)
            && ok.len() >= 3
            && !is_noisy_triple_subject(ok)
            && (contains_bounded_icase(query, &entry.object) || contains_bounded_icase(query, ok))
        {
            roots.push(ok.clone());
        }
    }
    if roots.is_empty() {
        return (Vec::new(), boost_ids);
    }
    roots.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    roots.dedup();

    let mut visited: FxHashSet<String> = FxHashSet::default();
    let mut queue: VecDeque<(String, u8)> = VecDeque::new();
    for root in roots {
        if visited.insert(root.clone()) {
            queue.push_back((root, 0));
        }
    }

    let mut emitted: FxHashSet<usize> = FxHashSet::default();
    let mut chosen: Vec<(u8, usize)> = Vec::new();
    while let Some((node, depth)) = queue.pop_front() {
        if depth >= MAX_ACTIVE_FACT_BFS_HOPS {
            continue;
        }
        if let Some(edges) = outgoing.get(node.as_str()) {
            for &idx in edges {
                if emitted.insert(idx) {
                    chosen.push((depth, idx));
                }
                if let Some(ok) = obj_keys.get(idx)
                    && depth + 1 < MAX_ACTIVE_FACT_BFS_HOPS
                    && ok.len() >= 2
                    && !is_noisy_triple_subject(ok)
                    && visited.insert(ok.clone())
                {
                    queue.push_back((ok.clone(), depth + 1));
                }
            }
        }
        if depth == 0
            && let Some(edges) = incoming.get(node.as_str())
        {
            for &idx in edges {
                if emitted.insert(idx) {
                    chosen.push((depth, idx));
                }
                if let Some(e) = active.get(idx)
                    && depth + 1 < MAX_ACTIVE_FACT_BFS_HOPS
                    && e.subj_key.len() >= 2
                    && visited.insert(e.subj_key.clone())
                {
                    queue.push_back((e.subj_key.clone(), depth + 1));
                }
            }
        }
    }

    chosen.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| Reverse(active[a.1].tx_seq).cmp(&Reverse(active[b.1].tx_seq)))
            .then_with(|| active[a.1].subj_key.cmp(&active[b.1].subj_key))
            .then_with(|| active[a.1].relation.cmp(&active[b.1].relation))
    });

    let mut lines: Vec<String> = Vec::with_capacity(MAX_ACTIVE_FACT_LINES);
    let mut seen_ids: FxHashSet<String> = boost_ids.iter().cloned().collect();
    for (_, idx) in chosen {
        let Some(entry) = active.get(idx) else {
            continue;
        };
        if lines.len() < MAX_ACTIVE_FACT_LINES {
            let line = format!(
                "[ACTIVE_FACT] {} :: {} = {}",
                entry.subject, entry.relation, entry.object
            );
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        if !entry.source_id.is_empty() && seen_ids.insert(entry.source_id.clone()) {
            boost_ids.push(entry.source_id.clone());
        }
    }
    (lines, boost_ids)
}
