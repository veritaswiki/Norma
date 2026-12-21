use std::collections::BTreeSet;

use norma_core::Redactor;

use super::types::collapse_whitespace;

#[path = "extract_budget.rs"]
mod extract_budget;
#[cfg(test)]
#[path = "extract_test.rs"]
mod extract_test;

#[cfg(test)]
pub(super) use extract_budget::measure_kind_tokens;
pub use extract_budget::{build_blob_hint, fit_atom_kind_to_budget};
pub(super) use extract_budget::{ensure_non_empty, trim_field};

const TRIM_CHARS: &[char] = &[
    '"', '\'', '`', '(', ')', '[', ']', '{', '}', ',', ';', '<', '>', '*',
];

fn is_sentinel(raw: &str, clean: &str) -> bool {
    raw.contains("[REDACTED:") || clean.starts_with("REDACTED:") || clean.contains("[REDACTED:")
}

fn clean_token(raw: &str) -> Option<&str> {
    let tok = raw.trim_matches(TRIM_CHARS).trim_end_matches('.');
    (!is_sentinel(raw, tok)).then_some(tok)
}

pub(super) fn strip_line_prefix(line: &str) -> &str {
    line.trim()
        .trim_start_matches(['-', '*', '•', '#', '>', ' '])
}

pub(super) fn literal_entropy_score(tok: &str) -> u16 {
    if !(3..=96).contains(&tok.len()) || tok.starts_with("http://") || tok.starts_with("https://") {
        return 0;
    }
    if looks_like_ip(tok) {
        return 90;
    }
    let b = tok.as_bytes();
    if (tok.starts_with('/') || tok.starts_with("~/"))
        && b.iter().filter(|&&c| c == b'/').count() >= 2
    {
        return 85;
    }
    let (mut u, mut l, mut d, mut s) = (0u16, 0u16, 0u16, 0u16);
    for &c in b {
        match c {
            b'A'..=b'Z' => u += 1,
            b'a'..=b'z' => l += 1,
            b'0'..=b'9' => d += 1,
            b'-' | b'_' | b':' | b'/' | b'.' => s += 1,
            _ => {}
        }
    }
    let a = u + l;
    if a > 0 && (d > 0 || s > 0) && a + d >= 4 {
        65 + u16::from(d > 0) * 15 + u16::from(s > 0) * 10
    } else if d >= 3
        && s >= 1
        && b.iter()
            .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-' | b':' | b'/' | b'%'))
    {
        75
    } else if u >= 2 && l >= 2 && a + d >= 6 && b.iter().all(u8::is_ascii_alphanumeric) {
        60
    } else {
        0
    }
}

pub(super) fn collect_scored_literals(
    text: &str,
    pool: &mut Vec<(u16, usize, String)>,
    seen: &mut BTreeSet<String>,
    order_base: usize,
    max_take: usize,
) {
    let mut taken = 0usize;
    for (idx, raw) in text.split_whitespace().enumerate() {
        if taken >= max_take {
            break;
        }
        let Some(tok) = clean_token(raw) else {
            continue;
        };
        let sc = literal_entropy_score(tok);
        if sc > 0 && seen.insert(tok.to_string()) {
            pool.push((sc, order_base.saturating_add(idx), tok.into()));
            taken += 1;
        }
    }
}

pub(super) fn select_top_literals(
    mut pool: Vec<(u16, usize, String)>,
    limit: usize,
) -> Vec<String> {
    if limit == 0 || pool.is_empty() {
        return Vec::new();
    }
    if pool.len() > limit {
        if let Some(tail) = pool.get_mut(2.min(limit)..) {
            tail.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        }
        pool.truncate(limit);
    }
    pool.into_iter().map(|(_, _, s)| s).collect()
}

#[must_use]
pub fn extract_technical_literals(text: &str, limit: usize) -> Vec<String> {
    extract_technical_literals_sanitized(Redactor::global().redact_cow(text).as_ref(), limit)
}

pub(super) fn extract_technical_literals_sanitized(text: &str, limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let (mut pool, mut seen) = (Vec::new(), BTreeSet::new());
    collect_scored_literals(
        text,
        &mut pool,
        &mut seen,
        0,
        limit.saturating_mul(6).max(24),
    );
    select_top_literals(pool, limit)
}

pub(super) fn score_kernel_line(line: &str, is_assistant: bool) -> u32 {
    if !(16..=240).contains(&line.len()) {
        return 0;
    }
    let (mut lits, mut lit_score, mut d_runs) = (0u32, 0u32, 0u32);
    for tok in line.split_whitespace().filter_map(clean_token) {
        let sc = u32::from(literal_entropy_score(tok));
        if sc > 0 && lits < 4 {
            lits += 1;
            lit_score = lit_score.saturating_add(sc / 4);
        }
        if tok.bytes().any(|b| b.is_ascii_digit()) {
            d_runs = d_runs.saturating_add(1);
        }
    }
    let policy = is_prohibition_line(line) || is_requirement_line(line);
    let structured = ["=>", "->", ": ", "："].iter().any(|m| line.contains(m))
        || (line.contains('=') && !line.contains("=="));
    if lits == 0 && !policy && d_runs == 0 {
        return 0;
    }
    lit_score
        + d_runs.min(3) * 12
        + u32::from(policy) * 35
        + u32::from(structured) * 20
        + u32::from(is_assistant) * 15
}

fn looks_like_ip(tok: &str) -> bool {
    let h = tok.split(':').next().unwrap_or(tok);
    h.split('.').count() == 4
        && h.split('.').all(|p| {
            (1..=3).contains(&p.len())
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u8>().is_ok()
        })
}

pub(super) fn has_kw(line: &str, ascii: &str, raw: &str, upper: bool) -> bool {
    let f = if upper {
        line.to_ascii_uppercase()
    } else {
        line.to_ascii_lowercase()
    };
    ascii.split('|').any(|k| f.contains(k)) || raw.split('|').any(|k| line.contains(k))
}

pub(super) fn is_prohibition_line(line: &str) -> bool {
    has_kw(
        line,
        "NEVER |DO NOT |DON'T |MUST NOT |FORBID|PROHIBIT|RETIRED|DEPRECATED",
        "严禁|禁止|切勿|不得|停用|作废|不要",
        true,
    )
}

pub(super) fn is_requirement_line(line: &str) -> bool {
    has_kw(
        line,
        "MUST |ALWAYS |REQUIRED|INVARIANT",
        "必须|务必|始终|一律|优先",
        true,
    )
}

pub(super) fn split_prohibition_and_redirect(line: &str) -> (String, String) {
    let c = collapse_whitespace(line);
    const M: &str = "=> USE|=> use|-> USE|instead use|Instead use|use |Use |prefer |Prefer |改用|改为|应使用|仅限|请用|替换为|替代为|优先使用|优先";
    M.split('|')
        .find_map(|m| {
            let pos = c.find(m)?;
            let l = c
                .get(..pos)?
                .trim_end_matches([' ', ';', ',', '；', '，', '。', ':', '：', '-', '>']);
            let r = c.get(pos..)?.trim();
            (!l.is_empty() && r.len() >= 3).then(|| (l.into(), r.into()))
        })
        .unwrap_or_else(|| (c, "follow active verified canonical policy".into()))
}

pub(super) fn extract_alias_pairs(text: &str, max_pairs: usize) -> Vec<(String, String)> {
    let (mut pairs, mut seen) = (Vec::new(), BTreeSet::new());
    for raw_line in text.lines() {
        if pairs.len() >= max_pairs {
            break;
        }
        let line = raw_line.trim();
        let ctx = line.contains("别名")
            || line.contains("简称")
            || line.to_ascii_lowercase().contains("alias")
            || (line.contains('`') && line.contains(" = "));
        if line.is_empty() || line.len() > 260 || !ctx {
            continue;
        }
        let body = line
            .split_once('：')
            .map(|(_, r)| r)
            .or_else(|| {
                line.split_once(':')
                    .and_then(|(_, r)| (r.contains('=') || r.contains("->")).then_some(r))
            })
            .unwrap_or(line);
        for seg in body.split(['，', ',', '；', ';']) {
            if pairs.len() >= max_pairs {
                break;
            }
            let sc = seg.trim().trim_end_matches(['。', '.']);
            if ["&&", "||", "<=", ">=", "!=", "==", "--", "://", "[", "]"]
                .iter()
                .any(|b| sc.contains(b))
            {
                continue;
            }
            let Some((l, r)) = sc
                .split_once("=>")
                .or_else(|| sc.split_once("->"))
                .or_else(|| sc.split_once('='))
            else {
                continue;
            };
            let lhs = collapse_whitespace(l.trim_matches(['`', '"', '\'', '*', '-', ' ']));
            let rhs = collapse_whitespace(r.trim_matches(['`', '"', '\'', '*', ' ', '。', '.']));
            let env = lhs.len() >= 5
                && lhs.contains('_')
                && lhs
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            let bad = lhs.is_empty()
                || rhs.is_empty()
                || lhs.len() > 48
                || rhs.len() > 64
                || env
                || lhs.split_whitespace().count() > 5
                || rhs.split_whitespace().count() > 5
                || lhs.eq_ignore_ascii_case(&rhs)
                || lhs.contains("[REDACTED:")
                || rhs.contains("[REDACTED:");
            if !bad && seen.insert(format!("{}->{}", lhs.to_lowercase(), rhs.to_lowercase())) {
                pairs.push((lhs, rhs));
            }
        }
    }
    pairs
}
