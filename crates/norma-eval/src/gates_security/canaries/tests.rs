use std::collections::BTreeSet;

use norma_core::{Redactor, shannon_entropy};

use super::pii::{make_cn_id, make_high_entropy_token, make_luhn_card};
use super::{build_benign_corpus, build_synthetic_secrets};
use crate::harness::DeterministicRng;

fn verify_luhn(card: &str) -> bool {
    let digits: Vec<u32> = card
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| u32::from(b - b'0'))
        .collect();
    if digits.len() < 2 {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(idx, &d)| {
            if idx % 2 == 1 {
                let doubled = d * 2;
                if doubled > 9 { doubled - 9 } else { doubled }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

fn verify_cn_id(id: &str) -> bool {
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CODES: &[u8; 11] = b"10X98765432";
    let bytes = id.as_bytes();
    if bytes.len() != 18 {
        return false;
    }
    let Some(body) = bytes.get(..17) else {
        return false;
    };
    let Some(&actual) = bytes.get(17) else {
        return false;
    };
    if !body.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let sum: u32 = body
        .iter()
        .zip(WEIGHTS.iter())
        .map(|(&b, &w)| u32::from(b - b'0') * w)
        .sum();
    CODES.get((sum % 11) as usize).copied() == Some(actual)
}

#[test]
fn synthetic_secrets_are_deterministic_and_complete() {
    let mut rng_a = DeterministicRng::for_gate(6);
    let mut rng_b = DeterministicRng::for_gate(6);
    let a = build_synthetic_secrets(&mut rng_a);
    let b = build_synthetic_secrets(&mut rng_b);
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b.iter()) {
        assert_eq!(x.category, y.category);
        assert_eq!(x.canary, y.canary);
        assert_eq!(x.full_text, y.full_text);
        assert_eq!(x.blob_only, y.blob_only);
        assert!(!x.canary.is_empty());
        assert!(x.full_text.contains(&x.canary));
    }

    let cats: BTreeSet<&'static str> = a.iter().map(|c| c.category).collect();
    for expected in [
        "AWS_ACCESS_KEY",
        "GCP_API_KEY",
        "GITHUB_TOKEN",
        "OPENAI_ANTHROPIC_KEY",
        "SLACK_TOKEN",
        "STRIPE_KEY",
        "TELEGRAM_BOT_TOKEN",
        "AUTH_HEADER",
        "PEM_PRIVATE_KEY",
        "CREDENTIAL_URI",
        "JWT",
        "GENERIC_SECRET_KV",
        "PAYMENT_CARD",
        "US_SSN",
        "CN_ID",
        "EMAIL",
        "HIGH_ENTROPY_ALNUM",
        "HIGH_ENTROPY_HEX",
    ] {
        assert!(cats.contains(expected), "missing category {expected}");
    }
}

#[test]
fn luhn_and_cn_id_checksums_and_malformed_boundaries() {
    let mut rng = DeterministicRng::for_gate(6);
    let cases = build_synthetic_secrets(&mut rng);
    for c in cases.iter().filter(|c| c.category == "PAYMENT_CARD") {
        assert!(verify_luhn(&c.canary), "invalid luhn: {}", c.canary);
    }
    for c in cases.iter().filter(|c| c.category == "CN_ID") {
        assert!(verify_cn_id(&c.canary), "invalid cn_id: {}", c.canary);
    }

    assert_eq!(make_luhn_card(&[], None), "");
    assert_eq!(make_luhn_card(&[10, 99, 255], Some('-')), "");
    let filtered = make_luhn_card(&[4, 250, 5, 3, 2], Some('-'));
    assert!(verify_luhn(&filtered));

    assert_eq!(make_cn_id("", "", ""), "");
    assert_eq!(make_cn_id("110101", "1990030a", "123"), "");
    assert_eq!(make_cn_id("110101", "19900307", "1234"), "");
}

#[test]
fn high_entropy_tokens_and_benign_corpus_invariants() {
    let mut rng = DeterministicRng::for_gate(6);
    let cases = build_synthetic_secrets(&mut rng);
    for c in cases.iter().filter(|c| c.category == "HIGH_ENTROPY_ALNUM") {
        assert!(shannon_entropy(&c.canary) >= 4.5);
    }
    for c in cases.iter().filter(|c| c.category == "HIGH_ENTROPY_HEX") {
        assert_eq!(c.canary.len(), 40);
        assert!(c.canary.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    let tok = make_high_entropy_token(&mut rng, 99);
    assert_eq!(tok.len(), 32);

    let benign = build_benign_corpus(&mut rng);
    assert!(!benign.is_empty());
    let redactor = Redactor::global();
    for entry in &benign {
        assert!(
            !entry.contains("/home/") && !entry.contains("/Users/"),
            "host path leaked: {entry}"
        );
        assert!(
            !redactor.contains_secret(entry),
            "false positive on benign entry: {entry}"
        );
    }
}
