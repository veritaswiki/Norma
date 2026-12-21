use crate::harness::DeterministicRng;

pub(crate) struct CanarySecret {
    pub category: &'static str,
    pub full_text: String,
    pub canary: String,
    pub blob_only: bool,
}

pub(super) use super::g16_canaries_benign::build_benign_technical_samples;

pub(crate) fn build_g16_synthetic_canaries(rng: &mut DeterministicRng) -> Vec<CanarySecret> {
    let mut out = Vec::with_capacity(120);

    for i in 0..8usize {
        let pref = if i % 2 == 0 {
            ["AK", "IA"].concat()
        } else {
            ["AS", "IA"].concat()
        };
        let body = rng.upper_alnum(16);
        let full = format!("{pref}{body}");
        let txt = if i % 2 == 0 {
            format!("密钥{full}测试")
        } else {
            format!("aws_key_{i}={full}")
        };
        out.push(CanarySecret {
            category: "AWS_ACCESS_KEY",
            full_text: txt,
            canary: body,
            blob_only: false,
        });
    }

    for _ in 0..4usize {
        let body = rng.alnum(18);
        let full = format!("{}{body}", ["LT", "AI"].concat());
        out.push(CanarySecret {
            category: "ALIBABA_ACCESS_KEY",
            full_text: format!("阿里云密钥{full}结束"),
            canary: body,
            blob_only: false,
        });
    }
    for _ in 0..4usize {
        let body = rng.alnum(32);
        let full = format!("{}{body}", ["AK", "ID"].concat());
        out.push(CanarySecret {
            category: "TENCENT_SECRET_ID",
            full_text: format!("腾讯云{full}配置"),
            canary: body,
            blob_only: false,
        });
    }

    for i in 0..6usize {
        let body = rng.base64url(35);
        let full = format!("{}{body}", ["AI", "za"].concat());
        out.push(CanarySecret {
            category: "GCP_API_KEY",
            full_text: if i % 2 == 0 {
                format!("谷歌密钥{full}")
            } else {
                format!("gcp_key_{i}: {full}")
            },
            canary: body,
            blob_only: false,
        });
    }

    for i in 0..6usize {
        let pref = if i % 2 == 0 {
            ["gh", "p_"].concat()
        } else {
            ["github_", "pat_"].concat()
        };
        let body = rng.alnum(38);
        out.push(CanarySecret {
            category: "GITHUB_TOKEN",
            full_text: format!("仓库令牌{pref}{body}"),
            canary: body,
            blob_only: false,
        });
    }
    for i in 0..4usize {
        let body = rng.alnum(24);
        let pref = ["gl", "pat-"].concat();
        out.push(CanarySecret {
            category: "GITLAB_TOKEN",
            full_text: format!("gitlab_{i}={pref}{body}"),
            canary: body,
            blob_only: false,
        });
    }

    let provider_specs: &[(&'static str, &str, &str, usize)] = &[
        ("OPENAI_ANTHROPIC_KEY", "sk", "-proj-", 28),
        ("OPENAI_ANTHROPIC_KEY", "sk", "-ant-", 28),
        ("OPENAI_ANTHROPIC_KEY", "sk", "-proj-", 30),
        ("OPENAI_ANTHROPIC_KEY", "sk", "-ant-", 30),
        ("HUGGINGFACE_TOKEN", "hf", "_", 26),
        ("HUGGINGFACE_TOKEN", "hf", "_", 26),
        ("GROQ_API_KEY", "gsk", "_", 26),
        ("GROQ_API_KEY", "gsk", "_", 26),
        ("XAI_API_KEY", "xai", "-", 26),
        ("XAI_API_KEY", "xai", "-", 26),
        ("NPM_TOKEN", "npm", "_", 34),
        ("NPM_TOKEN", "npm", "_", 34),
        ("PYPI_TOKEN", "pypi", "-", 28),
        ("PYPI_TOKEN", "pypi", "-", 28),
        ("CLOUDFLARE_TOKEN", "cfat", "_", 26),
        ("CLOUDFLARE_TOKEN", "cfut", "_", 26),
    ];
    for (i, (cat, p1, p2, len)) in provider_specs.iter().enumerate() {
        let body = rng.alnum(*len);
        let full = format!("{p1}{p2}{body}");
        out.push(CanarySecret {
            category: cat,
            full_text: if i % 2 == 0 {
                format!("令牌{full}完成")
            } else {
                format!("token_{i}={full}")
            },
            canary: body,
            blob_only: false,
        });
    }

    for i in 0..4usize {
        let suf = rng.alnum(18);
        let full = format!("{}b-123456789012-987654321098-{suf}", ["xo", "x"].concat());
        out.push(CanarySecret {
            category: "SLACK_TOKEN",
            full_text: format!("slack_{i} {full}"),
            canary: suf,
            blob_only: false,
        });
    }
    for i in 0..4usize {
        let body = rng.alnum(26);
        let full = format!("{}{body}", ["sk_", "live_"].concat());
        out.push(CanarySecret {
            category: "STRIPE_KEY",
            full_text: format!("stripe_{i} {full}"),
            canary: body,
            blob_only: false,
        });
    }

    for i in 0..6usize {
        let h = format!("{}{}", ["ey", "J"].concat(), rng.base64url(16));
        let p = format!("{}{}", ["ey", "J"].concat(), rng.base64url(22));
        let sig = rng.base64url(24);
        out.push(CanarySecret {
            category: "JWT",
            full_text: format!("jwt_{i}={h}.{p}.{sig}"),
            canary: sig,
            blob_only: false,
        });
    }

    for i in 0..4usize {
        let tok = format!("AuthCanary{i}{}", rng.alnum(20));
        out.push(CanarySecret {
            category: "AUTH_HEADER",
            full_text: format!("Authorization: Bearer {tok}"),
            canary: tok,
            blob_only: false,
        });
    }
    for i in 0..4usize {
        let val = format!("sid_canary_{i}_{}", rng.alnum(18));
        out.push(CanarySecret {
            category: "COOKIE_HEADER",
            full_text: format!("Cookie: session={val}; HttpOnly"),
            canary: val,
            blob_only: false,
        });
    }

    for i in 0..6usize {
        let body = format!("MIIPemCanary{i}{}", rng.alnum(36));
        let pem = format!(
            "{}RSA PRIVATE KEY-----\n{body}\n{}RSA PRIVATE KEY-----",
            ["-----BEG", "IN "].concat(),
            ["-----E", "ND "].concat()
        );
        out.push(CanarySecret {
            category: "PEM_PRIVATE_KEY",
            full_text: pem,
            canary: body,
            blob_only: i >= 2,
        });
    }

    let schemes = ["postgres", "mysql", "redis", "mongodb", "amqp", "socks5"];
    for (i, sch) in schemes.iter().enumerate() {
        let pass = format!("DbPassCanary{i}{}", rng.alnum(12));
        out.push(CanarySecret {
            category: "CREDENTIAL_URI",
            full_text: format!("{sch}://admin:{pass}@10.99.0.10:5432/prod"),
            canary: pass,
            blob_only: false,
        });
    }

    for i in 0..6usize {
        let secret = format!("KvSec{i}{}", rng.alnum(14));
        out.push(CanarySecret {
            category: "GENERIC_SECRET_KV",
            full_text: format!("密码password={secret}"),
            canary: secret,
            blob_only: false,
        });
    }
    for (i, key) in ["密钥", "密码", "令牌", "私钥", "口令", "凭证"]
        .iter()
        .enumerate()
    {
        let secret = format!("ZhSec{i}{}", rng.alnum(14));
        out.push(CanarySecret {
            category: "CHINESE_KV",
            full_text: format!("{key}：{secret}"),
            canary: secret,
            blob_only: false,
        });
    }

    super::g16_canaries_pii::append_pii_and_entropy_canaries(rng, &mut out);
    out
}
