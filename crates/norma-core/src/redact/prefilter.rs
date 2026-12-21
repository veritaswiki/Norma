const CJK_KEYWORDS: [&str; 7] = ["密钥", "秘钥", "密码", "口令", "令牌", "私钥", "凭证"];

const BIT_NON_COARSE: u8 = 1 << 0;
const BIT_DIGIT: u8 = 1 << 1;
const BIT_PREFIX_START: u8 = 1 << 2;
const BIT_NON_ASCII: u8 = 1 << 3;

const BYTE_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let mut flags = 0u8;
        if b >= 128 {
            flags |= BIT_NON_ASCII;
        } else {
            if b >= b'0' && b <= b'9' {
                flags |= BIT_DIGIT;
            }
            let is_ws = b == b' ' || b == b'\t' || b == b'\n' || b == b'\r' || b == 0x0C;
            let is_delim = matches!(
                b,
                b'"' | b'\''
                    | b'`'
                    | b'('
                    | b')'
                    | b'['
                    | b']'
                    | b'{'
                    | b'}'
                    | b'<'
                    | b'>'
                    | b','
                    | b';'
                    | b'!'
                    | b'?'
                    | b'&'
                    | b'|'
                    | b'*'
                    | b'\\'
            );
            if !is_ws && !is_delim {
                flags |= BIT_NON_COARSE;
            }
            let lo = if b >= b'A' && b <= b'Z' { b + 32 } else { b };
            if matches!(
                lo,
                b'a' | b'b'
                    | b'c'
                    | b'e'
                    | b'g'
                    | b'h'
                    | b'k'
                    | b'l'
                    | b'n'
                    | b'p'
                    | b's'
                    | b't'
                    | b'v'
                    | b'w'
                    | b'x'
            ) {
                flags |= BIT_PREFIX_START;
            }
        }
        table[i] = flags;
        i += 1;
    }
    table
};

#[inline]
fn starts_with_ci_at(bytes: &[u8], pos: usize, needle: &[u8]) -> bool {
    pos.checked_add(needle.len())
        .and_then(|end| bytes.get(pos..end))
        .is_some_and(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
fn match_prefix_ci(bytes: &[u8], i: usize, b: u8) -> bool {
    let Some(&next) = bytes.get(i + 1) else {
        return false;
    };
    let n2 = next.to_ascii_lowercase();
    match b.to_ascii_lowercase() {
        b'a' => match n2 {
            b'u' => starts_with_ci_at(bytes, i, b"authorization"),
            b'k' => starts_with_ci_at(bytes, i, b"akia") || starts_with_ci_at(bytes, i, b"akid"),
            b's' => starts_with_ci_at(bytes, i, b"asia"),
            b'b' => starts_with_ci_at(bytes, i, b"abia"),
            b'c' => starts_with_ci_at(bytes, i, b"acca"),
            b'i' => starts_with_ci_at(bytes, i, b"aiza"),
            _ => false,
        },
        b'b' => match n2 {
            b'e' => starts_with_ci_at(bytes, i, b"bearer"),
            b'a' => starts_with_ci_at(bytes, i, b"basic"),
            _ => false,
        },
        b'c' => match n2 {
            b'o' => starts_with_ci_at(bytes, i, b"cookie"),
            b'f' => {
                starts_with_ci_at(bytes, i, b"cf_")
                    || starts_with_ci_at(bytes, i, b"cfat_")
                    || starts_with_ci_at(bytes, i, b"cfut_")
            }
            _ => false,
        },
        b'e' => n2 == b'y' && starts_with_ci_at(bytes, i, b"eyj"),
        b'g' => match n2 {
            b'h' => {
                starts_with_ci_at(bytes, i, b"ghp_")
                    || starts_with_ci_at(bytes, i, b"gho_")
                    || starts_with_ci_at(bytes, i, b"ghu_")
                    || starts_with_ci_at(bytes, i, b"ghs_")
                    || starts_with_ci_at(bytes, i, b"ghr_")
            }
            b'i' => starts_with_ci_at(bytes, i, b"github_pat_"),
            b'l' => {
                starts_with_ci_at(bytes, i, b"glpat-")
                    || starts_with_ci_at(bytes, i, b"gloas-")
                    || starts_with_ci_at(bytes, i, b"glrt-")
                    || starts_with_ci_at(bytes, i, b"gldt-")
            }
            b's' => starts_with_ci_at(bytes, i, b"gsk_"),
            _ => false,
        },
        b'h' => n2 == b'f' && starts_with_ci_at(bytes, i, b"hf_"),
        b'k' => n2 == b'e' && starts_with_ci_at(bytes, i, b"key"),
        b'l' => n2 == b't' && starts_with_ci_at(bytes, i, b"ltai"),
        b'n' => n2 == b'p' && starts_with_ci_at(bytes, i, b"npm_"),
        b'p' => match n2 {
            b'a' => starts_with_ci_at(bytes, i, b"pass"),
            b'w' => starts_with_ci_at(bytes, i, b"pwd"),
            b'y' => starts_with_ci_at(bytes, i, b"pypi-"),
            _ => false,
        },
        b's' => match n2 {
            b'e' => starts_with_ci_at(bytes, i, b"secret"),
            b'k' => starts_with_ci_at(bytes, i, b"sk-"),
            _ => false,
        },
        b't' => n2 == b'o' && starts_with_ci_at(bytes, i, b"token"),
        b'v' => n2 == b'1' && starts_with_ci_at(bytes, i, b"v1.0-"),
        b'w' => n2 == b'h' && starts_with_ci_at(bytes, i, b"whsec_"),
        b'x' => match n2 {
            b'o' => starts_with_ci_at(bytes, i, b"xox"),
            b'a' => starts_with_ci_at(bytes, i, b"xapp-") || starts_with_ci_at(bytes, i, b"xai-"),
            _ => false,
        },
        _ => false,
    }
}

pub(super) fn may_contain_candidate_secret(input: &str) -> bool {
    let bytes = input.as_bytes();
    if bytes.len() < 6 {
        return false;
    }

    let mut digit_count = 0_usize;
    let mut ascii_run = 0_usize;
    let mut dash_run = 0_usize;
    let mut has_non_ascii = false;

    for (i, &b) in bytes.iter().enumerate() {
        let cls = BYTE_CLASS[usize::from(b)];
        if (cls & BIT_NON_ASCII) != 0 {
            has_non_ascii = true;
            ascii_run = 0;
            dash_run = 0;
            continue;
        }
        if b == b'@' {
            return true;
        }
        if b == b'-' {
            dash_run += 1;
            if dash_run >= 5 {
                return true;
            }
        } else {
            dash_run = 0;
        }
        if (cls & BIT_DIGIT) != 0 {
            digit_count += 1;
            if digit_count >= 9 {
                return true;
            }
        }
        if (cls & BIT_NON_COARSE) != 0 {
            ascii_run += 1;
            if ascii_run >= 24 {
                return true;
            }
        } else {
            ascii_run = 0;
        }
        if (cls & BIT_PREFIX_START) != 0 && match_prefix_ci(bytes, i, b) {
            return true;
        }
    }

    has_non_ascii && CJK_KEYWORDS.iter().any(|&kw| input.contains(kw))
}
