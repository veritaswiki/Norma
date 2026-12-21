use std::collections::{BTreeMap, BTreeSet};

use norma_core::distill_contract::{
    DistillCandidateInput, DistilledAtomDraft, MAX_DISTILL_SUBJECT_CHARS,
    cap_draft_value_to_atom_budget, normalize_value_iso_dates,
};
use norma_core::{Cardinality, Redactor, has_visible_text};

use super::consolidate::{extract_leading_speaker, truncate_utf8_chars};

fn is_rare_entity_stop(tok: &str) -> bool {
    const STOP: &str = "I|My|Me|We|Our|You|Your|He|She|They|It|This|That|These|Those|The|A|An|And|But|For|With|From|Into|After|Before|During|When|Where|What|Which|Who|Why|How|Yes|No|Well|Okay|Sure|Thanks|Thank|Hello|Hey|Please|Actually|Really|Maybe|Probably|Today|Yesterday|Tomorrow|Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday|January|February|March|April|May|June|July|August|September|October|November|December|User|Assistant|System|Chapter|Section|Part|Note|Update|Session|Turn";
    tok.len() < 3 || STOP.split('|').any(|s| s.eq_ignore_ascii_case(tok))
}

fn extract_sentence_rare_entities(sentence: &str) -> Vec<String> {
    let words: Vec<&str> = sentence.split_whitespace().collect();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < words.len() {
        let cur = words[idx].trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
        if cur.len() < 3 || cur.bytes().all(|b| b.is_ascii_digit()) {
            idx += 1;
            continue;
        }
        let has_digit = cur.bytes().any(|b| b.is_ascii_digit());
        let has_alpha = cur.bytes().any(|b| b.is_ascii_alphabetic());
        let is_code = has_digit && has_alpha && cur.len() >= 4;
        let is_acronym = cur.len() >= 3 && cur.bytes().all(|b| b.is_ascii_uppercase() || b == b'-');
        let is_cap = cur.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
            && cur.bytes().any(|b| b.is_ascii_lowercase())
            && !is_rare_entity_stop(cur);
        if is_code || is_acronym {
            if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(cur)) {
                out.push(cur.to_string());
            }
            idx += 1;
            continue;
        }
        if is_cap {
            if let Some(nxt_raw) = words.get(idx + 1)
                && !words[idx].ends_with(['.', '!', '?', ',', ';', ':'])
            {
                let nxt =
                    nxt_raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
                let nxt_cap = nxt.len() >= 2
                    && nxt.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
                    && !is_rare_entity_stop(nxt);
                if nxt_cap {
                    let phrase = format!("{cur} {nxt}");
                    if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(&phrase)) {
                        out.push(phrase);
                    }
                    idx += 2;
                    continue;
                }
            }
            if idx > 0 && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(cur)) {
                out.push(cur.to_string());
            }
        }
        idx += 1;
    }
    out
}

#[must_use]
pub fn extract_high_idf_rare_entity_drafts(
    input: &DistillCandidateInput,
) -> Vec<DistilledAtomDraft> {
    const MAX_RARE_ENTITY_DRAFTS: usize = 8;
    let redacted_text = Redactor::global().redact_cow(&input.text);
    let mut sentences: Vec<(String, Vec<String>)> = Vec::new();
    let mut current_speaker: Option<String> = None;

    for raw_line in redacted_text.lines() {
        let (spk, body) = extract_leading_speaker(raw_line);
        if let Some(s) = spk {
            current_speaker = Some(s);
        }
        if !has_visible_text(body)
            || current_speaker
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("assistant"))
        {
            continue;
        }
        for seg in body.split(['.', '!', '?', '。', '！', '？', ';', '；']) {
            let trimmed = seg.split_whitespace().collect::<Vec<_>>().join(" ");
            if trimmed.len() < 16 || trimmed.len() > 360 {
                continue;
            }
            let ents = extract_sentence_rare_entities(&trimmed);
            if !ents.is_empty() {
                sentences.push((trimmed, ents));
            }
        }
    }

    let total_sents = sentences.len();
    if total_sents < 3 {
        return Vec::new();
    }

    let mut df: BTreeMap<String, usize> = BTreeMap::new();
    for (_, ents) in &sentences {
        let mut uniq = BTreeSet::new();
        for e in ents {
            let key = e.to_ascii_lowercase();
            if uniq.insert(key.clone()) {
                *df.entry(key).or_insert(0) += 1;
            }
        }
    }

    let max_df = (total_sents / 10).clamp(1, 2);
    let mut ranked: Vec<(u32, usize, String, String)> = Vec::new();
    for (idx, (sent, ents)) in sentences.into_iter().enumerate() {
        let mut best_ent: Option<(u32, String)> = None;
        for e in ents {
            let key = e.to_ascii_lowercase();
            let freq = df.get(&key).copied().unwrap_or(total_sents);
            if freq > max_df {
                continue;
            }
            let specificity = if e.bytes().any(|b| b.is_ascii_digit()) {
                40u32
            } else if e.contains(' ') {
                32u32
            } else {
                18u32
            };
            let rarity = ((total_sents.saturating_mul(100)) / freq.max(1)) as u32;
            let score = rarity.saturating_add(specificity);
            if best_ent.as_ref().is_none_or(|(b, _)| score > *b) {
                best_ent = Some((score, e));
            }
        }
        if let Some((score, ent)) = best_ent {
            ranked.push((score, idx, ent, sent));
        }
    }

    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = Vec::new();
    let mut used_ent = BTreeSet::new();
    for (_, _, ent, sent) in ranked {
        if out.len() >= MAX_RARE_ENTITY_DRAFTS {
            break;
        }
        let slug: String = ent
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let slug = slug.trim_matches('_');
        if slug.len() < 3 || !used_ent.insert(slug.to_string()) {
            continue;
        }
        let subj =
            truncate_utf8_chars(&format!("entity:{slug}"), MAX_DISTILL_SUBJECT_CHARS).to_string();
        let dated = normalize_value_iso_dates(&sent, &input.anchor_iso_date);
        let val = cap_draft_value_to_atom_budget(&subj, "verbatim_entity", &dated);
        if has_visible_text(&val) {
            out.push(DistilledAtomDraft {
                subject: subj,
                slot: "verbatim_entity".into(),
                cardinality: Cardinality::Set,
                value: val,
                confidence_milli: 850,
                source_event_seq: Some(input.event_seq),
                source_blob_id: input.blob_id.clone(),
            });
        }
    }
    out
}
