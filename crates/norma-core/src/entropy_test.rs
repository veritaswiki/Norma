use super::*;

#[test]
fn shannon_entropy_basics_ascii_and_unicode() {
    assert_eq!(shannon_entropy(""), 0.0);
    assert_eq!(shannon_entropy("aaaaaaaa"), 0.0);
    assert!((shannon_entropy("ab") - 1.0).abs() < 1e-9);
    assert!((shannon_entropy("abcd") - 2.0).abs() < 1e-9);
    assert!((shannon_entropy("0123456789abcdef") - 4.0).abs() < 1e-9);

    assert_eq!(shannon_entropy("中中中中"), 0.0);
    assert!((shannon_entropy("中英") - 1.0).abs() < 1e-9);
    assert!((shannon_entropy("天地玄黄") - 2.0).abs() < 1e-9);
}

#[test]
fn benign_tokens_allowlisted() {
    assert!(is_benign_token("01ARZ3NDEKTSV4RRFFQ69G5FAV"));
    assert!(is_benign_token("550e8400-e29b-41d4-a716-446655440000"));
    assert!(is_benign_token("v12:deadbeef"));
    assert!(is_benign_token("git:a1b2c3d4e5f6a7b8c9d0"));
    assert!(is_benign_token(
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    ));
    assert!(is_benign_token(
        "blake3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    ));
    assert!(is_benign_token(
        "b3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    ));
    assert!(is_benign_token(
        "/srv/fixture/Workspaces/norma/crates/norma-core/src/entropy.rs"
    ));
    assert!(is_benign_token(
        "/srv/fixture/.local/share/fixtures/batches/01234567-abcd-4bcd-8abc-f0123456789a/log.json"
    ));
    assert!(is_benign_token("crates/norma-core/src/redact.rs"));
    assert!(is_benign_token("find_high_entropy_spans_linear_scan"));
    assert!(is_benign_token("MAX_COMPILE_CONTEXT_BUDGET_TOKENS"));
    assert!(is_benign_token("CompiledContextPrefixHashCache"));
    assert!(is_benign_token("norma_core::redact::Redactor"));
    assert!(is_benign_token("[REDACTED:HIGH_ENTROPY]"));
    assert!(is_benign_token("127.0.0.1:19420"));
    assert!(is_benign_token("v1.2.3-rc.1+build.20261204"));
}

#[test]
fn random_secrets_not_benign() {
    assert!(!is_benign_token("kJ8mP2qR5sT9vW1xY4zA7bC0dE3fG6hI"));
    assert!(!is_benign_token("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"));
    assert!(!is_benign_token("9xK2mP7vQ4rT8wZ1bN5cF0hJ3lS6yD=="));
    assert!(!is_benign_token("hf_aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567"));
    assert!(!is_benign_token(&format!(
        "glpat-{}",
        ('a'..='v').collect::<String>()
    )));
    assert!(!is_benign_token("npm_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789"));

    let low_h_hex64 = "00000000111111112222223333334444455555666677778888999aaabbbccdef";
    let h_hex64 = shannon_entropy(low_h_hex64);
    assert_eq!(low_h_hex64.len(), 64);
    assert!((3.2..3.8).contains(&h_hex64), "got H={h_hex64}");
    assert!(!is_benign_token(&format!("mypref_{low_h_hex64}")));
    assert!(!is_benign_token(&format!("mypref-{low_h_hex64}")));
    assert!(!is_benign_token(&format!(
        "MYPREF_{}",
        low_h_hex64.to_ascii_uppercase()
    )));

    assert!(is_benign_token("backup_1733285850123456"));
}

#[test]
fn finds_high_entropy_base64_and_contextual_hex() {
    let sample = ('A'..='Z').chain('0'..='5').collect::<String>();
    let input = &format!(
        "token={sample} and sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let spans = find_high_entropy_spans(input);
    assert_eq!(spans.len(), 1);
    assert_eq!(&input[spans[0].0..spans[0].1], sample.as_str());
    assert!(has_high_entropy_spans(input));

    let sample_hex = format!("{:040x}", 0x84b1_f22a_9ec3_576d_14bf_a28c_965d_e370_u128);
    let hex_secret = &format!("hmac_secret = {sample_hex}");
    let hex_spans = find_high_entropy_spans(hex_secret);
    assert_eq!(hex_spans.len(), 1);
    assert_eq!(
        &hex_secret[hex_spans[0].0..hex_spans[0].1],
        sample_hex.as_str()
    );

    let cjk_hex_secret = &format!("签名密钥：{sample_hex}");
    let cjk_hex_spans = find_high_entropy_spans(cjk_hex_secret);
    assert_eq!(cjk_hex_spans.len(), 1);
    assert_eq!(
        &cjk_hex_secret[cjk_hex_spans[0].0..cjk_hex_spans[0].1],
        sample_hex.as_str()
    );

    let benign_hex = &format!("slot_key = {}", &hex_secret[14..]);
    assert!(find_high_entropy_spans(benign_hex).is_empty());
    assert!(!has_high_entropy_spans(benign_hex));

    let commit_prose = "commit 9f8e7d6c5b4a3210fedcba98765432109f8e7d6c fix secret leak";
    assert!(find_high_entropy_spans(commit_prose).is_empty());
    assert!(!has_high_entropy_spans(commit_prose));
}

#[test]
fn unicode_char_boundaries_safe() {
    let input = "中文前缀：kJ8mP2qR5sT9vW1xY4zA7bC0dE3fG6hI，后缀完成";
    let spans = find_high_entropy_spans(input);
    assert_eq!(spans.len(), 1);
    let (s, e) = spans[0];
    assert!(input.is_char_boundary(s));
    assert!(input.is_char_boundary(e));
    assert_eq!(&input[s..e], "kJ8mP2qR5sT9vW1xY4zA7bC0dE3fG6hI");
}

#[test]
fn large_unicode_alphabet_fallback_does_not_panic_or_allocate() {
    let mut s = String::new();
    for cp in 0x4E00_u32..0x5000_u32 {
        if let Some(ch) = char::from_u32(cp) {
            s.push(ch);
        }
    }
    let h = shannon_entropy(&s);
    assert!(h > 0.0 && h <= 8.0);
}
