use norma_core::{
    SubqueryLeg, SubqueryMode, SubqueryPlan, civil_from_days, hash_term_u64,
    lemmatize_english_token,
};
use norma_engine::SpaceRecallView;
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice};

use super::turn_role::{TurnRole, atom_session_key, resolve_atom_role};

pub(super) const MAX_LEG_BMP_HITS: usize = 32;
pub(super) const MAX_LEG_KEEP_HITS: usize = 12;

pub(super) fn doc_session_hash(soa: &SpaceSoaArena, ep: &EpistemicState, doc_id: DocId) -> u64 {
    let es = soa.session_str(doc_id);
    if es != "default" && !es.is_empty() {
        return hash_term_u64(es);
    }
    if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
        let key = atom_session_key(soa, doc_id, atom);
        if !key.is_empty() && key != "default" {
            return hash_term_u64(key);
        }
    }
    let subj = soa.subject_str(doc_id);
    if let Some(rest) = subj
        .strip_prefix("session:")
        .or_else(|| subj.strip_prefix("turn:"))
    {
        let sid = rest.split([':', '.']).next().unwrap_or(rest);
        if !sid.is_empty() {
            return hash_term_u64(sid);
        }
    }
    u64::from(soa.session_id(doc_id as usize))
}

pub(super) fn strip_leading_meta_local(s: &str) -> &str {
    let mut cur = s.trim_start();
    while cur.starts_with('[') {
        let Some(end) = cur.find(']') else {
            break;
        };
        if end > 96 {
            break;
        }
        let Some(rest) = cur.get(end + 1..) else {
            break;
        };
        cur = rest.trim_start();
    }
    cur
}

pub(super) fn extract_turn_body_local(clause: &str) -> &str {
    let after_op = clause
        .find(" += \"")
        .and_then(|p| clause.get(p + 5..))
        .or_else(|| clause.find(" = \"").and_then(|p| clause.get(p + 4..)))
        .map(|s| s.strip_suffix('"').unwrap_or(s))
        .unwrap_or_else(|| clause_body_slice(clause));
    strip_leading_meta_local(after_op)
}

pub(super) fn is_numeric_aggregation_query(lower: &str) -> bool {
    const CUES: &[&str] = &[
        "how many",
        "how much",
        "total",
        "cost",
        "price",
        "difference",
        "pages",
        "page count",
        "hours",
        "years older",
        "years younger",
        "money",
        "raise",
        "spend",
        "spent",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

pub(super) fn is_asst_doc_in_view(view: &SpaceRecallView<'_>, doc_id: DocId) -> bool {
    view.soa
        .atom_id_at(doc_id)
        .and_then(|aid| view.ep.get_atom(aid))
        .is_some_and(|a| matches!(resolve_atom_role(view.soa, view.ep, a), TurnRole::Assistant))
}

pub(super) fn parse_ym_tuple(ym: &str) -> Option<(i32, u32)> {
    if ym.len() != 7 || ym.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    let y = ym.get(..4)?.parse::<i32>().ok()?;
    let m = ym.get(5..7)?.parse::<u32>().ok()?;
    (1..=12).contains(&m).then_some((y, m))
}

fn month_full_lower(m: u32) -> &'static str {
    match m {
        1 => "january",
        2 => "february",
        3 => "march",
        4 => "april",
        5 => "may",
        6 => "june",
        7 => "july",
        8 => "august",
        9 => "september",
        10 => "october",
        11 => "november",
        12 => "december",
        _ => "",
    }
}

pub(super) fn doc_matches_ym(soa: &SpaceSoaArena, doc_id: DocId, target: (i32, u32)) -> bool {
    if let Some(days) = soa.anchor_date(doc_id as usize) {
        let (y, m, _) = civil_from_days(i64::from(days));
        if y == target.0 && u32::from(m) == target.1 {
            return true;
        }
    }
    let clause = soa.clause_str(doc_id);
    let ym_dash = format!("{:04}-{:02}", target.0, target.1);
    let ym_slash = format!("{:04}/{:02}", target.0, target.1);
    if clause.contains(&ym_dash) || clause.contains(&ym_slash) {
        return true;
    }
    let mname = month_full_lower(target.1);
    if !mname.is_empty() {
        let mut end = clause.len().min(220);
        while end > 0 && !clause.is_char_boundary(end) {
            end -= 1;
        }
        let low = clause.get(..end).unwrap_or("").to_ascii_lowercase();
        let pat_comma = format!("{mname}, {:04}", target.0);
        let pat_space = format!("{mname} {:04}", target.0);
        if low.contains(&pat_comma) || low.contains(&pat_space) {
            return true;
        }
    }
    false
}

pub(super) fn expand_leg_synset_terms(query_lower: &str, terms: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    const ACQ_VERBS: &[&str] = &["buy", "bought", "purchase", "purchased", "acquire"];
    if terms.iter().any(|t| ACQ_VERBS.contains(&t.as_str())) {
        for syn in ["bought", "purchased", "ordered", "acquired", "paid"] {
            if !terms.iter().any(|x| x == syn) && !out.iter().any(|x| x == syn) {
                out.push(syn.to_owned());
            }
        }
    }
    if let Some(lex) = norma_lexicon::default_lexicon() {
        let refs: Vec<&str> = terms.iter().map(String::as_str).collect();
        let mut lex_added = 0usize;
        for exp in lex.expand_query_sense_gated(query_lower, &refs) {
            if exp.weight_q8 >= 220
                && !terms.iter().any(|x| x == &exp.term)
                && !out.iter().any(|x| x == &exp.term)
            {
                out.push(exp.term);
                lex_added += 1;
                if lex_added >= 3 {
                    break;
                }
            }
        }
    }
    out
}

fn expand_morph_variants(view: &SpaceRecallView<'_>, terms: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in terms {
        if t.len() < 4 || !t.bytes().all(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let mut cands: Vec<String> = Vec::with_capacity(5);
        let lem = lemmatize_english_token(t);
        if lem.len() >= 3 && lem != *t {
            cands.push(lem);
        }
        cands.push(format!("{t}s"));
        if t.ends_with('e') {
            cands.push(format!("{t}d"));
            if let Some(stem) = t.strip_suffix('e')
                && stem.len() >= 3
            {
                cands.push(format!("{stem}ing"));
            }
        } else {
            cands.push(format!("{t}ed"));
            cands.push(format!("{t}ing"));
        }
        for c in cands {
            if !terms.iter().any(|x| x == &c) && !out.iter().any(|x| x == &c) && view.has_term(&c) {
                out.push(c);
                if out.len() >= 8 {
                    return out;
                }
            }
        }
    }
    out
}

fn is_month_or_acq_meta(t: &str) -> bool {
    const WORDS: &str = "buy bought purchase purchased items item january february march april may june july august september october november december";
    WORDS.split_ascii_whitespace().any(|w| w == t)
}

fn is_generic_allmatch_quantifier(t: &str) -> bool {
    const WORDS: &str = "total money much many through currently events event items item participated participate related work commitments have did all earlier before after later recent recently last next first second third reach reaching level need want left due trip trips";
    WORDS.split_ascii_whitespace().any(|w| w == t)
}

pub(super) fn collect_time_entity_coactivated_docs(
    view: &SpaceRecallView<'_>,
    ym_target: (i32, u32),
    focus_terms: &[String],
    syn_terms: &[String],
) -> Vec<(u32, u32)> {
    let soa = view.soa;
    let mut hits: Vec<(u32, u32)> = Vec::new();
    let entity_terms: Vec<&str> = focus_terms
        .iter()
        .map(String::as_str)
        .filter(|t| {
            t.len() >= 3
                && !is_month_or_acq_meta(t)
                && !t.contains('-')
                && !t.bytes().all(|b| b.is_ascii_digit())
        })
        .collect();
    let is_acq_query = focus_terms
        .iter()
        .any(|t| matches!(t.as_str(), "buy" | "bought" | "purchase" | "purchased"));
    const ACQ_PHRASES: &[&str] = &[
        "my new ",
        "a new ",
        "got a ",
        "got myself",
        "bought ",
        "purchased ",
        "owning ",
    ];
    let non_entity_focus: Vec<&str> = focus_terms
        .iter()
        .map(String::as_str)
        .filter(|t| {
            t.len() >= 3
                && !t.contains('-')
                && !t.bytes().all(|b| b.is_ascii_digit())
                && !is_month_or_acq_meta(t)
                && !entity_terms.contains(t)
        })
        .collect();
    for idx in 0..soa.len() {
        let f = soa.flag(idx);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let doc_id = idx as DocId;
        if !doc_matches_ym(soa, doc_id, ym_target) {
            continue;
        }
        let subj_low = soa.subject_str(doc_id).to_ascii_lowercase();
        let stripped_low = extract_turn_body_local(soa.clause_str(doc_id)).to_ascii_lowercase();
        let ent_match = entity_terms.is_empty()
            || entity_terms
                .iter()
                .any(|e| subj_low.contains(e) || stripped_low.contains(e));
        if !ent_match {
            continue;
        }
        let mut sc = 900u32;
        if entity_terms.iter().any(|e| subj_low.contains(e)) {
            sc = sc.saturating_add(400);
        }
        let mut cue_hits = 0u32;
        for st in syn_terms {
            if contains_word_boundary(&stripped_low, st.as_str()) {
                cue_hits = cue_hits.saturating_add(1);
            }
        }
        for ft in &non_entity_focus {
            if contains_word_boundary(&stripped_low, ft) {
                cue_hits = cue_hits.saturating_add(1);
            }
        }
        if is_acq_query && ACQ_PHRASES.iter().any(|p| stripped_low.contains(p)) {
            cue_hits = cue_hits.saturating_add(1);
        }
        if cue_hits > 0 {
            sc = sc.saturating_add(cue_hits.min(4).saturating_mul(750));
            hits.push((doc_id, sc));
        }
    }
    hits.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    hits.truncate(MAX_LEG_KEEP_HITS);
    hits
}

fn contains_word_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack.get(start..).and_then(|s| s.find(needle)) {
        let pos = start.saturating_add(rel);
        let left_ok = pos == 0 || !hb[pos - 1].is_ascii_alphanumeric();
        let end = pos.saturating_add(nb.len());
        let right_ok = end >= hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = pos.saturating_add(1);
    }
    false
}

pub(super) fn execute_single_allmatch_raw(
    view: &SpaceRecallView<'_>,
    combined: &[String],
    r1_bmp: &[(u32, u32)],
    prefer_user: bool,
    is_numeric: bool,
    has_time_filter: bool,
) -> Vec<(u32, u32)> {
    let mut df_terms: Vec<(String, u32)> = combined
        .iter()
        .filter(|t| t.len() >= 3 && !t.contains('-') && !is_generic_allmatch_quantifier(t))
        .filter_map(|t| {
            let df = view.term_df(t);
            (df >= 1).then(|| (t.clone(), df))
        })
        .collect();
    df_terms.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.len().cmp(&a.0.len())));
    let min_df = df_terms
        .iter()
        .find(|(t, _)| t.len() >= 4)
        .or_else(|| df_terms.first())
        .map_or(120, |&(_, df)| df);
    let df_ceil = min_df.saturating_mul(5).clamp(16, 75);
    let mut rare_terms: Vec<String> = df_terms
        .iter()
        .filter(|(_, df)| *df <= df_ceil)
        .map(|(t, _)| t.clone())
        .collect();
    if rare_terms.is_empty() {
        rare_terms = df_terms
            .iter()
            .filter(|(_, df)| *df <= 120)
            .map(|(t, _)| t.clone())
            .collect();
    }
    if rare_terms.is_empty() {
        rare_terms = combined
            .iter()
            .filter(|t| t.len() >= 3 && !t.contains('-') && !is_generic_allmatch_quantifier(t))
            .cloned()
            .collect();
    }
    let rarest_anchor: Option<String> = df_terms
        .iter()
        .find(|(t, _)| t.len() >= 4)
        .map(|(t, _)| t.clone());
    let morph = expand_morph_variants(view, &rare_terms);
    for m in morph {
        if !rare_terms.iter().any(|x| x == &m) {
            rare_terms.push(m);
        }
    }

    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(64);
    if !rare_terms.is_empty() {
        let refs: Vec<&str> = rare_terms.iter().map(String::as_str).collect();
        let syms = view.intern_terms(&refs);
        if !syms.is_empty() {
            for (d, sc) in view.query_bmp(&syms, 64, true) {
                merged.push((d, sc));
            }
        }
    }
    for &(d, sc) in r1_bmp.iter().take(MAX_LEG_BMP_HITS) {
        if let Some(slot) = merged.iter_mut().find(|(ed, _)| *ed == d) {
            slot.1 = slot.1.max(sc).saturating_add(200);
        } else {
            merged.push((d, sc));
        }
    }

    let anchor_check: Vec<&str> = rare_terms
        .iter()
        .map(String::as_str)
        .filter(|t| t.len() >= 4 || (t.len() == 3 && view.term_df(t) <= 45))
        .collect();
    let mut scored: Vec<(u32, u32, usize, bool)> = Vec::with_capacity(merged.len());
    let mut max_matched = 0usize;
    for (doc_id, sc) in &mut merged {
        let asst = is_asst_doc_in_view(view, *doc_id);
        if prefer_user && asst {
            *sc /= 3;
            continue;
        }
        let body_low = extract_turn_body_local(view.soa.clause_str(*doc_id)).to_ascii_lowercase();
        let matched = anchor_check
            .iter()
            .filter(|&&a| contains_word_boundary(&body_low, a))
            .count();
        let hit_rarest = rarest_anchor
            .as_deref()
            .is_some_and(|r| contains_word_boundary(&body_low, r));
        if matched > 0 {
            *sc = sc.saturating_add((matched.min(4) as u32).saturating_mul(420));
        }
        if hit_rarest {
            *sc = sc.saturating_add(520);
        }
        if is_numeric && (matched > 0 || has_time_filter) {
            if body_low.contains('$') {
                *sc = sc.saturating_add(1_600);
            } else if body_low.bytes().any(|b| b.is_ascii_digit()) {
                *sc = sc.saturating_add(850);
            }
        }
        max_matched = max_matched.max(matched);
        if matched > 0 {
            scored.push((*doc_id, *sc, matched, hit_rarest));
        }
    }
    let _ = has_time_filter;
    let mut base: Vec<(u32, u32)> = if !scored.is_empty() {
        let strong: Vec<(u32, u32)> = scored
            .iter()
            .filter(|&&(_, _, m, hr)| {
                if max_matched >= 2 {
                    m >= 2 || (hr && m >= 1)
                } else {
                    m >= 1
                }
            })
            .map(|&(d, sc, _, _)| (d, sc))
            .collect();
        if !strong.is_empty() {
            strong
        } else {
            scored.into_iter().map(|(d, sc, _, _)| (d, sc)).collect()
        }
    } else {
        merged
    };
    base.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut sess_counts: norma_core::fxhash::FxHashMap<u64, usize> =
        norma_core::fxhash::FxHashMap::default();
    let mut diverse = Vec::with_capacity(base.len().min(32));
    for (d, sc) in base {
        let sid = doc_session_hash(view.soa, view.ep, d);
        let cnt = sess_counts.entry(sid).or_insert(0);
        if *cnt < 3 {
            *cnt += 1;
            diverse.push((d, sc));
        }
    }
    diverse
}

fn has_age_context_number(stripped_low: &str) -> bool {
    const AGE_CUES: &[&str] = &[
        "age", "old", "young", "birthday", "turned", "born", "20s", "30s", "40s", "50s", "60s",
        "70s",
    ];
    if !AGE_CUES.iter().any(|c| stripped_low.contains(c)) {
        return false;
    }
    stripped_low
        .split(|c: char| !c.is_ascii_digit())
        .filter(|w| w.len() == 2)
        .filter_map(|w| w.parse::<u32>().ok())
        .any(|n| (15..=99).contains(&n))
}

pub(super) fn filter_comparative_leg_hits(
    view: &SpaceRecallView<'_>,
    plan: &SubqueryPlan,
    leg_idx: usize,
    raw_hits: Vec<(u32, u32)>,
) -> Vec<(u32, u32)> {
    if plan.mode != SubqueryMode::ComparativeDiff || plan.legs.len() < 2 || leg_idx != 1 {
        return raw_hits;
    }
    let Some(l0) = plan.legs.first() else {
        return raw_hits;
    };
    let Some(l1) = plan.legs.get(1) else {
        return raw_hits;
    };
    let exclusive_l0: Vec<&str> = l0
        .focus_terms
        .iter()
        .map(String::as_str)
        .filter(|t| {
            !l1.focus_terms.iter().any(|x| x == t)
                && !l1.shared_terms.iter().any(|x| x == t)
                && !matches!(
                    *t,
                    "age" | "birthday" | "years" | "old" | "young" | "turned" | "page" | "reading"
                )
        })
        .collect();
    if exclusive_l0.is_empty() {
        return raw_hits;
    }
    let mut strong_self: Vec<(u32, u32)> = Vec::new();
    let mut non_other: Vec<(u32, u32)> = Vec::with_capacity(raw_hits.len());
    let mut fallback_other: Vec<(u32, u32)> = Vec::new();
    for (doc_id, sc) in raw_hits {
        let stripped_low =
            extract_turn_body_local(view.soa.clause_str(doc_id)).to_ascii_lowercase();
        let has_other = exclusive_l0.iter().any(|e| stripped_low.contains(e));
        let is_user = view
            .soa
            .atom_id_at(doc_id)
            .and_then(|aid| view.ep.get_atom(aid))
            .is_some_and(|a| matches!(resolve_atom_role(view.soa, view.ep, a), TurnRole::User));
        let has_first_person = stripped_low.contains("my birthday")
            || stripped_low.contains("i turned")
            || stripped_low.contains("i'm ")
            || stripped_low.contains("i am ")
            || stripped_low.contains("my age")
            || stripped_low.contains("born in");
        let has_digit = stripped_low.bytes().any(|b| b.is_ascii_digit());
        if has_other {
            let eff = sc / 4;
            if eff > 0 {
                fallback_other.push((doc_id, eff));
            }
        } else if is_user
            && ((has_first_person && has_digit) || has_age_context_number(&stripped_low))
        {
            strong_self.push((doc_id, sc.saturating_add(1_400)));
        } else {
            let mut eff = if is_user {
                sc.saturating_add(400)
            } else {
                sc / 3
            };
            if has_digit {
                eff = eff.saturating_add(200);
            }
            if eff > 0 {
                non_other.push((doc_id, eff));
            }
        }
    }
    let mut adjusted = if !strong_self.is_empty() {
        strong_self
    } else if !non_other.is_empty() {
        non_other
    } else {
        fallback_other
    };
    adjusted.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    adjusted.truncate(MAX_LEG_KEEP_HITS);
    adjusted
}

pub(super) fn refine_multileg_raw_scores(
    view: &SpaceRecallView<'_>,
    leg: &SubqueryLeg,
    raw: &mut Vec<(u32, u32)>,
    prefer_user: bool,
    is_numeric: bool,
) {
    if !leg.shared_terms.is_empty() && !raw.is_empty() {
        let rare_anchors: Vec<&str> = leg
            .shared_terms
            .iter()
            .map(String::as_str)
            .filter(|t| {
                t.len() >= 5
                    && !matches!(
                        *t,
                        "years"
                            | "birthday"
                            | "pages"
                            | "price"
                            | "total"
                            | "hours"
                            | "difference"
                            | "different"
                            | "compare"
                            | "similar"
                    )
                    && (1..=32).contains(&view.term_df(t))
            })
            .collect();
        if !rare_anchors.is_empty() {
            let anchored: Vec<(u32, u32)> = raw
                .iter()
                .copied()
                .filter(|&(d, _)| {
                    let c_low = view.soa.clause_str(d).to_ascii_lowercase();
                    rare_anchors.iter().any(|a| c_low.contains(a))
                })
                .collect();
            if !anchored.is_empty() {
                *raw = anchored;
            }
        }
    }
    if prefer_user || is_numeric {
        for (doc_id, sc) in raw.iter_mut() {
            let asst = is_asst_doc_in_view(view, *doc_id);
            if prefer_user && asst {
                *sc /= 3;
            } else if is_numeric {
                let body = extract_turn_body_local(view.soa.clause_str(*doc_id));
                if body.contains('$') {
                    *sc = sc.saturating_add(1_600);
                } else if body.bytes().any(|b| b.is_ascii_digit()) {
                    *sc = sc.saturating_add(700);
                }
            }
        }
    }
}
