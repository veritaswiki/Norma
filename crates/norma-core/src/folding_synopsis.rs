use std::collections::BTreeSet;

use crate::budget::estimate_tokens;

#[path = "folding_synopsis_fmt.rs"]
mod fmt;
#[path = "folding_synopsis_lex.rs"]
mod lex;

pub use fmt::looks_like_structured_document;
use fmt::{
    CharacterArc, RELATION_CUES, TURNING_POINT_VERBS, act_phase, ceil_boundary,
    extract_character_arcs, extract_segment_title, floor_boundary, is_fragmented_dialogue,
    is_meta_or_heading, pack_segment_sentences, sanitize_line, strip_document_headers,
};
use lex::{
    ACTION_VERBS, HONORIFICS, MAX_SALIENT_ENTITIES, clean_word_token, compute_salient_entities,
};

pub const DEFAULT_SYNOPSIS_MAX_TOKENS: u32 = 600;
const MAX_STORED_SENTENCE_BYTES: usize = 380;
const MIN_SENTENCES_PER_SEGMENT: usize = 2;
const MAX_SENTENCES_PER_SEGMENT: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynopsisPhase {
    Beginning,
    MiddleTurningPoint,
    Ending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SalientEntity {
    pub name: String,
    pub mentions: usize,
    pub section_spread: usize,
    pub salience_score: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChapterSynopsis {
    pub chapter_index: u32,
    pub phase: SynopsisPhase,
    pub title: String,
    pub key_sentence: String,
    pub entities: Vec<String>,
    pub byte_start: usize,
    pub byte_end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSynopsis {
    pub doc_id: String,
    pub total_bytes: usize,
    pub token_count: u32,
    pub chapters: Vec<ChapterSynopsis>,
    pub salient_entities: Vec<SalientEntity>,
    pub rendered: String,
}

struct SegmentData {
    phase: SynopsisPhase,
    title: String,
    sentences: Vec<String>,
    salience: i64,
}

fn target_segment_count(len: usize, budget: u32) -> usize {
    let cap = if budget >= 720 {
        10
    } else if budget >= 480 {
        8
    } else if budget >= 280 {
        6
    } else {
        (budget / 48).clamp(3, 5) as usize
    };
    if len < 1_600 {
        (len / 200).clamp(1, cap)
    } else {
        cap
    }
}

fn snap_split_offset(text: &str, target: usize, min_pos: usize, max_pos: usize) -> usize {
    let lo = ceil_boundary(text, target.saturating_sub(256).max(min_pos));
    let hi = floor_boundary(text, target.saturating_add(256).min(max_pos));
    if lo >= hi {
        return floor_boundary(text, target.clamp(min_pos, max_pos));
    }
    let window = text.get(lo..hi).unwrap_or("");
    let mut best_pos: Option<(usize, usize)> = None;
    for (rel, ch) in window.char_indices() {
        let abs = lo + rel + ch.len_utf8();
        let is_good = ch == '\n'
            || (matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
                && text
                    .get(abs..)
                    .and_then(|r| r.chars().next())
                    .is_none_or(char::is_whitespace));
        if is_good {
            let dist = abs.abs_diff(target);
            if best_pos.is_none_or(|(bd, _)| dist < bd) {
                best_pos = Some((dist, abs));
            }
        }
    }
    best_pos
        .map(|(_, p)| p)
        .unwrap_or_else(|| floor_boundary(text, target.clamp(min_pos, max_pos)))
}

fn partition_even_segments(text: &str, budget: u32) -> Vec<(usize, usize)> {
    let total = text.len();
    if total == 0 {
        return Vec::new();
    }
    let count = target_segment_count(total, budget);
    if count <= 1 {
        return vec![(0, total)];
    }
    let mut ranges = Vec::with_capacity(count);
    let mut cur = 0usize;
    for i in 1..count {
        let target = (total * i) / count;
        let next = snap_split_offset(text, target, cur.saturating_add(1), total);
        if next > cur && next < total {
            ranges.push((cur, next));
            cur = next;
        }
    }
    if cur < total {
        ranges.push((cur, total));
    }
    ranges
}

fn split_narrative_sentences(slice: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = slice.as_bytes();
    for (idx, ch) in slice.char_indices() {
        let is_end = matches!(ch, '.' | '!' | '?' | '\n' | '。' | '！' | '？');
        if !is_end {
            continue;
        }
        if ch == '.' {
            let next_ok = slice
                .get(idx + 1..)
                .and_then(|r| r.chars().next())
                .is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | ')'));
            if !next_ok {
                continue;
            }
            let before = slice.get(start..idx).unwrap_or("");
            let last_tok = before
                .split_whitespace()
                .last()
                .map(|w| clean_word_token(w).to_ascii_lowercase())
                .unwrap_or_default();
            if HONORIFICS.contains(&last_tok.as_str()) {
                continue;
            }
        }
        let mut end = idx + ch.len_utf8();
        while end < bytes.len()
            && let Some(next_ch) = slice.get(end..).and_then(|r| r.chars().next())
            && matches!(next_ch, '"' | '\'' | '”' | ')')
        {
            end += next_ch.len_utf8();
        }
        if let Some(seg) = slice.get(start..end).map(str::trim)
            && seg.len() >= 24
        {
            out.push(seg);
        }
        start = end;
    }
    if let Some(tail) = slice.get(start..).map(str::trim)
        && tail.len() >= 24
    {
        out.push(tail);
    }
    out
}

fn contains_whole_entity(sent: &str, ent: &str) -> bool {
    if ent.is_empty() || sent.len() < ent.len() {
        return false;
    }
    let bytes = sent.as_bytes();
    let mut offset = 0usize;
    while let Some(rel) = sent.get(offset..).and_then(|s| s.find(ent)) {
        let pos = offset + rel;
        let end = pos + ent.len();
        let left_ok = pos == 0
            || bytes
                .get(pos - 1)
                .is_none_or(|b| !b.is_ascii_alphanumeric());
        let right_ok =
            end == bytes.len() || bytes.get(end).is_none_or(|b| !b.is_ascii_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        offset = pos + 1;
        while offset < sent.len() && !sent.is_char_boundary(offset) {
            offset += 1;
        }
    }
    false
}

fn pick_segment_sentences(
    slice: &str,
    salient_names: &BTreeSet<String>,
    protagonists: &[String],
    global_ent_hits: &std::collections::BTreeMap<String, usize>,
    target_count: usize,
    seg_idx: usize,
    total_segs: usize,
) -> (Vec<String>, i64, Vec<String>) {
    let candidates = split_narrative_sentences(slice);
    if candidates.is_empty() {
        let fallback = sanitize_line(slice, 180);
        return if fallback.is_empty() {
            (Vec::new(), 0, Vec::new())
        } else {
            (vec![fallback], 1, Vec::new())
        };
    }

    let phase = act_phase(seg_idx, total_segs);
    let cand_total = candidates.len();
    let mut features: Vec<(usize, &str, Vec<String>, i64)> = Vec::with_capacity(cand_total);
    for (idx, sent) in candidates.into_iter().enumerate() {
        let lower = sent.to_ascii_lowercase();
        if is_meta_or_heading(sent, &lower) {
            continue;
        }
        let mut hit_entities = Vec::new();
        for ent in salient_names {
            if contains_whole_entity(sent, ent.as_str()) {
                hit_entities.push(ent.clone());
            }
        }
        let ent_score = (hit_entities.len().min(4) as i64) * 75;
        let protag_boost: i64 = hit_entities
            .iter()
            .filter_map(|e| protagonists.iter().position(|p| p == e))
            .map(|rank| {
                let seen = global_ent_hits
                    .get(&protagonists[rank])
                    .copied()
                    .unwrap_or(0);
                let base = if rank == 0 {
                    65
                } else if rank < 3 {
                    40
                } else {
                    20
                };
                if seen == 0 {
                    base + 55
                } else if seen <= seg_idx / 3 {
                    base
                } else {
                    0
                }
            })
            .sum::<i64>()
            .min(130);
        let turning_hits = TURNING_POINT_VERBS
            .iter()
            .filter(|&&v| lower.contains(v) || sent.contains(v))
            .take(2)
            .count();
        let verb_hits = ACTION_VERBS
            .iter()
            .filter(|&&v| lower.contains(v) || sent.contains(v))
            .take(2)
            .count();
        let verb_score = match turning_hits {
            0 => match verb_hits {
                0 => 0,
                1 => 50,
                _ => 80,
            },
            1 => 95,
            _ => 145,
        };
        let has_rel_cue = RELATION_CUES.iter().any(|&(k, _)| lower.contains(k));
        let rel_score = if has_rel_cue && !hit_entities.is_empty() {
            if matches!(phase, SynopsisPhase::Beginning) {
                85
            } else {
                55
            }
        } else {
            0
        };
        let starts_lower = sent
            .chars()
            .find(|c| c.is_alphabetic())
            .is_some_and(char::is_lowercase);
        let len_score = if (60..=220).contains(&sent.len()) {
            35
        } else if (40..=300).contains(&sent.len()) {
            10
        } else if sent.len() < 40 {
            -30
        } else {
            -25
        } + if starts_lower { -120 } else { 0 };
        let starts_quote = sent.starts_with(['"', '“', '\'', '‘']);
        let ends_quote = sent.ends_with(['"', '”', '\'', '’']);
        let frag_dialogue = is_fragmented_dialogue(sent, &lower);
        let pure_short_quote = starts_quote && (ends_quote || sent.len() < 120);
        let quote_score = if frag_dialogue && turning_hits == 0 {
            -180
        } else if pure_short_quote {
            if turning_hits > 0 {
                -55
            } else if hit_entities.len() < 2 {
                -155
            } else {
                -110
            }
        } else if starts_quote {
            if turning_hits > 0 {
                -40
            } else if hit_entities.len() < 2 {
                -125
            } else {
                -85
            }
        } else if !hit_entities.is_empty() {
            if turning_hits > 0 {
                90
            } else if verb_hits > 0 {
                65
            } else {
                40
            }
        } else {
            0
        };
        let arc_score = if seg_idx == 0 && idx * 6 <= cand_total {
            40
        } else if seg_idx + 1 == total_segs && (idx + 1) * 4 >= cand_total * 3 {
            if turning_hits > 0 { 65 } else { 40 }
        } else {
            0
        };
        let base_score =
            ent_score + protag_boost + verb_score + rel_score + len_score + quote_score + arc_score;
        features.push((idx, sent, hit_entities, base_score));
    }

    if features.is_empty() {
        let fallback = sanitize_line(slice, 180);
        return if fallback.is_empty() {
            (Vec::new(), 0, Vec::new())
        } else {
            (vec![fallback], 1, Vec::new())
        };
    }

    let want = target_count
        .clamp(MIN_SENTENCES_PER_SEGMENT, MAX_SENTENCES_PER_SEGMENT)
        .min(features.len());
    let mut picked: Vec<(usize, &str, i64)> = Vec::with_capacity(want);
    let mut used_idx: BTreeSet<usize> = BTreeSet::new();
    let mut used_text: BTreeSet<&str> = BTreeSet::new();
    let mut covered_ent: BTreeSet<String> = BTreeSet::new();

    for _ in 0..want {
        let mut best: Option<(i64, usize, usize)> = None;
        for (fi, (orig_idx, sent, ents, base)) in features.iter().enumerate() {
            if used_idx.contains(orig_idx) || used_text.contains(*sent) {
                continue;
            }
            let novel_ents = ents.iter().filter(|e| !covered_ent.contains(*e)).count() as i64;
            let adj_penalty = if picked.iter().any(|&(p, _, _)| p.abs_diff(*orig_idx) <= 1) {
                -30
            } else {
                0
            };
            let score = *base + novel_ents * 35 + adj_penalty;
            if best.is_none_or(|(bs, _, _)| score > bs) {
                best = Some((score, fi, *orig_idx));
            }
        }
        let Some((best_score, fi, orig_idx)) = best else {
            break;
        };
        used_idx.insert(orig_idx);
        if let Some((_, sent, ents, _)) = features.get(fi) {
            used_text.insert(*sent);
            for e in ents {
                covered_ent.insert(e.clone());
            }
            picked.push((orig_idx, *sent, best_score));
        }
    }

    let seg_salience = picked.iter().map(|&(_, _, s)| s).sum::<i64>();
    picked.sort_by_key(|&(idx, _, _)| idx);
    let sentences = picked
        .into_iter()
        .map(|(_, s, _)| sanitize_line(s, MAX_STORED_SENTENCE_BYTES))
        .filter(|s| !s.is_empty())
        .collect();
    (sentences, seg_salience, covered_ent.into_iter().collect())
}

fn three_act_outline(segments: &[&SegmentData]) -> String {
    let total = segments.len();
    if total == 0 {
        return "SYNOPSIS_OUTLINE: Act1->Act2->Act3 plot & character arc.".to_string();
    }
    let a1_end = segments
        .iter()
        .rposition(|s| matches!(s.phase, SynopsisPhase::Beginning))
        .map_or(1, |i| i + 1);
    let a3_start = segments
        .iter()
        .position(|s| matches!(s.phase, SynopsisPhase::Ending))
        .map_or(total, |i| i + 1);
    if a3_start > a1_end + 1 {
        format!(
            "SYNOPSIS_OUTLINE: Act1 1-{a1_end}, Act2 {}-{}, Act3 {a3_start}-{total}.",
            a1_end + 1,
            a3_start - 1
        )
    } else {
        format!("SYNOPSIS_OUTLINE: Act1 1-{a1_end}, Act3 {a3_start}-{total}.")
    }
}

#[allow(clippy::too_many_arguments)]
fn render_segments(
    doc_id: &str,
    total_bytes: usize,
    salient: &[SalientEntity],
    arcs: &[CharacterArc],
    segments: &[&SegmentData],
    per_seg_bytes: usize,
    ent_cap: usize,
    arc_cap: usize,
    budget: u32,
) -> String {
    let total = segments.len();
    let mut lines = Vec::with_capacity(total + 4);
    lines.push(format!(
        "[SYNOPSIS doc={doc_id} bytes={total_bytes} segments={total}]"
    ));
    if budget >= 180 {
        lines.push(three_act_outline(segments));
    }
    if !salient.is_empty() && ent_cap > 0 {
        let ent_list: Vec<String> = salient
            .iter()
            .take(ent_cap)
            .map(|e| format!("{}({})", e.name, e.section_spread))
            .collect();
        lines.push(format!("KEY_ENTITIES: {}", ent_list.join(", ")));
    }
    if !arcs.is_empty() && arc_cap > 0 && budget >= 520 {
        let arc_list: Vec<String> = arcs
            .iter()
            .take(arc_cap)
            .map(|a| {
                format!(
                    "{}<->{}({},A{}-{})",
                    a.first, a.second, a.relation, a.first_act, a.last_act
                )
            })
            .collect();
        lines.push(format!("CHARACTER_ARCS: {}", arc_list.join("; ")));
    }
    let show_title = budget >= 960;
    for (pos, seg) in segments.iter().enumerate() {
        let body = pack_segment_sentences(&seg.sentences, per_seg_bytes);
        if show_title && !seg.title.is_empty() {
            lines.push(format!("[{}/{total}] ({}) {body}", pos + 1, seg.title));
        } else {
            lines.push(format!("[{}/{total}] {body}", pos + 1));
        }
    }
    lines.join("\n")
}

fn sample_balanced_segments<'a>(all_refs: &[&'a SegmentData], keep: usize) -> Vec<&'a SegmentData> {
    let n = all_refs.len();
    if keep >= n {
        return all_refs.to_vec();
    }
    if keep <= 1 {
        return all_refs.first().copied().into_iter().collect();
    }
    let mut picked_indices: BTreeSet<usize> = BTreeSet::new();
    picked_indices.insert(0);
    picked_indices.insert(n - 1);

    if keep >= 3 && n > 2 {
        let mut best_mid: Option<(i64, usize)> = None;
        for (idx, seg) in all_refs.iter().enumerate().take(n - 1).skip(1) {
            if best_mid.is_none_or(|(bs, _)| seg.salience > bs) {
                best_mid = Some((seg.salience, idx));
            }
        }
        if let Some((_, mid_idx)) = best_mid {
            picked_indices.insert(mid_idx);
        }
    }

    let mut stride_i = 1usize;
    while picked_indices.len() < keep && stride_i < n {
        let idx = (stride_i * (n - 1)) / (keep - 1);
        picked_indices.insert(idx);
        stride_i += 1;
    }
    for idx in 1..n.saturating_sub(1) {
        if picked_indices.len() >= keep {
            break;
        }
        picked_indices.insert(idx);
    }

    picked_indices
        .into_iter()
        .filter_map(|idx| all_refs.get(idx).copied())
        .collect()
}

#[must_use]
pub fn build_hierarchical_synopsis(doc_id: &str, text: &str, max_tokens: u32) -> DocumentSynopsis {
    let budget = max_tokens.max(32);
    let cleaned = strip_document_headers(text);
    if cleaned.is_empty() {
        let rendered = format!("[SYNOPSIS doc={doc_id} bytes=0 segments=0]");
        return DocumentSynopsis {
            doc_id: doc_id.to_string(),
            total_bytes: text.len(),
            token_count: estimate_tokens(&rendered),
            chapters: Vec::new(),
            salient_entities: Vec::new(),
            rendered,
        };
    }

    let ranges = partition_even_segments(&cleaned, budget);
    let (mut salient_entities, per_seg_entities) = compute_salient_entities(&cleaned, &ranges);
    salient_entities.sort_by(|a, b| {
        let arc_a = (a.mentions as u64).saturating_mul(a.section_spread as u64);
        let arc_b = (b.mentions as u64).saturating_mul(b.section_spread as u64);
        arc_b
            .cmp(&arc_a)
            .then_with(|| b.salience_score.cmp(&a.salience_score))
            .then_with(|| a.name.cmp(&b.name))
    });
    let character_arcs = extract_character_arcs(&cleaned, &ranges, &salient_entities);
    let salient_names: BTreeSet<String> = salient_entities.iter().map(|e| e.name.clone()).collect();
    let protagonists: Vec<String> = salient_entities
        .iter()
        .take(5)
        .map(|e| e.name.clone())
        .collect();
    let mut global_ent_hits: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let total_segs = ranges.len();
    let target_sents = if budget >= 400 { 3 } else { 2 };

    let mut seg_data = Vec::with_capacity(total_segs);
    let mut chapters = Vec::with_capacity(total_segs);
    for (idx, &(byte_start, byte_end)) in ranges.iter().enumerate() {
        let slice = cleaned.get(byte_start..byte_end).unwrap_or("");
        let phase = act_phase(idx, total_segs);
        let title = extract_segment_title(slice);
        let (sentences, seg_salience, seg_covered) = pick_segment_sentences(
            slice,
            &salient_names,
            &protagonists,
            &global_ent_hits,
            target_sents,
            idx,
            total_segs,
        );
        for ent in seg_covered {
            *global_ent_hits.entry(ent).or_insert(0) += 1;
        }
        let key_sentence = sentences.join(" ");
        let entities = per_seg_entities.get(idx).cloned().unwrap_or_default();
        let salience = seg_salience.saturating_add((entities.len() as i64).saturating_mul(20));
        chapters.push(ChapterSynopsis {
            chapter_index: u32::try_from(idx).unwrap_or(u32::MAX),
            phase,
            title: title.clone(),
            key_sentence,
            entities,
            byte_start,
            byte_end,
        });
        seg_data.push(SegmentData {
            phase,
            title,
            sentences,
            salience,
        });
    }

    let all_refs: Vec<&SegmentData> = seg_data.iter().collect();
    let ent_cap = if budget >= 750 {
        MAX_SALIENT_ENTITIES.min(12)
    } else if budget >= 240 {
        8
    } else {
        6
    };
    let arc_cap = if budget >= 720 { 3 } else { 2 };
    let pack_budget = budget;
    let floor_bytes = if budget >= 500 {
        80usize
    } else if budget >= 350 {
        64usize
    } else {
        40usize
    };
    let max_bytes = if budget >= 680 { 680usize } else { 480usize };
    let render = |segs: &[&SegmentData], per_bytes: usize, ec: usize, ac: usize| {
        render_segments(
            doc_id,
            text.len(),
            &salient_entities,
            &character_arcs,
            segs,
            per_bytes,
            ec,
            ac,
            budget,
        )
    };
    let mut rendered = render(&all_refs, max_bytes, ent_cap, arc_cap);
    if estimate_tokens(&rendered) > pack_budget {
        let mut lo = floor_bytes;
        let mut hi = max_bytes;
        let mut best_rendered: Option<String> = None;
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let cand = render(&all_refs, mid, ent_cap, arc_cap);
            if estimate_tokens(&cand) <= pack_budget {
                best_rendered = Some(cand);
                lo = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        rendered =
            best_rendered.unwrap_or_else(|| render(&all_refs, floor_bytes, ent_cap, arc_cap));
    }

    if estimate_tokens(&rendered) > budget {
        let mut keep = all_refs.len().saturating_sub(1);
        let reduced_ent = ent_cap.min(6);
        while estimate_tokens(&rendered) > budget && keep >= 2 {
            let sampled = sample_balanced_segments(&all_refs, keep);
            rendered = render(&sampled, floor_bytes, reduced_ent, arc_cap.min(2));
            keep -= 1;
        }
        if estimate_tokens(&rendered) > budget && budget < 350 {
            let sampled = sample_balanced_segments(&all_refs, 2.min(all_refs.len()));
            rendered = render(&sampled, 40, 4, 0);
        }
    }

    let token_count = estimate_tokens(&rendered);
    DocumentSynopsis {
        doc_id: doc_id.to_string(),
        total_bytes: text.len(),
        token_count,
        chapters,
        salient_entities,
        rendered,
    }
}
