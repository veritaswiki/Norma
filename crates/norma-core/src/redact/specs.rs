use regex::{Regex, RegexSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedactMode {
    Redact,
    StrictReject,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactHit {
    pub rule_id: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactOutcome {
    pub sanitized: String,
    pub hits: Vec<RedactHit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedactError {
    SecretRejected { rule_id: String, field: String },
}

impl std::fmt::Display for RedactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SecretRejected { rule_id, field } => {
                write!(f, "secret rejected by rule {rule_id} in field {field}")
            }
        }
    }
}

impl std::error::Error for RedactError {}

#[derive(Clone, Copy, Debug)]
pub(super) enum RuleKind {
    Direct,
    TrailingBoundary,
    CredentialUri,
    AuthHeader,
    StandaloneAuth,
    CookieHeader,
    AlibabaKey,
    OpenAiKey,
    TelegramToken,
    PypiToken,
    CloudflareToken,
    GenericKv,
    ChineseKv,
    PaymentCard,
    UsSsn,
    CnId,
    Email,
}

pub(super) struct CompiledRule {
    pub(super) rule_id: &'static str,
    pub(super) priority: u8,
    pub(super) kind: RuleKind,
    pub(super) regex: Regex,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SpanMatch {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) priority: u8,
    pub(super) rule_id: &'static str,
}

pub(super) fn compile_rules() -> (RegexSet, Vec<CompiledRule>) {
    macro_rules! rule_specs {
        ($($id:literal, $p:literal, $k:ident, $re:literal;)*) => {
            &[$(($id, $p, RuleKind::$k, $re)),*]
        };
    }
    let specs: &[(&'static str, u8, RuleKind, &'static str)] = rule_specs! {
        "PEM_PRIVATE_KEY", 0, Direct, r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?[A-Z0-9 ]*-----.*?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?[A-Z0-9 ]*-----";
        "PEM_PRIVATE_KEY", 1, Direct, r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?[A-Z0-9 ]*-----";
        "CREDENTIAL_URI", 3, CredentialUri, r#"(?i)(?-u:\b)(?:postgres|postgresql|mysql|mariadb|redis|rediss|mongodb(?:\+srv)?|amqps?|https?|ftps?|sftp|ssh|socks5h?|socks4a?|clickhouse|mssql|oracle|ldaps?|nats|kafka)://[^:\s/@"']+:([^@\s/"']+)@"#;
        "AUTH_HEADER", 4, AuthHeader, r#"(?i)(?-u:\b)(?:Proxy[-_])?Authorization(?:\\*["'])?[ \t]*[:=：](?:[ \t]*(?:\r?\n|(?:\\r)?\\n))?[ \t]*(?:\\*["'])?[ \t]*((?:Bearer|Basic|Token|Api[-_]?Key)(?:[ \t]+|[ \t]*(?:\r?\n|(?:\\r)?\\n)[ \t]*)([A-Za-z0-9._~+/=:@!$&*?%#-]{6,}))"#;
        "COOKIE_HEADER", 4, CookieHeader, r#"(?i)(?-u:\b)(?:set-)?cookie(?:\\*["'])?[ \t]*:[ \t]*(?:\\*["'])?([^\r\n"'\\]{12,})"#;
        "AUTH_HEADER", 5, StandaloneAuth, r"(?i)(?-u:\b)((?:Bearer|Basic)[ \t]+([A-Za-z0-9._~+/=-]{12,}))";
        "AWS_ACCESS_KEY", 5, Direct, r"(?-u:\b)(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}(?-u:\b)";
        "ALIBABA_ACCESS_KEY", 5, AlibabaKey, r"(?-u:\b)LTAI[0-9A-Za-z]{16,24}(?-u:\b)";
        "TENCENT_SECRET_ID", 5, Direct, r"(?-u:\b)AKID[0-9A-Za-z]{28,40}(?-u:\b)";
        "GCP_API_KEY", 5, TrailingBoundary, r"(?-u:\b)AIza[0-9A-Za-z_-]{35}";
        "GITHUB_TOKEN", 5, TrailingBoundary, r"(?-u:\b)(?:gh[pousr]_[A-Za-z0-9_]{36,}|github_pat_[A-Za-z0-9_]{22,})";
        "GITLAB_TOKEN", 5, TrailingBoundary, r"(?-u:\b)gl(?:pat|oas|rt|dt)-[A-Za-z0-9_-]{20,}";
        "OPENAI_ANTHROPIC_KEY", 5, OpenAiKey, r"(?-u:\b)sk-(?:proj-|ant-|svcacct-|admin-|none-)?[A-Za-z0-9_-]{20,}";
        "SLACK_TOKEN", 5, TrailingBoundary, r"(?-u:\b)(?:xox[baprs]-[0-9A-Za-z-]{10,}|xapp-\d-[A-Za-z0-9-]{16,})";
        "STRIPE_KEY", 5, Direct, r"(?-u:\b)(?:[srp]k_(?:live|test)|whsec)_[0-9A-Za-z]{20,}(?-u:\b)";
        "TELEGRAM_BOT_TOKEN", 5, TelegramToken, r"(?-u:\b)\d{8,10}:[A-Za-z0-9_-]{35}";
        "HUGGINGFACE_TOKEN", 5, Direct, r"(?-u:\b)hf_[A-Za-z0-9]{20,}(?-u:\b)";
        "GROQ_API_KEY", 5, Direct, r"(?-u:\b)gsk_[A-Za-z0-9]{20,}(?-u:\b)";
        "XAI_API_KEY", 5, TrailingBoundary, r"(?-u:\b)xai-[A-Za-z0-9_-]{20,}";
        "NPM_TOKEN", 5, Direct, r"(?-u:\b)npm_[A-Za-z0-9]{30,}(?-u:\b)";
        "PYPI_TOKEN", 5, PypiToken, r"(?-u:\b)pypi-[A-Za-z0-9_-]{20,}";
        "CLOUDFLARE_TOKEN", 5, CloudflareToken, r"(?-u:\b)(?:cf(?:at|ut)?_[A-Za-z0-9_-]{20,}|v1\.0-[0-9a-fA-F]{16,}-[0-9a-fA-F]{32,})";
        "JWT", 6, TrailingBoundary, r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}";
        "GENERIC_SECRET_KV", 15, GenericKv, r#"(?i)(?:api[_-]?key|apikey|api[_-]?secret|secret[_-]?key|client[_-]?secret|app[_-]?secret|access[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|bearer[_-]?token|session[_-]?token|api[_-]?token|private[_-]?key|signing[_-]?key|master[_-]?key|encryption[_-]?key|password|passwd|pwd|passphrase|secret|token)(?:\\*["'])?[ \t]*(?:([:=：])[ \t]*|[ \t]+)(?:"([^"\r\n]{6,})"|'([^'\r\n]{6,})'|\\+"([^"\\\r\n]{6,})|((?:[A-Za-z0-9_./+~@#$%^&*!?:=-]*\[REDACTED:[A-Z0-9_-]+\][A-Za-z0-9_./+~@#$%^&*!?:=-]*)+|[A-Za-z0-9_./+~@#$%^&*!?:=-]{6,}))"#;
        "GENERIC_SECRET_KV", 15, ChineseKv, r#"(?:密钥|秘钥|密码|口令|令牌|私钥|凭证)[ \t]*(?:([:=：])[ \t]*|(?:为|是)[ \t]*)?(?:"([^"\r\n]{6,})"|'([^'\r\n]{6,})'|\\+"([^"\\\r\n]{6,})|((?:[A-Za-z0-9_./+~@#$%^&*!?:=-]*\[REDACTED:[A-Z0-9_-]+\][A-Za-z0-9_./+~@#$%^&*!?:=-]*)+|[A-Za-z0-9_./+~@#$%^&*!?:=-]{6,}))"#;
        "CN_ID", 24, CnId, r"(?-u:\b)[1-9]\d{5}(?:19|20)\d{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01])\d{3}[\dXx](?-u:\b)";
        "PAYMENT_CARD", 25, PaymentCard, r"(?-u:\b)(?:\d[ -]?){12,18}\d(?-u:\b)";
        "US_SSN", 25, UsSsn, r"(?-u:\b)\d{3}-\d{2}-\d{4}(?-u:\b)";
        "EMAIL", 30, Email, r"(?-u:\b)[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+(?-u:\b)";
    };
    let set = RegexSet::new(specs.iter().map(|s| s.3)).unwrap_or_else(|_| RegexSet::empty());
    let rules = specs
        .iter()
        .filter_map(|&(rule_id, priority, kind, pat)| {
            Regex::new(pat).ok().map(|regex| CompiledRule {
                rule_id,
                priority,
                kind,
                regex,
            })
        })
        .collect();
    (set, rules)
}
