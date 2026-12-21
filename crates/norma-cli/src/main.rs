mod bench;
mod cli;
mod cli_parse;
mod cli_parse_cmds;
mod commands;
mod error;
mod format;

#[cfg(test)]
mod cli_parity_test;
#[cfg(test)]
mod tests;

use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use norma_core::{Redactor, json_obj, to_json_string};

use crate::cli::{Cli, Command};
use crate::cli_parse::ParseOutcome;

const ENV_LOG_FORMAT: &str = "NORMA_LOG_FORMAT";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogFormat {
    Compact,
    Json,
}

fn parse_log_format(raw: Option<&str>) -> LogFormat {
    match raw.map(str::trim) {
        Some(value) if value.eq_ignore_ascii_case("json") => LogFormat::Json,
        _ => LogFormat::Compact,
    }
}

fn format_redacted_error(err: &str) -> String {
    format!("error: {}", Redactor::global().redact_text(err))
}

fn format_stderr_log(level: &str, msg: &str, format: LogFormat) -> String {
    let scrubbed = Redactor::global().redact_text(msg);
    match format {
        LogFormat::Compact => format!("{level}: {scrubbed}"),
        LogFormat::Json => {
            let ts_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0u64, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            to_json_string(&json_obj!({
                "ts_ms": ts_ms,
                "level": level,
                "message": scrubbed
            }))
        }
    }
}

fn main() -> ExitCode {
    let format = parse_log_format(std::env::var(ENV_LOG_FORMAT).ok().as_deref());
    let cli = match Cli::parse_from_env() {
        Ok(ParseOutcome::Parsed(c)) => *c,
        Ok(ParseOutcome::Help) => {
            println!("{}", Cli::usage_text());
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Version) => {
            println!("norma {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("{}", format_redacted_error(&err.to_string()));
            return err.exit_code();
        }
    };

    if matches!(cli.command, Command::Serve(_)) {
        eprintln!(
            "{}",
            format_stderr_log("INFO", "starting norma UDS service", format)
        );
    }

    match commands::dispatch(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if !err.already_reported() {
                if format == LogFormat::Json {
                    eprintln!(
                        "{}",
                        format_stderr_log("ERROR", &err.to_string(), LogFormat::Json)
                    );
                } else {
                    eprintln!("{}", format_redacted_error(&err.to_string()));
                }
            }
            err.exit_code()
        }
    }
}

#[cfg(test)]
mod log_format_tests {
    use super::{LogFormat, format_redacted_error, format_stderr_log, parse_log_format};

    #[test]
    fn parse_log_format_defaults_to_compact_and_accepts_json() {
        assert_eq!(parse_log_format(None), LogFormat::Compact);
        assert_eq!(parse_log_format(Some("")), LogFormat::Compact);
        assert_eq!(parse_log_format(Some("compact")), LogFormat::Compact);
        assert_eq!(parse_log_format(Some("text")), LogFormat::Compact);
        assert_eq!(parse_log_format(Some("json")), LogFormat::Json);
        assert_eq!(parse_log_format(Some("JSON")), LogFormat::Json);
        assert_eq!(parse_log_format(Some("  json \n")), LogFormat::Json);
    }

    #[test]
    fn format_redacted_error_scrubs_secrets() {
        let synthetic_token = ["ghp", "_", &"a".repeat(36)].concat();
        let raw = format!("request failed with token={synthetic_token}");
        let formatted = format_redacted_error(&raw);
        assert!(formatted.starts_with("error: "));
        assert!(!formatted.contains(&synthetic_token));
        assert!(formatted.contains("[REDACTED"));
        let json_line = format_stderr_log("ERROR", &raw, LogFormat::Json);
        assert!(!json_line.contains(&synthetic_token));
        assert!(json_line.contains("\"level\":\"ERROR\""));
    }
}
