use norma_core::{AtomKind, AtomValue, TokenCounter};

use super::types::BulkAtomInput;

pub(super) fn quick_state_literal_fits_max(inp: &BulkAtomInput, max_tokens: u16) -> bool {
    if !inp.anchors.is_empty() || !inp.deref_blobs.is_empty() {
        return false;
    }
    let AtomKind::State {
        subject,
        slot,
        value: AtomValue::Literal(lit),
        ..
    } = &inp.kind
    else {
        return false;
    };
    if lit
        .bytes()
        .any(|b| matches!(b, b'"' | b'\\' | b'\n' | b'\r' | b'\t'))
    {
        return false;
    }
    let mut ctr = TokenCounter::new();
    ctr.push_str(subject);
    ctr.push_byte(b'.');
    ctr.push_str(slot);
    ctr.push_byte(b' ');
    ctr.push_str(lit);
    ctr.tokens().saturating_add(24) <= u32::from(max_tokens)
}

pub(super) fn fast_tile_text_for_atoms(
    text: &str,
    max_tokens: u16,
    overlap_tokens: u16,
) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let hi_tokens = u32::from(max_tokens.clamp(32, 512));
    let lo_tokens = (hi_tokens.saturating_mul(75) / 100).max(1);
    let ov_tokens = u32::from(overlap_tokens).min(hi_tokens / 2);

    let mut tiles = Vec::new();
    let mut start = 0usize;
    let total = text.len();

    while start < total {
        let rest = text.get(start..).unwrap_or("");
        let mut ctr = TokenCounter::new();
        let mut end_rel = rest.len();
        let mut last_ws_rel = 0usize;
        let mut last_sent_rel = 0usize;
        let mut last_char_rel = 0usize;
        let mut exceeded = false;

        for (rel, ch) in rest.char_indices() {
            let next_rel = rel.saturating_add(ch.len_utf8());
            match ch {
                '\n' => ctr.push_str("\\n"),
                '\r' => ctr.push_str("\\r"),
                '\t' => ctr.push_str("\\t"),
                '"' => ctr.push_str("\\\""),
                '\\' => ctr.push_str("\\\\"),
                c if c.is_control() => {}
                _ => {
                    if let Some(ch_str) = rest.get(rel..next_rel) {
                        ctr.push_str(ch_str);
                    }
                }
            }
            let toks = ctr.tokens();
            if toks > hi_tokens {
                exceeded = true;
                break;
            }
            last_char_rel = next_rel;
            if toks >= lo_tokens {
                if matches!(ch, '\n' | '.' | '!' | '?' | '。' | '！' | '？') {
                    last_sent_rel = next_rel;
                } else if ch.is_whitespace() {
                    last_ws_rel = next_rel;
                }
            }
        }

        if exceeded {
            end_rel = if last_sent_rel > 0 {
                last_sent_rel
            } else if last_ws_rel > 0 {
                last_ws_rel
            } else {
                last_char_rel.max(rest.chars().next().map_or(rest.len(), char::len_utf8))
            };
        }

        let end = start.saturating_add(end_rel).min(total);
        if let Some(seg) = text.get(start..end) {
            tiles.push(seg.to_owned());
        }
        if end >= total {
            break;
        }

        let mut next_start = end;
        if ov_tokens > 0
            && let Some(seg) = text.get(start..end)
        {
            let mut back_ctr = TokenCounter::new();
            let mut cand_rel = seg.len();
            for (rel, ch) in seg.char_indices().rev() {
                let ch_end = rel.saturating_add(ch.len_utf8());
                if let Some(ch_str) = seg.get(rel..ch_end) {
                    back_ctr.push_str(ch_str);
                }
                if back_ctr.tokens() >= ov_tokens {
                    cand_rel = rel;
                    break;
                }
            }
            let cand = start.saturating_add(cand_rel);
            if cand > start && cand < end {
                let tail = text.get(cand..end).unwrap_or("");
                let shift = tail
                    .char_indices()
                    .find(|&(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i.saturating_add(c.len_utf8()));
                let snapped = cand.saturating_add(shift);
                next_start = if snapped > start && snapped < end {
                    snapped
                } else {
                    cand
                };
            }
        }
        if next_start <= start {
            next_start = end;
        }
        start = next_start;
    }

    tiles
}
