use crate::entropy::{
    is_benign_token, is_camel_case_ident, is_ipv4_or_addr, is_kebab_case, is_prefixed_digest,
    is_redaction_sentinel, is_screaming_snake_case, is_semver, is_unix_path, shannon_entropy,
};

use super::rules::SpanMatch;

#[inline]
pub(super) fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix.as_bytes()))
}

#[inline]
pub(super) fn ends_with_ci(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()
            .get(s.len().saturating_sub(suffix.len())..)
            .is_some_and(|p| p.eq_ignore_ascii_case(suffix.as_bytes()))
}

#[inline]
fn contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
pub(super) fn has_trailing_token_boundary(bytes: &[u8], end: usize) -> bool {
    bytes
        .get(end)
        .is_none_or(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

#[inline]
pub(super) fn has_mixed_secret_chars(s: &str) -> bool {
    let b = s.as_bytes();
    b.iter().any(u8::is_ascii_digit)
        || (b.iter().any(u8::is_ascii_uppercase) && b.iter().any(u8::is_ascii_lowercase))
}

#[inline]
pub(super) fn has_short_secret_complexity(val: &str) -> bool {
    let b = val.as_bytes();
    let d = b.iter().any(u8::is_ascii_digit);
    let u = b.iter().any(u8::is_ascii_uppercase);
    let l = b.iter().any(u8::is_ascii_lowercase);
    let s = b.iter().any(|c| !c.is_ascii_alphanumeric());
    (d && (u || l)) || (u && l && s)
}

pub(super) fn is_standalone_bearer_secret(tok: &str) -> bool {
    if tok.len() < 12
        || tok.starts_with("[REDACTED:")
        || is_benign_token(tok)
        || is_explicit_placeholder(tok)
    {
        return false;
    }
    let bytes = tok.as_bytes();
    if bytes.iter().all(u8::is_ascii_alphabetic) {
        let upper = bytes.iter().filter(|b| b.is_ascii_uppercase()).count();
        if upper <= 1 || upper == bytes.len() || is_camel_case_ident(tok) {
            return false;
        }
        return shannon_entropy(tok) >= 3.8;
    }
    has_mixed_secret_chars(tok)
        || (bytes
            .iter()
            .any(|b| matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'='))
            && shannon_entropy(tok) >= 3.4)
}

pub(super) fn is_valid_basic_auth_base64(b64: &str) -> bool {
    let bytes = b64.as_bytes();
    if bytes.len() < 12 || !bytes.len().is_multiple_of(4) {
        return false;
    }
    let b64_val = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut total = 0_usize;
    let mut colon: Option<usize> = None;
    let mut push = |out: u8| -> bool {
        if !(0x20..=0x7E).contains(&out) {
            return false;
        }
        if out == b':' && colon.is_none() {
            colon = Some(total);
        }
        total += 1;
        true
    };
    let n_chunks = bytes.len() / 4;
    for (ci, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = ci + 1 == n_chunks;
        let (Some(v0), Some(v1)) = (b64_val(chunk[0]), b64_val(chunk[1])) else {
            return false;
        };
        if !push((v0 << 2) | (v1 >> 4)) {
            return false;
        }
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return false;
            }
            continue;
        }
        let Some(v2) = b64_val(chunk[2]) else {
            return false;
        };
        if !push(((v1 & 0x0F) << 4) | (v2 >> 2)) {
            return false;
        }
        if chunk[3] == b'=' {
            if !is_last {
                return false;
            }
            continue;
        }
        let Some(v3) = b64_val(chunk[3]) else {
            return false;
        };
        if !push(((v2 & 0x03) << 6) | v3) {
            return false;
        }
    }
    colon.is_some_and(|pos| pos > 0 && pos + 1 < total)
}

pub(super) fn collect_cookie_secret_spans(
    header_val: &str,
    base_offset: usize,
    priority: u8,
    rule_id: &'static str,
    out: &mut Vec<SpanMatch>,
) {
    const ATTRS: &str = "path domain expires max-age samesite priority partitioned httponly secure";
    let mut seg_start = 0_usize;
    for seg in header_val.split(';') {
        if let Some(eq_rel) = seg.find('=') {
            let name = seg.get(..eq_rel).unwrap_or_default().trim();
            let raw_val = seg.get(eq_rel + 1..).unwrap_or_default();
            let trimmed = raw_val.trim();
            let is_attr = ATTRS.split(' ').any(|a| name.eq_ignore_ascii_case(a));
            if !name.is_empty()
                && !is_attr
                && trimmed.len() >= 8
                && is_redactable_kv_value(trimmed, true)
            {
                let lead = raw_val.len() - raw_val.trim_start().len();
                let start = base_offset + seg_start + eq_rel + 1 + lead;
                out.push(SpanMatch {
                    start,
                    end: start + trimmed.len(),
                    priority,
                    rule_id,
                });
            }
        }
        seg_start = seg_start.saturating_add(seg.len() + 1);
    }
}

pub(super) fn is_benign_kv_key(key: &str) -> bool {
    const KEYS: &str = "eos_token eos-token bos_token bos-token pad_token pad-token unk_token unk-token cls_token cls-token sep_token sep-token mask_token mask-token stop_token stop-token special_token special-token page_token page-token next_token next-token prev_token prev-token cursor_token cursor-token continuation_token continuation-token cancel_token cancel-token cancellation_token cancellation-token input_token input-token output_token output-token prompt_token prompt-token completion_token completion-token cached_token cached-token context_token context-token token_type max_token min_token budget_token";
    KEYS.split(' ')
        .any(|b| key.eq_ignore_ascii_case(b) || ends_with_ci(key, b))
}

pub(super) fn starts_with_english_kv_assignment(val: &str) -> bool {
    let Some(sep) = val.find(['=', ':']) else {
        return false;
    };
    let lhs = val.get(..sep).unwrap_or_default();
    if lhs.is_empty() || lhs.len() > 32 {
        return false;
    }
    const KWS: &str = "password passwd pwd passphrase secret token apikey api_key api-key access_key access-key private_key private-key secret_key secret-key signing_key signing-key master_key master-key encryption_key encryption-key authorization cookie";
    KWS.split(' ')
        .any(|kw| lhs.eq_ignore_ascii_case(kw) || ends_with_ci(lhs, kw))
}

pub(super) fn is_followed_by_kv_sep(bytes: &[u8], mut pos: usize) -> bool {
    let mut p = pos;
    while bytes.get(p) == Some(&b'\\') {
        p += 1;
    }
    if bytes.get(p).is_some_and(|&b| matches!(b, b'"' | b'\'')) {
        pos = p + 1;
    }
    while bytes.get(pos).is_some_and(|&b| matches!(b, b' ' | b'\t')) {
        pos += 1;
    }
    bytes.get(pos).is_some_and(|&b| matches!(b, b':' | b'='))
        || bytes
            .get(pos..)
            .is_some_and(|b| b.starts_with("：".as_bytes()))
}

pub(super) fn is_redactable_kv_value(val: &str, has_sep: bool) -> bool {
    if is_benign_kv_value(val) {
        return false;
    }
    if has_sep {
        return val.len() >= 8 || (val.len() >= 6 && has_short_secret_complexity(val));
    }
    let bytes = val.as_bytes();
    if val.len() < 8
        || bytes.iter().all(u8::is_ascii_alphabetic)
        || bytes.iter().all(u8::is_ascii_digit)
        || ((is_kebab_case(val) || is_camel_case_ident(val))
            && !bytes.iter().any(u8::is_ascii_digit))
    {
        return false;
    }
    has_short_secret_complexity(val) || shannon_entropy(val) >= 3.8
}

fn is_benign_kv_value(val: &str) -> bool {
    const WORDS: &str = "true false null none empty undefined string boolean number integer object default required optional disabled enabled readonly anonymous localhost plaintext encrypted inherited standard automatic external internal temporary permanent provided generated configured keychain keyring environment bearer basic manual public private strict normal legacy custom";
    let bytes = val.as_bytes();
    val.is_empty()
        || val.starts_with("[REDACTED:")
        || is_redaction_sentinel(val)
        || val.starts_with(['$', '<'])
        || val.starts_with("{{")
        || val.starts_with("%{")
        || starts_with_ci(val, "env:")
        || starts_with_ci(val, "vault:")
        || starts_with_ci(val, "op://")
        || val.contains("::")
        || bytes
            .first()
            .is_some_and(|&f| bytes.iter().all(|&b| b == f))
        || is_unix_path(val)
        || is_prefixed_digest(val)
        || is_semver(val)
        || is_ipv4_or_addr(val)
        || val.strip_prefix("--").is_some_and(|f| {
            !f.is_empty()
                && f.bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'-' || b == b'_')
        })
        || is_explicit_placeholder(val)
        || WORDS.split(' ').any(|w| val.eq_ignore_ascii_case(w))
        || (is_screaming_snake_case(val) && !bytes.iter().any(u8::is_ascii_digit))
}

pub(super) fn is_explicit_placeholder(val: &str) -> bool {
    const EXACT: &str = "redacted <redacted> example placeholder changeme change_me change-me replace_me replace-me your_api_key your-api-key your_secret your-secret your_secret_key your-secret-key your_token your-token your_password your-password dummy fake todo tbd not_set unset secret password token apikey api_key";
    const PREFIXES: &str = "your_ your- change_me change-me replace_me replace-me placeholder example_ example- dummy_ dummy- fake_ fake- sample_ sample- test_only_ <";
    const SUBS: &str = "placeholder changeme change_me change-me your_api_key your-api-key";
    EXACT.split(' ').any(|p| val.eq_ignore_ascii_case(p))
        || PREFIXES.split(' ').any(|p| starts_with_ci(val, p))
        || SUBS
            .split(' ')
            .any(|s| contains_ci(val.as_bytes(), s.as_bytes()))
        || val
            .strip_prefix("[REDACTED:")
            .and_then(|r| r.strip_suffix(']'))
            .is_some_and(|in_s| {
                !in_s.is_empty()
                    && in_s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
}

pub(super) fn is_benign_tech_term(val: &str) -> bool {
    const TERMS: &str = "ed25519 x25519 aes-128 aes-256 aes-256-gcm aes-128-gcm chacha20 chacha20-poly1305 sha-256 sha-512 blake3 rsa-2048 rsa-4096 ecdsa-p256 ecdsa-p384 pbkdf2 argon2id scrypt bcrypt oauth2 openssh postgresql";
    TERMS.split(' ').any(|t| val.eq_ignore_ascii_case(t))
}

pub(super) fn is_valid_payment_card(all: &[u8], start: usize, end: usize) -> bool {
    let adj_digit = |sep_i: usize, dig_i: usize| {
        all.get(sep_i).is_some_and(|&b| matches!(b, b'-' | b'.'))
            && all.get(dig_i).is_some_and(u8::is_ascii_digit)
    };
    if (start >= 2 && adj_digit(start - 1, start - 2)) || adj_digit(end, end + 1) {
        return false;
    }
    let (mut digits, mut len, mut sep) = ([0_u8; 19], 0_usize, None::<u8>);
    for &b in all.get(start..end).unwrap_or_default() {
        if b.is_ascii_digit() {
            if len >= 19 {
                return false;
            }
            digits[len] = b - b'0';
            len += 1;
        } else if matches!(b, b'-' | b' ') && sep.replace(b).is_none_or(|p| p == b) {
        } else {
            return false;
        }
    }
    let Some(sl) = digits.get(..len).filter(|s| (13..=19).contains(&s.len())) else {
        return false;
    };
    if sl.iter().all(|&d| d == sl[0]) || (sep.is_none() && sl[0] == 0) {
        return false;
    }
    if sep.is_none()
        && sl[0] == 1
        && (matches!(len, 13 | 16 | 19) || ((16..=19).contains(&len) && (5..=9).contains(&sl[1])))
    {
        return false;
    }
    luhn_check(sl)
}

pub(super) fn luhn_check(digits: &[u8]) -> bool {
    let mut sum = 0_u32;
    for (i, &d) in digits.iter().rev().enumerate() {
        let mut v = u32::from(d);
        if i % 2 == 1 {
            v = if v * 2 > 9 { v * 2 - 9 } else { v * 2 };
        }
        sum += v;
    }
    sum.is_multiple_of(10)
}

pub(super) fn is_valid_us_ssn(all: &[u8], start: usize, end: usize) -> bool {
    if end.saturating_sub(start) != 11 {
        return false;
    }
    if (start >= 2
        && all.get(start - 1) == Some(&b'-')
        && all.get(start - 2).is_some_and(u8::is_ascii_alphanumeric))
        || (all.get(end) == Some(&b'-') && all.get(end + 1).is_some_and(u8::is_ascii_alphanumeric))
    {
        return false;
    }
    let Some(b) = all.get(start..end) else {
        return false;
    };
    let (Some(area), Some(group), Some(serial)) = (b.get(0..3), b.get(4..6), b.get(7..11)) else {
        return false;
    };
    b.get(3) == Some(&b'-')
        && b.get(6) == Some(&b'-')
        && area != b"000"
        && area != b"666"
        && area.first() != Some(&b'9')
        && group != b"00"
        && serial != b"0000"
}

pub(super) fn is_valid_cn_id(s: &str) -> bool {
    const W: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const C: &[u8; 11] = b"10X98765432";
    let b = s.as_bytes();
    if b.len() != 18 {
        return false;
    }
    let (Some(Ok(y)), Some(Ok(m)), Some(Ok(d))) = (
        s.get(6..10).map(str::parse::<u32>),
        s.get(10..12).map(str::parse::<u32>),
        s.get(12..14).map(str::parse::<u32>),
    ) else {
        return false;
    };
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400) => 29,
        2 => 28,
        _ => return false,
    };
    if d == 0 || d > max_d {
        return false;
    }
    let mut sum = 0_u32;
    for (i, &w) in W.iter().enumerate() {
        let Some(&ch) = b.get(i).filter(|c| c.is_ascii_digit()) else {
            return false;
        };
        sum += u32::from(ch - b'0') * w;
    }
    b.get(17).map(u8::to_ascii_uppercase) == C.get((sum % 11) as usize).copied()
}

pub(super) fn is_redactable_email(input: &str, start: usize, end: usize) -> bool {
    const SCHEMES: &str = "ssh:// git+ssh:// sftp:// scp:// rsync://";
    const FORGES: &str = "github.com ssh.github.com gitlab.com bitbucket.org gitee.com codeberg.org sr.ht git.sr.ht gitea.io ssh.dev.azure.com";
    const DOM_EXACT: &str =
        "example.com example.org example.net users.noreply.github.com noreply.github.com";
    const DOM_SUFFIX: &str =
        ".example.com .example.org .example.net .noreply.github.com .localhost .invalid";
    let Some((local, domain)) = input.get(start..end).unwrap_or_default().split_once('@') else {
        return false;
    };
    if local.is_empty() || local.len() > 64 || domain.len() > 253 {
        return false;
    }
    let (mut n_labels, mut last) = (0_usize, "");
    for lbl in domain.split('.') {
        let lb = lbl.as_bytes();
        if lb.is_empty() || lb.len() > 63 || lb.first() == Some(&b'-') || lb.last() == Some(&b'-') {
            return false;
        }
        n_labels += 1;
        last = lbl;
    }
    if n_labels < 2
        || last.len() < 2
        || !last.bytes().all(|b| b.is_ascii_alphabetic())
        || is_semver(domain)
    {
        return false;
    }
    let before = input.get(..start).unwrap_or_default();
    let after = input.get(end..).unwrap_or_default();
    if SCHEMES.split(' ').any(|s| ends_with_ci(before, s))
        || after.starts_with(":/")
        || after.starts_with(":~/")
    {
        return false;
    }
    if local.eq_ignore_ascii_case("git")
        && (FORGES.split(' ').any(|f| domain.eq_ignore_ascii_case(f))
            || after
                .strip_prefix(':')
                .and_then(|r| r.as_bytes().first())
                .is_some_and(|&f| {
                    f.is_ascii_alphanumeric() || matches!(f, b'/' | b'_' | b'.' | b'~' | b'-')
                }))
    {
        return false;
    }
    !(local.eq_ignore_ascii_case("noreply")
        || local.eq_ignore_ascii_case("no-reply")
        || starts_with_ci(local, "noreply+")
        || starts_with_ci(local, "no-reply+")
        || DOM_EXACT.split(' ').any(|d| domain.eq_ignore_ascii_case(d))
        || DOM_SUFFIX.split(' ').any(|s| ends_with_ci(domain, s)))
}

pub(super) fn resolve_non_overlapping(mut raw: Vec<SpanMatch>) -> Vec<SpanMatch> {
    if raw.len() <= 1 {
        return raw;
    }
    raw.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| (b.end - b.start).cmp(&(a.end - a.start)))
    });
    let mut chosen: std::collections::BTreeMap<usize, SpanMatch> =
        std::collections::BTreeMap::new();
    for cand in raw {
        if cand.start >= cand.end
            || chosen
                .range(..=cand.start)
                .next_back()
                .is_some_and(|(_, e)| e.end > cand.start)
            || chosen
                .range(cand.start..)
                .next()
                .is_some_and(|(_, e)| e.start < cand.end)
        {
            continue;
        }
        chosen.insert(cand.start, cand);
    }
    chosen.into_values().collect()
}

pub(super) fn entropy_spans(input: &str) -> Vec<SpanMatch> {
    crate::entropy::find_high_entropy_spans(input)
        .into_iter()
        .map(|(start, end)| SpanMatch {
            start,
            end,
            priority: 0,
            rule_id: "HIGH_ENTROPY",
        })
        .collect()
}

pub(super) fn kv_capture<'a>(caps: &regex::Captures<'a>) -> (bool, bool, Option<regex::Match<'a>>) {
    let quoted = caps.get(2).or_else(|| caps.get(3)).or_else(|| caps.get(4));
    (
        caps.get(1).is_some(),
        quoted.is_some(),
        quoted.or_else(|| caps.get(5)),
    )
}

pub(super) fn replace_spans(
    input: &str,
    spans: &[SpanMatch],
    mut counts: Option<&mut std::collections::BTreeMap<&'static str, usize>>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    for sp in spans {
        out.push_str(input.get(cursor..sp.start).unwrap_or_default());
        out.push_str("[REDACTED:");
        out.push_str(sp.rule_id);
        out.push(']');
        if let Some(ref mut map) = counts {
            *map.entry(sp.rule_id).or_insert(0) += 1;
        }
        cursor = sp.end;
    }
    out.push_str(input.get(cursor..).unwrap_or_default());
    out
}
