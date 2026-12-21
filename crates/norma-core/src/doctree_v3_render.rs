use std::collections::BTreeMap;

use crate::budget::estimate_tokens;
use crate::doctree_v3_lex::{floor_char, sanitize_sentence};
use crate::narrative_slice_engine::{
    DOCTREE_L3_PLUS_L2_MAX_BYTES, DOCTREE_MAX_DEREF_BYTES, DocTreeV3ChapterArc, DocTreeV3Pyramid,
    THREE_ACT_ACT1_QUOTA_PCT, THREE_ACT_ACT2_QUOTA_PCT, THREE_ACT_ACT3_QUOTA_PCT,
};

pub(crate) fn build_pyramid_header(
    doc_id: &str,
    total_bytes: usize,
    total_ch: usize,
    effective_l3_tok: u32,
    global_entities: &[(String, usize, u8)],
    l2_arcs: &[DocTreeV3ChapterArc],
) -> String {
    let hdr_tok_cap = (effective_l3_tok / 2).max(32);
    let mut hdr = format!(
        "[SYNOPSIS doc={doc_id} bytes={total_bytes} chapters={total_ch} quota={}/{}/{}]",
        THREE_ACT_ACT1_QUOTA_PCT, THREE_ACT_ACT2_QUOTA_PCT, THREE_ACT_ACT3_QUOTA_PCT
    );
    if !global_entities.is_empty() && effective_l3_tok >= 180 {
        let ent_str: Vec<String> = global_entities
            .iter()
            .take(10)
            .map(|(n, sp, _)| format!("{n}({sp})"))
            .collect();
        let cand_line = format!("\n[KEY_ENTITIES]: {}", ent_str.join(", "));
        if estimate_tokens(&hdr).saturating_add(estimate_tokens(&cand_line)) <= hdr_tok_cap {
            hdr.push_str(&cand_line);
        }
    }
    let mut pair_acts: BTreeMap<(String, String), (usize, u8)> = BTreeMap::new();
    for arc in l2_arcs {
        let top_k: Vec<&str> = arc
            .key_entities
            .iter()
            .take(4)
            .map(String::as_str)
            .collect();
        for i in 0..top_k.len() {
            for j in (i + 1)..top_k.len() {
                let (a, b) = if top_k[i] <= top_k[j] {
                    (top_k[i], top_k[j])
                } else {
                    (top_k[j], top_k[i])
                };
                let entry = pair_acts
                    .entry((a.to_owned(), b.to_owned()))
                    .or_insert((0, 0));
                entry.0 = entry.0.saturating_add(1);
                entry.1 |= 1u8 << arc.act.saturating_sub(1).min(2);
            }
        }
    }
    let mut ranked_pairs: Vec<(usize, u8, String, String)> = pair_acts
        .into_iter()
        .filter(|(_, (cnt, _))| *cnt >= 2)
        .map(|((a, b), (cnt, mask))| (cnt, mask, a, b))
        .collect();
    ranked_pairs.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.2.cmp(&y.2)));
    if !ranked_pairs.is_empty() && effective_l3_tok >= 220 {
        let arc_strs: Vec<String> = ranked_pairs
            .into_iter()
            .take(3)
            .map(|(_, mask, a, b)| {
                let first_a = if (mask & 1) != 0 {
                    1
                } else if (mask & 2) != 0 {
                    2
                } else {
                    3
                };
                let last_a = if (mask & 4) != 0 {
                    3
                } else if (mask & 2) != 0 {
                    2
                } else {
                    1
                };
                format!("{a}<->{b}(A{first_a}-A{last_a})")
            })
            .collect();
        let cand_line = format!("\n[CHARACTER_ARCS]: {}", arc_strs.join("; "));
        if estimate_tokens(&hdr).saturating_add(estimate_tokens(&cand_line)) <= hdr_tok_cap {
            hdr.push_str(&cand_line);
        }
    }
    if estimate_tokens(&hdr) > effective_l3_tok {
        hdr = format!("[SYNOPSIS doc={doc_id}]");
    }
    hdr
}

pub(crate) fn render_act_band(
    act_tag: &str,
    arcs: &[DocTreeV3ChapterArc],
    chosen: &[usize],
    slot_offset: usize,
    total_slots: usize,
    byte_budget: usize,
) -> String {
    if chosen.is_empty() || byte_budget < 40 {
        return String::new();
    }
    let mut out = String::with_capacity(byte_budget.min(2_400));
    out.push_str(act_tag);
    out.push('\n');
    for (local_i, &idx) in chosen.iter().enumerate() {
        let Some(arc) = arcs.get(idx) else {
            continue;
        };
        let remaining_slots = chosen.len().saturating_sub(local_i).max(1);
        let per_ch = (byte_budget.saturating_sub(out.len()) / remaining_slots).max(72);
        let slot_num = slot_offset.saturating_add(local_i).saturating_add(1);
        let mut line = format!("[{slot_num}/{total_slots}] ");
        let body_cap = per_ch.saturating_sub(line.len()).max(48);
        let mut body = String::new();
        for s in &arc.arc_sentences {
            let need = if body.is_empty() {
                s.len()
            } else {
                body.len() + 1 + s.len()
            };
            if need <= body_cap {
                if !body.is_empty() {
                    body.push(' ');
                }
                body.push_str(s);
            } else if body.is_empty() {
                body.push_str(&sanitize_sentence(s, body_cap));
                break;
            } else {
                let rem = body_cap.saturating_sub(body.len() + 1);
                if rem >= 44 {
                    let tail = sanitize_sentence(s, rem);
                    if !tail.is_empty() {
                        body.push(' ');
                        body.push_str(&tail);
                    }
                }
                break;
            }
        }
        line.push_str(&body);
        if out.len().saturating_add(line.len()).saturating_add(1) > byte_budget {
            let rem = byte_budget.saturating_sub(out.len());
            if rem >= 48 {
                let clipped = sanitize_sentence(&line, rem);
                if !clipped.is_empty() {
                    out.push_str(&clipped);
                }
            }
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

pub(crate) fn render_doctree_all_arcs_impl(pyramid: &DocTreeV3Pyramid, max_bytes: usize) -> String {
    let cap = max_bytes
        .min(DOCTREE_MAX_DEREF_BYTES)
        .min(DOCTREE_L3_PLUS_L2_MAX_BYTES);
    if cap == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(cap);
    if pyramid.l3_synopsis.len() <= cap {
        out.push_str(&pyramid.l3_synopsis);
    } else {
        let end = floor_char(&pyramid.l3_synopsis, cap);
        out.push_str(pyramid.l3_synopsis.get(..end).unwrap_or(""));
        return out;
    }
    if pyramid.l2_arcs.is_empty() || out.len().saturating_add(64) >= cap {
        return out;
    }
    out.push_str("\n[DOCTREE_V3_L2_ARCS]");
    let rem_for_l2 = cap.saturating_sub(out.len());
    let per_arc_cap = (rem_for_l2 / pyramid.l2_arcs.len().max(1)).clamp(96, 480);
    for arc in &pyramid.l2_arcs {
        let blob_ref = if arc.blob_id.is_empty() {
            format!("span={}..{}", arc.byte_start, arc.byte_end)
        } else {
            format!(
                "@blob:{}[{}..{}]",
                arc.blob_id, arc.byte_start, arc.byte_end
            )
        };
        let ents = if arc.key_entities.is_empty() {
            String::new()
        } else {
            format!(
                " ent=[{}]",
                arc.key_entities
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let prefix = format!(
            "\n[L2 {} A{} \"{}\" {}{ents}] ",
            arc.chapter_id, arc.act, arc.heading, blob_ref
        );
        let body_budget = per_arc_cap.saturating_sub(prefix.len()).max(48);
        let joined = arc.arc_sentences.join(" ");
        let body = sanitize_sentence(&joined, body_budget);
        let add_len = prefix.len().saturating_add(body.len());
        if out.len().saturating_add(add_len) > cap {
            break;
        }
        out.push_str(&prefix);
        out.push_str(&body);
    }
    out
}
