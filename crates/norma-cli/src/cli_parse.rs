use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use crate::cli::{Cli, CliDurability};
use crate::cli_parse_cmds::{
    parse_assert, parse_bench, parse_compact, parse_compile, parse_deref, parse_diagnose,
    parse_doctor, parse_export, parse_feedback_note, parse_import, parse_ingest_sessions,
    parse_inspect, parse_mcp, parse_recall_or_explain, parse_serve, parse_transition,
};
use crate::error::CliError;

const USAGE: &str = "\
norma — deterministic AI-native working-memory microkernel

USAGE:
  norma [GLOBAL FLAGS] <SUBCOMMAND> [ARGS]

GLOBAL FLAGS:
  --data-dir <PATH>                      Storage directory [env: NORMA_DATA_DIR]
  --durability <normal|full|bulk-ingest> Durability mode [env: NORMA_DURABILITY]
  --strict-reject-secrets                Fail closed on detected secrets [env: NORMA_STRICT_REJECT_SECRETS]
  -h, --help                             Print help
  -V, --version                          Print version

SUBCOMMANDS:
  serve           Start UDS NORM/1-BIN server
  mcp             Run synchronous stdio MCP server
  compile         Compile bounded context payload
  recall          Recall memory atoms
  explain         Explain recall scoring
  diagnose        Run 7-stage deterministic waterfall & Decision-2 diagnostics
  assert          Assert a state, operator, or guard atom
  transition      Transition an atom lifecycle/epistemic state or run space GC
  feedback-note   Record feedback note atom
  deref           Dereference atom or blob handles
  inspect         Inspect store status, events, and chain parity
  doctor          Run storage and UDS socket diagnostics
  bench           Run storage and query benchmarks
  export          Export jsonl, nmg1-backup, or markdown-wiki
  import          Import jsonl snapshots or host memory sources
  ingest-sessions Ingest dialogue sessions (jsonl|locomo|longmemeval|mab|mcp-transcript)
  compact         Compact and prune store segments";

pub(crate) fn err_arg(msg: impl Into<String>) -> CliError {
    CliError::InvalidArgument(msg.into())
}

pub(super) struct ArgStream {
    items: VecDeque<String>,
}

impl ArgStream {
    fn from_vec(items: Vec<String>) -> Self {
        Self {
            items: VecDeque::from(items),
        }
    }

    pub(super) fn next_any(&mut self) -> Result<Option<String>, CliError> {
        let Some(tok) = self.items.pop_front() else {
            return Ok(None);
        };
        if let Some((flag, val)) = tok.split_once('=')
            && flag.starts_with("--")
        {
            self.items.push_front(val.to_string());
            return Ok(Some(flag.to_string()));
        }
        Ok(Some(tok))
    }

    pub(super) fn next_flag(&mut self) -> Result<Option<String>, CliError> {
        let Some(tok) = self.next_any()? else {
            return Ok(None);
        };
        if !tok.starts_with('-') {
            return Err(err_arg(format!("unexpected positional argument '{tok}'")));
        }
        Ok(Some(tok))
    }

    pub(super) fn next_str(&mut self, flag: &str) -> Result<String, CliError> {
        self.items
            .pop_front()
            .ok_or_else(|| err_arg(format!("{flag} requires a value")))
    }

    pub(super) fn next_parse<T: FromStr>(&mut self, flag: &str) -> Result<T, CliError> {
        let raw = self.next_str(flag)?;
        raw.parse::<T>()
            .map_err(|_| err_arg(format!("invalid value '{raw}' for {flag}")))
    }
}

fn parse_durability(raw: &str) -> Result<CliDurability, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "normal" => Ok(CliDurability::Normal),
        "full" => Ok(CliDurability::Full),
        "bulk-ingest" | "bulk_ingest" => Ok(CliDurability::BulkIngest),
        _ => Err(err_arg(format!(
            "invalid durability '{raw}' (expected normal|full|bulk-ingest)"
        ))),
    }
}

fn env_bool(key: &str) -> bool {
    std::env::var(key).ok().is_some_and(|v| {
        let t = v.trim();
        t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
    })
}

pub enum ParseOutcome {
    Parsed(Box<Cli>),
    Help,
    Version,
}

impl Cli {
    pub fn parse_from_env() -> Result<ParseOutcome, CliError> {
        Self::parse_outcome_from(std::env::args_os())
    }

    #[cfg(test)]
    pub fn try_parse_from<I, T>(itr: I) -> Result<Self, CliError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        match Self::parse_outcome_from(itr)? {
            ParseOutcome::Parsed(cli) => Ok(*cli),
            ParseOutcome::Help => Err(err_arg(USAGE)),
            ParseOutcome::Version => Err(err_arg(format!("norma {}", env!("CARGO_PKG_VERSION")))),
        }
    }

    pub fn parse_outcome_from<I, T>(itr: I) -> Result<ParseOutcome, CliError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let mut raw_args = Vec::new();
        for (idx, item) in itr.into_iter().enumerate() {
            let os: OsString = item.into();
            let s = os
                .into_string()
                .map_err(|_| err_arg("non-UTF-8 CLI argument"))?;
            if idx == 0 {
                continue;
            }
            raw_args.push(s);
        }
        if raw_args.is_empty() {
            return Err(err_arg(USAGE));
        }

        let mut data_dir = std::env::var_os("NORMA_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let mut durability = match std::env::var("NORMA_DURABILITY") {
            Ok(v) if !v.trim().is_empty() => parse_durability(&v)?,
            _ => CliDurability::Normal,
        };
        let mut strict_reject_secrets = env_bool("NORMA_STRICT_REJECT_SECRETS");

        let mut pre = ArgStream::from_vec(raw_args);
        let mut remaining = Vec::new();
        while let Some(tok) = pre.next_any()? {
            match tok.as_str() {
                "-h" | "--help" => return Ok(ParseOutcome::Help),
                "-V" | "--version" => return Ok(ParseOutcome::Version),
                "--data-dir" => data_dir = Some(PathBuf::from(pre.next_str("--data-dir")?)),
                "--durability" => durability = parse_durability(&pre.next_str("--durability")?)?,
                "--strict-reject-secrets" => strict_reject_secrets = true,
                _ => remaining.push(tok),
            }
        }

        let mut cur = ArgStream::from_vec(remaining);
        let Some(sub) = cur.next_any()? else {
            return Err(err_arg(USAGE));
        };
        let command = match sub.as_str() {
            "serve" => parse_serve(&mut cur)?,
            "mcp" => parse_mcp(&mut cur)?,
            "compile" => parse_compile(&mut cur)?,
            "recall" => parse_recall_or_explain(&mut cur, false)?,
            "explain" => parse_recall_or_explain(&mut cur, true)?,
            "diagnose" => parse_diagnose(&mut cur)?,
            "assert" => parse_assert(&mut cur)?,
            "transition" => parse_transition(&mut cur)?,
            "feedback-note" => parse_feedback_note(&mut cur)?,
            "deref" => parse_deref(&mut cur)?,
            "inspect" => parse_inspect(&mut cur)?,
            "doctor" => parse_doctor(&mut cur)?,
            "bench" => parse_bench(&mut cur)?,
            "export" => parse_export(&mut cur)?,
            "import" => parse_import(&mut cur)?,
            "ingest-sessions" => parse_ingest_sessions(&mut cur)?,
            "compact" => parse_compact(&mut cur)?,
            other => return Err(err_arg(format!("unknown subcommand '{other}'\n\n{USAGE}"))),
        };

        Ok(ParseOutcome::Parsed(Box::new(Cli {
            data_dir,
            durability,
            strict_reject_secrets,
            command,
        })))
    }

    #[must_use]
    pub const fn usage_text() -> &'static str {
        USAGE
    }
}
