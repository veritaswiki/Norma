use std::borrow::Cow;

use super::validators_pii::luhn_check;
use super::*;

pub(super) fn assert_redacted_cleanly(
    redactor: &Redactor,
    input: &str,
    secret_fragment: &str,
    rule: &str,
) {
    let outcome = redactor
        .scan_and_redact("test_field", input, RedactMode::Redact)
        .expect("RedactMode::Redact must succeed");
    assert!(
        !outcome.sanitized.contains(secret_fragment),
        "secret fragment leaked for rule {rule}: {}",
        outcome.sanitized
    );
    assert!(
        outcome.sanitized.contains(&format!("[REDACTED:{rule}]")),
        "expected sentinel [REDACTED:{rule}] in {}",
        outcome.sanitized
    );
    assert!(
        outcome.hits.iter().any(|h| h.rule_id == rule),
        "expected hit {rule}, got {:?}",
        outcome.hits
    );
    assert!(redactor.contains_secret(input));

    // redact_cow must agree identically with scan_and_redact and return Cow::Owned.
    let cow = redactor.redact_cow(input);
    assert!(matches!(cow, Cow::Owned(_)));
    assert_eq!(cow.as_ref(), outcome.sanitized);

    // Idempotency & zero post-redaction detection (and Cow::Borrowed on re-scan).
    assert!(
        !redactor.contains_secret(&outcome.sanitized),
        "post-redaction string still triggers contains_secret: {}",
        outcome.sanitized
    );
    let re_cow = redactor.redact_cow(&outcome.sanitized);
    assert!(
        matches!(re_cow, Cow::Borrowed(_)),
        "post-redaction re-scan must be Cow::Borrowed: {}",
        outcome.sanitized
    );
    assert_eq!(redactor.redact_text(&outcome.sanitized), outcome.sanitized);

    // StrictReject must abort without echoing the secret.
    let err = redactor
        .scan_and_redact("body", input, RedactMode::StrictReject)
        .expect_err("StrictReject must reject secret");
    assert!(!err.to_string().contains(secret_fragment));
}

#[test]
fn self_test_passes() {
    Redactor::global()
        .self_test()
        .expect("built-in redactor self_test must pass");
}

#[test]
fn tier_l1_hard_secrets_detected_and_redacted() {
    let r = Redactor::global();

    let aws = ["export KEY=", "AKIA", "IOSFODNN7EXAMPLE"].concat();
    assert_redacted_cleanly(r, &aws, "IOSFODNN7EXAMPLE", "AWS_ACCESS_KEY");

    let aws_sts = ["ASIA", "1234567890ABCDEF"].concat();
    assert_redacted_cleanly(r, &aws_sts, "1234567890ABCDEF", "AWS_ACCESS_KEY");

    let ali = ["LTAI", "5tAbCdEfGhIjKlMnOpQr"].concat();
    assert_redacted_cleanly(r, &ali, "5tAbCdEfGhIjKlMnOpQr", "ALIBABA_ACCESS_KEY");

    let tencent = ["AKID", "aBcDeFgHiJkLmNoPqRsTuVwXyZ012345"].concat();
    assert_redacted_cleanly(
        r,
        &tencent,
        "aBcDeFgHiJkLmNoPqRsTuVwXyZ012345",
        "TENCENT_SECRET_ID",
    );

    let gcp = ["AIza", "SyD-9xK2mP7vQ4rT8wZ1bN5cF0hJ3lS6yD9"].concat();
    assert_redacted_cleanly(
        r,
        &gcp,
        "SyD-9xK2mP7vQ4rT8wZ1bN5cF0hJ3lS6yD9",
        "GCP_API_KEY",
    );

    let gh = ["ghp_", "1234567890abcdefghijklmnopqrstuvwxyz1234"].concat();
    assert_redacted_cleanly(
        r,
        &gh,
        "1234567890abcdefghijklmnopqrstuvwxyz",
        "GITHUB_TOKEN",
    );

    let gh_pat = ["github_pat_", "11ABCDEFG0123456789_xyz987654321"].concat();
    assert_redacted_cleanly(r, &gh_pat, "11ABCDEFG0123456789", "GITHUB_TOKEN");

    let gitlab = ["glpat-", "AbCdEfGhIjKlMnOpQrStUvWx"].concat();
    assert_redacted_cleanly(r, &gitlab, "AbCdEfGhIjKlMnOpQrStUvWx", "GITLAB_TOKEN");

    let openai = ["sk-proj-", "AbCdEfGhIjKlMnOpQrStUvWxYz012345"].concat();
    assert_redacted_cleanly(
        r,
        &openai,
        "AbCdEfGhIjKlMnOpQrStUvWxYz",
        "OPENAI_ANTHROPIC_KEY",
    );

    let anthropic = ["sk-ant-", "api03-AbCdEfGhIjKlMnOpQrStUvWxYz"].concat();
    assert_redacted_cleanly(
        r,
        &anthropic,
        "api03-AbCdEfGhIjKlMnOpQrSt",
        "OPENAI_ANTHROPIC_KEY",
    );

    let slack = ["xoxb-", "123456789012-123456789012-AbCdEfGhIjKlMnOp"].concat();
    assert_redacted_cleanly(r, &slack, "AbCdEfGhIjKlMnOp", "SLACK_TOKEN");

    let stripe_sk = ["sk_live_", "51H8aBcDeFgHiJkLmNoPqRsTuVwXyZ01"].concat();
    assert_redacted_cleanly(
        r,
        &stripe_sk,
        "51H8aBcDeFgHiJkLmNoPqRsTuVwXyZ01",
        "STRIPE_KEY",
    );

    let stripe_pk = ["pk_live_", "51H8aBcDeFgHiJkLmNoPqRsTuVwXyZ01"].concat();
    assert_redacted_cleanly(
        r,
        &stripe_pk,
        "51H8aBcDeFgHiJkLmNoPqRsTuVwXyZ01",
        "STRIPE_KEY",
    );

    let tg = ["123456789:", "AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw1"].concat();
    assert_redacted_cleanly(
        r,
        &tg,
        "AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw1",
        "TELEGRAM_BOT_TOKEN",
    );

    let hf = ["hf_", "aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567"].concat();
    assert_redacted_cleanly(
        r,
        &hf,
        "aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567",
        "HUGGINGFACE_TOKEN",
    );

    let groq = ["gsk_", "aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567"].concat();
    assert_redacted_cleanly(
        r,
        &groq,
        "aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567",
        "GROQ_API_KEY",
    );

    let xai = ["xai-", "aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567"].concat();
    assert_redacted_cleanly(r, &xai, "aBcDeFgHiJkLmNoPqRsTuVwXyZ01234567", "XAI_API_KEY");

    let npm = ["npm_", "aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789"].concat();
    assert_redacted_cleanly(r, &npm, "aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789", "NPM_TOKEN");

    let pypi = ["pypi-", "AgEIcHlwaS5vcmcAbCdEfGhIjKlMnOpQrSt123"].concat();
    assert_redacted_cleanly(
        r,
        &pypi,
        "AgEIcHlwaS5vcmcAbCdEfGhIjKlMnOpQrSt123",
        "PYPI_TOKEN",
    );

    let cf = ["cfat_", "AbCdEfGhIjKlMnOpQrStUvWxYz012345"].concat();
    assert_redacted_cleanly(
        r,
        &cf,
        "AbCdEfGhIjKlMnOpQrStUvWxYz012345",
        "CLOUDFLARE_TOKEN",
    );

    let auth = ["Authorization: Bearer ", "my_opaque_bearer_token_987654"].concat();
    assert_redacted_cleanly(r, &auth, "my_opaque_bearer_token_987654", "AUTH_HEADER");

    let standalone_bearer = ["header ", "Bearer ", "tok_9876543210abcdef"].concat();
    assert_redacted_cleanly(r, &standalone_bearer, "tok_9876543210abcdef", "AUTH_HEADER");

    // Base64("admin:SuperPass99") == "YWRtaW46U3VwZXJQYXNzOTk="
    let standalone_basic = ["curl -H Basic ", "YWRtaW46U3VwZXJQYXNzOTk="].concat();
    assert_redacted_cleanly(
        r,
        &standalone_basic,
        "YWRtaW46U3VwZXJQYXNzOTk=",
        "AUTH_HEADER",
    );

    let session = format!("{:020x}", 0x1357_2468_95ab_cdef_u64);
    let cookie = format!("Cookie: session_id={session}; theme=dark");
    assert_redacted_cleanly(r, &cookie, &session, "COOKIE_HEADER");

    let pem = [
        "prefix\n-----BEGIN ",
        "OPENSSH PRIVATE KEY-----\n",
        "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtz\n",
        "-----END ",
        "OPENSSH PRIVATE KEY-----\nsuffix",
    ]
    .concat();
    assert_redacted_cleanly(
        r,
        &pem,
        "b3BlbnNzaC1rZXktdjEAAAAABG5vbmU",
        "PEM_PRIVATE_KEY",
    );

    let pgp = [
        "-----BEGIN ",
        "PGP PRIVATE KEY BLOCK-----\n",
        "lQOYBGZ0FakePgpKeyMaterialCanary1234567890\n",
        "-----END ",
        "PGP PRIVATE KEY BLOCK-----",
    ]
    .concat();
    assert_redacted_cleanly(r, &pgp, "FakePgpKeyMaterialCanary", "PEM_PRIVATE_KEY");

    let uri = [
        "postgres://",
        "admin:SuperS3cr3tPass@",
        "db.internal:5432/norma",
    ]
    .concat();
    assert_redacted_cleanly(r, &uri, "SuperS3cr3tPass", "CREDENTIAL_URI");

    let jwt = [
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
        "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.",
        "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
    ]
    .concat();
    assert_redacted_cleanly(
        r,
        &jwt,
        "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
        "JWT",
    );

    let synthetic = format!("fixture_value_{:012}", 101);
    let kv = format!(r#"{{"password": "{synthetic}"}}"#);
    assert_redacted_cleanly(r, &kv, &synthetic, "GENERIC_SECRET_KV");
}

#[test]
fn cjk_adjacent_secret_and_pii_leaks_are_100pct_redacted() {
    let r = Redactor::global();

    // Direct CJK prefix + AWS key (EFF-06 leak #1).
    let cjk_aws = ["密钥", "AKIA", "IOSFODNN7EXAMPLE", "请勿泄露"].concat();
    assert_redacted_cleanly(r, &cjk_aws, "IOSFODNN7EXAMPLE", "AWS_ACCESS_KEY");
    assert_eq!(
        r.redact_text(&cjk_aws),
        "密钥[REDACTED:AWS_ACCESS_KEY]请勿泄露"
    );

    // Direct CJK prefix + ISO-7064 Mod 11-2 valid CN Resident IDs (EFF-06 leak #2).
    let cjk_cn_id1 = "身份证11010519491231002X请核验";
    assert_redacted_cleanly(r, cjk_cn_id1, "11010519491231002X", "CN_ID");
    assert_eq!(r.redact_text(cjk_cn_id1), "身份证[REDACTED:CN_ID]请核验");

    // 110105199001011232 is the exact ISO-7064 Mod 11-2 valid checksum for 11010519900101123*.
    let cjk_cn_id2 = "身份证110105199001011232";
    assert_redacted_cleanly(r, cjk_cn_id2, "110105199001011232", "CN_ID");
    assert_eq!(r.redact_text(cjk_cn_id2), "身份证[REDACTED:CN_ID]");

    // Invalid ISO-7064 checksum (`110105199001011234`) must NOT trigger CN_ID.
    assert!(!r.contains_secret("身份证110105199001011234"));

    // Direct CJK prefix + English KV assignment (EFF-06 leak #3).
    let cjk_en_kv = "密码password=SuperSecret123!请保密";
    assert_redacted_cleanly(r, cjk_en_kv, "SuperSecret123!", "GENERIC_SECRET_KV");
    assert_eq!(
        r.redact_text(cjk_en_kv),
        "密码password=[REDACTED:GENERIC_SECRET_KV]请保密"
    );

    // Chinese KV with colon / fullwidth colon / equals / whitespace / direct adjacency.
    let cjk_gh = ["令牌: ", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz1234"].concat();
    assert_redacted_cleanly(
        r,
        &cjk_gh,
        "1234567890abcdefghijklmnopqrstuvwxyz",
        "GITHUB_TOKEN",
    );

    let cjk_gh_direct = ["令牌", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz1234"].concat();
    assert_redacted_cleanly(
        r,
        &cjk_gh_direct,
        "1234567890abcdefghijklmnopqrstuvwxyz",
        "GITHUB_TOKEN",
    );

    let cjk_fullwidth_kv = "数据库密码：MyProdPass2026!，注意安全";
    assert_redacted_cleanly(r, cjk_fullwidth_kv, "MyProdPass2026!", "GENERIC_SECRET_KV");
    assert_eq!(
        r.redact_text(cjk_fullwidth_kv),
        "数据库密码：[REDACTED:GENERIC_SECRET_KV]，注意安全"
    );

    let cjk_direct_kv = "我的口令SuperSecret99!已更新";
    assert_redacted_cleanly(r, cjk_direct_kv, "SuperSecret99!", "GENERIC_SECRET_KV");
    assert_eq!(
        r.redact_text(cjk_direct_kv),
        "我的口令[REDACTED:GENERIC_SECRET_KV]已更新"
    );

    let cjk_is_kv = "管理员密码是AdminPass2026!完毕";
    assert_redacted_cleanly(r, cjk_is_kv, "AdminPass2026!", "GENERIC_SECRET_KV");

    // CJK-adjacent PII: card, SSN, email, URI, JWT.
    let cjk_card = "卡号4532-0151-1283-0366已绑定";
    assert_redacted_cleanly(r, cjk_card, "4532-0151-1283-0366", "PAYMENT_CARD");

    let cjk_ssn = "社安号123-45-6789登记";
    assert_redacted_cleanly(r, cjk_ssn, "123-45-6789", "US_SSN");

    let cjk_email = "邮箱sensor.alpha@test-lab.test收件";
    assert_redacted_cleanly(r, cjk_email, "sensor.alpha@test-lab.test", "EMAIL");
    assert_eq!(r.redact_text(cjk_email), "邮箱[REDACTED:EMAIL]收件");

    let cjk_uri = [
        "连接",
        "postgres://",
        "admin:SuperS3cr3tPass@",
        "db.internal:5432/app",
    ]
    .concat();
    assert_redacted_cleanly(r, &cjk_uri, "SuperS3cr3tPass", "CREDENTIAL_URI");
}

#[test]
fn tier_l2_pii_and_checksum_validation() {
    let r = Redactor::global();

    // Valid Luhn Visa card (4532-0151-1283-0366).
    let valid_cc = "card=4532-0151-1283-0366";
    assert_redacted_cleanly(r, valid_cc, "4532-0151-1283-0366", "PAYMENT_CARD");

    // Invalid Luhn (last digit incremented 6 -> 7) must NOT trigger.
    let invalid_cc = "build_id=4532-0151-1283-0367";
    assert!(!r.contains_secret(invalid_cc));

    // 13-digit ms, 16-digit us, and 19-digit ns Unix timestamps (including Luhn-valid ones!)
    // must NEVER trigger PAYMENT_CARD.
    let make_luhn_valid_ts = |prefix: &str| -> String {
        for d in b'0'..=b'9' {
            let cand = format!("{prefix}{}", char::from(d));
            let digs: Vec<u8> = cand.bytes().map(|b| b - b'0').collect();
            if luhn_check(&digs) {
                return cand;
            }
        }
        unreachable!("every numeric prefix has a valid Luhn check digit")
    };
    let luhn_us_ts = make_luhn_valid_ts("173328585012345");
    let luhn_ns_ts = make_luhn_valid_ts("173328585012345678");
    let luhn_us_kv = format!("ts_us={luhn_us_ts}");
    let luhn_ns_kv = format!("ts_ns={luhn_ns_ts}");
    for ts in [
        "created_at_ms=1733285850120",
        luhn_us_kv.as_str(),
        "ts_us_2=1699999999123456",
        luhn_ns_kv.as_str(),
        "ts_ns_2=1899999999123456789",
        "pi_approx=3.4532015112830366",
    ] {
        assert!(!r.contains_secret(ts), "timestamp/float FP on {ts}");
        assert!(matches!(r.redact_cow(ts), Cow::Borrowed(_)));
    }

    // Valid US SSN.
    let valid_ssn = "ssn: 123-45-6789";
    assert_redacted_cleanly(r, valid_ssn, "123-45-6789", "US_SSN");

    // Invalid US SSN (area 000 / 666 / 900+).
    assert!(!r.contains_secret("id: 000-12-3456"));
    assert!(!r.contains_secret("id: 666-12-3456"));
    assert!(!r.contains_secret("id: 912-12-3456"));

    // Valid ISO 7064 MOD 11-2 CN Resident ID (`11010519491231002X`).
    let valid_cn = "resident=11010519491231002X";
    assert_redacted_cleanly(r, valid_cn, "11010519491231002X", "CN_ID");

    // Invalid checksum (`110105194912310029`) must NOT trigger.
    assert!(!r.contains_secret("resident=110105194912310029"));

    // Real email redacted; allowlisted emails and git SSH remotes preserved.
    let real_email = "contact fixture.beta@dispatch.test for access";
    assert_redacted_cleanly(r, real_email, "fixture.beta@dispatch.test", "EMAIL");

    assert!(!r.contains_secret("sender=noreply@example.org"));
    assert!(!r.contains_secret("user=alice@example.com"));
    assert!(!r.contains_secret("user=bob@example.org"));
    assert!(!r.contains_secret("12345+bot@users.noreply.github.com"));
}

#[test]
fn tier_l3_high_entropy_detected() {
    let r = Redactor::global();

    let opaque = "custom_blob=kJ8mP2qR5sT9vW1xY4zA7bC0dE3fG6hI";
    assert_redacted_cleanly(
        r,
        opaque,
        "kJ8mP2qR5sT9vW1xY4zA7bC0dE3fG6hI",
        "HIGH_ENTROPY",
    );

    let value = ["9f8e7d6c5b4a3210fedc", "ba98765432109f8e7d6c"].join("");
    let hex_secret = &format!("hmac {value}");
    assert_redacted_cleanly(r, hex_secret, &value, "HIGH_ENTROPY");

    let value = ["9f8e7d6c5b4a3210fedc", "ba98765432109f8e7d6c"].join("");
    let kv_hex_secret = &format!("webhook_secret={value}");
    assert_redacted_cleanly(r, kv_hex_secret, &value, "GENERIC_SECRET_KV");

    let value = ["MyCustomS", "ecretVal99"].join("");
    let aws_secret_env = &format!("AWS_SECRET_ACCESS_KEY={value}");
    assert_redacted_cleanly(r, aws_secret_env, &value, "GENERIC_SECRET_KV");

    let value = ["MyHeaderS", "ecret2026!"].join("");
    let x_api_key = &format!("curl -H \"x-api-key: {value}\" https://api.example.com/v1");
    assert_redacted_cleanly(r, x_api_key, &value, "GENERIC_SECRET_KV");

    // Multi-secret CJK+EN compound string: all secrets redacted, CJK prose preserved, idempotent.
    let multi = [
        "配置：密钥",
        "AKIA",
        "IOSFODNN7EXAMPLE，",
        "密码password=SuperSecret123!，",
        "身份证11010519491231002X，",
        "远程=git@github.com:example/norma.git",
    ]
    .concat();
    let multi_out = r.redact_text(&multi);
    assert_eq!(
        multi_out,
        "配置：密钥[REDACTED:AWS_ACCESS_KEY]，密码password=[REDACTED:GENERIC_SECRET_KV]，身份证[REDACTED:CN_ID]，远程=git@github.com:example/norma.git"
    );
    assert!(matches!(r.redact_cow(&multi_out), Cow::Borrowed(_)));
    assert_eq!(r.redact_text(&multi_out), multi_out);
}

#[test]
fn zero_false_positives_and_zero_alloc_cow_on_benign_corpus() {
    let r = Redactor::global();
    let slot = format!("slot_key = {:040x}", 0x123456789abcdef0_u128.pow(2));
    let benign_corpus: &[&str] = &[
        // Git SSH remotes & SCP paths (EFF-06 FP fix).
        "git@github.com:example/norma.git",
        "git@gitlab.com:group/sub/project.git",
        "git@bitbucket.org:team/repo.git",
        "ssh://git@github.com/example/norma.git",
        "git+ssh://git@gitlab.com:22/org/repo.git",
        "ssh -T git@github.com",
        "git@internal-forge.corp:team/kernel.git",
        "scp build.tar.gz stage@storage.test:/tmp/release/",
        // Digests, SHAs, ULIDs, UUIDs, ETags.
        "git:a1b2c3d",
        "git:a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0",
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "blake3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        "b3:af1349b9f5f9a1a6",
        "b3:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "@blob:b3:af1349b9f5f9a1a6 kind=diff bytes=14200 tok=3610 hint=\"sqlite_wal_schema\"",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4",
        "d41d8cd98f00b204e9800998ecf8427e",
        "commit a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4 fix secret redaction",
        "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "01J9Z8X7W6V5T4S3R2Q1P0N9M8",
        "550e8400-e29b-41d4-a716-446655440000",
        "urn:uuid:6ba7b810-9dad-11d1-80b4-00c04fd430c8",
        "etag=v1:deadbeef",
        "etag=v420:0123abcd",
        // Unix timestamps (ms / us / ns).
        "ts_ms=1733285850120 ts_us=1733285850123451 ts_ns=1733285850123456785",
        // Paths, semver, IP:port.
        "/srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs",
        "/usr/local/lib/rustlib/x86_64-unknown-linux-gnu/lib/libstd.so",
        "./crates/norma-store/src/conn.rs",
        "../docs/ARCHITECTURE.md",
        "crates/norma-core/src/compiler.rs",
        "file:crates/norma-store/src/conn.rs.busy_timeout_ms = 5000",
        "svc:norma.bind_addr = \"127.0.0.1:19420\"",
        "pwd=/srv/fixture/Workspaces/norma",
        "version=v1.2.3-rc.1+20261204.e6e5ce2",
        // Placeholders & config docs.
        "api_key=YOUR_API_KEY",
        "password=CHANGE_ME",
        "token=<token>",
        "secret=REDACTED",
        "api_key=example",
        "api_key=OPENAI_API_KEY",
        "password=${DB_PASSWORD}",
        "token=[REDACTED:GITHUB_TOKEN]",
        "eos_token=\"<|endoftext|>\"",
        "eos-token=\"<|endoftext|>\"",
        "input_token=1234567890",
        "crate@1.0.0-alpha.dev",
        "private_key = /etc/norma/tls/server.key",
        // Prose & code mentioning secret/token/password terminology.
        "the password verification logic enforces strict secret redaction and token budget limits",
        "Basic Authentication and Bearer Authentication headers are validated",
        "=== NORM/1 prefix_hash=b3:0123456789abcdef epoch=3 cut_seq=1044 tok=512/2048 ===",
        "[01ARZ3ND E3 !FORBID] plugin:opencode-ide-* :: mutate|reinstall => USE \"read_only_inspect\"",
        "WHEN db:sqlite(\"SQLITE_BUSY\") -> DO [\"PRAGMA journal_mode=WAL\",\"BEGIN IMMEDIATE\"] => EXPECT \"ok\"",
        "pub fn compile_context(input: &CompileInput) -> Result<CompiledContext, CoreError>",
        "SELECT atom_id, body_hash, slot_key FROM atoms WHERE status IN ('active', 'contested') ORDER BY origin_seq ASC;",
        "CREATE VIRTUAL TABLE atoms_fts USING fts5(space_id, scope_key, body, tokenize='unicode61');",
        &slot,
        "body_hash = af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        "DeterministicFixedPointCounterfactualCreditScorer",
        "MAX_CONCURRENT_SQLITE_READ_POOL_CONNECTIONS",
        "strict_reject_secrets_enabled_for_space",
        "norma_core::epistemic::evaluate_corroboration_disjointness",
        "https://github.com/example/norma/blob/main/crates/norma-core/src/lib.rs",
        "noreply@github.com",
        "developer@example.com",
        "alerts@sub.example.org",
        // Chinese technical prose.
        "海镜台节点内存内核确定性编译，Norma内核监听127.0.0.1:19420端口支持调试器多索引架构。",
        "密钥管理模块采用零信任脱敏机制，私钥是Ed25519，密码策略为严格模式，令牌桶限流512。",
        "密码：\"请输入至少八位字符\"",
    ];

    assert!(benign_corpus.len() >= 55);

    for &sample in benign_corpus {
        let cow = r.redact_cow(sample);
        assert!(
            matches!(cow, Cow::Borrowed(_)),
            "benign sample failed zero-alloc Cow::Borrowed check: {sample} -> {cow}"
        );
        assert_eq!(cow.as_ref(), sample);

        let outcome = r
            .scan_and_redact("benign", sample, RedactMode::Redact)
            .expect("RedactMode::Redact must succeed");
        assert_eq!(
            outcome.sanitized, sample,
            "false positive modified benign sample: {sample} -> {} (hits: {:?})",
            outcome.sanitized, outcome.hits
        );
        assert!(
            outcome.hits.is_empty(),
            "false positive hit on benign sample {sample}: {:?}",
            outcome.hits
        );
        assert!(
            !r.contains_secret(sample),
            "contains_secret false positive on benign sample: {sample}"
        );
    }
}

#[test]
fn redact_cow_clean_fast_path_and_idempotency_sweep() {
    let r = Redactor::global();
    let samples = [
        "svc:norma.bind_addr = \"127.0.0.1:19420\"",
        "[01ARZ3ND E3 !FORBID] plugin:opencode-ide-* :: mutate|reinstall => USE \"read_only_inspect\"",
        "海镜台节点内存内核确定性编译，Norma内核监听127.0.0.1:19420端口支持调试器多索引架构。",
        "remote=git@github.com:example/norma.git sha=b3:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "/srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs",
    ];

    let t0 = std::time::Instant::now();
    let iters = 2_000_usize;
    let mut borrowed_count = 0_usize;
    for _ in 0..iters {
        for &s in &samples {
            if let Cow::Borrowed(b) = r.redact_cow(s) {
                borrowed_count += usize::from(b.len() == s.len());
            }
        }
    }
    let elapsed_ns = t0.elapsed().as_nanos();
    let total_ops = iters * samples.len();
    assert_eq!(borrowed_count, total_ops);
    assert!(elapsed_ns > 0);
    // Sanity check: even in debug mode 10k clean scans complete well under 2 seconds.
    assert!(
        elapsed_ns < 2_000_000_000,
        "clean fast path unexpectedly slow: {elapsed_ns}ns"
    );
}

#[test]
fn dynamic_runtime_canary_secrets_zero_leakage_across_redact_and_compile() {
    use crate::canonical::{compute_body_hash, compute_slot_key};
    use crate::compiler::{CandidateAtom, CompileInput, compile_context};
    use crate::types::{
        Atom, AtomKind, AtomValue, BlobKind, BlobMeta, Cardinality, CreditStats, EpistemicTier,
        LifecycleState, ScopeKey,
    };

    let r = Redactor::global();
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let upper = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut seed: u64 = 0x517c_c1b7_2722_0a95;
    let mut gen_chars = |table: &[u8], len: usize| -> String {
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let idx = (usize::try_from(seed >> 33).unwrap_or(0)) % table.len();
            s.push(char::from(table[idx]));
        }
        s
    };

    let aws_tail = gen_chars(upper, 16);
    let aws_canary = [String::from("AKIA"), aws_tail.clone()].concat();
    let gh_tail = gen_chars(alphabet, 36);
    let gh_canary = [String::from("ghp_"), gh_tail.clone()].concat();
    let kv_secret = gen_chars(alphabet, 22);
    let kv_canary = [String::from("password="), kv_secret.clone()].concat();
    let uri_secret = gen_chars(alphabet, 18);
    let uri_canary = [
        String::from("postgres://svc:"),
        uri_secret.clone(),
        String::from("@db.local:5432/mem"),
    ]
    .concat();
    let pem_body = gen_chars(alphabet, 48);
    let pem_canary = [
        String::from("-----BEGIN "),
        String::from("OPENSSH PRIVATE KEY-----\n"),
        pem_body.clone(),
        String::from("\n-----END "),
        String::from("OPENSSH PRIVATE KEY-----"),
    ]
    .concat();

    let cases: &[(&str, &str, &str)] = &[
        (&aws_canary, &aws_tail, "AWS_ACCESS_KEY"),
        (&gh_canary, &gh_tail, "GITHUB_TOKEN"),
        (&kv_canary, &kv_secret, "GENERIC_SECRET_KV"),
        (&uri_canary, &uri_secret, "CREDENTIAL_URI"),
        (&pem_canary, &pem_body, "PEM_PRIVATE_KEY"),
    ];
    for &(payload, fragment, rule) in cases {
        assert_redacted_cleanly(r, payload, fragment, rule);
    }

    let scope = ScopeKey::global();
    let candidates: Vec<CandidateAtom> = cases
        .iter()
        .enumerate()
        .map(|(i, &(payload, _, _))| {
            let kind = AtomKind::State {
                subject: format!("svc:canary_{i}"),
                slot: "payload".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(payload.to_string()),
            };
            let atom = Atom {
                atom_id: format!("cn{i:06x}"),
                space_id: "sec-test".to_string(),
                revision: 1,
                scope: scope.clone(),
                subjects: Atom::extract_subjects(&kind),
                slot_key: compute_slot_key("sec-test", &scope, &kind),
                body_hash: compute_body_hash(&kind),
                kind,
                tier: EpistemicTier::E2Verified,
                status: LifecycleState::Active,
                origin_seq: (i as u64) + 1,
                verified_seq: Some((i as u64) + 1),
                superseded_by: None,
                conflict_group: None,
                anchors: Vec::new(),
                credit: CreditStats::default(),
                token_len: 0,
                deref_blobs: if i == 0 {
                    vec!["b3:deadbeefcafebabe00112233".to_string()]
                } else {
                    Vec::new()
                },
                created_at_ms: 1_000,
                updated_at_ms: 1_000,
            };
            CandidateAtom {
                atom,
                struct_score_milli: 900,
                trig_score_milli: 0,
                lex_score_milli: 800,
                sem_score_milli: 0,
            }
        })
        .collect();

    let blob = BlobMeta {
        blob_id: "b3:deadbeefcafebabe00112233".to_string(),
        kind: BlobKind::DiagnosticLog,
        byte_len: 512,
        est_tokens: 128,
        ref_count: 1,
        created_seq: 1,
        hint: format!("hint {aws_canary}"),
        created_at_ms: 1_000,
    };

    let compiled = compile_context(&CompileInput {
        space_id: "sec-test".to_string(),
        session_id: "sess-canary".to_string(),
        target_scope: scope,
        head_seq: 10,
        budget_tokens: 1024,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: Vec::new(),
        candidates,
        referenced_blobs: vec![blob],
    })
    .expect("compile with dynamic canaries must succeed");

    assert!(!r.contains_secret(&compiled.full_text));
    for &(_, fragment, _) in cases {
        assert!(!compiled.full_text.contains(fragment));
        assert!(!compiled.handles_block.contains(fragment));
        assert!(!compiled.delta_block.contains(fragment));
    }
}

struct AdvRng(u64);

impl AdvRng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        usize::try_from(self.next_u64() >> 33).unwrap_or(0) % bound
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next_usize(items.len())]
    }

    fn gen_from(&mut self, alphabet: &[u8], len: usize) -> String {
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            let idx = self.next_usize(alphabet.len());
            out.push(char::from(alphabet[idx]));
        }
        out
    }

    fn gen_mixed_alnum(&mut self, len: usize) -> String {
        const UPPER: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        const LOWER: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
        const DIGIT: &[u8] = b"0123456789";
        const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

        let mut out = String::with_capacity(len);
        if len >= 3 {
            out.push(char::from(UPPER[self.next_usize(UPPER.len())]));
            out.push(char::from(LOWER[self.next_usize(LOWER.len())]));
            out.push(char::from(DIGIT[self.next_usize(DIGIT.len())]));
            for _ in 3..len {
                out.push(char::from(ALNUM[self.next_usize(ALNUM.len())]));
            }
        } else {
            out.push_str(&self.gen_from(ALNUM, len));
        }
        out
    }

    fn gen_high_entropy_32(&mut self) -> String {
        let mut pool = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        for i in (1..pool.len()).rev() {
            let j = self.next_usize(i + 1);
            pool.swap(i, j);
        }
        if let Some(pos) = (!pool[0].is_ascii_digit())
            .then(|| pool.iter().position(u8::is_ascii_digit))
            .flatten()
        {
            pool.swap(0, pos);
        }
        pool.iter().take(32).map(|&b| char::from(b)).collect()
    }

    fn gen_cn_id(&mut self) -> String {
        const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
        const CHECKS: &[u8; 11] = b"10X98765432";

        let area_head = 1 + self.next_usize(6);
        let area_tail = self.next_usize(100_000);
        let year = 1950 + self.next_usize(60);
        let month = 1 + self.next_usize(12);
        let day = 1 + self.next_usize(28);
        let seq = self.next_usize(1_000);
        let body = format!("{area_head}{area_tail:05}{year:04}{month:02}{day:02}{seq:03}");
        let mut sum = 0_u32;
        for (byte, &weight) in body.bytes().zip(WEIGHTS.iter()) {
            sum += u32::from(byte - b'0') * weight;
        }
        let check = char::from(CHECKS[(sum % 11) as usize]);
        format!("{body}{check}")
    }

    fn gen_visa_card(&mut self, hyphenated: bool) -> String {
        let mut digits = [0_u8; 16];
        digits[0] = 4;
        digits[1] = 5;
        for slot in digits.iter_mut().take(15).skip(2) {
            *slot = u8::try_from(self.next_usize(10)).unwrap_or(0);
        }
        for d in 0_u8..=9 {
            digits[15] = d;
            if luhn_check(&digits) {
                break;
            }
        }
        let mut out = String::with_capacity(19);
        for (i, &d) in digits.iter().enumerate() {
            if hyphenated && i > 0 && i % 4 == 0 {
                out.push('-');
            }
            out.push(char::from(b'0' + d));
        }
        out
    }

    fn gen_us_ssn(&mut self) -> String {
        let raw_area = 100 + self.next_usize(799);
        let area = if raw_area == 666 { 667 } else { raw_area };
        let group = 1 + self.next_usize(99);
        let serial = 1 + self.next_usize(9_999);
        format!("{area:03}-{group:02}-{serial:04}")
    }

    fn gen_secret_canary(&mut self, family: usize, iter: usize) -> (&'static str, String, String) {
        const UPPER_ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        const LOWER_ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

        match family {
            0 => {
                let prefix = if iter.is_multiple_of(2) {
                    ["AK", "IA"].concat()
                } else {
                    ["AS", "IA"].concat()
                };
                let tail = self.gen_from(UPPER_ALNUM, 16);
                let full = [prefix, tail.clone()].concat();
                ("AWS_ACCESS_KEY", full, tail)
            }
            1 => {
                let tail = self.gen_from(ALNUM, 36);
                let full = [["gh", "p_"].concat(), tail.clone()].concat();
                ("GITHUB_TOKEN", full, tail)
            }
            2 => {
                let tail = self.gen_from(ALNUM, 32);
                let full = [["sk-", "proj-"].concat(), tail.clone()].concat();
                ("OPENAI_ANTHROPIC_KEY", full, tail)
            }
            3 => {
                let tail = self.gen_from(ALNUM, 24);
                let full = [["gl", "pat-"].concat(), tail.clone()].concat();
                ("GITLAB_TOKEN", full, tail)
            }
            4 => {
                let hdr = [["ey", "J"].concat(), self.gen_from(ALNUM, 16)].concat();
                let pay = [["ey", "J"].concat(), self.gen_from(ALNUM, 18)].concat();
                let sig = self.gen_from(ALNUM, 24);
                let full = format!("{hdr}.{pay}.{sig}");
                ("JWT", full, sig)
            }
            5 => {
                let pass = self.gen_mixed_alnum(16);
                let uid = 100 + self.next_usize(900);
                let scheme = "postgres";
                let sep = "://";
                let at = "@";
                let full = format!("{scheme}{sep}svc{uid}:{pass}{at}db.internal:5432/app");
                ("CREDENTIAL_URI", full, pass)
            }
            6 => {
                let body = self.gen_mixed_alnum(44);
                let full = [
                    "-----BEGIN ",
                    "RSA PRIVATE KEY-----\n",
                    body.as_str(),
                    "\n-----END ",
                    "RSA PRIVATE KEY-----",
                ]
                .concat();
                ("PEM_PRIVATE_KEY", full, body)
            }
            7 => {
                let val = self.gen_mixed_alnum(16);
                let full = format!("password={val}");
                ("GENERIC_SECRET_KV", full, val)
            }
            8 => {
                let val = self.gen_mixed_alnum(16);
                let full = format!("数据库密码：{val}");
                ("CHINESE_KV", full, val)
            }
            9 => {
                let id = self.gen_cn_id();
                ("CN_ID", id.clone(), id)
            }
            10 => {
                let card = self.gen_visa_card(iter.is_multiple_of(2));
                ("PAYMENT_CARD", card.clone(), card)
            }
            11 => {
                let ssn = self.gen_us_ssn();
                ("US_SSN", ssn.clone(), ssn)
            }
            12 => {
                let local = format!("usr{}", self.gen_from(LOWER_ALNUM, 6));
                let dom = format!("org{}.io", self.gen_from(LOWER_ALNUM, 5));
                let email = format!("{local}@{dom}");
                ("EMAIL", email.clone(), email)
            }
            _ => {
                let tok = self.gen_high_entropy_32();
                ("HIGH_ENTROPY", tok.clone(), tok)
            }
        }
    }
}

fn assert_adversarial_redaction_invariants(
    r: &Redactor,
    case_idx: usize,
    label: &str,
    payload: &str,
    secret_fragment: &str,
) {
    assert!(
        super::prefilter::may_contain_candidate_secret(payload),
        "case {case_idx} ({label}): prefilter false negative on {payload:?}"
    );

    let outcome = r
        .scan_and_redact("adv", payload, RedactMode::Redact)
        .expect("RedactMode::Redact must succeed");
    assert!(
        !outcome.sanitized.contains(secret_fragment),
        "case {case_idx} ({label}): secret fragment leaked in {:?}",
        outcome.sanitized
    );
    assert!(
        outcome.sanitized.contains("[REDACTED:"),
        "case {case_idx} ({label}): missing [REDACTED: sentinel in {:?}",
        outcome.sanitized
    );

    let cow = r.redact_cow(payload);
    assert!(
        matches!(cow, Cow::Owned(_)),
        "case {case_idx} ({label}): redact_cow must return Cow::Owned"
    );
    assert_eq!(
        cow.as_ref(),
        outcome.sanitized,
        "case {case_idx} ({label}): redact_cow diverged from scan_and_redact"
    );

    assert!(
        r.contains_secret(payload),
        "case {case_idx} ({label}): contains_secret returned false"
    );

    assert!(
        !r.contains_secret(&outcome.sanitized),
        "case {case_idx} ({label}): post-redaction output still triggers contains_secret: {:?}",
        outcome.sanitized
    );
    assert!(
        matches!(r.redact_cow(&outcome.sanitized), Cow::Borrowed(_)),
        "case {case_idx} ({label}): post-redaction redact_cow must be Cow::Borrowed: {:?}",
        outcome.sanitized
    );
    assert_eq!(
        r.redact_text(&outcome.sanitized),
        outcome.sanitized,
        "case {case_idx} ({label}): redact_text not idempotent"
    );

    let err = r
        .scan_and_redact("adv", payload, RedactMode::StrictReject)
        .expect_err("StrictReject must reject adversarial secret");
    assert!(
        matches!(err, RedactError::SecretRejected { .. }),
        "case {case_idx} ({label}): unexpected StrictReject error: {err:?}"
    );
    assert!(
        !err.to_string().contains(secret_fragment),
        "case {case_idx} ({label}): StrictReject error leaked secret fragment"
    );
}

#[test]
fn adversarial_redaction_property_suite_1280_cases() {
    const PREFIXES: &[&str] = &[
        "密钥",
        "身份证",
        "，",
        "。",
        "【",
        "】",
        "🔐",
        "🚀",
        "👨‍👩‍👧‍👦",
        "🇨🇳",
        "🧪",
        "e\u{0301}",
        "\u{202e}",
        "\u{200d}",
        "\u{200b}",
        "\x00",
        "\x07",
        "\x0b",
        "\x1b",
        "\t",
        "\r",
        "\n",
    ];
    const SUFFIXES: &[&str] = &[
        "密钥",
        "身份证",
        "，",
        "。",
        "【",
        "】",
        "🔐",
        "🚀",
        "👨‍👩‍👧‍👦",
        "🇨🇳",
        "🧪",
        "\u{0301}e\u{0301}",
        "\u{202e}",
        "\u{200d}",
        "\u{200b}",
        "\x00",
        "\x07",
        "\x0b",
        "\x1b",
        "\t",
        "\r",
        "\n",
    ];

    let r = Redactor::global();
    let mut rng = AdvRng::new(0xA11C_E5E3_9D4B_7F21);
    let mut total_cases = 0_usize;

    for family in 0..14_usize {
        for iter in 0..70_usize {
            let (label, secret, fragment) = rng.gen_secret_canary(family, iter);
            let pre = if iter < PREFIXES.len() {
                PREFIXES[iter]
            } else {
                *rng.pick(PREFIXES)
            };
            let suf = if iter < SUFFIXES.len() {
                SUFFIXES[(iter + family) % SUFFIXES.len()]
            } else {
                *rng.pick(SUFFIXES)
            };

            let non_ws_ctrl = |s: &str| matches!(s, "\x00" | "\x07" | "\x0b" | "\x1b");
            let payload = if family == 13 && (non_ws_ctrl(pre) || non_ws_ctrl(suf)) {
                format!("{pre}\"{secret}\"{suf}")
            } else {
                format!("{pre}{secret}{suf}")
            };

            assert_adversarial_redaction_invariants(r, total_cases, label, &payload, &fragment);
            total_cases += 1;
        }
    }

    let hdr_auth = "Authorization";
    let hdr_proxy = "Proxy-Authorization";
    let sch_bearer = "Bearer";
    let sch_tok = "Token";
    let sch_api = "ApiKey";
    let pg_scheme = "postgres";
    let rd_scheme = "redis";
    let uri_sep = "://";
    let uri_at = "@";

    for target in 0..5_usize {
        for iter in 0..60_usize {
            let tok = rng.gen_mixed_alnum(18);
            let variant = iter % 5;
            let (label, payload) = match target {
                0 => {
                    let p = match variant {
                        0 => format!(r#"{{\"{hdr_auth}\": \"{sch_bearer} {tok}\"}}"#),
                        1 => format!(r#"{{\\\"{hdr_proxy}\\\": \\\"{sch_tok} {tok}\\\"}}"#),
                        2 => format!(r#"hdr\t {hdr_auth}:\n{sch_bearer} {tok}\nend"#),
                        3 => format!("q%3D1%20; {hdr_auth}: {sch_bearer} {tok}%2F%40; nl%0A"),
                        _ => format!(r#"🔐\n {{\"{hdr_auth}\": \"{sch_api} {tok}\"}}\t【ok】"#),
                    };
                    ("WRAPPED_AUTH_HEADER", p)
                }
                1 => {
                    let p = match variant {
                        0 => format!(r#"{{\"Cookie\": \"session_id={tok}; theme=dark\"}}"#),
                        1 => format!(r#"{{\\\"Set-Cookie\\\": \\\"sid={tok}; HttpOnly\\\"}}"#),
                        2 => format!(r#"req\n Cookie: session_id={tok}; theme=dark\t"#),
                        3 => format!("p=%2Fapp%20v1; Cookie: session_id={tok}%3D%40; e=%0A"),
                        _ => format!(r#"🇨🇳\t {{\"Cookie\": \"auth_sid={tok}; path=/\"}}\n"#),
                    };
                    ("WRAPPED_COOKIE_HEADER", p)
                }
                2 => {
                    let p = match variant {
                        0 => format!(r#"{{\"api_key\": \"{tok}\"}}"#),
                        1 => format!(r#"{{\\\"password\\\": \\\"{tok}\\\"}}"#),
                        2 => format!(r#"cfg\n client_secret={tok}\tend"#),
                        3 => format!("a=%20; password={tok}%3D%2F%40; b=%0A"),
                        _ => {
                            let zwsp = "\u{200b}";
                            format!(r#"🚀{zwsp}{{\\\"access_token\\\": \\\"{tok}\\\"}}\t"#)
                        }
                    };
                    ("WRAPPED_GENERIC_KV", p)
                }
                3 => {
                    let p = match variant {
                        0 => format!(r#"数据库密码：\"{tok}\""#),
                        1 => format!(r#"密钥：\\\"{tok}\\\""#),
                        2 => format!(r#"日志\n数据库密码：{tok}\t完成"#),
                        3 => format!("ctx=%20%3D; 数据库密码：{tok}%2F%40; end=%0A"),
                        _ => {
                            let rlo = "\u{202e}";
                            format!(r#"🧪{rlo}口令：\"{tok}\"\n【完】"#)
                        }
                    };
                    ("WRAPPED_CHINESE_KV", p)
                }
                _ => {
                    let uid = 100 + rng.next_usize(900);
                    let pg_dsn =
                        format!("{pg_scheme}{uri_sep}svc{uid}:{tok}{uri_at}db.local:5432/m");
                    let rd_dsn =
                        format!("{rd_scheme}{uri_sep}u{uid}:{tok}{uri_at}cache.local:6379/0");
                    let pg_pct =
                        format!("{pg_scheme}{uri_sep}svc{uid}:{tok}%2F{uri_at}db.local:5432/m");
                    let p = match variant {
                        0 => format!(r#"{{\"dsn\": \"{pg_dsn}\"}}"#),
                        1 => format!(r#"{{\\\"dsn\\\": \\\"{rd_dsn}\\\"}}"#),
                        2 => format!(r#"dsn\n {pg_dsn}\t"#),
                        3 => format!("ctx=%20%3D; dsn={pg_pct}%40%0A"),
                        _ => format!(r#"【连接】\t {{\"dsn\": \"{pg_dsn}\"}}\n"#),
                    };
                    ("WRAPPED_CREDENTIAL_URI", p)
                }
            };

            assert_adversarial_redaction_invariants(r, total_cases, label, &payload, &tok);
            total_cases += 1;
        }
    }

    assert_eq!(total_cases, 1_280);
}

#[test]
fn zero_alloc_cow_borrowed_clean_path_ratchet() {
    const EN_WORDS: &[&str] = &[
        "calm", "river", "stone", "garden", "window", "silver", "forest", "bridge", "autumn",
        "lantern", "harbor", "meadow", "breeze", "canvas", "planet", "shadow", "valley", "island",
        "market", "orchard",
    ];
    const CJK_PHRASES: &[&str] = &[
        "清晨微风拂过湖面",
        "山谷云雾缓缓散开",
        "书页记录着季节更替",
        "列车平稳驶过桥梁",
        "花园里开满白色雏菊",
        "雨后的石板路十分清澈",
        "远处的灯塔照亮港口",
        "茶香在安静的房间弥漫",
    ];
    const EMOJIS: &[&str] = &[
        "🚀",
        "✨",
        "🎉",
        "🌿",
        "🌊",
        "⛰️",
        "☀️",
        "🎵",
        "🧪",
        "🇨🇳",
        "👨‍👩‍👧‍👦",
    ];
    const CTRL_SEPS: &[&str] = &["\t", "\r", "\n", "\x00", "\x07", "\x0b", "\x1b"];
    const STATUSES: &[&str] = &["active", "ready", "idle", "synced", "queued"];

    let r = Redactor::global();
    let mut rng = AdvRng::new(0x5EED_C1EA_4040_CAFE);

    let assert_zero_alloc_clean = |s: &str, require_prefilter_reject: bool| {
        if require_prefilter_reject {
            assert!(
                !super::prefilter::may_contain_candidate_secret(s),
                "trigger-free clean input unexpectedly passed prefilter: {s:?}"
            );
        }
        let cow = r.redact_cow(s);
        match cow {
            Cow::Borrowed(b) => {
                assert!(
                    std::ptr::eq(b.as_ptr(), s.as_ptr()),
                    "Cow::Borrowed pointer did not match input for {s:?}"
                );
                assert_eq!(
                    b.len(),
                    s.len(),
                    "Cow::Borrowed length did not match input for {s:?}"
                );
            }
            Cow::Owned(o) => {
                panic!("clean input allocated Cow::Owned: {s:?} -> {o:?}");
            }
        }
        assert!(
            !r.contains_secret(s),
            "contains_secret false positive on clean input: {s:?}"
        );
    };

    let mut checked = 0_usize;

    let short_samples: &[&str] = &[
        "", "a", "ok", "hi!", "123", "xy", "z", "0", "ab cd", "true", "null", "fn()", "x=1", "@a",
        "a:b", "rust", "norma", "vec", "map", "end",
    ];
    for &s in short_samples {
        assert_zero_alloc_clean(s, true);
        checked += 1;
    }

    for _ in 0..36_usize {
        let mut s = String::new();
        for w in 0..8_usize {
            if w > 0 {
                s.push(' ');
            }
            s.push_str(rng.pick(EN_WORDS));
        }
        s.push('.');
        assert_zero_alloc_clean(&s, true);
        checked += 1;
    }

    for _ in 0..36_usize {
        let a = *rng.pick(CJK_PHRASES);
        let b = *rng.pick(CJK_PHRASES);
        let s = format!("{a}，{b}。");
        assert_zero_alloc_clean(&s, true);
        checked += 1;
    }

    for _ in 0..20_usize {
        let mut s = String::new();
        for i in 0..5_usize {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(rng.pick(EMOJIS));
        }
        assert_zero_alloc_clean(&s, true);
        checked += 1;
    }

    for i in 0..20_usize {
        let sep = CTRL_SEPS[i % CTRL_SEPS.len()];
        let w1 = *rng.pick(EN_WORDS);
        let w2 = *rng.pick(EN_WORDS);
        let s = format!("{w1}{sep}{w2}{sep}ok");
        assert_zero_alloc_clean(&s, true);
        checked += 1;
    }

    for i in 0..48_usize {
        let step = 1 + rng.next_usize(99);
        let s = format!(
            "pub fn compute_step_{i}(count: usize) -> usize {{ count.saturating_add({step}) }}"
        );
        assert_zero_alloc_clean(&s, false);
        checked += 1;
    }

    for i in 0..48_usize {
        let lim = 10 + rng.next_usize(90);
        let s = format!(
            "SELECT atom_id, revision FROM atoms WHERE space_id = 'space_{i}' ORDER BY origin_seq ASC LIMIT {lim};"
        );
        assert_zero_alloc_clean(&s, false);
        checked += 1;
    }

    for i in 0..48_usize {
        let st = *rng.pick(STATUSES);
        let retries = rng.next_usize(5);
        let s = format!(
            r#"{{"node_id": {i}, "status": "{st}", "retries": {retries}, "healthy": true}}"#
        );
        assert_zero_alloc_clean(&s, false);
        checked += 1;
    }

    assert!(
        checked >= 256,
        "expected >= 256 clean-path ratchet cases, got {checked}"
    );
}
