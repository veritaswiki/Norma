use std::borrow::Cow;

use crate::compiler::parse_reference_date_iso;
use crate::query_planner::{QueryIntent, classify_query_intent, strip_few_shot_wrapper};

#[cfg(test)]
#[path = "subquery_decomposer_test.rs"]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultiHopSubEngineConfig {
    pub enabled: bool,
    pub enable_subquery_routing: bool,
    pub enable_rm3_feedback: bool,
    pub enable_quad_hypergraph_ppr: bool,
    pub enable_entity_state_table: bool,
    pub enable_celf_leg_quota_and_dedup: bool,
}

impl Default for MultiHopSubEngineConfig {
    fn default() -> Self {
        Self::all_enabled()
    }
}

impl MultiHopSubEngineConfig {
    #[must_use]
    pub const fn all_enabled() -> Self {
        Self {
            enabled: true,
            enable_subquery_routing: true,
            enable_rm3_feedback: true,
            enable_quad_hypergraph_ppr: true,
            enable_entity_state_table: true,
            enable_celf_leg_quota_and_dedup: true,
        }
    }

    #[must_use]
    pub const fn all_disabled() -> Self {
        Self {
            enabled: false,
            enable_subquery_routing: false,
            enable_rm3_feedback: false,
            enable_quad_hypergraph_ppr: false,
            enable_entity_state_table: false,
            enable_celf_leg_quota_and_dedup: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubqueryMode {
    Standard,
    ConjunctiveSplit,
    ComparativeDiff,
    MultiSessionAllMatch,
    OpenConsultation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubqueryLeg {
    pub leg_id: u8,
    pub focus_terms: Vec<String>,
    pub shared_terms: Vec<String>,
    pub time_filter_ym: Option<String>,
    pub weight_q8: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubqueryPlan {
    pub mode: SubqueryMode,
    pub clean_query: String,
    pub embedded_date_iso: Option<String>,
    pub legs: Vec<SubqueryLeg>,
    pub negated_terms: Vec<String>,
    pub max_per_session: usize,
    pub is_open_consultation: bool,
}

pub trait SubqueryPlanner: Send + Sync {
    fn decompose(&self, raw_query: &str, question_date: Option<&str>) -> SubqueryPlan;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DeterministicSubqueryDecomposer;

impl SubqueryPlanner for DeterministicSubqueryDecomposer {
    fn decompose(&self, raw_query: &str, question_date: Option<&str>) -> SubqueryPlan {
        decompose_subqueries(raw_query, question_date)
    }
}

fn make_leg(
    leg_id: u8,
    focus_terms: Vec<String>,
    shared_terms: Vec<String>,
    time_filter_ym: Option<String>,
) -> SubqueryLeg {
    SubqueryLeg {
        leg_id,
        focus_terms,
        shared_terms,
        time_filter_ym,
        weight_q8: 256,
    }
}

fn make_plan(
    mode: SubqueryMode,
    clean: &str,
    embedded_date_iso: Option<String>,
    legs: Vec<SubqueryLeg>,
    negated_terms: Vec<String>,
    max_per_session: usize,
    is_open_consultation: bool,
) -> SubqueryPlan {
    SubqueryPlan {
        mode,
        clean_query: clean.to_owned(),
        embedded_date_iso,
        legs,
        negated_terms,
        max_per_session,
        is_open_consultation,
    }
}

#[must_use]
pub fn strip_prompt_metadata_wrapper(query: &str) -> (Cow<'_, str>, Option<String>) {
    let base = strip_few_shot_wrapper(query);
    let s = base.as_ref().trim();
    if s.is_empty() {
        return (Cow::Borrowed(""), None);
    }
    let lower = s.to_ascii_lowercase();
    let mut extracted_date: Option<String> = None;
    let mut body_start = 0usize;

    if lower.starts_with("current date:") || lower.starts_with("question date:") {
        let colon = lower.find(':').unwrap_or(0).saturating_add(1);
        let tail = s.get(colon..).unwrap_or("").trim_start();
        let line_end = tail.find(['\n', ',']).unwrap_or(tail.len());
        extracted_date = extract_slash_or_iso_date(tail.get(..line_end).unwrap_or("").trim());
    }

    for marker in [
        "now answer the question:",
        "now, answer the question:",
        "answer the question:",
        "now answer the following question:",
        "now, answer the following question:",
    ] {
        if let Some(pos) = lower.find(marker)
            && let Some(rest) = s.get(pos.saturating_add(marker.len())..)
        {
            let trimmed_rest = rest.trim();
            if !trimmed_rest.is_empty() {
                body_start = s.len().saturating_sub(trimmed_rest.len());
                break;
            }
        }
    }

    if body_start > 0 {
        return (
            Cow::Owned(s.get(body_start..).unwrap_or(s).trim().to_owned()),
            extracted_date,
        );
    }
    if extracted_date.is_some()
        && let Some(nl) = s.find('\n')
    {
        let rest = s.get(nl.saturating_add(1)..).unwrap_or("").trim();
        if !rest.is_empty() {
            return (Cow::Owned(rest.to_owned()), extracted_date);
        }
    }
    (base, extracted_date)
}

fn extract_slash_or_iso_date(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    let mut i = 0usize;
    while i + 10 <= b.len() {
        let sep1 = b.get(i + 4).copied().unwrap_or(0);
        let sep2 = b.get(i + 7).copied().unwrap_or(0);
        if (sep1 == b'-' || sep1 == b'/')
            && sep1 == sep2
            && b.get(i..i + 4)
                .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
            && b.get(i + 5..i + 7)
                .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
            && b.get(i + 8..i + 10)
                .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
        {
            let (y, m, d) = (
                raw.get(i..i + 4)?,
                raw.get(i + 5..i + 7)?,
                raw.get(i + 8..i + 10)?,
            );
            let (mv, dv) = (m.parse::<u8>().ok()?, d.parse::<u8>().ok()?);
            if (1..=12).contains(&mv) && (1..=31).contains(&dv) {
                return Some(format!("{y}-{m}-{d}"));
            }
        }
        i += 1;
    }
    None
}

fn is_decomposer_stopword(low: &str) -> bool {
    const STOPS: &str = " about after all also and any are been before being between both but can could currently did does done during each every for from had has have her him his how into its just left many may might more most much must not now only other our out over own pair related same shall she should similar since some still such than that the their them then there these they this those through total two under until very was were what when where which while who whom whose why will with would you your ";
    low.len() < 3
        || low.bytes().all(|b| b.is_ascii_digit())
        || STOPS.split_ascii_whitespace().any(|w| w == low)
}

fn extract_content_tokens(text: &str, max_tokens: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
        let low = raw.trim_matches(['-', '_']).to_ascii_lowercase();
        if low.len() < 3 || is_decomposer_stopword(&low) || out.iter().any(|x| x == &low) {
            continue;
        }
        out.push(low);
        if out.len() >= max_tokens {
            break;
        }
    }
    out
}

fn parse_month_num(low: &str) -> Option<(u8, &'static str)> {
    match low {
        "january" | "jan" => Some((1, "january")),
        "february" | "feb" => Some((2, "february")),
        "march" | "mar" => Some((3, "march")),
        "april" | "apr" => Some((4, "april")),
        "may" => Some((5, "may")),
        "june" | "jun" => Some((6, "june")),
        "july" | "jul" => Some((7, "july")),
        "august" | "aug" => Some((8, "august")),
        "september" | "sep" | "sept" => Some((9, "september")),
        "october" | "oct" => Some((10, "october")),
        "november" | "nov" => Some((11, "november")),
        "december" | "dec" => Some((12, "december")),
        _ => None,
    }
}

fn resolve_month_ym(
    month_num: u8,
    explicit_year: Option<i32>,
    anchor_iso: Option<&str>,
) -> Option<String> {
    if let Some(y) = explicit_year {
        return Some(format!("{y:04}-{month_num:02}"));
    }
    let anchor = anchor_iso?;
    let y = anchor.get(..4)?.parse::<i32>().ok()?;
    let am = anchor.get(5..7)?.parse::<u8>().ok()?;
    let eff_y = if month_num <= am {
        y
    } else {
        y.saturating_sub(1)
    };
    Some(format!("{eff_y:04}-{month_num:02}"))
}

fn has_first_person_user_cue(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .any(|w| {
            matches!(
                w,
                "i" | "my" | "me" | "mine" | "myself" | "i'm" | "i've" | "i'd" | "i'll"
            )
        })
}

fn detect_open_consultation(lower: &str, intent: QueryIntent) -> bool {
    if matches!(
        intent,
        QueryIntent::AbstentionCheck
            | QueryIntent::InContextClassification
            | QueryIntent::LongDocumentSummary
            | QueryIntent::TemporalReasoning
    ) || !has_first_person_user_cue(lower)
    {
        return false;
    }
    const FACTUAL_BLOCKS: &[&str] = &[
        "how many",
        "how much",
        "how often",
        "when did",
        "what date",
        "what time",
        "where did",
        "how old",
        "did i ",
        "have i ever",
        "what did i",
        "which did i",
        "who did i",
        "what was ",
        "what were ",
    ];
    if FACTUAL_BLOCKS.iter().any(|b| lower.contains(b)) {
        return false;
    }
    const CONSULT_CUES: &[&str] = &[
        "recommend",
        "suggest",
        "any advice",
        "need some advice",
        "any recommendations",
        "any suggestions",
        "what do you think",
        "trying to decide",
        "whether to ",
        "why is my",
        "ways to ",
        "ideas for ",
        "any ideas",
        "what should i",
        "which one",
        "tips for ",
        "help me choose",
        "help me decide",
    ];
    CONSULT_CUES.iter().any(|cue| lower.contains(cue))
}

fn extract_negated_terms(lower: &str) -> Vec<String> {
    let mut negated = Vec::new();
    for marker in [
        "not related to ",
        "unrelated to ",
        "other than ",
        "besides ",
        "apart from ",
    ] {
        if let Some(pos) = lower.find(marker) {
            let tail = lower.get(pos.saturating_add(marker.len())..).unwrap_or("");
            let stop = tail.find(['?', '.', ',', ';']).unwrap_or(tail.len());
            for tok in extract_content_tokens(tail.get(..stop).unwrap_or(""), 4) {
                if !negated.iter().any(|x| x == &tok) {
                    negated.push(tok);
                }
            }
        }
    }
    negated
}

fn try_decompose_multi_month(lower: &str, anchor_iso: Option<&str>) -> Option<Vec<SubqueryLeg>> {
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let explicit_year = words.iter().find_map(|w| {
        (w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()))
            .then(|| w.parse::<i32>().ok())
            .flatten()
            .filter(|&y| (1900..=2100).contains(&y))
    });
    let mut months: Vec<(u8, &'static str)> = Vec::new();
    for (idx, &w) in words.iter().enumerate() {
        let Some((m, full)) = parse_month_num(w) else {
            continue;
        };
        let prev = idx.checked_sub(1).and_then(|p| words.get(p)).copied();
        let next = words.get(idx.saturating_add(1)).copied();
        let in_conj = prev.is_some_and(|p| matches!(p, "in" | "during" | "and" | "or" | "between"))
            || next.is_some_and(|n| matches!(n, "and" | "or"));
        if (w != "may" || in_conj) && in_conj && !months.iter().any(|&(pm, _)| pm == m) {
            months.push((m, full));
        }
    }
    if months.len() < 2 {
        return None;
    }
    let shared: Vec<String> = extract_content_tokens(lower, 8)
        .into_iter()
        .filter(|t| parse_month_num(t).is_none())
        .collect();
    let legs = months
        .into_iter()
        .take(4)
        .enumerate()
        .map(|(idx, (m_num, m_name))| {
            let ym = resolve_month_ym(m_num, explicit_year, anchor_iso);
            let mut focus = vec![m_name.to_owned()];
            if let Some(ref ym_s) = ym {
                focus.push(ym_s.clone());
            }
            make_leg(idx as u8, focus, shared.clone(), ym)
        })
        .collect();
    Some(legs)
}

fn try_decompose_comparative(lower: &str, clean: &str) -> Option<Vec<SubqueryLeg>> {
    if (lower.contains("pages left to read")
        || lower.contains("pages do i have left")
        || lower.contains("pages remaining"))
        && let Some(title) = extract_quoted_or_tail_entity(clean, lower)
    {
        let mut l0 = title.clone();
        l0.extend(["page", "reading", "progress", "currently"].map(str::to_owned));
        let mut l1 = title.clone();
        l1.extend(["total", "pages", "length", "book", "long"].map(str::to_owned));
        return Some(vec![
            make_leg(0, l0, title.clone(), None),
            make_leg(1, l1, title, None),
        ]);
    }
    if (lower.contains("years older") || lower.contains("years younger"))
        && (lower.contains("than me") || lower.contains("than i"))
    {
        let mut l0: Vec<String> = extract_content_tokens(lower, 6)
            .into_iter()
            .filter(|t| !matches!(t.as_str(), "years" | "older" | "younger" | "age"))
            .collect();
        l0.extend(["age", "birthday", "years", "old", "turned"].map(str::to_owned));
        let l1 = ["birthday", "turned", "years", "old", "young", "age", "born"]
            .map(str::to_owned)
            .to_vec();
        return Some(vec![
            make_leg(0, l0, vec!["years".to_owned(), "birthday".to_owned()], None),
            make_leg(1, l1, vec!["years".to_owned(), "old".to_owned()], None),
        ]);
    }
    if let Some(since_pos) = lower.find("since ")
        && let Some(when_rel) = lower.get(since_pos + 6..).and_then(|s| s.find(" when "))
    {
        let a_toks = extract_content_tokens(
            lower
                .get(since_pos + 6..since_pos + 6 + when_rel)
                .unwrap_or(""),
            5,
        );
        let b_toks =
            extract_content_tokens(lower.get(since_pos + 6 + when_rel + 6..).unwrap_or(""), 5);
        if !a_toks.is_empty() && !b_toks.is_empty() {
            return Some(vec![
                make_leg(0, a_toks, Vec::new(), None),
                make_leg(1, b_toks, Vec::new(), None),
            ]);
        }
    }
    None
}

fn extract_quoted_or_tail_entity(clean: &str, lower: &str) -> Option<Vec<String>> {
    for quote in ['\'', '"'] {
        if let Some(s) = clean.find(quote)
            && let Some(e_rel) = clean.get(s + 1..).and_then(|r| r.find(quote))
            && e_rel >= 3
        {
            let toks = extract_content_tokens(clean.get(s + 1..s + 1 + e_rel).unwrap_or(""), 6);
            if !toks.is_empty() {
                return Some(toks);
            }
        }
    }
    let pos = lower.rfind(" in ")?;
    let toks = extract_content_tokens(lower.get(pos + 4..).unwrap_or(""), 5);
    (!toks.is_empty()).then_some(toks)
}

fn try_decompose_conjunctive_and(lower: &str) -> Option<Vec<SubqueryLeg>> {
    const SPLIT_FRAMES: &[&str] = &[
        "total ",
        "difference ",
        "between ",
        "both ",
        "combined ",
        "cost of ",
        "price ",
        "how much ",
        "how many ",
        "compare ",
    ];
    if !SPLIT_FRAMES.iter().any(|f| lower.contains(f)) {
        return None;
    }
    let anchor = if let Some(p) = lower.find("between ") {
        lower.get(p + 8..)
    } else if let Some(p) = lower.find("both ") {
        lower.get(p + 5..)
    } else if let Some(p) = lower.find(" of the ") {
        lower.get(p + 8..)
    } else if let Some(p) = lower.find(" of ") {
        lower.get(p + 4..)
    } else if let Some(p) = lower.find(" to ") {
        lower.get(p + 4..)
    } else {
        Some(lower)
    }?;
    let and_pos = anchor.find(" and ")?;
    let lhs_toks = extract_content_tokens(anchor.get(..and_pos).unwrap_or(""), 5);
    let rhs_toks = extract_content_tokens(anchor.get(and_pos + 5..).unwrap_or(""), 5);
    if lhs_toks.is_empty() || rhs_toks.is_empty() {
        return None;
    }
    const FRAME_META: &str =
        "difference different compare comparison total combined between both amount number average";
    let prefix_len = lower.len().saturating_sub(anchor.len());
    let mut shared: Vec<String> = extract_content_tokens(lower.get(..prefix_len).unwrap_or(""), 4)
        .into_iter()
        .filter(|w| !FRAME_META.split_ascii_whitespace().any(|m| m == w))
        .collect();
    for w in ["cost", "price", "time", "hours", "minutes", "dollars"] {
        if lower.contains(w) && !shared.iter().any(|x| x == w) {
            shared.push(w.to_owned());
        }
    }
    Some(vec![
        make_leg(0, lhs_toks, shared.clone(), None),
        make_leg(1, rhs_toks, shared, None),
    ])
}

fn extract_single_month_ym(
    lower: &str,
    anchor_iso: Option<&str>,
) -> Option<(String, &'static str)> {
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let explicit_year = words.iter().find_map(|w| {
        (w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()))
            .then(|| w.parse::<i32>().ok())
            .flatten()
            .filter(|&y| (1900..=2100).contains(&y))
    });
    for (idx, &w) in words.iter().enumerate() {
        let Some((m, full)) = parse_month_num(w) else {
            continue;
        };
        let prev = idx.checked_sub(1).and_then(|p| words.get(p)).copied();
        if w == "may" && !prev.is_some_and(|p| matches!(p, "in" | "during")) {
            continue;
        }
        if prev.is_some_and(|p| matches!(p, "in" | "during" | "for"))
            && let Some(ym) = resolve_month_ym(m, explicit_year, anchor_iso)
        {
            return Some((ym, full));
        }
    }
    None
}

fn is_multi_session_all_match_query(lower: &str, intent: QueryIntent) -> bool {
    if matches!(intent, QueryIntent::MultiSessionEnumeration) {
        return true;
    }
    const CUES: &[&str] = &[
        "in total",
        "through all",
        "all the ",
        "all of my",
        "currently have",
        "did i miss",
        "did i participate",
        "what items ",
        "what emotions ",
        "what goals ",
        "what are ",
        "goals for ",
        "list all",
        "every ",
        "each ",
        "how many ",
        "how much money",
        "multiple times",
    ];
    CUES.iter().any(|cue| lower.contains(cue))
}

#[must_use]
pub fn decompose_subqueries(raw_query: &str, question_date: Option<&str>) -> SubqueryPlan {
    let (clean_cow, embedded_date) = strip_prompt_metadata_wrapper(raw_query);
    let clean = clean_cow.as_ref().trim();
    let space_cnt = clean.bytes().filter(|&b| b == b' ').count();
    if clean.is_empty() || (space_cnt < 3 && !clean.contains('?') && !clean.contains(" and ")) {
        return make_plan(
            SubqueryMode::Standard,
            clean,
            embedded_date,
            Vec::new(),
            Vec::new(),
            4,
            false,
        );
    }
    let lower = clean.to_ascii_lowercase();
    let intent = classify_query_intent(clean);
    let eff_anchor =
        parse_reference_date_iso(question_date, None).or_else(|| embedded_date.clone());
    let negated = extract_negated_terms(&lower);
    let is_consult = detect_open_consultation(&lower, intent);

    if let Some(legs) = try_decompose_multi_month(&lower, eff_anchor.as_deref()) {
        return make_plan(
            SubqueryMode::ConjunctiveSplit,
            clean,
            embedded_date,
            legs,
            negated,
            2,
            false,
        );
    }
    if let Some(legs) = try_decompose_comparative(&lower, clean) {
        return make_plan(
            SubqueryMode::ComparativeDiff,
            clean,
            embedded_date,
            legs,
            negated,
            2,
            false,
        );
    }
    if let Some(legs) = try_decompose_conjunctive_and(&lower) {
        return make_plan(
            SubqueryMode::ConjunctiveSplit,
            clean,
            embedded_date,
            legs,
            negated,
            2,
            false,
        );
    }
    if is_consult {
        let focus = extract_content_tokens(&lower, 6);
        let legs = if focus.is_empty() {
            Vec::new()
        } else {
            vec![make_leg(0, focus, Vec::new(), None)]
        };
        return make_plan(
            SubqueryMode::OpenConsultation,
            clean,
            embedded_date,
            legs,
            negated,
            2,
            true,
        );
    }
    if is_multi_session_all_match_query(&lower, intent) {
        let single_month = extract_single_month_ym(&lower, eff_anchor.as_deref());
        let mut pos: Vec<String> = extract_content_tokens(&lower, 8)
            .into_iter()
            .filter(|t| !negated.iter().any(|n| n == t))
            .collect();
        let time_ym = single_month.map(|(ym, full)| {
            if !pos.iter().any(|x| x == full) {
                pos.push(full.to_owned());
            }
            if !pos.iter().any(|x| x == &ym) {
                pos.push(ym.clone());
            }
            ym
        });
        let legs = if pos.is_empty() {
            Vec::new()
        } else {
            vec![make_leg(0, pos, Vec::new(), time_ym)]
        };
        return make_plan(
            SubqueryMode::MultiSessionAllMatch,
            clean,
            embedded_date,
            legs,
            negated,
            2,
            false,
        );
    }
    make_plan(
        SubqueryMode::Standard,
        clean,
        embedded_date,
        Vec::new(),
        negated,
        4,
        false,
    )
}
