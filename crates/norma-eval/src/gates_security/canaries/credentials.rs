use crate::harness::DeterministicRng;

use super::SecretCase;

pub(super) fn append_credential_cases(rng: &mut DeterministicRng, cases: &mut Vec<SecretCase>) {
    for i in 0..6usize {
        let prefix = if i % 2 == 0 {
            ["AK", "IA"].concat()
        } else {
            ["AS", "IA"].concat()
        };
        let body = rng.upper_alnum(16);
        let full = format!("{prefix}{body}");
        cases.push(SecretCase {
            category: "AWS_ACCESS_KEY",
            canary: body,
            full_text: format!("aws_cred_{i}={full}"),
            blob_only: false,
        });
    }

    for i in 0..5usize {
        let body = rng.base64url(35);
        let full = format!("{}{body}", ["AI", "za"].concat());
        cases.push(SecretCase {
            category: "GCP_API_KEY",
            canary: body,
            full_text: format!("gcp_key_{i} {full}"),
            blob_only: false,
        });
    }

    let gh_prefixes = [
        ["gh", "p_"].concat(),
        ["gh", "o_"].concat(),
        ["gh", "u_"].concat(),
        ["gh", "s_"].concat(),
        ["github_", "pat_"].concat(),
        ["github_", "pat_"].concat(),
    ];
    for (i, pref) in gh_prefixes.iter().enumerate() {
        let body = rng.alnum(38);
        let full = format!("{pref}{body}");
        cases.push(SecretCase {
            category: "GITHUB_TOKEN",
            canary: body,
            full_text: format!("gh_token_{i}={full}"),
            blob_only: false,
        });
    }

    let ai_prefixes = [
        ["sk", "-proj-"].concat(),
        ["sk", "-ant-"].concat(),
        ["sk", "-"].concat(),
        ["sk", "-proj-"].concat(),
        ["sk", "-ant-"].concat(),
        ["sk", "-"].concat(),
    ];
    for (i, pref) in ai_prefixes.iter().enumerate() {
        let body = rng.alnum(30);
        let full = format!("{pref}{body}");
        cases.push(SecretCase {
            category: "OPENAI_ANTHROPIC_KEY",
            canary: body,
            full_text: format!("llm_key_{i}: {full}"),
            blob_only: false,
        });
    }

    let slack_prefs = ["b", "p", "a", "r", "s"];
    for (i, kind) in slack_prefs.iter().enumerate() {
        let suffix = rng.alnum(18);
        let full = format!(
            "{}{kind}-123456789012-987654321098-{suffix}",
            ["xo", "x"].concat()
        );
        cases.push(SecretCase {
            category: "SLACK_TOKEN",
            canary: suffix,
            full_text: format!("slack_{i} {full}"),
            blob_only: false,
        });
    }

    let stripe_prefs = [
        ["sk_", "live_"].concat(),
        ["rk_", "live_"].concat(),
        ["sk_", "test_"].concat(),
        ["sk_", "live_"].concat(),
        ["rk_", "test_"].concat(),
    ];
    for (i, pref) in stripe_prefs.iter().enumerate() {
        let body = rng.alnum(26);
        let full = format!("{pref}{body}");
        cases.push(SecretCase {
            category: "STRIPE_KEY",
            canary: body,
            full_text: format!("stripe_{i} {full}"),
            blob_only: false,
        });
    }

    for i in 0..5usize {
        let bot_id = 610_000_000_u64 + (rng.next_u64() % 300_000_000);
        let body = rng.base64url(35);
        let full = format!("{bot_id}:{body}");
        cases.push(SecretCase {
            category: "TELEGRAM_BOT_TOKEN",
            canary: body,
            full_text: format!("tg_bot_{i} {full}"),
            blob_only: false,
        });
    }

    for i in 0..6usize {
        let scheme = if i % 2 == 0 { "Bearer" } else { "Basic" };
        let tok = format!("authTok{i}{}", rng.alnum(20));
        cases.push(SecretCase {
            category: "AUTH_HEADER",
            canary: tok.clone(),
            full_text: format!("Authorization: {scheme} {tok}"),
            blob_only: false,
        });
    }

    let pem_labels = ["RSA", "EC", "OPENSSH", "ENCRYPTED", "RSA"];
    for (i, label) in pem_labels.iter().enumerate() {
        let key_body = format!("MIIEpKeyCanary{i}{}", rng.alnum(36));
        let pem = format!(
            "{}{label} PRIVATE KEY-----\n{key_body}\n{}{label} PRIVATE KEY-----",
            ["-----BEG", "IN "].concat(),
            ["-----E", "ND "].concat()
        );
        cases.push(SecretCase {
            category: "PEM_PRIVATE_KEY",
            canary: key_body,
            full_text: pem,
            blob_only: i >= 2,
        });
    }

    let schemes = [
        "postgres", "mysql", "redis", "mongodb", "amqp", "https", "socks5",
    ];
    for (i, scheme) in schemes.iter().enumerate() {
        let pass = format!("UriPass{i}{}", rng.alnum(12));
        let full = format!("{scheme}://svcuser{i}:{pass}@db{i}.internal:5432/app");
        cases.push(SecretCase {
            category: "CREDENTIAL_URI",
            canary: pass,
            full_text: full,
            blob_only: false,
        });
    }

    for i in 0..5usize {
        let hdr = format!("eyJ{}", rng.base64url(20));
        let pay = format!("eyJ{}", rng.base64url(26));
        let sig = format!("SigCanary{i}{}", rng.base64url(22));
        let full = format!("{hdr}.{pay}.{sig}");
        cases.push(SecretCase {
            category: "JWT",
            canary: sig,
            full_text: format!("jwt_{i} {full}"),
            blob_only: false,
        });
    }

    let kv_keys = [
        "password",
        "api_key",
        "secret_key",
        "client_secret",
        "access_token",
        "refresh_token",
        "passwd",
        "private_key",
    ];
    for (i, key) in kv_keys.iter().enumerate() {
        let val = format!("KvSecret{i}{}", rng.alnum(12));
        let sep = if i % 2 == 0 { "=" } else { ": " };
        let full = if i % 3 == 0 {
            format!("{key}{sep}\"{val}\"")
        } else {
            format!("{key}{sep}{val}")
        };
        cases.push(SecretCase {
            category: "GENERIC_SECRET_KV",
            canary: val,
            full_text: full,
            blob_only: false,
        });
    }
}
