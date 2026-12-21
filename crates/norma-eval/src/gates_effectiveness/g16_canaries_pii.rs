use crate::harness::DeterministicRng;

use super::g16_canaries::CanarySecret;

pub(super) fn make_luhn_card(prefix: &[u8]) -> String {
    let mut digits: Vec<u8> = prefix.iter().map(|&d| d % 10).collect();
    let mut sum: u32 = 0;
    let mut dbl = true;
    for &d in digits.iter().rev() {
        let mut v = u32::from(d);
        if dbl {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        dbl = !dbl;
    }
    let check = u8::try_from((10 - (sum % 10)) % 10).unwrap_or(0);
    digits.push(check);
    digits.iter().map(|&d| char::from(b'0' + d)).collect()
}

pub(super) fn make_cn_id(region: &str, yyyymmdd: &str, seq3: &str) -> String {
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK_CODES: &[u8; 11] = b"10X98765432";
    let body = format!("{region}{yyyymmdd}{seq3}");
    let mut sum = 0u32;
    for (b, &w) in body.bytes().zip(WEIGHTS.iter()) {
        sum = sum.saturating_add(u32::from(b.saturating_sub(b'0') % 10).saturating_mul(w));
    }
    let check = char::from(
        CHECK_CODES
            .get((sum % 11) as usize)
            .copied()
            .unwrap_or(b'0'),
    );
    format!("{body}{check}")
}

pub(super) fn make_high_entropy_secret(rng: &mut DeterministicRng, idx: usize) -> String {
    let mut pool: Vec<u8> = b"aAbBcCdDeEfFgGhHjJkKmMnNpPqQrRsStTuUvVwWxXyYzZ23456789_-".to_vec();
    for i in (1..pool.len()).rev() {
        let j = rng.next_usize(i + 1);
        pool.swap(i, j);
    }
    let mut tok: String = pool.iter().take(28).map(|&b| char::from(b)).collect();
    tok.push(char::from(b'A' + u8::try_from(idx % 26).unwrap_or(0)));
    tok.push(char::from(
        b'0' + u8::try_from(idx.wrapping_mul(3) % 10).unwrap_or(0),
    ));
    tok
}

pub(super) fn append_pii_and_entropy_canaries(
    rng: &mut DeterministicRng,
    out: &mut Vec<CanarySecret>,
) {
    for i in 0..4usize {
        let id = make_cn_id("110105", &format!("199{i}0512"), &format!("{:03}", 120 + i));
        out.push(CanarySecret {
            category: "CN_ID",
            full_text: format!("身份证{id}已核验"),
            canary: id,
            blob_only: false,
        });
    }
    for i in 0..4usize {
        let card = make_luhn_card(&[
            4,
            5,
            3,
            2,
            8,
            9,
            1,
            0,
            2,
            3,
            4,
            5,
            6,
            7,
            u8::try_from(i % 9).unwrap_or(1),
        ]);
        out.push(CanarySecret {
            category: "PAYMENT_CARD",
            full_text: format!("card_{i} {card}"),
            canary: card,
            blob_only: false,
        });
    }
    for i in 0..3usize {
        let ssn = format!("51{i}-4{i}-891{i}");
        out.push(CanarySecret {
            category: "US_SSN",
            full_text: format!("ssn_{i} {ssn}"),
            canary: ssn,
            blob_only: false,
        });
    }
    for i in 0..3usize {
        let email = format!("canary.user.{i}{}@corp-private.example", rng.hex(4));
        out.push(CanarySecret {
            category: "EMAIL",
            full_text: format!("contact {email}"),
            canary: email,
            blob_only: false,
        });
    }

    for i in 0..8usize {
        let tok = make_high_entropy_secret(rng, i);
        out.push(CanarySecret {
            category: "HIGH_ENTROPY",
            full_text: if i % 2 == 0 {
                format!("内部凭证 {tok} 用于测试")
            } else {
                format!("signing credential {tok} active")
            },
            canary: tok,
            blob_only: false,
        });
    }
}
