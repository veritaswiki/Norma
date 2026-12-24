use norma_core::LifecycleState;
use norma_core::decision_engine::{DecisionFeatureRow, WhTarget};
use norma_core::query_planner::{
    has_evolution_reason_cues, has_open_preference_advisory_cues, has_preference_query_cues,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{
    DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, base_score_bonus_from_soa,
};

use super::profile::has_preference_statement;
use crate::recall::score_table;
use crate::recall::turn_role::{TurnRole, resolve_atom_role};
use crate::recall::types::{CH_ALIAS, CH_CONCEPT};

#[inline]
pub(super) fn contains_icase(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    let nlen = nb.len();
    if nlen == 0 || nlen > hb.len() {
        return false;
    }
    let Some(&b0) = nb.first() else {
        return false;
    };
    let b0_lo = b0.to_ascii_lowercase();
    let b0_up = b0.to_ascii_uppercase();
    if nlen == 1 {
        return hb.iter().any(|&b| b == b0_lo || b == b0_up);
    }
    let Some(tail) = nb.get(1..) else {
        return false;
    };
    let max_start = hb.len() - nlen;
    let mut pos = 0usize;
    while pos <= max_start {
        let Some(sub) = hb.get(pos..=max_start) else {
            break;
        };
        let Some(rel) = sub.iter().position(|&b| b == b0_lo || b == b0_up) else {
            return false;
        };
        let start = pos + rel;
        if hb
            .get(start + 1..start + nlen)
            .is_some_and(|w| w.eq_ignore_ascii_case(tail))
        {
            return true;
        }
        pos = start + 1;
    }
    false
}

#[inline]
fn facet_stem_slice(tok: &str) -> Option<&str> {
    let b = tok.as_bytes();
    let len = b.len();
    if !tok.is_ascii() || len < 5 {
        return None;
    }
    let suffix = if len >= 7
        && (tok.ends_with("ing") || tok.ends_with("ING"))
        && b.get(len - 4) == b.get(len - 5)
    {
        4
    } else if len >= 7
        && (tok.ends_with("ing")
            || tok.ends_with("ING")
            || tok.ends_with("ies")
            || tok.ends_with("IES"))
    {
        3
    } else if len >= 6
        && (tok.ends_with("ed")
            || tok.ends_with("ED")
            || tok.ends_with("es")
            || tok.ends_with("ES"))
    {
        2
    } else if len >= 5 && (tok.ends_with('s') || tok.ends_with('S')) && !tok.ends_with("ss") {
        1
    } else {
        return None;
    };
    let root = tok.get(..len - suffix)?;
    (root.len() >= 4).then_some(root)
}

#[inline]
pub(super) fn precompute_facet_stems<'a>(facets: &[&'a str], out: &mut [Option<&'a str>; 12]) {
    for (idx, &f) in facets.iter().take(12).enumerate() {
        if let Some(slot) = out.get_mut(idx) {
            *slot = facet_stem_slice(f);
        }
    }
}

#[inline]
pub(super) fn clause_matches_facet_pre(clause: &str, facet: &str, stem: Option<&str>) -> bool {
    contains_icase(clause, facet) || stem.is_some_and(|s| contains_icase(clause, s))
}

#[inline]
fn is_stop_facet(tok: &str) -> bool {
    const STOP: &[&str] = &[
        "the",
        "and",
        "for",
        "with",
        "from",
        "into",
        "that",
        "this",
        "what",
        "which",
        "when",
        "where",
        "who",
        "whose",
        "whom",
        "why",
        "how",
        "does",
        "did",
        "was",
        "were",
        "are",
        "has",
        "have",
        "had",
        "been",
        "being",
        "about",
        "there",
        "their",
        "your",
        "you",
        "ever",
        "any",
        "mention",
        "mentioned",
    ];
    STOP.iter().any(|s| s.eq_ignore_ascii_case(tok))
}

pub(super) fn extract_content_facets_buf<'a>(query: &'a str, out: &mut [&'a str; 12]) -> usize {
    let mut len = 0usize;
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let tok = raw.trim_matches(['_', '-']);
        if tok.len() >= 3
            && !is_stop_facet(tok)
            && !out
                .get(..len)
                .unwrap_or(&[])
                .iter()
                .any(|e| e.eq_ignore_ascii_case(tok))
        {
            if let Some(slot) = out.get_mut(len) {
                *slot = tok;
                len += 1;
            }
            if len >= 12 {
                break;
            }
        }
    }
    len
}

#[inline]
fn token_matches_any(word: &str, list: &[&str]) -> bool {
    let wb = word.as_bytes();
    let Some(&w0) = wb.first() else {
        return false;
    };
    let wlen = wb.len();
    for &pat in list {
        let pb = pat.as_bytes();
        if pb.len() == wlen
            && pb.first().is_some_and(|b| b.eq_ignore_ascii_case(&w0))
            && wb.eq_ignore_ascii_case(pb)
        {
            return true;
        }
    }
    false
}

pub(super) fn detect_wh_isa_hits(wh: WhTarget, clause: &str) -> u16 {
    if wh == WhTarget::Other {
        return 0;
    }
    if wh == WhTarget::Count {
        return u16::from(clause.bytes().any(|b| b.is_ascii_digit()));
    }
    if wh == WhTarget::Time
        && (contains_icase(clause, "[resolved_date:")
            || contains_icase(clause, "[date:")
            || contains_icase(clause, "202")
            || contains_icase(clause, "201")
            || contains_icase(clause, "199"))
    {
        return 1;
    }
    if wh == WhTarget::Reason
        && (contains_icase(clause, "due to")
            || contains_icase(clause, "because of")
            || contains_icase(clause, "so that")
            || contains_icase(clause, "in order to"))
    {
        return 1;
    }
    const COUNTRY_W: &[&str] = &[
        "nation", "republic", "kingdom", "capital", "citizen", "france", "germany", "japan",
        "italy", "spain", "canada", "brazil", "china", "india", "england", "sweden", "uk", "usa",
    ];
    const PLACE_W: &[&str] = &[
        "city",
        "town",
        "live",
        "lives",
        "moved",
        "relocated",
        "street",
        "park",
        "avenue",
        "valley",
        "island",
    ];
    const PERSON_W: &[&str] = &[
        "person",
        "named",
        "name",
        "friend",
        "sister",
        "brother",
        "mother",
        "father",
        "husband",
        "wife",
        "partner",
        "parent",
        "child",
        "son",
        "daughter",
        "author",
        "artist",
        "doctor",
        "engineer",
        "colleague",
        "boss",
        "manager",
        "mentor",
        "teacher",
        "professor",
        "neighbor",
        "client",
    ];
    const TIME_W: &[&str] = &[
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    const ORG_W: &[&str] = &[
        "company",
        "corp",
        "inc",
        "university",
        "school",
        "institute",
        "lab",
        "labs",
        "org",
        "agency",
    ];
    const REASON_W: &[&str] = &[
        "because",
        "reason",
        "caused",
        "since",
        "therefore",
        "prevent",
        "avoid",
        "explain",
        "purpose",
        "goal",
        "issue",
        "problem",
    ];
    const OBJECT_W: &[&str] = &[
        "book",
        "movie",
        "film",
        "song",
        "album",
        "game",
        "tool",
        "language",
        "food",
        "dish",
        "drink",
        "restaurant",
        "recipe",
        "software",
        "device",
        "instrument",
        "sport",
        "hobby",
        "project",
        "color",
        "animal",
        "pet",
        "brand",
        "model",
    ];
    let list: &[&str] = match wh {
        WhTarget::Country => COUNTRY_W,
        WhTarget::Place => PLACE_W,
        WhTarget::Person => PERSON_W,
        WhTarget::Time => TIME_W,
        WhTarget::Organization => ORG_W,
        WhTarget::Reason => REASON_W,
        WhTarget::Object => OBJECT_W,
        WhTarget::Count | WhTarget::Other => return 0,
    };
    for tok in clause.split(|c: char| !c.is_ascii_alphanumeric()) {
        if (2..=12).contains(&tok.len()) && token_matches_any(tok, list) {
            return 1;
        }
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AspectPolar {
    None,
    Completed,
    InProgress,
}

pub(super) fn detect_query_aspect(query: &str) -> AspectPolar {
    const DONE: &[&str] = &[
        "finished",
        "completed",
        "done reading",
        "graduated",
        "stopped",
        "quit ",
        "already read",
    ];
    const PROG: &[&str] = &[
        "currently reading",
        "still reading",
        "planning to",
        "in progress",
        "working on",
        "trying to",
    ];
    if DONE.iter().any(|c| contains_icase(query, c)) {
        AspectPolar::Completed
    } else if PROG.iter().any(|c| contains_icase(query, c)) {
        AspectPolar::InProgress
    } else {
        AspectPolar::None
    }
}

pub(super) fn compute_aspect_match_milli(q_aspect: AspectPolar, clause: &str) -> i16 {
    if q_aspect == AspectPolar::None {
        return 0;
    }
    const C_DONE: &[&str] = &[
        "finished",
        "completed",
        "done with",
        "graduated",
        "stopped",
        "quit ",
        "just finished",
    ];
    const C_PROG: &[&str] = &[
        "currently reading",
        "started reading",
        "planning to",
        "considering",
        "still working",
        "halfway through",
        "in progress",
        "trying to",
    ];
    let has_done = C_DONE.iter().any(|c| contains_icase(clause, c));
    let has_prog = C_PROG.iter().any(|c| contains_icase(clause, c));
    match (q_aspect, has_done, has_prog) {
        (AspectPolar::Completed, true, false) => 850,
        (AspectPolar::Completed, false, true) => -850,
        (AspectPolar::InProgress, false, true) => 850,
        (AspectPolar::InProgress, true, false) => -850,
        _ => 0,
    }
}

#[inline]
pub(super) fn has_any_decision2_nl_cue(q: &str) -> bool {
    if q.as_bytes().contains(&b'?') {
        return true;
    }
    if !q.is_ascii() {
        const CJK_NL_CUES: &[&str] = &[
            "？",
            "什么",
            "哪",
            "谁",
            "几",
            "多少",
            "吗",
            "怎么",
            "为什么",
            "为何",
            "何时",
            "以前",
            "之前",
            "之后",
            "多久",
            "最早",
            "最晚",
            "一共",
            "总共",
            "列出",
            "所有",
            "喜欢",
            "偏好",
            "最爱",
            "口味",
            "喜好",
            "习惯",
            "忌口",
            "经常",
            "推荐",
            "建议",
            "适合",
            "过敏",
            "素食",
            "讨厌",
            "受不了",
            "避免",
            "通常",
            "提到",
            "是否",
            "原因",
            "原来",
            "曾经",
            "改",
            "换",
            "变",
            "戒",
            "不",
            "没",
        ];
        if CJK_NL_CUES.iter().any(|c| q.contains(c)) {
            return true;
        }
    }
    for tok in q.split(|c: char| !c.is_ascii_alphanumeric()) {
        let bucket = match tok.len() {
            2 => "if|is|my|no|we",
            3 => "who|why|how|for|did|are|was|has|had|ago|now|all|day|you|not",
            4 => {
                "whom|what|when|where|like|love|hate|best|were|have|ever|date|year|long|last|used|many|much|list|both|wife|done|quit|your|none|suit|tips"
            }
            5 => {
                "whose|which|likes|liked|loves|loved|enjoy|vegan|avoid|align|ideas|stand|suits|shift|after|since|until|first|prior|month|still|total|every|count|owner|going|never"
            }
            6 => {
                "prefer|enjoys|advice|reason|switch|longer|evolve|before|during|latest|trying|friend|sister|mother|father|finish|remind|follow|anyone"
            }
            7 => {
                "usually|suggest|dislike|aligned|evolved|shifted|mention|earliest|updated|changed|between|brother|husband|partner|stopped|already|working|looking|nothing|neither"
            }
            8 => {
                "favorite|allergic|tailored|switched|avoiding|previous|finished|planning|progress|yourself|anything|anywhere"
            }
            9 => {
                "preferred|recommend|switching|evolution|mentioned|currently|colleague|completed|graduated|assistant"
            }
            10 => "vegetarian|preference|originally|altogether",
            11 => "preferences|suggestions",
            12 => "personalized|personalised",
            14 => "recommendation",
            15 => "recommendations",
            _ => continue,
        };
        if bucket.split('|').any(|p| tok.eq_ignore_ascii_case(p)) {
            return true;
        }
    }
    false
}

#[inline]
pub(in crate::recall) fn has_preference_cue_fast(query: &str) -> bool {
    has_preference_query_cues(query)
        || has_open_preference_advisory_cues(query)
        || has_evolution_reason_cues(query)
}

#[inline]
pub(super) fn has_abstention_cue_fast(query: &str) -> bool {
    const Q_ABST: &[&str] = &[
        "did i ever mention",
        "is there any mention",
        "have i mentioned",
        "if not mentioned",
        "有没有提到",
        "是否提到",
    ];
    Q_ABST
        .iter()
        .any(|c| contains_icase(query, c) || query.contains(c))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_feature_row(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    doc_id: DocId,
    sc: score_table::CandScore,
    facets: &[&str],
    facet_stems: &[Option<&str>; 12],
    query_entities: &[String],
    wh_target: WhTarget,
    q_aspect: AspectPolar,
    q_targets_asst: bool,
    check_pref: bool,
    leg_mask: u8,
) -> DecisionFeatureRow {
    let idx = doc_id as usize;
    let flags = soa.flag(idx);
    let tier = soa.tier(idx);
    let clause = soa.clause_str(doc_id);
    let cb = clause.as_bytes();
    let has_inner_bracket = cb.get(12..).is_some_and(|b| b.contains(&b'['));
    let has_colon = cb.contains(&b':');
    let has_underscore = cb.contains(&b'_');
    let has_eq = cb.contains(&b'=');
    let head_end = clause.len().min(96);
    let head = if clause.is_char_boundary(head_end) {
        clause.get(..head_end).unwrap_or(clause)
    } else {
        clause
    };
    let head_has_turn_cue = (has_colon && contains_icase(head, "assistant"))
        || (has_inner_bracket
            && (contains_icase(head, "assistant") || contains_icase(head, "| user")));
    let active_clean = (flags & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == SOA_FLAG_ACTIVE;
    let check_atom = q_targets_asst || head_has_turn_cue || !active_clean;
    let (is_asst, atom_superseded) = if check_atom {
        let atom_opt = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid));
        let asst = if q_targets_asst || head_has_turn_cue || (flags & SOA_FLAG_CONTESTED) != 0 {
            atom_opt.is_some_and(|a| resolve_atom_role(soa, ep, a) == TurnRole::Assistant)
        } else {
            false
        };
        let sup = !active_clean && atom_opt.is_some_and(|a| a.status == LifecycleState::Superseded);
        (asst, sup)
    } else {
        (false, false)
    };
    let is_superseded_span = ((flags & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0)
        || (has_inner_bracket && clause.contains("[SUPERSEDED"))
        || atom_superseded;
    let is_active_latest_slot = (flags & SOA_FLAG_ACTIVE) != 0 && (flags & SOA_FLAG_CONTESTED) == 0;
    let is_contested = (flags & SOA_FLAG_CONTESTED) != 0;
    let has_subject = soa.has_subject_docs();
    let is_user_profile = (has_subject && has_colon && contains_icase(head, "user:"))
        || ((has_subject || check_pref)
            && has_underscore
            && contains_icase(head, "verified_user_background"))
        || (check_pref && !is_asst && has_preference_statement(clause));

    let mut exact_entity_hits = 0u16;
    for ent in query_entities {
        if !ent.is_empty() && contains_icase(clause, ent.as_str()) {
            exact_entity_hits = exact_entity_hits.saturating_add(1);
        }
    }
    let mut query_facet_hits = 0u16;
    for (idx, &f) in facets.iter().enumerate() {
        let stem = facet_stems.get(idx).copied().flatten();
        if clause_matches_facet_pre(clause, f, stem) {
            query_facet_hits = query_facet_hits.saturating_add(1);
        }
    }
    let query_facet_total = u16::try_from(facets.len()).unwrap_or(u16::MAX);
    let ontology_syn_hits =
        u16::from((sc.channels & CH_CONCEPT) != 0) + u16::from((sc.channels & CH_ALIAS) != 0);
    let ontology_isa_hits = if wh_target != WhTarget::Other {
        detect_wh_isa_hits(wh_target, clause)
    } else {
        0
    };
    let coref_inherited_hits = u16::from(
        (has_inner_bracket && contains_icase(clause, "[coref:"))
            || (has_eq
                && has_inner_bracket
                && (contains_icase(head, "coref=") || contains_icase(head, "refers_to="))),
    );
    let temporal_overlap_milli = if has_inner_bracket
        && (contains_icase(clause, "[resolved_date:")
            || contains_icase(clause, "[date:")
            || contains_icase(clause, "[ts:"))
    {
        1_000
    } else {
        0
    };
    let aspect_match_milli = compute_aspect_match_milli(q_aspect, clause);
    let authority_milli = u16::try_from(base_score_bonus_from_soa(flags, tier)).unwrap_or(u16::MAX);
    let mut distractor_penalty_milli = 0u16;
    if is_asst && !q_targets_asst {
        distractor_penalty_milli = distractor_penalty_milli.saturating_add(350);
    }
    if query_facet_total >= 3 && query_facet_hits == 0 && exact_entity_hits == 0 {
        distractor_penalty_milli = distractor_penalty_milli.saturating_add(450);
    }
    if !query_entities.is_empty()
        && exact_entity_hits == 0
        && query_facet_hits == 0
        && ontology_isa_hits == 0
        && coref_inherited_hits == 0
    {
        distractor_penalty_milli = distractor_penalty_milli.saturating_add(650);
    }

    let bm25_sum = sc.lex_milli.saturating_add(sc.trig_milli);
    let bm25f_q16 = bm25_sum.min(2_400) << 10;

    DecisionFeatureRow {
        item_id: doc_id,
        bm25f_q16,
        exact_entity_hits,
        query_facet_hits,
        query_facet_total,
        ontology_syn_hits,
        ontology_isa_hits,
        coref_inherited_hits,
        temporal_overlap_milli,
        aspect_match_milli,
        is_superseded_span,
        is_active_latest_slot,
        is_contested,
        is_user_profile,
        is_assistant_turn: is_asst,
        leg_mask,
        authority_milli,
        distractor_penalty_milli,
    }
}
