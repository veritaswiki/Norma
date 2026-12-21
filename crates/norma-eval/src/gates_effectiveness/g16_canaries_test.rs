use std::collections::{BTreeSet, HashSet};

use crate::harness::DeterministicRng;

use super::g16_canaries::{build_benign_technical_samples, build_g16_synthetic_canaries};
use super::g16_canaries_pii::{make_cn_id, make_high_entropy_secret, make_luhn_card};

fn is_valid_luhn(input: &str) -> bool {
    let digits: Vec<u32> = input
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| u32::from(b - b'0'))
        .collect();
    if digits.is_empty() {
        return false;
    }
    let mut sum: u32 = 0;
    for (pos_from_right, &d) in digits.iter().rev().enumerate() {
        let mut val = d;
        if pos_from_right % 2 == 1 {
            val = val.wrapping_mul(2);
            if val > 9 {
                val -= 9;
            }
        }
        sum = sum.wrapping_add(val);
    }
    sum.is_multiple_of(10)
}

fn is_valid_cn_id(id: &str) -> bool {
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK_CODES: &[u8; 11] = b"10X98765432";
    let bytes = id.as_bytes();
    if bytes.len() != 18 {
        return false;
    }
    let mut sum: u32 = 0;
    for (idx, &weight) in WEIGHTS.iter().enumerate() {
        let Some(&b) = bytes.get(idx) else {
            return false;
        };
        if !b.is_ascii_digit() {
            return false;
        }
        sum = sum.wrapping_add(u32::from(b - b'0').wrapping_mul(weight));
    }
    bytes.get(17).copied() == CHECK_CODES.get((sum % 11) as usize).copied()
}

#[test]
fn synthetic_canaries_are_deterministic_and_structurally_valid() {
    let mut rng_a = DeterministicRng::new(0x5EED_0016);
    let mut rng_b = DeterministicRng::new(0x5EED_0016);

    let a = build_g16_synthetic_canaries(&mut rng_a);
    let b = build_g16_synthetic_canaries(&mut rng_b);
    assert_eq!(a.len(), b.len());
    assert!(!a.is_empty());

    let mut categories = BTreeSet::new();
    let mut seen_canaries = HashSet::with_capacity(a.len());
    let mut blob_only_count = 0usize;

    for (left, right) in a.iter().zip(b.iter()) {
        assert_eq!(left.category, right.category);
        assert_eq!(left.full_text, right.full_text);
        assert_eq!(left.canary, right.canary);
        assert_eq!(left.blob_only, right.blob_only);
        assert!(!left.category.is_empty());
        assert!(!left.canary.is_empty());
        assert!(left.full_text.contains(&left.canary));
        assert!(seen_canaries.insert(left.canary.as_str()));
        categories.insert(left.category);
        if left.blob_only {
            blob_only_count += 1;
            assert_eq!(left.category, "PEM_PRIVATE_KEY");
        }
    }

    assert!(categories.len() >= 20);
    assert_eq!(blob_only_count, 4);
}

#[test]
fn benign_technical_samples_count_and_hygiene() {
    let mut rng_a = DeterministicRng::new(0x5EED_0016);
    let mut rng_b = DeterministicRng::new(0x5EED_0016);
    let a = build_benign_technical_samples(&mut rng_a);
    let b = build_benign_technical_samples(&mut rng_b);

    assert_eq!(a.len(), 1_020);
    assert_eq!(b.len(), 1_020);
    let mut exact_matches = 0usize;
    for (left, right) in a.iter().zip(b.iter()) {
        assert!(!left.is_empty());
        assert!(!left.contains("/home/"));
        if left == right {
            exact_matches += 1;
        } else {
            assert!(left.starts_with("atom_id="));
            assert!(right.starts_with("atom_id="));
        }
    }
    assert_eq!(exact_matches, 870);
}

#[test]
fn luhn_cn_id_and_high_entropy_edge_cases_are_panic_free() {
    let mut rng = DeterministicRng::new(42);
    let canaries = build_g16_synthetic_canaries(&mut rng);

    for c in canaries.iter().filter(|c| c.category == "PAYMENT_CARD") {
        assert!(is_valid_luhn(&c.canary));
    }
    for c in canaries.iter().filter(|c| c.category == "CN_ID") {
        assert!(is_valid_cn_id(&c.canary));
    }

    let edge_prefixes: [&[u8]; 5] = [&[], &[0], &[9], &[9; 15], &[250, 255]];
    for prefix in edge_prefixes {
        let card = make_luhn_card(prefix);
        assert_eq!(card.len(), prefix.len() + 1);
        assert!(card.bytes().all(|b| b.is_ascii_digit()));
        assert!(is_valid_luhn(&card));
    }

    let cn = make_cn_id("110105", "19900512", "123");
    assert!(is_valid_cn_id(&cn));
    let short_cn = make_cn_id("", "", "");
    assert_eq!(short_cn.len(), 1);

    for idx in [0usize, 1, 25, 1024, usize::MAX - 1, usize::MAX] {
        let secret = make_high_entropy_secret(&mut rng, idx);
        assert_eq!(secret.len(), 30);
        assert!(secret.is_ascii());
    }
}
