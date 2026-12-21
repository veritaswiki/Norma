#[path = "entropy_classify.rs"]
mod classify;

pub(crate) use classify::{
    is_camel_case_ident, is_ipv4_or_addr, is_kebab_case, is_prefixed_digest, is_redaction_sentinel,
    is_screaming_snake_case, is_semver, is_unix_path,
};

pub(super) const MIN_ALNUM_LEN: usize = 24;

const SECRET_CONTEXT_KEYWORDS_ASCII: &str = concat!(
    "secret|token|password|passwd|pwd|api_key|api-key|apikey|api_secret|api-secret|",
    "secret_key|secret-key|private_key|private-key|privkey|private|access_key|access-key|",
    "accesskey|signing_key|signing-key|master_key|master-key|encryption_key|encryption-key|",
    "auth_key|auth-key|auth_token|auth-token|client_key|client-key|session_key|session-key|",
    "ssh_key|ssh-key|gpg_key|gpg-key|credential|bearer|authorization|hmac|webhook|oauth|jwt|cookie"
);
const SECRET_CONTEXT_KEYWORDS_CJK: &str = "密钥|秘钥|密码|口令|令牌|私钥|凭证";
const BENIGN_HEX_PRECEDING_LABELS: &str = concat!(
    "commit|sha|sha1|sha256|sha512|blake3|b3|md5|hash|digest|checksum|slot_key|body_hash|",
    "event_hash|prefix_hash|prev_hash|blob_id|atom_id|etag|rev|tree|parent|git"
);
const KNOWN_SECRET_PREFIXES: &str = concat!(
    "AKIA|ASIA|ABIA|ACCA|AIza|LTAI|AKID|ghp_|gho_|ghu_|ghs_|ghr_|github_pat_|",
    "glpat-|gloas-|glrt-|gldt-|sk-|sk_live_|sk_test_|pk_live_|pk_test_|rk_live_|rk_test_|",
    "whsec_|xoxb-|xoxa-|xoxp-|xoxr-|xoxs-|xapp-|hf_|gsk_|xai-|npm_|pypi-|",
    "cfat_|cfut_|cf_|dckr_pat_|sbp_|SG.|eyJ"
);

fn entropy_from_counts(counts: impl Iterator<Item = u32>, total: usize) -> f64 {
    let f = total as f64;
    let h: f64 = counts
        .map(|c| {
            let p = f64::from(c) / f;
            -p * p.log2()
        })
        .sum();
    if total <= 1 || h <= 0.0 { 0.0 } else { h }
}

pub(super) fn shannon_entropy_bytes<const N: usize>(bytes: &[u8], mask: u8) -> f64 {
    let mut counts = [0_u32; N];
    for &b in bytes {
        counts[usize::from(b & mask)] += 1;
    }
    entropy_from_counts(counts.into_iter().filter(|&c| c > 0), bytes.len())
}

pub fn shannon_entropy(s: &str) -> f64 {
    if s.is_ascii() {
        return shannon_entropy_bytes::<128>(s.as_bytes(), 0x7F);
    }
    let (mut keys, mut counts, mut distinct, mut total) = ([u32::MAX; 512], [0_u32; 512], 0, 0);
    for ch in s.chars() {
        let cp = ch as u32;
        let mut idx = (cp.wrapping_mul(2_654_435_761) >> 23) as usize & 511;
        loop {
            if keys[idx] == cp {
                counts[idx] += 1;
                break;
            }
            if keys[idx] == u32::MAX {
                if distinct >= 384 {
                    return shannon_entropy_bytes::<256>(s.as_bytes(), 0xFF);
                }
                keys[idx] = cp;
                counts[idx] = 1;
                distinct += 1;
                break;
            }
            idx = (idx + 1) & 511;
        }
        total += 1;
    }
    entropy_from_counts(counts.into_iter().filter(|&c| c > 0), total)
}

pub fn is_benign_token(s: &str) -> bool {
    s.is_empty()
        || classify::is_redaction_sentinel(s)
        || classify::is_ulid(s)
        || classify::is_uuid(s)
        || s.strip_prefix('v')
            .and_then(|r| r.split_once(':'))
            .is_some_and(|(d, h)| {
                classify::is_digits(d, usize::MAX) && h.len() == 8 && classify::is_hex(h)
            })
        || classify::is_prefixed_digest(s)
        || classify::is_semver(s)
        || classify::is_ipv4_or_addr(s)
        || classify::is_unix_path(s)
        || classify::is_rust_path(s)
        || (!KNOWN_SECRET_PREFIXES.split('|').any(|p| s.starts_with(p))
            && (classify::is_delimited_ident(s, b'_', false, true)
                || classify::is_screaming_snake_case(s)
                || classify::is_kebab_case(s)
                || classify::is_camel_case_ident(s)))
}

pub fn find_high_entropy_spans(input: &str) -> Vec<(usize, usize)> {
    let (mut spans, mut last_end) = (Vec::new(), 0_usize);
    scan_high_entropy_spans(input, &mut |s, e| {
        if s >= last_end {
            spans.push((s, e));
            last_end = e;
        }
        true
    });
    spans
}

pub fn has_high_entropy_spans(input: &str) -> bool {
    let mut found = false;
    scan_high_entropy_spans(input, &mut |_, _| {
        found = true;
        false
    });
    found
}

fn is_coarse_delim(b: u8) -> bool {
    !b.is_ascii() || b.is_ascii_whitespace() || b"\"'`()[]{}<>,;!?&|*\\".contains(&b)
}

fn trim_outer_punct(b: &[u8], mut s: usize, mut e: usize) -> (usize, usize) {
    while s < e
        && b".:=-+".contains(&b[s])
        && !b
            .get(s..e)
            .is_some_and(|r| r.starts_with(b"./") || r.starts_with(b"../"))
    {
        s += 1;
    }
    while e > s && matches!(b[e - 1], b'.' | b':') {
        e -= 1;
    }
    (s, e)
}

fn scan_high_entropy_spans(input: &str, on_span: &mut impl FnMut(usize, usize) -> bool) {
    let (bytes, mut i) = (input.as_bytes(), 0);
    while i < bytes.len() {
        while i < bytes.len() && is_coarse_delim(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_coarse_delim(bytes[i]) {
            i += 1;
        }
        let (ts, te) = trim_outer_punct(bytes, start, i);
        let Some(slice) = (te.saturating_sub(ts) >= MIN_ALNUM_LEN)
            .then(|| input.get(ts..te))
            .flatten()
            .filter(|s| !is_benign_token(s))
        else {
            continue;
        };
        if let Some(pos) = slice.find("://") {
            if pos >= MIN_ALNUM_LEN && !scan_kv_piece(input, ts, ts + pos, on_span) {
                return;
            }
            let mut seg = ts + pos + 3;
            for part in slice.get(pos + 3..).unwrap_or("").split(['/', '@']) {
                let seg_end = seg + part.len();
                if part.len() >= MIN_ALNUM_LEN && !scan_kv_piece(input, seg, seg_end, on_span) {
                    return;
                }
                seg = seg_end + 1;
            }
        } else if !scan_kv_piece(input, ts, te, on_span) {
            return;
        }
    }
}

fn scan_kv_piece(
    input: &str,
    start: usize,
    end: usize,
    on_span: &mut impl FnMut(usize, usize) -> bool,
) -> bool {
    if end - start < MIN_ALNUM_LEN || input.get(start..end).is_none_or(is_benign_token) {
        return true;
    }
    let b = input.as_bytes();
    let mut sub = start;
    for i in start..end {
        let split = (b[i] == b':' && !input.get(sub..end).is_some_and(is_benign_token))
            || (b[i] == b'='
                && !(end - i <= 2
                    && i > sub
                    && b.get(i..end).is_some_and(|t| t.iter().all(|&c| c == b'='))));
        if split {
            if i - sub >= MIN_ALNUM_LEN && !evaluate_candidate(input, sub, i, on_span) {
                return false;
            }
            sub = i + 1;
        }
    }
    end.saturating_sub(sub) < MIN_ALNUM_LEN || evaluate_candidate(input, sub, end, on_span)
}

fn evaluate_candidate(
    input: &str,
    start: usize,
    end: usize,
    on: &mut impl FnMut(usize, usize) -> bool,
) -> bool {
    let (s, e) = trim_outer_punct(input.as_bytes(), start, end);
    let Some(tok) = (e.saturating_sub(s) >= MIN_ALNUM_LEN)
        .then(|| input.get(s..e))
        .flatten()
        .filter(|t| !is_benign_token(t))
    else {
        return true;
    };
    let b = tok.as_bytes();
    let hit = if classify::is_hex(tok) {
        tok.len() >= 32
            && shannon_entropy_bytes::<128>(b, 0x7F) >= 3.6
            && has_secret_keyword_nearby(input, s, e)
    } else {
        b.iter()
            .all(|c| c.is_ascii_alphanumeric() || b"+/=_-".contains(c))
            && shannon_entropy_bytes::<128>(b, 0x7F) >= 4.5
    };
    !hit || on(s, e)
}

fn has_secret_keyword_nearby(input: &str, start: usize, end: usize) -> bool {
    let all = input.as_bytes();
    let pre = all.get(..start).unwrap_or(&[]);
    let end_i = pre
        .iter()
        .rposition(|b| !b" \t=:\"'`([".contains(b))
        .map_or(0, |i| i + 1);
    let head = pre.get(..end_i).unwrap_or(&[]);
    let start_i = head
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    let label = head.get(start_i..).unwrap_or(&[]);
    if !label.is_empty()
        && BENIGN_HEX_PRECEDING_LABELS
            .split('|')
            .any(|b| label.eq_ignore_ascii_case(b.as_bytes()))
    {
        return false;
    }
    let lo = input.floor_char_boundary(start.saturating_sub(32));
    let hi = input.ceil_char_boundary(end.saturating_add(32).min(input.len()));
    let win = [
        all.get(lo..start).unwrap_or(&[]),
        all.get(end..hi).unwrap_or(&[]),
    ];
    [
        (SECRET_CONTEXT_KEYWORDS_ASCII, true),
        (SECRET_CONTEXT_KEYWORDS_CJK, false),
    ]
    .into_iter()
    .any(|(list, ci)| {
        list.split('|').map(str::as_bytes).any(|kw| {
            win.iter().any(|h| {
                h.windows(kw.len()).any(|w| {
                    if ci {
                        w.eq_ignore_ascii_case(kw)
                    } else {
                        w == kw
                    }
                })
            })
        })
    })
}

#[cfg(test)]
#[path = "entropy_test.rs"]
mod entropy_test;

#[cfg(test)]
#[path = "entropy_proptest.rs"]
mod entropy_proptest;
