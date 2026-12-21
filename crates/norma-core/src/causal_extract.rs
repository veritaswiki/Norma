use crate::compiler::extract_or_resolve_iso_date;
use crate::tier0_solver::norm_key;

#[path = "causal_extract_filter.rs"]
pub(crate) mod filter;
#[path = "causal_extract_rules.rs"]
pub(crate) mod rules;

use filter::{
    detect_polarity, is_valid_extracted_triple, parse_rel_that_clause_en,
    parse_where_relative_clause_en, strip_object_wrapper,
};
use rules::{
    EN_OF_COPULAS, EN_POSS_COPULAS, NON_COPULA_RHS_PREFIXES, ZH_POSS_COPULAS,
    canonicalize_relation_inner, clean_entity, is_location_relation, split_of_relation_subject,
    split_once_ci, strip_leading_modifiers, strip_location_verb_prefix, strip_trailing_aux,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelationPolarity {
    Assert,
    Update,
    Replace { old_value: String },
    Negate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarativeTriple {
    pub subject: String,
    pub relation: String,
    pub object: String,
    pub polarity: RelationPolarity,
    pub temporal_marker: Option<String>,
    pub source_id: String,
    pub tx_seq: u64,
}

#[must_use]
pub fn canonicalize_relation(raw: &str) -> String {
    canonicalize_relation_inner(raw)
}

#[must_use]
pub fn extract_declarative_triples(
    text: &str,
    source_id: &str,
    tx_seq: u64,
    anchor_iso: Option<&str>,
) -> Vec<DeclarativeTriple> {
    extract_declarative_triples_with_pack(
        text,
        source_id,
        tx_seq,
        anchor_iso,
        &crate::knowledge_pack::DEFAULT_KNOWLEDGE_PACK,
    )
}

#[must_use]
pub fn extract_declarative_triples_with_pack(
    text: &str,
    source_id: &str,
    tx_seq: u64,
    anchor_iso: Option<&str>,
    pack: &dyn crate::knowledge_pack::KnowledgePack,
) -> Vec<DeclarativeTriple> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (line_anchor, speaker, body) = parse_line_header(line, anchor_iso);
        let eff_anchor = line_anchor.as_deref().or(anchor_iso);
        for clause in split_clauses(body) {
            parse_clause_into(
                &clause, speaker, source_id, tx_seq, eff_anchor, pack, &mut out,
            );
        }
    }
    out
}

fn strip_leading_brackets_and_list<'a>(
    input: &'a str,
    anchor_iso: Option<&str>,
) -> (Option<String>, &'a str) {
    let mut s = input.trim();
    let mut found_anchor = None;
    loop {
        let trimmed = s.trim_start();
        if let Some((bracket, tail)) = trimmed.strip_prefix('[').and_then(|t| t.split_once(']')) {
            let tail_trimmed = tail.trim_start();
            if bracket.len() <= 128 && !tail_trimmed.is_empty() {
                if found_anchor.is_none() {
                    found_anchor = extract_or_resolve_iso_date(bracket, anchor_iso);
                }
                s = tail_trimmed;
                continue;
            }
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
            .or_else(|| trimmed.strip_prefix("· "))
        {
            s = rest.trim_start();
            continue;
        }
        let digit_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if (1..=6).contains(&digit_len)
            && let Some(after_digits) = trimmed.get(digit_len..)
            && let Some(rest) = after_digits
                .strip_prefix(". ")
                .or_else(|| after_digits.strip_prefix(") "))
                .or_else(|| after_digits.strip_prefix(".\t"))
                .or_else(|| after_digits.strip_prefix(")\t"))
        {
            s = rest.trim_start();
            continue;
        }
        return (found_anchor, trimmed);
    }
}

fn parse_line_header<'a>(
    line: &'a str,
    anchor_iso: Option<&str>,
) -> (Option<String>, Option<&'a str>, &'a str) {
    let (mut line_anchor, mut rest) = strip_leading_brackets_and_list(line, anchor_iso);
    let mut speaker = None;
    if let Some((prefix, tail)) = rest.split_once(':') {
        let p = prefix.trim();
        let p_low = p.to_ascii_lowercase();
        if !p.is_empty()
            && p.split_whitespace().count() <= 3
            && p.len() <= 40
            && !p.contains(['(', ')'])
            && !p.chars().all(|c| c.is_ascii_digit())
            && !p_low.starts_with("the ")
            && !p_low.contains(" of ")
            && !matches!(p_low.as_str(), "update" | "correction" | "note" | "fact")
            && !tail.trim().is_empty()
        {
            speaker = Some(p);
            let (after_anchor, cleaned) = strip_leading_brackets_and_list(tail, anchor_iso);
            if line_anchor.is_none() {
                line_anchor = after_anchor;
            }
            rest = cleaned;
        }
    }
    (line_anchor, speaker, rest)
}

fn should_split_at_dot(chars: &[char], i: usize) -> bool {
    let Some(&next) = chars.get(i + 1) else {
        return true;
    };
    if !next.is_whitespace() {
        return false;
    }
    let Some(next_non_ws) = chars
        .get(i + 1..)
        .and_then(|rest| rest.iter().find(|c| !c.is_whitespace()).copied())
    else {
        return true;
    };
    if next_non_ws.is_ascii_lowercase() {
        return false;
    }
    if i >= 1
        && let Some(&prev) = chars.get(i - 1)
    {
        if prev.is_ascii_uppercase()
            && (i == 1 || chars.get(i - 2).is_none_or(|c| !c.is_ascii_alphabetic()))
        {
            return false;
        }
        let mut start = i;
        while start > 0 && chars.get(start - 1).is_some_and(char::is_ascii_alphabetic) {
            start -= 1;
        }
        if start < i && (i - start) <= 4 {
            let word: String = chars
                .get(start..i)
                .unwrap_or(&[])
                .iter()
                .map(char::to_ascii_lowercase)
                .collect();
            if matches!(
                word.as_str(),
                "dr" | "mr" | "mrs" | "ms" | "st" | "jr" | "sr" | "prof"
            ) {
                return false;
            }
        }
    }
    true
}

fn strip_leading_honorific_title(s: &str) -> &str {
    let trimmed = s.trim();
    let lower = trimmed.to_ascii_lowercase();
    for pfx in ["dr. ", "mr. ", "mrs. ", "ms. ", "prof. "] {
        if lower.starts_with(pfx)
            && let Some(rest) = trimmed.get(pfx.len()..).map(str::trim_start)
            && rest.len() >= 2
        {
            return rest;
        }
    }
    trimmed
}

fn mask_inline_dots(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(". ") {
        return std::borrow::Cow::Borrowed(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        out.push(ch);
        if ch == '.'
            && chars.get(i + 1).is_some_and(|c| *c == ' ')
            && !should_split_at_dot(&chars, i)
        {
            out.push('\u{200B}');
            i += 2;
            continue;
        }
        i += 1;
    }
    std::borrow::Cow::Owned(out)
}

fn split_clauses(body: &str) -> Vec<String> {
    let mut clauses = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = body.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        let is_sep = matches!(ch, '。' | '！' | '？' | '；' | '!' | '?' | ';')
            || (ch == '.' && should_split_at_dot(&chars, i));
        if is_sep {
            push_subclauses(&current, &mut clauses);
            current.clear();
        } else {
            current.push(ch);
        }
    }
    push_subclauses(&current, &mut clauses);
    clauses
}

fn push_subclauses(segment: &str, out: &mut Vec<String>) {
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return;
    }
    for delim in [", but ", ", however ", "，但", "，不过", "，现在", "，其实"] {
        if let Some((left, right)) = split_once_ci(trimmed, delim) {
            push_subclauses(left, out);
            let keep = delim.trim_start_matches('，');
            let rhs = if matches!(keep, "现在" | "其实") {
                format!("{keep}{right}")
            } else {
                right.to_string()
            };
            push_subclauses(&rhs, out);
            return;
        }
    }
    out.push(trimmed.to_string());
}

fn polarity_from_code(code: u8, base: &RelationPolarity) -> RelationPolarity {
    match code {
        1 => RelationPolarity::Update,
        3 => RelationPolarity::Negate,
        _ => base.clone(),
    }
}

fn resolve_subject(raw: &str, speaker: Option<&str>) -> String {
    let cleaned = clean_entity(filter::strip_entity_type_modifier(strip_object_wrapper(
        raw,
    )));
    let lower = cleaned.to_ascii_lowercase();
    let is_self = matches!(lower.as_str(), "i" | "my") || matches!(cleaned.as_str(), "我" | "我的");
    match (is_self, speaker) {
        (true, Some(sp)) => clean_entity(sp),
        _ => cleaned,
    }
}

fn parse_clause_into(
    clause: &str,
    speaker: Option<&str>,
    source_id: &str,
    tx_seq: u64,
    anchor_iso: Option<&str>,
    pack: &dyn crate::knowledge_pack::KnowledgePack,
    out: &mut Vec<DeclarativeTriple>,
) {
    let (clause_anchor, stripped) = strip_leading_brackets_and_list(clause, anchor_iso);
    let eff_anchor = clause_anchor.as_deref().or(anchor_iso);
    let temporal_marker = extract_or_resolve_iso_date(stripped, eff_anchor).or(clause_anchor);
    let base_pol = detect_polarity(stripped);
    let body_raw = strip_leading_modifiers(stripped);
    if body_raw.is_empty() {
        return;
    }
    let body_owned = filter::strip_appositive_clauses(body_raw);
    let body = body_owned.as_str();
    let Some((subj, rel, obj, pol)) = parse_replace_transition(body, speaker)
        .or_else(|| {
            parse_where_relative_clause_en(
                body,
                speaker,
                &base_pol,
                resolve_subject,
                polarity_from_code,
            )
        })
        .or_else(|| {
            parse_rel_that_clause_en(
                body,
                speaker,
                &base_pol,
                resolve_subject,
                polarity_from_code,
            )
        })
        .or_else(|| parse_possessive_en(body, speaker, &base_pol))
        .or_else(|| parse_possessive_zh(body, speaker, &base_pol))
        .or_else(|| parse_the_rel_of_copula_en(body, speaker, &base_pol))
        .or_else(|| parse_copula_en(body, speaker, &base_pol))
        .or_else(|| parse_verb_en_with_pack(body, speaker, &base_pol, pack.en_verb_rules()))
        .or_else(|| parse_verb_zh_with_pack(body, speaker, &base_pol, pack.zh_verb_rules()))
    else {
        return;
    };
    let subject = clean_entity(strip_leading_honorific_title(
        filter::strip_entity_type_modifier(strip_object_wrapper(&subj)),
    ));
    let relation = canonicalize_relation(&rel);
    let object = clean_entity(strip_leading_honorific_title(strip_object_wrapper(&obj)));
    let object_probe = mask_inline_dots(&object);
    if !is_valid_extracted_triple(&subject, &relation, &object_probe) {
        return;
    }
    if relation == "spouse" && norm_key(&subject) != norm_key(&object) {
        let sym_pol = match &pol {
            RelationPolarity::Replace { .. } => RelationPolarity::Update,
            other => other.clone(),
        };
        out.push(DeclarativeTriple {
            subject: object.clone(),
            relation: relation.clone(),
            object: subject.clone(),
            polarity: sym_pol,
            temporal_marker: temporal_marker.clone(),
            source_id: source_id.to_string(),
            tx_seq,
        });
    }
    out.push(DeclarativeTriple {
        subject,
        relation,
        object,
        polarity: pol,
        temporal_marker,
        source_id: source_id.to_string(),
        tx_seq,
    });
}

fn parse_replace_transition(
    body: &str,
    speaker: Option<&str>,
) -> Option<(String, String, String, RelationPolarity)> {
    for (pat, default_rel) in [
        (" relocated from ", "location"),
        (" moved from ", "location"),
        (" switched from ", "preference"),
        (" changed from ", "state"),
    ] {
        let Some((left, right)) = split_once_ci(body, pat) else {
            continue;
        };
        let Some((old_raw, new_raw)) = split_once_ci(right, " to ") else {
            continue;
        };
        let (old_val, new_val) = (clean_entity(old_raw), clean_entity(new_raw));
        if old_val.is_empty() || new_val.is_empty() {
            continue;
        }
        let pol = RelationPolarity::Replace { old_value: old_val };
        if let Some((owner, rel)) = split_possessive_head(left, speaker) {
            return Some((owner, rel, new_val, pol));
        }
        return Some((
            resolve_subject(left, speaker),
            default_rel.to_string(),
            new_val,
            pol,
        ));
    }
    let (left, right) = body.split_once('从')?;
    for sep in ["搬到了", "搬到", "换成了", "换成", "改为"] {
        let Some((old_raw, new_raw)) = right.split_once(sep) else {
            continue;
        };
        let (old_val, new_val) = (clean_entity(old_raw), clean_entity(new_raw));
        if !old_val.is_empty() && !new_val.is_empty() {
            let rel = if sep.starts_with('搬') {
                "location"
            } else {
                "state"
            };
            let pol = RelationPolarity::Replace { old_value: old_val };
            return Some((
                resolve_subject(left, speaker),
                rel.to_string(),
                new_val,
                pol,
            ));
        }
    }
    None
}

fn split_possessive_head(raw: &str, speaker: Option<&str>) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if let Some((sp, rest)) = speaker.zip(
        trimmed
            .strip_prefix("My ")
            .or_else(|| trimmed.strip_prefix("my ")),
    ) {
        return Some((clean_entity(sp), rest.trim().to_string()));
    }
    for marker in ["'s ", "’s "] {
        if let Some((subj, rel)) = trimmed.split_once(marker) {
            let (s, r) = (resolve_subject(subj, speaker), rel.trim());
            if !s.is_empty() && !r.is_empty() {
                return Some((s, r.to_string()));
            }
        }
    }
    None
}

fn parse_possessive_en(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
) -> Option<(String, String, String, RelationPolarity)> {
    for &(cop, code) in EN_POSS_COPULAS {
        let Some((left, right)) = split_once_ci(body, cop) else {
            continue;
        };
        let Some((subj, rel)) = split_possessive_head(left, speaker) else {
            continue;
        };
        return Some((
            subj,
            rel,
            right.to_string(),
            polarity_from_code(code, base_pol),
        ));
    }
    None
}

fn parse_possessive_zh(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
) -> Option<(String, String, String, RelationPolarity)> {
    for &(cop, code) in ZH_POSS_COPULAS {
        let Some((left, right)) = body.split_once(cop) else {
            continue;
        };
        let Some((subj, rel)) = left.split_once('的') else {
            continue;
        };
        let (s, r) = (resolve_subject(subj, speaker), rel.trim());
        if !s.is_empty() && !r.is_empty() {
            return Some((
                s,
                r.to_string(),
                right.to_string(),
                polarity_from_code(code, base_pol),
            ));
        }
    }
    None
}

fn parse_copula_en(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
) -> Option<(String, String, String, RelationPolarity)> {
    for &(cop, code) in EN_OF_COPULAS {
        let Some((left, right)) = split_once_ci(body, cop) else {
            continue;
        };
        let Some((rel, owner)) = split_of_relation_subject(right) else {
            continue;
        };
        let (obj, subj) = (
            resolve_subject(left, speaker),
            resolve_subject(owner, speaker),
        );
        if !subj.is_empty() && !rel.is_empty() && !obj.is_empty() {
            return Some((subj, rel, obj, polarity_from_code(code, base_pol)));
        }
    }
    None
}

fn parse_the_rel_of_copula_en(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
) -> Option<(String, String, String, RelationPolarity)> {
    for &(cop, code) in EN_POSS_COPULAS {
        let Some((left, right)) = split_once_ci(body, cop) else {
            continue;
        };
        let right_t = right.trim();
        let right_low = right_t.to_ascii_lowercase();
        if NON_COPULA_RHS_PREFIXES
            .iter()
            .any(|p| right_low.starts_with(p))
        {
            continue;
        }
        let Some((rel, owner)) = split_of_relation_subject(left) else {
            continue;
        };
        let rel_canon = canonicalize_relation(&rel);
        let obj = if let Some(loc_obj) = strip_location_verb_prefix(right_t) {
            if !is_location_relation(&rel_canon) {
                continue;
            }
            loc_obj
        } else {
            right_t
        };
        let subj = resolve_subject(owner, speaker);
        if !subj.is_empty() && !rel.is_empty() && !obj.is_empty() {
            return Some((
                subj,
                rel,
                obj.to_string(),
                polarity_from_code(code, base_pol),
            ));
        }
    }
    None
}

fn parse_verb_en_with_pack(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
    rules: &[(&str, &str, u8, bool)],
) -> Option<(String, String, String, RelationPolarity)> {
    for &(pat, rel, code, invert) in rules {
        if let Some((left, right)) = split_once_ci(body, pat) {
            let (clean_left, aux_code) = strip_trailing_aux(left);
            let pol = polarity_from_code(code.max(aux_code), base_pol);
            let (s_raw, o_raw) = if invert {
                (right, clean_left)
            } else {
                (clean_left, right)
            };
            return Some((
                resolve_subject(s_raw, speaker),
                rel.to_string(),
                o_raw.to_string(),
                pol,
            ));
        }
    }
    None
}

fn parse_verb_zh_with_pack(
    body: &str,
    speaker: Option<&str>,
    base_pol: &RelationPolarity,
    rules: &[(&str, &str, u8)],
) -> Option<(String, String, String, RelationPolarity)> {
    for (marker, code) in [("不再在", 3u8), ("在", 0u8)] {
        if let Some((left, org)) = body
            .split_once(marker)
            .and_then(|(l, r)| r.strip_suffix("工作").map(|o| (l, o)))
        {
            return Some((
                resolve_subject(left, speaker),
                "employer".to_string(),
                org.to_string(),
                polarity_from_code(code, base_pol),
            ));
        }
    }
    for &(pat, rel, code) in rules {
        if let Some((left, right)) = body.split_once(pat) {
            return Some((
                resolve_subject(left, speaker),
                rel.to_string(),
                right.to_string(),
                polarity_from_code(code, base_pol),
            ));
        }
    }
    None
}
