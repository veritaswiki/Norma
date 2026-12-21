use super::{MIN_ALNUM_LEN, shannon_entropy_bytes};

pub(super) fn is_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn is_digits(s: &str, max_len: usize) -> bool {
    !s.is_empty() && s.len() <= max_len && s.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn is_redaction_sentinel(s: &str) -> bool {
    let inner = s
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .unwrap_or(s);
    inner.strip_prefix("REDACTED:").is_some_and(|r| {
        !r.is_empty()
            && r.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    })
}

pub(crate) fn is_ulid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 26
        && !(b.iter().any(u8::is_ascii_uppercase) && b.iter().any(u8::is_ascii_lowercase))
        && b.iter()
            .all(|c| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&c.to_ascii_uppercase()))
}

pub(crate) fn is_uuid(s: &str) -> bool {
    let b = s.strip_prefix("urn:uuid:").unwrap_or(s).as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub(crate) fn is_prefixed_digest(s: &str) -> bool {
    let s = s.strip_prefix("@blob:").unwrap_or(s);
    [
        ("git:", 7, 40),
        ("sha256:", 64, 64),
        ("sha512:", 128, 128),
        ("sha1:", 40, 40),
        ("md5:", 32, 32),
        ("blake3:", 64, 64),
        ("b3:", 12, 64),
    ]
    .iter()
    .any(|&(p, lo, hi)| {
        s.strip_prefix(p)
            .is_some_and(|h| (lo..=hi).contains(&h.len()) && is_hex(h))
    })
}

fn has_mixed_alnum_entropy(s: &str, min_len: usize, min_h: f64) -> bool {
    let b = s.as_bytes();
    s.len() >= min_len
        && b.iter().any(u8::is_ascii_uppercase)
        && b.iter().any(u8::is_ascii_lowercase)
        && b.iter().any(u8::is_ascii_digit)
        && shannon_entropy_bytes::<128>(b, 0x7F) >= min_h
}

pub(crate) fn is_semver(s: &str) -> bool {
    let core = s.strip_prefix('v').unwrap_or(s);
    let (ver, rest) = core
        .find(['-', '+'])
        .and_then(|p| core.split_at_checked(p))
        .unwrap_or((core, ""));
    ver.split('.').count() == 3
        && ver.split('.').all(|p| is_digits(p, 6))
        && (rest.is_empty()
            || rest.get(1..).is_some_and(|m| {
                !m.is_empty()
                    && m.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
                    && m.split(['.', '-', '+'])
                        .all(|seg| !seg.is_empty() && !has_mixed_alnum_entropy(seg, 16, 4.0))
            }))
}

pub(crate) fn is_ipv4_or_addr(s: &str) -> bool {
    let (host, port) = s.split_once(':').map_or((s, None), |(h, p)| (h, Some(p)));
    port.is_none_or(|p| is_digits(p, 5) && p.parse::<u16>().is_ok())
        && host.split('.').count() == 4
        && host
            .split('.')
            .all(|o| is_digits(o, 3) && o.parse::<u8>().is_ok())
}

pub(crate) fn is_unix_path(s: &str) -> bool {
    if !s.contains('/') || s.contains("://") || s.ends_with('=') || s.contains('+') {
        return false;
    }
    let explicit = ["/", "./", "../", "~/"].iter().any(|p| s.starts_with(p));
    let mut n = 0_usize;
    let ok = s
        .strip_prefix("file:")
        .unwrap_or(s)
        .split('/')
        .filter(|p| !p.is_empty())
        .all(|seg| {
            n += 1;
            seg.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-@~".contains(&b))
                && !is_random_secret_segment(seg, explicit)
        });
    ok && (explicit || n >= 2)
}

fn is_random_secret_segment(seg: &str, explicit: bool) -> bool {
    let b = seg.as_bytes();
    if is_hex(seg)
        || is_uuid(seg)
        || (b.len() == 38 && b.get(1) == Some(&b'-') && seg.get(2..).is_some_and(is_uuid))
    {
        return false;
    }
    if has_mixed_alnum_entropy(seg, MIN_ALNUM_LEN, 4.2) && !is_camel_case_ident(seg) {
        return true;
    }
    if explicit {
        return false;
    }
    let (u, l, d) = (
        b.iter().any(u8::is_ascii_uppercase),
        b.iter().any(u8::is_ascii_lowercase),
        b.iter().any(u8::is_ascii_digit),
    );
    let base = seg.split('.').next().unwrap_or(seg);
    base.len() >= 6
        && ((u && l && !is_camel_case_ident(base))
            || (u && d && !l && !base.contains(['_', '-']) && !seg.contains('.')))
}

pub(super) fn is_rust_path(s: &str) -> bool {
    s.contains("::")
        && s.split("::").all(|p| {
            p.is_empty() || {
                let b = p.as_bytes();
                (b[0].is_ascii_alphabetic() || b[0] == b'_')
                    && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
                    && !(has_mixed_alnum_entropy(p, 16, 4.0) && !is_camel_case_ident(p))
            }
        })
}

fn is_secret_like_ident_segment(part: &str) -> bool {
    let pb = part.as_bytes();
    pb.len() >= 16
        && pb.iter().any(u8::is_ascii_digit)
        && pb.iter().any(u8::is_ascii_alphabetic)
        && shannon_entropy_bytes::<128>(pb, 0x7F) >= if is_hex(part) { 3.2 } else { 3.8 }
}

pub(super) fn is_delimited_ident(s: &str, sep: u8, upper: bool, allow_edge_sep: bool) -> bool {
    let b = s.as_bytes();
    let alpha: fn(&u8) -> bool = if upper {
        u8::is_ascii_uppercase
    } else {
        u8::is_ascii_lowercase
    };
    let mut n = 0_usize;
    b.contains(&sep)
        && (alpha(&b[0]) || (allow_edge_sep && b[0] == sep))
        && (allow_edge_sep || b[b.len() - 1] != sep)
        && b.iter()
            .all(|c| alpha(c) || c.is_ascii_digit() || *c == sep)
        && s.split(sep as char).filter(|p| !p.is_empty()).all(|p| {
            n += 1;
            !is_secret_like_ident_segment(p)
        })
        && n >= 2
}

pub(crate) fn is_screaming_snake_case(s: &str) -> bool {
    is_delimited_ident(s, b'_', true, true)
}

pub(crate) fn is_kebab_case(s: &str) -> bool {
    is_delimited_ident(s, b'-', false, false)
}

pub(crate) fn is_camel_case_ident(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_alphabetic() || !b.iter().all(u8::is_ascii_alphanumeric) {
        return false;
    }
    let (mut upper, mut lower, mut vowels, mut druns, mut crun, mut mrun) = (0, 0, 0, 0, 0, 0);
    for &c in b {
        if c.is_ascii_digit() {
            druns += usize::from(crun == 0);
            crun += 1;
            mrun = mrun.max(crun);
        } else {
            crun = 0;
            upper += usize::from(c.is_ascii_uppercase());
            lower += usize::from(c.is_ascii_lowercase());
            vowels += usize::from(b"aeiouy".contains(&c.to_ascii_lowercase()));
        }
    }
    let letters = upper + lower;
    let ok = upper > 0
        && lower > 0
        && druns <= 1
        && mrun <= 4
        && lower * 2 >= letters
        && vowels * 5 >= letters;
    ok && {
        let words = 1
            + (1..b.len())
                .filter(|&i| {
                    b[i].is_ascii_uppercase()
                        && (b[i - 1].is_ascii_lowercase()
                            || (b[i - 1].is_ascii_uppercase()
                                && b.get(i + 1).is_some_and(u8::is_ascii_lowercase)))
                })
                .count();
        words >= 2 && b.len() >= words * 3
    }
}
