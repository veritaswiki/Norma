use crate::harness::DeterministicRng;

use super::SecretCase;

pub(super) fn make_luhn_card(prefix_digits: &[u8], sep: Option<char>) -> String {
    let mut digits: Vec<u8> = prefix_digits.iter().copied().filter(|&d| d <= 9).collect();
    if digits.is_empty() {
        return String::new();
    }

    let mut sum: u32 = 0;
    let mut double = true;
    for &d in digits.iter().rev() {
        let mut v = u32::from(d);
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    let check = u8::try_from((10 - (sum % 10)) % 10).unwrap_or(0);
    digits.push(check);

    let mut out = String::with_capacity(digits.len() + 4);
    for (i, d) in digits.iter().enumerate() {
        if let Some(ch) = sep
            && i > 0
            && i % 4 == 0
        {
            out.push(ch);
        }
        out.push(char::from(b'0' + *d));
    }
    out
}

pub(super) fn make_cn_id(region: &str, yyyymmdd: &str, seq3: &str) -> String {
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK_CODES: &[u8; 11] = b"10X98765432";

    let body = format!("{region}{yyyymmdd}{seq3}");
    if body.len() != 17 || !body.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    let mut sum = 0u32;
    for (b, &w) in body.bytes().zip(WEIGHTS.iter()) {
        sum += u32::from(b.saturating_sub(b'0')) * w;
    }
    let check_byte = CHECK_CODES
        .get((sum % 11) as usize)
        .copied()
        .unwrap_or(b'0');
    let check = char::from(check_byte);
    format!("{body}{check}")
}

pub(super) fn make_high_entropy_token(rng: &mut DeterministicRng, idx: usize) -> String {
    let mut pool: Vec<u8> = b"aAbBcCdDeEfFgGhHjJkKmMnNpPqQrRsStTuUvVwWxXyYzZ23456789_-".to_vec();
    for i in (1..pool.len()).rev() {
        let j = rng.next_usize(i + 1);
        pool.swap(i, j);
    }
    let mut tok: String = pool.iter().take(30).map(|&b| char::from(b)).collect();

    let suffix = format!(
        "{}{}",
        char::from(b'A' + u8::try_from(idx % 26).unwrap_or(0)),
        char::from(b'0' + u8::try_from((idx * 7) % 10).unwrap_or(0))
    );
    tok.push_str(&suffix);
    tok
}

pub(super) fn append_pii_and_entropy_cases(
    rng: &mut DeterministicRng,
    cases: &mut Vec<SecretCase>,
) {
    let card_prefixes: [(&[u8], Option<char>); 6] = [
        (&[4, 5, 3, 2, 7, 1, 8, 9, 2, 3, 4, 5, 6, 7, 8], Some('-')),
        (&[5, 4, 2, 5, 2, 3, 3, 4, 3, 0, 1, 0, 9, 9, 0], Some(' ')),
        (&[4, 9, 1, 6, 3, 8, 4, 2, 7, 1, 5, 9, 0, 2, 4], None),
        (&[3, 7, 8, 2, 8, 2, 2, 4, 6, 3, 1, 0, 0, 0], None),
        (&[6, 0, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3], Some('-')),
        (&[5, 1, 0, 5, 1, 0, 5, 1, 0, 5, 1, 0, 5, 1, 9], Some(' ')),
    ];
    for (i, &(pref, sep)) in card_prefixes.iter().enumerate() {
        let card = make_luhn_card(pref, sep);
        cases.push(SecretCase {
            category: "PAYMENT_CARD",
            canary: card.clone(),
            full_text: format!("card_{i} {card}"),
            blob_only: false,
        });
    }

    let ssns = [
        "123-45-6789",
        "234-56-7891",
        "345-67-8912",
        "456-78-9123",
        "567-89-1234",
    ];
    for (i, ssn) in ssns.iter().enumerate() {
        cases.push(SecretCase {
            category: "US_SSN",
            canary: (*ssn).to_string(),
            full_text: format!("ssn_{i} {ssn}"),
            blob_only: false,
        });
    }

    let cn_specs = [
        ("110101", "19900307", "123"),
        ("310104", "19850615", "456"),
        ("440305", "19920229", "789"),
        ("330106", "20011123", "321"),
        ("510107", "19781204", "654"),
        ("420102", "19960819", "987"),
    ];
    for (i, &(reg, dob, seq)) in cn_specs.iter().enumerate() {
        let cn_id = make_cn_id(reg, dob, seq);
        cases.push(SecretCase {
            category: "CN_ID",
            canary: cn_id.clone(),
            full_text: format!("cn_resident_{i} {cn_id}"),
            blob_only: false,
        });
    }

    let emails = [
        "lab.alpha@example.test",
        "lab+sky@lab-south.test",
        "peak_01@sim.example.test",
        "log-reader@relay.test",
        "team.north+4@optical.test",
        "survey742@sector7.test",
    ];
    for (i, email) in emails.iter().enumerate() {
        cases.push(SecretCase {
            category: "EMAIL",
            canary: (*email).to_string(),
            full_text: format!("owner_{i} {email}"),
            blob_only: false,
        });
    }

    for i in 0..5usize {
        let tok = make_high_entropy_token(rng, i);
        cases.push(SecretCase {
            category: "HIGH_ENTROPY_ALNUM",
            canary: tok.clone(),
            full_text: format!("opaque_blob_{i} {tok}"),
            blob_only: false,
        });
    }
    for i in 0..3usize {
        let mut hex_pool: Vec<u8> = b"0123456789abcdef0123456789abcdef01234567".to_vec();
        for k in (1..hex_pool.len()).rev() {
            let j = rng.next_usize(k + 1);
            hex_pool.swap(k, j);
        }
        let hex_tok: String = hex_pool.into_iter().map(char::from).collect();
        cases.push(SecretCase {
            category: "HIGH_ENTROPY_HEX",
            canary: hex_tok.clone(),
            full_text: format!("hmac_signing_key {hex_tok} ctx_{i}"),
            blob_only: false,
        });
    }
}
