use super::tech::{
    is_cjk_char, is_tech_span_byte, is_tech_span_char, normalize_fullwidth_char,
    process_tech_span_into,
};
use super::types::{
    CHAR_TRIGRAM_HASH_TAG, NO_PARENT_IDX, QueryAcc, QueryTokenScratch, QueryWorkBufs,
    STACK_EDIT_MAX_LEN, TokenKind, TokenizedTerm, hash_token_u64, with_doc_scratch,
};

#[inline]
fn emit_cjk_ngrams(
    acc: &mut QueryAcc,
    text: &str,
    offsets: &[usize],
    span_id: u32,
    w: usize,
    kind: TokenKind,
    tri: u16,
) {
    let n = offsets.len().saturating_sub(1);
    if n < w {
        return;
    }
    let wt = kind.default_weight_milli();
    for i in 0..=(n - w) {
        if let Some(s) = text.get(offsets[i]..offsets[i + w]) {
            acc.emit(span_id, s, kind, wt, NO_PARENT_IDX, tri);
        }
    }
}

fn process_cjk_offsets_into(acc: &mut QueryAcc, text: &str, offsets: &[usize], span_id: u32) {
    let n = offsets.len().saturating_sub(1);
    if n == 0 {
        return;
    }
    if n == 1 {
        if let Some(s) = text.get(offsets[0]..offsets[1]) {
            let k = if acc.is_query {
                TokenKind::SubToken
            } else {
                TokenKind::CjkUnigram
            };
            acc.emit(
                span_id,
                s,
                TokenKind::CjkUnigram,
                k.default_weight_milli(),
                NO_PARENT_IDX,
                NO_PARENT_IDX,
            );
        }
        return;
    }
    let tri = if acc.is_query && n >= 3 && span_id < 64 {
        u16::try_from(span_id).unwrap_or(NO_PARENT_IDX)
    } else {
        NO_PARENT_IDX
    };
    emit_cjk_ngrams(acc, text, offsets, span_id, 2, TokenKind::CjkBigram, tri);
    emit_cjk_ngrams(acc, text, offsets, span_id, 3, TokenKind::CjkTrigram, tri);
    if !acc.is_query {
        emit_cjk_ngrams(
            acc,
            text,
            offsets,
            span_id,
            1,
            TokenKind::CjkUnigram,
            NO_PARENT_IDX,
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunKind {
    None,
    Tech,
    Cjk,
    Other,
}

fn flush_run(
    kind: RunKind,
    acc: &mut QueryAcc,
    work: &mut QueryWorkBufs,
    text: &str,
    tslice: &mut Option<(usize, usize)>,
    cend: usize,
    sid: &mut u32,
) {
    match kind {
        RunKind::None => return,
        RunKind::Tech => {
            if let Some((s, e)) = tslice.take() {
                if let Some(sl) = text.get(s..e) {
                    process_tech_span_into(acc, &mut work.tech_scratch, *sid, sl);
                }
            } else if !work.tech_buf.is_empty() {
                process_tech_span_into(acc, &mut work.tech_scratch, *sid, work.tech_buf.as_str());
                work.tech_buf.clear();
            } else {
                return;
            }
        }
        RunKind::Cjk => {
            if work.cjk_offsets.is_empty() {
                return;
            }
            work.cjk_offsets.push(cend);
            process_cjk_offsets_into(acc, text, &work.cjk_offsets, *sid);
            work.cjk_offsets.clear();
        }
        RunKind::Other => {
            if work.other_word_buf.is_empty() {
                return;
            }
            work.tech_scratch.lower_buf.clear();
            for ch in work.other_word_buf.chars() {
                work.tech_scratch.lower_buf.extend(ch.to_lowercase());
            }
            acc.emit_default(
                *sid,
                work.tech_scratch.lower_buf.as_str(),
                TokenKind::SubToken,
                NO_PARENT_IDX,
            );
            work.other_word_buf.clear();
        }
    }
    *sid = sid.wrapping_add(1).max(1);
}

fn tokenize_into_scratch(text: &str, is_query: bool, scratch: &mut QueryTokenScratch) {
    scratch.acc.clear(is_query);
    if text.is_empty() {
        return;
    }
    let (acc, work) = (&mut scratch.acc, &mut scratch.work);
    let mut sid: u32 = 1;

    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            while i < bytes.len() && !is_tech_span_byte(bytes[i]) {
                i += 1;
            }
            let s = i;
            while i < bytes.len() && is_tech_span_byte(bytes[i]) {
                i += 1;
            }
            if i > s
                && let Some(span) = text.get(s..i)
            {
                process_tech_span_into(acc, &mut work.tech_scratch, sid, span);
                sid = sid.wrapping_add(1).max(1);
            }
        }
        return;
    }

    work.tech_buf.clear();
    work.cjk_offsets.clear();
    work.other_word_buf.clear();
    let (mut tslice, mut cend, mut cur) = (None::<(usize, usize)>, 0usize, RunKind::None);

    for (bidx, raw) in text.char_indices() {
        let ch = normalize_fullwidth_char(raw);
        acc.had_fullwidth |= ch != raw;
        let next = if is_cjk_char(ch) {
            RunKind::Cjk
        } else if is_tech_span_char(ch) {
            RunKind::Tech
        } else if ch.is_alphanumeric() {
            RunKind::Other
        } else {
            RunKind::None
        };
        if next != cur {
            flush_run(cur, acc, work, text, &mut tslice, cend, &mut sid);
            cur = next;
        }
        match next {
            RunKind::Cjk => {
                work.cjk_offsets.push(bidx);
                cend = bidx + raw.len_utf8();
            }
            RunKind::Tech if raw == ch && work.tech_buf.is_empty() => {
                tslice = Some((tslice.map_or(bidx, |(s, _)| s), bidx + 1));
            }
            RunKind::Tech => {
                if let Some((s, e)) = tslice.take()
                    && let Some(sl) = text.get(s..e)
                {
                    work.tech_buf.push_str(sl);
                }
                work.tech_buf.push(ch);
            }
            RunKind::Other => work.other_word_buf.push(ch),
            RunKind::None => {}
        }
    }
    flush_run(cur, acc, work, text, &mut tslice, cend, &mut sid);
}

fn tokenize_owned(text: &str, is_query: bool) -> Vec<TokenizedTerm> {
    if text.is_empty() {
        return Vec::new();
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(text, is_query, s);
        let arena = s.arena();
        s.terms()
            .iter()
            .map(|t| TokenizedTerm {
                hash: t.hash,
                text: t.text(arena).to_owned(),
                kind: t.kind,
                weight_milli: t.weight_milli,
                tf: t.tf,
            })
            .collect()
    })
}

#[must_use]
pub fn tokenize_document(text: &str) -> Vec<TokenizedTerm> {
    tokenize_owned(text, false)
}
#[must_use]
pub fn tokenize_query(query: &str) -> Vec<TokenizedTerm> {
    tokenize_owned(query, true)
}
pub fn tokenize_query_into(query: &str, scratch: &mut QueryTokenScratch) {
    tokenize_into_scratch(query, true, scratch);
}

pub fn for_each_doc_token_hash<F: FnMut(u64)>(text: &str, mut f: F) {
    if text.is_empty() {
        return;
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(text, false, s);
        for t in s.terms() {
            f(t.hash);
        }
    });
}

pub fn for_each_doc_token_hash_tf<F: FnMut(u64, u16)>(text: &str, mut f: F) {
    if text.is_empty() {
        return;
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(text, false, s);
        for t in s.terms() {
            f(t.hash, t.tf);
        }
    });
}

pub fn for_each_query_token_hash<F: FnMut(u64)>(query: &str, mut f: F) {
    if query.is_empty() {
        return;
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(query, true, s);
        for t in s.terms() {
            f(t.hash);
        }
    });
}

#[must_use]
pub fn extract_char_trigrams(token: &str) -> Vec<u64> {
    let mut out = Vec::with_capacity(token.len());
    for_each_char_trigram(token, |h| out.push(h));
    out
}

pub fn for_each_char_trigram<F: FnMut(u64)>(token: &str, mut f: F) {
    if token.is_empty() {
        return;
    }
    if token.is_ascii() {
        if let Some((&first, rest)) = token.as_bytes().split_first() {
            let (mut p2, mut p1) = (b'^', first.to_ascii_lowercase());
            for &rb in rest {
                let b = rb.to_ascii_lowercase();
                f(hash_token_u64(CHAR_TRIGRAM_HASH_TAG, &[p2, p1, b]));
                (p2, p1) = (p1, b);
            }
            f(hash_token_u64(CHAR_TRIGRAM_HASH_TAG, &[p2, p1, b'$']));
        }
        return;
    }
    let mut buf = [0u8; 12];
    let mut emit = |a: (&[u8], usize), b: (&[u8], usize), c: (&[u8], usize)| {
        let len_ab = a.1 + b.1;
        let total = len_ab + c.1;
        if let Some(d0) = buf.get_mut(..a.1) {
            d0.copy_from_slice(a.0);
        }
        if let Some(d1) = buf.get_mut(a.1..len_ab) {
            d1.copy_from_slice(b.0);
        }
        if let Some(d2) = buf.get_mut(len_ab..total) {
            d2.copy_from_slice(c.0);
        }
        if let Some(tri) = buf.get(..total) {
            f(hash_token_u64(CHAR_TRIGRAM_HASH_TAG, tri));
        }
    };
    let mut p2_buf = [b'^', 0, 0, 0];
    let mut p2_len = 1usize;
    let mut p1_buf = [0u8; 4];
    let mut p1_len = 0usize;
    let mut cur_buf = [0u8; 4];
    for raw in token.chars() {
        for ch in normalize_fullwidth_char(raw).to_lowercase() {
            let cur_len = ch.encode_utf8(&mut cur_buf).len();
            if p1_len > 0 {
                emit(
                    (p2_buf.get(..p2_len).unwrap_or_default(), p2_len),
                    (p1_buf.get(..p1_len).unwrap_or_default(), p1_len),
                    (cur_buf.get(..cur_len).unwrap_or_default(), cur_len),
                );
                p2_buf = p1_buf;
                p2_len = p1_len;
            }
            p1_buf = cur_buf;
            p1_len = cur_len;
        }
    }
    if p1_len > 0 {
        let end_buf = *b"$";
        emit(
            (p2_buf.get(..p2_len).unwrap_or_default(), p2_len),
            (p1_buf.get(..p1_len).unwrap_or_default(), p1_len),
            (&end_buf, 1),
        );
    }
}

pub fn for_each_embed_feature<F: FnMut(u64, f32)>(text: &str, mut f: F) {
    if text.is_empty() {
        return;
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(text, false, s);
        let arena = s.arena();
        for term in s.terms() {
            f(term.hash, f32::from(term.weight_milli) / 1000.0);
            if matches!(
                term.kind,
                TokenKind::SubToken | TokenKind::SepFolded | TokenKind::ExactCompound
            ) {
                let t = term.text(arena);
                if t.is_ascii() && (3..=32).contains(&t.len()) {
                    for_each_char_trigram(t, |h| f(h, 0.55));
                }
            }
        }
    });
}

#[must_use]
pub fn damerau_levenshtein_within(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    if a == b {
        return Some(0);
    }
    if max_dist == 0 {
        return None;
    }
    if a.is_ascii() && b.is_ascii() {
        return damerau_slice_within(a.as_bytes(), b.as_bytes(), max_dist);
    }
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    damerau_slice_within(&ca, &cb, max_dist)
}

#[inline]
#[must_use]
pub fn is_within_edit_distance_1(a: &str, b: &str) -> bool {
    damerau_levenshtein_within(a, b, 1).is_some()
}

fn damerau_dp<T: PartialEq>(
    a: &[T],
    b: &[T],
    max_dist: usize,
    p2: &mut [usize],
    p1: &mut [usize],
    cur: &mut [usize],
) -> Option<usize> {
    let (m, n, inf) = (a.len(), b.len(), max_dist + 1);
    for (j, slot) in p1.iter_mut().enumerate().take(n + 1) {
        *slot = j;
    }
    for i in 1..=m {
        cur[0] = i;
        let mut row_min = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (p1[j] + 1).min(cur[j - 1] + 1).min(p1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(p2[j - 2] + 1);
            }
            cur[j] = best.min(inf);
            row_min = row_min.min(cur[j]);
        }
        if row_min > max_dist {
            return None;
        }
        p2.copy_from_slice(p1);
        p1.copy_from_slice(cur);
    }
    (p1[n] <= max_dist).then_some(p1[n])
}

fn damerau_slice_within<T: PartialEq>(a: &[T], b: &[T], max_dist: usize) -> Option<usize> {
    let (m, n) = (a.len(), b.len());
    if m.abs_diff(n) > max_dist {
        return None;
    }
    if max_dist == 1 {
        let mut i = 0;
        while i < m.min(n) && a[i] == b[i] {
            i += 1;
        }
        if i == m.min(n) {
            return Some(m.abs_diff(n));
        }
        let ok = if m == n {
            a.get(i + 1..) == b.get(i + 1..)
                || (i + 1 < m
                    && a.get(i) == b.get(i + 1)
                    && a.get(i + 1) == b.get(i)
                    && a.get(i + 2..) == b.get(i + 2..))
        } else if m + 1 == n {
            a.get(i..) == b.get(i + 1..)
        } else {
            a.get(i + 1..) == b.get(i..)
        };
        return ok.then_some(1);
    }
    let stride = n + 1;
    if m <= STACK_EDIT_MAX_LEN && n <= STACK_EDIT_MAX_LEN {
        let (mut p2, mut p1, mut cur) = (
            [0; STACK_EDIT_MAX_LEN + 1],
            [0; STACK_EDIT_MAX_LEN + 1],
            [0; STACK_EDIT_MAX_LEN + 1],
        );
        damerau_dp(
            a,
            b,
            max_dist,
            p2.get_mut(..stride)?,
            p1.get_mut(..stride)?,
            cur.get_mut(..stride)?,
        )
    } else {
        let (mut p2, mut p1, mut cur) = (vec![0; stride], vec![0; stride], vec![0; stride]);
        damerau_dp(a, b, max_dist, &mut p2, &mut p1, &mut cur)
    }
}

#[must_use]
pub fn fts_index_text(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(text, false, s);
        let (terms, arena, skip) = (s.terms(), s.arena(), s.acc.has_cjk_bigram);
        let mut out = String::with_capacity(
            text.len()
                .saturating_add(arena.len())
                .saturating_add(terms.len())
                .max(64),
        );
        if !s.acc.had_fullwidth {
            out.push_str(text);
        } else {
            out.extend(text.chars().map(normalize_fullwidth_char));
        }
        for t in terms {
            if !(skip && t.kind == TokenKind::CjkUnigram) {
                out.push(' ');
                out.push_str(t.text(arena));
            }
        }
        out
    })
}

#[must_use]
pub fn fts_query_terms(query: &str) -> Vec<String> {
    if query.is_empty() {
        return Vec::new();
    }
    with_doc_scratch(|s| {
        tokenize_into_scratch(query, true, s);
        let arena = s.arena();
        s.terms().iter().map(|t| t.text(arena).to_owned()).collect()
    })
}
