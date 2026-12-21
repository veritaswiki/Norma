use std::borrow::Cow;

use crate::entropy::shannon_entropy;

use super::redact_core_test::assert_redacted_cleanly;
use super::scanner::resolve_non_overlapping;
use super::types::SpanMatch;
use super::*;

#[test]
fn resolve_non_overlapping_btree_matches_bruteforce_and_scales_nlogn() {
    fn brute_force(mut raw: Vec<SpanMatch>) -> Vec<SpanMatch> {
        raw.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.start.cmp(&b.start))
                .then_with(|| (b.end - b.start).cmp(&(a.end - a.start)))
        });
        let mut chosen: Vec<SpanMatch> = Vec::new();
        for cand in raw {
            if cand.start >= cand.end {
                continue;
            }
            let overlaps = chosen
                .iter()
                .any(|e| !(cand.end <= e.start || cand.start >= e.end));
            if !overlaps {
                chosen.push(cand);
            }
        }
        chosen.sort_by_key(|m| m.start);
        chosen
    }

    // Deterministic LCG generating dense overlapping spans across multiple priorities.
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed
    };

    for trial in 0..32usize {
        let mut spans = Vec::with_capacity(200);
        for _ in 0..200 {
            let start = (next_u64() % 400) as usize;
            let len = ((next_u64() % 25) + 1) as usize;
            let priority = (next_u64() % 6) as u8;
            spans.push(SpanMatch {
                start,
                end: start + len,
                priority,
                rule_id: "TEST_RULE",
            });
        }
        let expected = brute_force(spans.clone());
        let actual = resolve_non_overlapping(spans);
        assert_eq!(
            actual.len(),
            expected.len(),
            "trial {trial} length mismatch"
        );
        for (a, e) in actual.iter().zip(expected.iter()) {
            assert_eq!(
                (a.start, a.end, a.priority, a.rule_id),
                (e.start, e.end, e.priority, e.rule_id),
                "trial {trial} span mismatch"
            );
        }
    }

    // Large-M scaling check: 10,000 overlapping spans must resolve in O(M log M).
    let mut large = Vec::with_capacity(10_000);
    for i in 0..10_000usize {
        let start = i * 3;
        large.push(SpanMatch {
            start,
            end: start + 5,
            priority: (i % 4) as u8,
            rule_id: "SCALE_RULE",
        });
    }
    let t0 = std::time::Instant::now();
    let resolved = resolve_non_overlapping(large);
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(!resolved.is_empty());
    for w in resolved.windows(2) {
        assert!(w[0].end <= w[1].start, "resolved spans overlapped");
    }
    assert!(
        elapsed_ms < 500,
        "O(M log M) sweep unexpectedly slow: {elapsed_ms}ms for 10k spans"
    );
}

#[test]
fn auth_header_realdb_structural_shapes_and_variants_100pct_redacted() {
    let r = Redactor::global();

    // 1. RealDB G16 structural shape #1: curl `--header` with 17-char lowercase-hyphen
    // placeholder token (`your-api-key-here`) in both raw blob and JSON-escaped event payload.
    let placeholder = ["your", "api", "key", "here"].join("-");
    let curl_plain = &format!(
        r#"curl https://api.example.com/v1 \
  --header "Authorization: Bearer {placeholder}""#
    );
    assert_redacted_cleanly(r, curl_plain, &placeholder, "AUTH_HEADER");
    assert!(
        r.redact_text(curl_plain)
            .contains(r#"--header "Authorization: [REDACTED:AUTH_HEADER]""#)
    );

    let curl_escaped = &format!(r#"--header \"Authorization: Bearer {placeholder}\""#);
    assert_redacted_cleanly(r, curl_escaped, &placeholder, "AUTH_HEADER");
    assert_eq!(
        r.redact_text(curl_escaped),
        r#"--header \"Authorization: [REDACTED:AUTH_HEADER]\""#
    );

    // 2. RealDB structural shape #2: JSON-escaped (`\"` and `\\\"`) Bearer token of shape
    // `<6-lower>_<64-hex>` whose 64-hex segment has Shannon entropy < 3.8 (~3.74).
    let synthetic_low_h_hex64 = "00000000111111112222223333334444455555666677778888999aaabbbccdef";
    let h = shannon_entropy(synthetic_low_h_hex64);
    assert!((3.2..3.8).contains(&h), "expected H in [3.2, 3.8), got {h}");
    let prefixed_hex_tok = format!("mypref_{synthetic_low_h_hex64}");
    assert_eq!(prefixed_hex_tok.len(), 71);

    let json_esc_1 = format!(r#"{{\"Authorization\": \"Bearer {prefixed_hex_tok}\"}}"#);
    assert_redacted_cleanly(r, &json_esc_1, &prefixed_hex_tok, "AUTH_HEADER");
    assert_eq!(
        r.redact_text(&json_esc_1),
        r#"{\"Authorization\": \"[REDACTED:AUTH_HEADER]\"}"#
    );

    let json_esc_3 = format!(r#"\\\"Authorization\\\": \\\"Bearer {prefixed_hex_tok}\\\""#);
    assert_redacted_cleanly(r, &json_esc_3, &prefixed_hex_tok, "AUTH_HEADER");
    assert_eq!(
        r.redact_text(&json_esc_3),
        r#"\\\"Authorization\\\": \\\"[REDACTED:AUTH_HEADER]\\\""#
    );

    // Standalone (including lowercase `bearer`) must also redact `<6-lower>_<64-hex>`.
    let standalone_prefixed = format!("header Bearer {prefixed_hex_tok}");
    assert_redacted_cleanly(r, &standalone_prefixed, &prefixed_hex_tok, "AUTH_HEADER");
    let standalone_lower = format!("header bearer {prefixed_hex_tok}");
    assert_redacted_cleanly(r, &standalone_lower, &prefixed_hex_tok, "AUTH_HEADER");

    // 3. Proxy-Authorization, Token, ApiKey, equals, fullwidth colon, mixed/lowercase,
    // multiline header folding, JSON-escaped newline, custom charsets & short complex tokens.
    let basic_b64 = ["YWRtaW46U3Vw", "ZXJQYXNzOTk="];
    let variants: &[(&str, [&str; 2])] = &[
        ("Proxy-Authorization: Basic <value>", basic_b64),
        (
            "proxy-authorization=Bearer <value>",
            ["proxy_tok", "_987654321"],
        ),
        (
            "PROXY_AUTHORIZATION: Token <value>",
            ["drf_tok_", "987654321"],
        ),
        ("authorization: bearer <value>", ["lower_tok", "_987654321"]),
        ("AUTHORIZATION: TOKEN <value>", ["UPPER_TOK", "_987654321"]),
        (
            "Authorization: ApiKey <value>",
            ["custom_api", "key_987654"],
        ),
        (
            "Authorization: Api-Key <value>",
            ["custom_das", "h_key_9876"],
        ),
        (
            r#"{"Authorization": "Bearer <value>"}"#,
            ["json_plain", "_tok_98765"],
        ),
        (
            r#"Authorization="Bearer <value>""#,
            ["eq_quoted", "_tok_98765"],
        ),
        ("Authorization：Bearer <value>", ["fullwidth", "_tok_98765"]),
        (
            "Authorization:\r\n  Bearer <value>",
            ["folded_crl", "f_tok_9876"],
        ),
        ("Authorization:\nBearer <value>", ["newline_", "tok_98765"]),
        (
            "Authorization: Bearer\n  <value>",
            ["split_lin", "e_tok_9876"],
        ),
        (
            r#"Authorization:\nBearer <value>"#,
            ["escaped_n", "l_tok_9876"],
        ),
        (
            "Authorization: Bearer <value>",
            ["v2:usr@org!", "tok%2B~#9876"],
        ),
        ("Authorization: Bearer <value>", ["a1B", "2c3!"]),
        ("curl -H basic <value>", basic_b64),
    ];
    for &(template, parts) in variants {
        let secret = parts.join("");
        let sample = template.replace("<value>", &secret);
        assert_redacted_cleanly(r, &sample, &secret, "AUTH_HEADER");
    }

    // 4. Benign templates, prose, function calls, RFC links, and empty folded headers
    // must remain 0% FP and take the zero-alloc `Cow::Borrowed` fast path.
    let benign_auth_samples: &[&str] = &[
        "Authorization: Bearer $OPENAI_API_KEY",
        "Authorization: Bearer ${OPENAI_API_KEY}",
        "Authorization: Bearer <your-token>",
        "Authorization: Bearer {{auth_token}}",
        "Authorization: Bearer [REDACTED:AUTH_HEADER]",
        "Authorization: [REDACTED:AUTH_HEADER]",
        "Authorization: Bearer ********",
        "Authorization: Bearer header",
        "Authorization: Basic base64(user:pass)",
        "Authorization: Bearer https://datatracker.ietf.org/doc/html/rfc6750",
        "Authorization: Bearer\nContent-Type: application/json",
        "basic authentication and bearer authentication headers are validated",
    ];
    for &sample in benign_auth_samples {
        let cow = r.redact_cow(sample);
        assert!(
            matches!(cow, Cow::Borrowed(_)),
            "benign auth sample triggered FP or allocation: {sample} -> {cow}"
        );
        assert!(!r.contains_secret(sample), "contains_secret FP: {sample}");
    }
}

#[test]
fn generic_kv_adjacent_keywords_and_json_escaped_headers_redacted() {
    let r = Redactor::global();

    // Adjacent-keyword `GenericKv` edge cases (#53).
    let cases: &[(&str, [&str; 2], &str)] = &[
        (
            "x_api_key x-api-key: <value>",
            ["MySecret", "Value123"],
            "x_api_key x-api-key: [REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            "x_api_key x-api-key: <value>",
            ["mylower", "casepass"],
            "x_api_key x-api-key: [REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            "x_api_key x-api-key:<value>",
            ["MySecret", "Value123"],
            "x_api_key x-api-key:[REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            "password X-API-Key: <value>",
            ["MySecret", "Value123"],
            "password X-API-Key: [REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            r#"token "x-api-key": "<value>""#,
            ["mylower", "casepass"],
            r#"token "x-api-key": "[REDACTED:GENERIC_SECRET_KV]""#,
        ),
        (
            r#"token \"x-api-key\": \"<value>\""#,
            ["mylower", "casepass"],
            r#"token \"x-api-key\": \"[REDACTED:GENERIC_SECRET_KV]\""#,
        ),
        (
            "mytoken api_key: <value>",
            ["MySecret", "Value123"],
            "mytoken api_key: [REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            "eos_token api_key: <value>",
            ["MySecret", "Value123"],
            "eos_token api_key: [REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            "secret password x_api_key x-api-key: <value>",
            ["mylower", "casepass"],
            "secret password x_api_key x-api-key: [REDACTED:GENERIC_SECRET_KV]",
        ),
        (
            r#"{\"api_key\": \"<value>\"}"#,
            ["MyEscaped", "Secret2026"],
            r#"{\"api_key\": \"[REDACTED:GENERIC_SECRET_KV]\"}"#,
        ),
        (
            r#"{\\\"api_key\\\": \\\"<value>\\\"}"#,
            ["MyTripleE", "scaped2026"],
            r#"{\\\"api_key\\\": \\\"[REDACTED:GENERIC_SECRET_KV]\\\"}"#,
        ),
        (
            r#"密码：\"<value>\""#,
            ["MyChinese", "Escaped99"],
            r#"密码：\"[REDACTED:GENERIC_SECRET_KV]\""#,
        ),
    ];
    for &(template, parts, expected) in cases {
        let secret = parts.join("");
        let input = template.replace("<value>", &secret);
        assert_redacted_cleanly(r, &input, &secret, "GENERIC_SECRET_KV");
        assert_eq!(
            r.redact_text(&input),
            expected,
            "unexpected output for: {input}"
        );
    }

    // JSON-escaped Cookie header.
    let esc_cookie = r#"{\"Cookie\": \"session_id=sid_9f8e7d6c5b4a3210; theme=dark\"}"#;
    assert_redacted_cleanly(r, esc_cookie, "sid_9f8e7d6c5b4a3210", "COOKIE_HEADER");
    assert_eq!(
        r.redact_text(esc_cookie),
        r#"{\"Cookie\": \"session_id=[REDACTED:COOKIE_HEADER]; theme=dark\"}"#
    );

    // Linear-time adversarial check: 2,000 repeated adjacent keywords followed by a real KV secret.
    let mut chain = String::with_capacity(20_000);
    for _ in 0..2_000 {
        chain.push_str("token ");
    }
    let last = ["FinalSec", "retVal99"].join("");
    chain.push_str("x-api-key: ");
    chain.push_str(&last);
    let t0 = std::time::Instant::now();
    let out = r.redact_text(&chain);
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(!out.contains(&last));
    assert!(out.ends_with("x-api-key: [REDACTED:GENERIC_SECRET_KV]"));
    assert!(
        elapsed_ms < 500,
        "adjacent-keyword GenericKv scan unexpectedly slow: {elapsed_ms}ms"
    );
}
