use norma_core::compiler::{emit_wire_blocks, measure_wire_envelope};
use norma_core::{CompiledContext, MAX_COMPILE_BYTES, TokenCounter};

fn protected_delta(delta: &str) -> bool {
    ["[!CONFLICT ", "[!INCOMPLETE]", " !FORBID]", " !REQUIRE]"]
        .iter()
        .any(|tag| delta.contains(tag))
}

pub(super) fn rewrite_delta_block_budgeted(
    compiled: &mut CompiledContext,
    extra_lines: &[String],
    primary_replace: bool,
    budget_tokens: u32,
) {
    let protected = protected_delta(&compiled.delta_block);
    if protected && primary_replace {
        return;
    }
    let mut kept_extra: Vec<(String, TokenCounter)> = extra_lines
        .iter()
        .map(|l| (l.clone(), TokenCounter::of(l)))
        .collect();
    let mut kept_body: Vec<(String, TokenCounter)> = if primary_replace {
        Vec::new()
    } else {
        compiled
            .delta_block
            .lines()
            .filter(|l| *l != "[SCOPED_DELTA]" && *l != "[/SCOPED_DELTA]")
            .map(|l| {
                let owned = l.to_owned();
                let ctr = TokenCounter::of(&owned);
                (owned, ctr)
            })
            .collect()
    };

    let handle_lines: Vec<(&str, TokenCounter)> = compiled
        .handles_block
        .lines()
        .filter(|l| *l != "[LAZY_HANDLES]" && *l != "[/LAZY_HANDLES]")
        .map(|l| (l, TokenCounter::of(l)))
        .collect();
    let prefix_counter = TokenCounter::of(&compiled.prefix_block);

    let (tokens_used, total_bytes) = loop {
        let (tok, bytes) = measure_wire_envelope(
            &compiled.prefix_hash,
            compiled.epoch_num,
            compiled.snapshot_seq,
            budget_tokens,
            prefix_counter,
            handle_lines.iter().map(|(_, c)| *c),
            kept_extra
                .iter()
                .map(|(_, c)| *c)
                .chain(kept_body.iter().map(|(_, c)| *c)),
        );
        if tok <= budget_tokens && bytes <= MAX_COMPILE_BYTES {
            break (tok, bytes);
        }
        if !protected && kept_body.len() > 1 {
            kept_body.pop();
            continue;
        }
        if !kept_extra.is_empty() {
            kept_extra.pop();
            continue;
        }
        if !kept_body.is_empty() {
            kept_body.pop();
            continue;
        }
        break (tok, bytes);
    };

    if tokens_used > budget_tokens || total_bytes > MAX_COMPILE_BYTES {
        return;
    }

    if primary_replace {
        compiled.delta_exposed.clear();
    } else if !protected && kept_body.len() < compiled.delta_exposed.len() {
        compiled.delta_exposed.truncate(kept_body.len());
    }

    let (_, new_delta, new_full) = emit_wire_blocks(
        &compiled.prefix_hash,
        compiled.epoch_num,
        compiled.snapshot_seq,
        tokens_used,
        budget_tokens,
        total_bytes,
        &compiled.prefix_block,
        handle_lines.iter().map(|(l, _)| *l),
        kept_extra
            .iter()
            .map(|(l, _)| l.as_str())
            .chain(kept_body.iter().map(|(l, _)| l.as_str())),
    );
    compiled.delta_block = new_delta;
    compiled.full_text = new_full;
    compiled.tokens_used = tokens_used;
}

pub(super) fn append_delta_tail_budgeted(
    compiled: &mut CompiledContext,
    tail_lines: &[String],
    budget_tokens: u32,
) {
    if tail_lines.is_empty() {
        return;
    }
    let protected = protected_delta(&compiled.delta_block);
    let mut kept_tail: Vec<(String, TokenCounter)> = tail_lines
        .iter()
        .map(|l| (l.clone(), TokenCounter::of(l)))
        .collect();
    let mut kept_body: Vec<(String, TokenCounter)> = compiled
        .delta_block
        .lines()
        .filter(|l| *l != "[SCOPED_DELTA]" && *l != "[/SCOPED_DELTA]")
        .map(|l| {
            let owned = l.to_owned();
            let ctr = TokenCounter::of(&owned);
            (owned, ctr)
        })
        .collect();
    let handle_lines: Vec<(&str, TokenCounter)> = compiled
        .handles_block
        .lines()
        .filter(|l| *l != "[LAZY_HANDLES]" && *l != "[/LAZY_HANDLES]")
        .map(|l| (l, TokenCounter::of(l)))
        .collect();
    let prefix_counter = TokenCounter::of(&compiled.prefix_block);

    let (tokens_used, total_bytes) = loop {
        let (tok, bytes) = measure_wire_envelope(
            &compiled.prefix_hash,
            compiled.epoch_num,
            compiled.snapshot_seq,
            budget_tokens,
            prefix_counter,
            handle_lines.iter().map(|(_, c)| *c),
            kept_body
                .iter()
                .map(|(_, c)| *c)
                .chain(kept_tail.iter().map(|(_, c)| *c)),
        );
        if tok <= budget_tokens && bytes <= MAX_COMPILE_BYTES {
            break (tok, bytes);
        }
        if let Some(pos) = kept_tail
            .iter()
            .rposition(|(l, _)| l.starts_with("[!DECISION2_"))
        {
            kept_tail.remove(pos);
            continue;
        }
        if !protected && kept_body.len() > 1 {
            kept_body.pop();
            continue;
        }
        if !kept_tail.is_empty() {
            kept_tail.pop();
            continue;
        }
        if !kept_body.is_empty() {
            kept_body.pop();
            continue;
        }
        break (tok, bytes);
    };

    if tokens_used > budget_tokens || total_bytes > MAX_COMPILE_BYTES {
        return;
    }
    if !protected && kept_body.len() < compiled.delta_exposed.len() {
        compiled.delta_exposed.truncate(kept_body.len());
    }

    let (_, new_delta, new_full) = emit_wire_blocks(
        &compiled.prefix_hash,
        compiled.epoch_num,
        compiled.snapshot_seq,
        tokens_used,
        budget_tokens,
        total_bytes,
        &compiled.prefix_block,
        handle_lines.iter().map(|(l, _)| *l),
        kept_body
            .iter()
            .map(|(l, _)| l.as_str())
            .chain(kept_tail.iter().map(|(l, _)| l.as_str())),
    );
    compiled.delta_block = new_delta;
    compiled.full_text = new_full;
    compiled.tokens_used = tokens_used;
}

pub(super) fn month_part_cue(y: i32, m: u8, d: u8) -> String {
    let part = match d {
        1..=10 => "early",
        11..=20 => "mid",
        _ => "late",
    };
    let mon = match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    };
    format!("{part}-{mon} {y:04}")
}

fn find_next_date_tag(s: &str) -> Option<usize> {
    match (s.find("[RESOLVED_DATE:"), s.find("[date:")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(super) fn extract_resolved_date_tags(text: &str) -> (String, String) {
    let mut body = String::with_capacity(text.len());
    let mut tags = String::new();
    let mut cursor = 0usize;
    while let Some(rel_pos) = text.get(cursor..).and_then(find_next_date_tag) {
        let start = cursor.saturating_add(rel_pos);
        if let Some(before) = text.get(cursor..start) {
            body.push_str(before);
        }
        if let Some(rel_end) = text.get(start..).and_then(|s| s.find(']')) {
            let end = start.saturating_add(rel_end).saturating_add(1);
            if let Some(tag) = text.get(start..end) {
                if !tags.is_empty() {
                    tags.push(' ');
                }
                tags.push_str(tag);
            }
            cursor = end;
        } else {
            if let Some(rem) = text.get(start..) {
                body.push_str(rem);
            }
            cursor = text.len();
            break;
        }
    }
    if cursor < text.len()
        && let Some(rem) = text.get(cursor..)
    {
        body.push_str(rem);
    }
    (body.trim().to_owned(), tags)
}
