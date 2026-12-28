use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use norma_core::{
    AtomKind, AtomValue, Cardinality, CompactStep, GuardPolarity, MAX_OPERATOR_STEPS,
    MAX_PREFIX_RATIO_MILLI, RedactMode, ScopeKey, WitnessKind, days_from_civil, format_iso_date,
    parse_iso_date,
};
use norma_store::{DurabilityMode, StoreConfig};

use crate::error::CliError;

pub struct Cli {
    pub data_dir: Option<PathBuf>,
    pub durability: CliDurability,
    pub strict_reject_secrets: bool,
    pub command: Command,
}

// Arguments can contain raw queries, evidence, and local paths before redaction.
impl fmt::Debug for Cli {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cli")
            .field("durability", &self.durability)
            .field("strict_reject_secrets", &self.strict_reject_secrets)
            .field("command", &self.command)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliDurability {
    Normal,
    Full,
    BulkIngest,
}

impl From<CliDurability> for DurabilityMode {
    fn from(v: CliDurability) -> Self {
        match v {
            CliDurability::Normal => Self::Normal,
            CliDurability::Full => Self::Full,
            CliDurability::BulkIngest => Self::BulkIngest,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliCardinality {
    Single,
    Set,
}

impl From<CliCardinality> for Cardinality {
    fn from(v: CliCardinality) -> Self {
        match v {
            CliCardinality::Single => Self::Single,
            CliCardinality::Set => Self::Set,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliGuardPolarity {
    Require,
    Forbid,
}

impl From<CliGuardPolarity> for GuardPolarity {
    fn from(v: CliGuardPolarity) -> Self {
        match v {
            CliGuardPolarity::Require => Self::Require,
            CliGuardPolarity::Forbid => Self::Forbid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompileFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliAtomKind {
    State,
    Operator,
    Guard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliValueType {
    Literal,
    Int,
    Bool,
    Sym,
    BlobRef,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Jsonl,
    Nmg1Backup,
    MarkdownWiki,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportFormat {
    Jsonl,
}

pub enum Command {
    Serve(ServeArgs),
    Mcp(McpArgs),
    Compile(CompileArgs),
    Recall(RecallArgs),
    Explain(RecallArgs),
    Diagnose(DiagnoseArgs),
    Assert(Box<AssertArgs>),
    Transition(Box<TransitionArgs>),
    FeedbackNote(FeedbackNoteArgs),
    Deref(DerefArgs),
    Inspect(InspectArgs),
    Doctor(DoctorArgs),
    Bench(BenchArgs),
    Export(ExportArgs),
    Import(ImportArgs),
    IngestSessions(IngestSessionsArgs),
    Compact(CompactArgs),
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Serve(args) => return f.debug_tuple("Serve").field(args).finish(),
            Self::Mcp(_) => "Mcp",
            Self::Compile(_) => "Compile",
            Self::Recall(_) => "Recall",
            Self::Explain(_) => "Explain",
            Self::Diagnose(_) => "Diagnose",
            Self::Assert(_) => "Assert",
            Self::Transition(_) => "Transition",
            Self::FeedbackNote(_) => "FeedbackNote",
            Self::Deref(_) => "Deref",
            Self::Inspect(_) => "Inspect",
            Self::Doctor(_) => "Doctor",
            Self::Bench(_) => "Bench",
            Self::Export(_) => "Export",
            Self::Import(_) => "Import",
            Self::IngestSessions(_) => "IngestSessions",
            Self::Compact(_) => "Compact",
        };
        f.debug_tuple(name).finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct DiagnoseArgs {
    pub scope: ScopeArgs,
    pub query: String,
    pub budget: u32,
    pub db: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug)]
pub struct IngestSessionsArgs {
    pub space: String,
    pub format: String,
    pub input: PathBuf,
    pub db: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug)]
pub struct ScopeArgs {
    pub space: String,
    pub workspace: Option<String>,
    pub repo: Option<String>,
    pub task: Option<String>,
    pub session: Option<String>,
}

impl ScopeArgs {
    pub fn to_scope_key(&self) -> ScopeKey {
        build_recall_scope(
            None,
            self.workspace.as_deref(),
            self.repo.as_deref(),
            self.task.as_deref(),
            self.session.as_deref(),
        )
    }
}

pub struct ServeArgs {
    pub uds: Option<PathBuf>,
    pub uds_upstream: Option<PathBuf>,
    pub bind: Option<SocketAddr>,
    pub allowed_hosts: Vec<String>,
    pub auth_token: Option<String>,
    pub allow_non_loopback: bool,
    pub max_in_flight: usize,
}

impl fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeArgs")
            .field("has_uds", &self.uds.is_some())
            .field("has_uds_upstream", &self.uds_upstream.is_some())
            .field("has_bind", &self.bind.is_some())
            .field("allowed_host_count", &self.allowed_hosts.len())
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("allow_non_loopback", &self.allow_non_loopback)
            .field("max_in_flight", &self.max_in_flight)
            .finish()
    }
}

#[derive(Debug)]
pub struct McpArgs {
    pub harness: String,
    pub agent: String,
    pub session: String,
}

#[derive(Debug)]
pub struct CompileArgs {
    pub scope: ScopeArgs,
    pub symbols: Vec<String>,
    pub query: String,
    pub max_tokens: u32,
    pub prefix_ratio: f64,
    pub prev_frame: Option<String>,
    pub known_prefix_hash: Option<String>,
    pub include_quarantine: bool,
    pub check_file_anchors: bool,
    pub workspace_dir: Option<PathBuf>,
    pub question_date: Option<String>,
    pub reference_timestamp_ms: Option<i64>,
    pub format: CompileFormat,
}

#[derive(Debug)]
pub struct RecallArgs {
    pub query: String,
    pub space: String,
    pub scope: Option<String>,
    pub workspace: Option<String>,
    pub repo: Option<String>,
    pub task: Option<String>,
    pub session: Option<String>,
    pub symbols: Vec<String>,
    pub limit: usize,
    pub include_quarantine: bool,
    pub check_file_anchors: bool,
    pub workspace_dir: Option<PathBuf>,
    pub explain: bool,
    pub question_date: Option<String>,
    pub reference_timestamp_ms: Option<i64>,
    pub db: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug)]
pub struct AssertArgs {
    pub scope: ScopeArgs,
    pub kind: CliAtomKind,
    pub subject: Option<String>,
    pub slot: Option<String>,
    pub cardinality: CliCardinality,
    pub value: Option<String>,
    pub value_type: CliValueType,
    pub domain: Option<String>,
    pub match_terms: Vec<String>,
    pub steps: Vec<String>,
    pub postcondition: Option<String>,
    pub target: Option<String>,
    pub polarity: Option<CliGuardPolarity>,
    pub rule: Option<String>,
    pub redirect: Option<String>,
    pub hard_pin: bool,
    pub witness: String,
    pub evidence_ref: String,
    pub read_cut_seq: u64,
    pub supersedes_id: Option<String>,
    pub expected_rev: Option<u64>,
    pub lease_seconds: Option<u64>,
    pub anchor_file: Option<String>,
    pub anchor_digest: Option<String>,
    pub workspace_dir: Option<PathBuf>,
    pub update_atom_id: Option<String>,
    pub override_supersession: bool,
    pub blob_ids: Vec<String>,
    pub json: bool,
}

#[derive(Debug)]
pub struct TransitionArgs {
    pub space: Option<String>,
    pub atom_id: Option<String>,
    pub expected_rev: Option<u64>,
    pub action: String,
    pub target_tier: Option<String>,
    pub source_event_seqs: Vec<u64>,
    pub new_atom_id: Option<String>,
    pub retention_seq_delta: Option<u64>,
    pub witness: Option<String>,
    pub evidence_ref: String,
    pub reason: Option<String>,
    pub anchor_file: Option<String>,
    pub anchor_digest: Option<String>,
    pub workspace_dir: Option<PathBuf>,
    pub lease_seconds: Option<u64>,
    pub session: Option<String>,
    pub json: bool,
}

#[derive(Debug)]
pub struct DerefArgs {
    pub space: Option<String>,
    pub atoms: Vec<String>,
    pub blobs: Vec<String>,
    pub byte_offset: usize,
    pub byte_limit: usize,
    pub include_provenance: bool,
    pub include_quarantined: bool,
    pub include_superseded: bool,
}

#[derive(Debug)]
pub struct InspectArgs {
    pub space: Option<String>,
    pub atom: Option<String>,
    pub quarantined: bool,
    pub contested: bool,
    pub drifted: bool,
    pub events: usize,
    pub verify_chain: bool,
    pub verify_projection: bool,
}

#[derive(Debug)]
pub struct DoctorArgs {
    pub uds: Option<PathBuf>,
    pub workspace: Option<PathBuf>,
    pub space: Option<String>,
    pub json: bool,
}

#[derive(Debug)]
pub struct FeedbackNoteArgs {
    pub scope: ScopeArgs,
    pub subject: String,
    pub slot: String,
    pub value: String,
    pub evidence_ref: String,
    pub frame_id: Option<String>,
    pub json: bool,
}

#[derive(Debug)]
pub struct BenchArgs {
    pub records: usize,
    pub edges: usize,
    pub concurrency: usize,
    pub iterations: usize,
    pub threads: Vec<usize>,
    pub json: bool,
}

#[derive(Debug)]
pub struct ExportArgs {
    pub out: PathBuf,
    pub format: ExportFormat,
    pub space: Option<String>,
    pub include_superseded: bool,
}

#[derive(Debug)]
pub struct ImportArgs {
    pub input: Option<PathBuf>,
    pub format: ImportFormat,
    pub verify_only: bool,
    pub all: bool,
    pub nowledge: bool,
    pub agents: bool,
    pub db: Option<PathBuf>,
    pub nowledge_url: Option<String>,
    pub nowledge_content_db: Option<PathBuf>,
    pub max_blob_bytes: Option<usize>,
    pub dry_run: bool,
    pub json: bool,
}

#[derive(Debug)]
pub struct CompactArgs {
    pub db: Option<PathBuf>,
    pub dry_run: bool,
    pub keep_events: bool,
    pub prune_diagnostic_logs: bool,
    pub json: bool,
}

fn err_arg(msg: impl Into<String>) -> CliError {
    CliError::InvalidArgument(msg.into())
}

fn opt_trim(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn req_str(v: &Option<String>, flag: &str, kind: &str) -> Result<String, CliError> {
    opt_trim(v.as_deref()).ok_or_else(|| err_arg(format!("{flag} is required for --kind {kind}")))
}

pub(crate) fn resolve_data_dir_with<F: Fn(&str) -> Option<String>>(
    explicit: Option<PathBuf>,
    env_get: F,
) -> Result<PathBuf, CliError> {
    if let Some(d) = explicit {
        return (!d.as_os_str().is_empty())
            .then_some(d)
            .ok_or_else(|| err_arg("--data-dir must not be empty"));
    }
    for (var, sub) in [("XDG_DATA_HOME", "norma"), ("HOME", ".local/share/norma")] {
        if let Some(v) = env_get(var).filter(|s| !s.trim().is_empty()) {
            return Ok(PathBuf::from(v).join(sub));
        }
    }
    Ok(std::env::current_dir()?.join(".norma"))
}

pub fn resolve_data_dir_with_db(
    db: Option<&Path>,
    explicit: Option<PathBuf>,
) -> Result<PathBuf, CliError> {
    let Some(p) = db else {
        return resolve_data_dir_with(explicit, |k| std::env::var(k).ok());
    };
    if p.as_os_str().is_empty() {
        return Err(err_arg("--db must not be empty"));
    }
    if p.file_name()
        .is_some_and(|n| n == "nmg1.seg" || n == "norma.db")
    {
        let dir = p.parent().filter(|d| !d.as_os_str().is_empty());
        return Ok(dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf));
    }
    let ext = p
        .extension()
        .is_some_and(|e| ["seg", "db"].iter().any(|x| e.eq_ignore_ascii_case(x)));
    if p.is_file() || ext {
        return Err(err_arg(format!(
            "--db '{}' must point to a data directory or a '.../nmg1.seg' file path",
            p.display()
        )));
    }
    Ok(p.to_path_buf())
}

pub fn build_store_config_with_db(cli: &Cli, db: Option<&Path>) -> Result<StoreConfig, CliError> {
    let mode = if cli.strict_reject_secrets {
        RedactMode::StrictReject
    } else {
        RedactMode::Redact
    };
    let dir = resolve_data_dir_with_db(db, cli.data_dir.clone())?;
    Ok(StoreConfig::new(dir)
        .with_durability(cli.durability.into())
        .with_redact_mode(mode))
}

pub fn parse_loopback_http_url(raw: &str) -> Result<Option<String>, CliError> {
    let t = raw.trim().trim_end_matches('/');
    if t.is_empty()
        || ["none", "off", "disabled"]
            .iter()
            .any(|k| t.eq_ignore_ascii_case(k))
    {
        return Ok(None);
    }
    let Some(rest) = t
        .strip_prefix("http://")
        .or_else(|| t.strip_prefix("HTTP://"))
    else {
        return Err(err_arg(format!(
            "--nowledge-url '{t}' must be a loopback http:// URL (or 'none')"
        )));
    };
    let a = rest.split('/').next().unwrap_or("");
    let ok_chars = !a.is_empty()
        && !a
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b'@' | b'?' | b'#'));
    let ok_host = if let Some(v6) = a.strip_prefix("[::1]") {
        v6.is_empty()
            || v6
                .strip_prefix(':')
                .is_some_and(|p| p.parse::<u16>().is_ok())
    } else {
        let (h, p) = a.split_once(':').map_or((a, None), |(h, p)| (h, Some(p)));
        let ok_p =
            p.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok());
        (h == "127.0.0.1" || h.eq_ignore_ascii_case("localhost")) && ok_p
    };
    if !(ok_chars && ok_host) {
        return Err(err_arg(format!(
            "--nowledge-url '{t}' rejected: only loopback hosts (127.0.0.1, localhost, [::1]) are permitted"
        )));
    }
    Ok(Some(t.to_string()))
}

#[must_use]
pub fn build_recall_scope(
    scope: Option<&str>,
    ws: Option<&str>,
    repo: Option<&str>,
    task: Option<&str>,
    sess: Option<&str>,
) -> ScopeKey {
    let mut k = scope.map(ScopeKey::from_canonical).unwrap_or_default();
    for (slot, raw) in [
        (&mut k.workspace, ws),
        (&mut k.repo, repo),
        (&mut k.task, task),
        (&mut k.session, sess),
    ] {
        if let Some(v) = opt_trim(raw) {
            *slot = Some(v);
        }
    }
    k
}

pub fn parse_prefix_ratio_milli(ratio: f64) -> Result<u32, CliError> {
    if !ratio.is_finite() || !(0.0..=0.8).contains(&ratio) {
        return Err(err_arg(format!(
            "--prefix-ratio must be finite and in 0.0..=0.8, got {ratio}"
        )));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(((ratio * 1_000.0).round() as u32).min(MAX_PREFIX_RATIO_MILLI))
}

pub fn parse_atom_value(vt: CliValueType, raw: &str) -> Result<AtomValue, CliError> {
    let t = raw.trim();
    match vt {
        CliValueType::Literal => Ok(AtomValue::Literal(raw.to_string())),
        CliValueType::Int => t
            .parse()
            .map(AtomValue::Int)
            .map_err(|e| err_arg(format!("invalid integer --value '{raw}': {e}"))),
        CliValueType::Bool => match t.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(AtomValue::Bool(true)),
            "false" | "0" | "no" => Ok(AtomValue::Bool(false)),
            _ => Err(err_arg(format!(
                "invalid boolean --value '{raw}' (expected true/false)"
            ))),
        },
        CliValueType::Sym if !t.is_empty() => Ok(AtomValue::Sym(t.to_string())),
        CliValueType::BlobRef if !t.is_empty() => Ok(AtomValue::BlobRef(t.to_string())),
        _ => Err(err_arg(format!(
            "--value for value-type '{}' must not be empty",
            if vt == CliValueType::Sym {
                "sym"
            } else {
                "blob_ref"
            }
        ))),
    }
}

pub fn parse_compact_step(raw: &str) -> Result<CompactStep, CliError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(err_arg("--step must not be empty"));
    }
    let (cmd, expect) = t
        .split_once("=>")
        .map_or((t, None), |(c, e)| (c.trim(), opt_trim(Some(e))));
    if cmd.is_empty() {
        return Err(err_arg("--step command before '=>' must not be empty"));
    }
    Ok(CompactStep {
        cmd: cmd.to_string(),
        expect,
    })
}

pub fn build_atom_kind(args: &AssertArgs) -> Result<AtomKind, CliError> {
    let kind = match args.kind {
        CliAtomKind::State => {
            let raw = args
                .value
                .as_deref()
                .ok_or_else(|| err_arg("--value is required for --kind state"))?;
            AtomKind::State {
                subject: req_str(&args.subject, "--subject", "state")?,
                slot: req_str(&args.slot, "--slot", "state")?,
                cardinality: args.cardinality.into(),
                value: parse_atom_value(args.value_type, raw)?,
            }
        }
        CliAtomKind::Operator => {
            let (dom, post) = (
                req_str(&args.domain, "--domain", "operator")?,
                req_str(&args.postcondition, "--postcondition", "operator")?,
            );
            if args.steps.len() > MAX_OPERATOR_STEPS {
                return Err(err_arg(format!(
                    "--step specified {} times, exceeding maximum {MAX_OPERATOR_STEPS}",
                    args.steps.len()
                )));
            }
            let steps = args
                .steps
                .iter()
                .map(|s| parse_compact_step(s))
                .collect::<Result<Vec<_>, _>>()?;
            let terms = args
                .match_terms
                .iter()
                .filter_map(|t| opt_trim(Some(t)))
                .collect();
            AtomKind::try_operator(dom, terms, steps, post)?
        }
        CliAtomKind::Guard => AtomKind::Guard {
            target: req_str(&args.target, "--target", "guard")?,
            polarity: args
                .polarity
                .ok_or_else(|| err_arg("--polarity <require|forbid> is required for --kind guard"))?
                .into(),
            rule: req_str(&args.rule, "--rule", "guard")?,
            redirect: opt_trim(args.redirect.as_deref()),
            hard_pin: args.hard_pin,
        },
    };
    kind.validate()?;
    Ok(kind)
}

pub fn parse_question_date_ms(raw: &str) -> Result<(String, i64), CliError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(err_arg("--question-date must not be empty"));
    }
    if t.len() > 10 && !matches!(t.as_bytes().get(10), Some(b'T' | b't' | b' ')) {
        return Err(err_arg(format!(
            "invalid --question-date '{raw}' (expected ISO date YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS)"
        )));
    }
    let Some((y, m, d)) = parse_iso_date(t) else {
        return Err(err_arg(format!(
            "invalid --question-date '{raw}' (expected ISO date YYYY-MM-DD)"
        )));
    };
    let ms = days_from_civil(y, m, d)
        .checked_mul(86_400_000)
        .ok_or_else(|| err_arg(format!("--question-date '{raw}' timestamp out of range")))?;
    Ok((format_iso_date(y, m, d), ms))
}

pub fn resolve_temporal_anchor(
    question_date: Option<&str>,
    reference_timestamp_ms: Option<i64>,
) -> Result<(Option<String>, Option<i64>), CliError> {
    if let Some(raw) = question_date {
        let (iso, derived_ms) = parse_question_date_ms(raw)?;
        Ok((Some(iso), reference_timestamp_ms.or(Some(derived_ms))))
    } else {
        Ok((None, reference_timestamp_ms))
    }
}

pub fn parse_witness_kind(raw: &str) -> Result<WitnessKind, CliError> {
    WitnessKind::from_str_opt(raw).ok_or_else(|| {
        err_arg(format!("unknown --witness '{raw}' (expected model_assertion, corroboration, tool_receipt, test_pass, command_exit, file_hash, or principal_directive)"))
    })
}
