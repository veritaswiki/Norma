use norma_core::compiler::extract_all_dates_with_anchor;
use norma_core::fxhash::FxHashSet;
use norma_core::tier0_solver::{DatedEvidence, compute_idf_filtered_date_diff};
use norma_core::{
    Atom, LifecycleState, QueryTokenScratch, for_each_doc_token_hash, solve_temporal_tier0_answer,
    tokenize_query_into,
};

use crate::derived_cache_types::{atom_plain_text, extract_atom_anchor_iso};

const TEMPORAL_MIN_DIRECT_CONFIDENCE_MILLI: u32 = 920;

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    !nb.is_empty()
        && nb.len() <= hb.len()
        && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

pub(super) fn is_day_diff_query(query: &str) -> bool {
    const EN: [&str; 4] = [
        "how many days",
        "days between",
        "days apart",
        "days elapsed",
    ];
    const ZH: [&str; 4] = ["几天", "间隔多少天", "相差多少天", "相隔多少天"];
    EN.iter().any(|p| contains_ignore_ascii_case(query, p)) || ZH.iter().any(|p| query.contains(p))
}

fn is_week_diff_query(query: &str) -> bool {
    contains_ignore_ascii_case(query, "how many weeks")
        || contains_ignore_ascii_case(query, "weeks between")
        || query.contains("几周")
}

fn has_fuzzy_temporal_phrase(text: &str) -> bool {
    const FUZZY: [&str; 27] = [
        "last weekend",
        "this weekend",
        "next weekend",
        "week before",
        "weeks before",
        "month before",
        "year before",
        "years ago",
        "months ago",
        "weeks ago",
        "days ago",
        "couple of",
        "a few",
        "few days",
        "few weeks",
        "few months",
        "few years",
        "a while ago",
        "recently",
        "roughly",
        "approximately",
        "around ",
        "two-week",
        "three-week",
        "four-week",
        "week break",
        "weeks break",
    ];
    FUZZY.iter().any(|p| contains_ignore_ascii_case(text, p))
}

fn strip_leading_header_bracket(text: &str) -> &str {
    let trimmed = text.trim_start();
    if trimmed.starts_with('[')
        && let Some(close) = trimmed.find(']')
        && close < 128
        && let Some(rest) = trimmed.get(close + 1..)
    {
        return rest.trim_start();
    }
    trimmed
}

fn strip_leading_iso_bracket_if_body_has_date(text: String, anchor_iso: Option<&str>) -> String {
    let Some(anchor) = anchor_iso else {
        return text;
    };
    let body = strip_leading_header_bracket(&text);
    const EN_REL: [&str; 5] = [
        "yesterday",
        "tomorrow",
        "last week",
        "next week",
        "days ago",
    ];
    let has_rel = EN_REL.iter().any(|p| contains_ignore_ascii_case(body, p))
        || body.contains("昨天")
        || body.contains("明天");
    let body_dates = extract_all_dates_with_anchor(body, Some(anchor));
    if !has_rel && body_dates.is_empty() {
        return text;
    }
    if body.len() < text.len() {
        body.to_owned()
    } else {
        text.replace(&format!("[{anchor}]"), "").trim().to_owned()
    }
}

fn build_dated_evidence(atoms: &[&Atom]) -> Vec<DatedEvidence> {
    let mut dated = Vec::with_capacity(atoms.len());
    for atom in atoms {
        if atom.status != LifecycleState::Active {
            continue;
        }
        let Some(raw_text) = atom_plain_text(atom) else {
            continue;
        };
        if raw_text.is_empty() {
            continue;
        }
        let anchor_iso = extract_atom_anchor_iso(atom);
        let text = strip_leading_iso_bracket_if_body_has_date(raw_text, anchor_iso.as_deref());
        dated.push(DatedEvidence {
            id: atom.atom_id.clone(),
            text,
            anchor_iso,
        });
    }
    dated
}

fn evidence_ids_have_fuzzy_phrase(ids: &[String], dated: &[DatedEvidence]) -> bool {
    ids.iter().any(|id| {
        dated
            .iter()
            .find(|d| d.id == *id)
            .is_some_and(|d| has_fuzzy_temporal_phrase(&d.text))
    })
}

fn is_temporal_glue_word(w: &str) -> bool {
    const GLUE: [&str; 44] = [
        "how", "many", "day", "days", "week", "weeks", "month", "months", "year", "years",
        "between", "apart", "elapsed", "passed", "pass", "from", "until", "before", "after",
        "since", "when", "did", "does", "was", "were", "have", "had", "been", "long", "ago",
        "date", "dates", "time", "first", "take", "for", "the", "that", "this", "with", "into",
        "about", "where", "there",
    ];
    GLUE.contains(&w)
}

fn collect_content_hashes(text: &str) -> FxHashSet<u64> {
    let mut scratch = QueryTokenScratch::default();
    tokenize_query_into(text, &mut scratch);
    let arena = scratch.arena();
    let mut out = FxHashSet::default();
    for qt in scratch.terms() {
        let txt = qt.text(arena);
        if txt.is_ascii() && (txt.len() < 3 || is_temporal_glue_word(txt)) {
            continue;
        }
        out.insert(qt.hash);
    }
    out
}

fn is_common_cap_word(lower: &str) -> bool {
    matches!(
        lower,
        "how"
            | "what"
            | "when"
            | "where"
            | "who"
            | "which"
            | "did"
            | "was"
            | "were"
            | "the"
            | "this"
            | "that"
            | "since"
            | "after"
            | "before"
            | "january"
            | "february"
            | "march"
            | "april"
            | "may"
            | "june"
            | "july"
            | "august"
            | "september"
            | "october"
            | "november"
            | "december"
    )
}

fn extract_clause_entities_and_ordinals(clause: &str) -> Vec<String> {
    let mut anchors = Vec::new();
    for (idx, raw) in clause.split_whitespace().enumerate() {
        let trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        let base = trimmed.strip_suffix("'s").unwrap_or(trimmed);
        if base.len() < 2 || !base.is_ascii() {
            continue;
        }
        let is_ordinal = base.bytes().next().is_some_and(|b| b.is_ascii_digit())
            && (base.ends_with("st")
                || base.ends_with("nd")
                || base.ends_with("rd")
                || base.ends_with("th"));
        let is_proper = idx > 0
            && base.len() >= 3
            && base.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
            && base.bytes().any(|b| b.is_ascii_lowercase());
        if is_ordinal || is_proper {
            let low = base.to_ascii_lowercase();
            if !is_common_cap_word(&low) && !anchors.contains(&low) {
                anchors.push(low);
            }
        }
    }
    anchors
}

fn split_two_event_clauses(query: &str) -> Option<(&str, &str)> {
    const SEPS: [&str; 5] = [" when ", " after ", " before ", " since ", " until "];
    let lower = query.to_ascii_lowercase();
    for sep in SEPS {
        if let Some(pos) = lower.find(sep)
            && let (Some(left), Some(right)) = (query.get(..pos), query.get(pos + sep.len()..))
        {
            let l_terms = collect_content_hashes(left);
            let r_terms = collect_content_hashes(right);
            if !l_terms.is_empty() && !r_terms.is_empty() {
                return Some((left, right));
            }
        }
    }
    None
}

fn sentence_matches_hashes(sentence: &str, target: &FxHashSet<u64>) -> usize {
    let mut hits = FxHashSet::default();
    for_each_doc_token_hash(sentence, |h| {
        if target.contains(&h) {
            hits.insert(h);
        }
    });
    hits.len()
}

fn anchor_sentences(ev: &DatedEvidence) -> Vec<&str> {
    let body = strip_leading_header_bracket(&ev.text);
    let sentences: Vec<&str> = body
        .split(['.', '!', '?', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if sentences.is_empty() {
        return vec![body];
    }
    let dated_sents: Vec<&str> = sentences
        .iter()
        .copied()
        .filter(|s| !extract_all_dates_with_anchor(s, ev.anchor_iso.as_deref()).is_empty())
        .collect();
    if dated_sents.is_empty() {
        sentences
    } else {
        dated_sents
    }
}

fn ev_matches_entities(text: &str, entities: &[String]) -> bool {
    entities.iter().all(|e| contains_ignore_ascii_case(text, e))
}

fn temporal_has_bidirectional_strict_support(
    query: &str,
    matched_ids: &[String],
    dated: &[DatedEvidence],
) -> bool {
    if matched_ids.len() < 2 {
        return false;
    }
    let q_content = collect_content_hashes(query);
    if q_content.len() < 2 {
        return false;
    }

    let mut matched_evs: Vec<&DatedEvidence> = Vec::with_capacity(matched_ids.len());
    for id in matched_ids {
        let Some(ev) = dated.iter().find(|d| d.id == *id) else {
            return false;
        };
        let body = strip_leading_header_bracket(&ev.text);
        let body_dates = extract_all_dates_with_anchor(body, ev.anchor_iso.as_deref());
        if body_dates.len() >= 2 {
            return false;
        }
        matched_evs.push(ev);
    }

    let mut total_matched_terms: FxHashSet<u64> = FxHashSet::default();
    for ev in &matched_evs {
        let anchors = anchor_sentences(ev);
        let anchor_hit = anchors
            .iter()
            .any(|s| sentence_matches_hashes(s, &q_content) >= 1);
        if !anchor_hit {
            return false;
        }
        for_each_doc_token_hash(&ev.text, |h| {
            if q_content.contains(&h) {
                total_matched_terms.insert(h);
            }
        });
    }
    if total_matched_terms.len() < 2 {
        return false;
    }

    if let Some((left, right)) = split_two_event_clauses(query) {
        let l_hashes = collect_content_hashes(left);
        let r_hashes = collect_content_hashes(right);
        let l_entities = extract_clause_entities_and_ordinals(left);
        let r_entities = extract_clause_entities_and_ordinals(right);
        let left_covered = matched_evs.iter().any(|ev| {
            let anchors = anchor_sentences(ev);
            anchors
                .iter()
                .any(|s| sentence_matches_hashes(s, &l_hashes) >= 1)
                && ev_matches_entities(&ev.text, &l_entities)
        });
        let right_covered = matched_evs.iter().any(|ev| {
            let anchors = anchor_sentences(ev);
            anchors
                .iter()
                .any(|s| sentence_matches_hashes(s, &r_hashes) >= 1)
                && ev_matches_entities(&ev.text, &r_entities)
        });
        if !left_covered || !right_covered {
            return false;
        }
    } else {
        let q_entities = extract_clause_entities_and_ordinals(query);
        if !q_entities.is_empty()
            && !matched_evs
                .iter()
                .all(|ev| ev_matches_entities(&ev.text, &q_entities))
        {
            return false;
        }
    }

    true
}

pub(super) fn solve_temporal_tier0(
    query: &str,
    cand_atoms: &[&Atom],
) -> (Option<String>, Vec<String>) {
    let dated = build_dated_evidence(cand_atoms);
    if dated.is_empty() {
        return (None, Vec::new());
    }
    let query_fuzzy = has_fuzzy_temporal_phrase(query);
    if is_day_diff_query(query)
        && dated.len() >= 2
        && let Some(ans) = compute_idf_filtered_date_diff(query, &dated)
        && !ans.from_iso.is_empty()
        && !ans.to_iso.is_empty()
    {
        let ev_fuzzy = evidence_ids_have_fuzzy_phrase(&ans.matched_ids, &dated);
        if !query_fuzzy
            && !ev_fuzzy
            && temporal_has_bidirectional_strict_support(query, &ans.matched_ids, &dated)
        {
            return (
                Some(format!(
                    "{} days ({} to {})",
                    ans.abs_days, ans.from_iso, ans.to_iso
                )),
                ans.matched_ids,
            );
        }
        return (None, ans.matched_ids);
    }
    if let Some(ans) = solve_temporal_tier0_answer(query, &dated) {
        let trimmed = ans.answer.trim();
        let ev_fuzzy = evidence_ids_have_fuzzy_phrase(&ans.supporting_atom_ids, &dated);
        let non_exact_weeks =
            is_week_diff_query(query) && contains_ignore_ascii_case(trimmed, " and ");
        if !trimmed.is_empty()
            && !query_fuzzy
            && !ev_fuzzy
            && !non_exact_weeks
            && ans.confidence_milli >= TEMPORAL_MIN_DIRECT_CONFIDENCE_MILLI
            && temporal_has_bidirectional_strict_support(query, &ans.supporting_atom_ids, &dated)
        {
            return (Some(trimmed.to_owned()), ans.supporting_atom_ids);
        }
        return (None, ans.supporting_atom_ids);
    }
    (None, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bidirectional_gate_rejects_mismatched_entity_and_accepts_strict_pair() {
        let query =
            "How many days did it take to finish the mural after signing a contract with Veda?";
        let bad = vec![
            DatedEvidence {
                id: "a1".into(),
                text: "[2022-02-10 | s1 | user] I photographed the mural in the lobby.".into(),
                anchor_iso: Some("2022-02-10".into()),
            },
            DatedEvidence {
                id: "a2".into(),
                text: "[2022-03-02 | s2 | user] I signed a contract with Orin.".into(),
                anchor_iso: Some("2022-03-02".into()),
            },
        ];
        assert!(!temporal_has_bidirectional_strict_support(
            query,
            &["a1".into(), "a2".into()],
            &bad
        ));

        let good = vec![
            DatedEvidence {
                id: "g1".into(),
                text: "On 2/15 I signed a contract with Veda for the west wall.".into(),
                anchor_iso: Some("2022-03-02".into()),
            },
            DatedEvidence {
                id: "g2".into(),
                text: "I put the finishing touches on the mural on 3/1.".into(),
                anchor_iso: Some("2022-03-02".into()),
            },
        ];
        assert!(temporal_has_bidirectional_strict_support(
            query,
            &["g1".into(), "g2".into()],
            &good
        ));
    }
}
