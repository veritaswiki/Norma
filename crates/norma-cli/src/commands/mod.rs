mod data;
mod diagnose;
mod import;
mod ops;

#[cfg(test)]
mod commands_test;

use std::path::Path;
use std::sync::Arc;

use norma_core::{BitemporalAblationConfig, ToJson, json_obj, to_json_pretty};
use norma_server::{HttpBridgeConfig, StdioConfig, UdsConfig};
use norma_store::{NormaStore, SessionFormat};

use crate::bench::run_bench;
use crate::cli::{Cli, Command, IngestSessionsArgs, ServeArgs, build_store_config_with_db};
use crate::error::CliError;
use crate::format::print_bench_summary;

pub use self::data::RecallCliOutput;
#[cfg(test)]
pub(crate) use self::data::build_recall_output;
pub(crate) use self::data::{
    run_assert_cmd, run_compile_cmd, run_deref_cmd, run_explain_cmd, run_feedback_note_cmd,
    run_recall_cmd, run_transition_cmd,
};
use self::diagnose::run_diagnose_cmd;
pub use self::import::UniversalImportOutput;
use self::import::run_import_dispatch;
#[cfg(test)]
pub(crate) use self::import::{
    build_universal_import_config, execute_universal_import, run_import_cmd,
};
pub use self::ops::DoctorOutput;
pub(crate) use self::ops::run_export_cmd;
#[cfg(test)]
pub(crate) use self::ops::{build_doctor_output, build_inspect_output, probe_uds_socket};
use self::ops::{run_compact_cmd, run_doctor_cmd, run_inspect_cmd};

pub(super) fn err_arg(msg: impl Into<String>) -> CliError {
    CliError::InvalidArgument(msg.into())
}
pub(super) fn err_chk(msg: &str) -> CliError {
    CliError::CheckFailed(msg.into())
}
pub(super) fn emit_json<T: ToJson>(v: &T) -> Result<(), CliError> {
    println!("{}", to_json_pretty(&v.to_json()));
    Ok(())
}
pub(super) fn emit_output<T: ToJson>(
    json: bool,
    v: &T,
    human: impl FnOnce(&T),
) -> Result<(), CliError> {
    if json {
        emit_json(v)
    } else {
        human(v);
        Ok(())
    }
}
pub(super) fn open_store(cli: &Cli, db: Option<&Path>) -> Result<NormaStore, CliError> {
    Ok(NormaStore::open(build_store_config_with_db(cli, db)?)?)
}
pub(super) fn open_store_readonly(cli: &Cli, db: Option<&Path>) -> Result<NormaStore, CliError> {
    Ok(NormaStore::open_readonly(build_store_config_with_db(
        cli, db,
    )?)?)
}

pub fn dispatch(cli: Cli) -> Result<(), CliError> {
    match &cli.command {
        Command::Bench(a) => emit_output(
            a.json,
            &run_bench(a, cli.durability.into())?,
            print_bench_summary,
        ),
        Command::Serve(a) => run_serve_cmd(&cli, a),
        Command::Mcp(a) => norma_server::run_stdio(
            Arc::new(open_store(&cli, None)?),
            StdioConfig {
                default_harness: a.harness.clone(),
                default_agent: a.agent.clone(),
                default_session: a.session.clone(),
            },
        )
        .map_err(CliError::from),
        Command::Compile(a) => run_compile_cmd(&open_store_readonly(&cli, None)?, a),
        Command::Recall(a) => run_recall_cmd(&open_store_readonly(&cli, a.db.as_deref())?, a),
        Command::Explain(a) => run_explain_cmd(&open_store_readonly(&cli, a.db.as_deref())?, a),
        Command::Diagnose(a) => run_diagnose_cmd(&open_store_readonly(&cli, a.db.as_deref())?, a),
        Command::Assert(a) => run_assert_cmd(&open_store(&cli, None)?, a),
        Command::Transition(a) => run_transition_cmd(&open_store(&cli, None)?, a),
        Command::FeedbackNote(a) => run_feedback_note_cmd(&open_store(&cli, None)?, a),
        Command::Deref(a) => run_deref_cmd(&open_store_readonly(&cli, None)?, a),
        Command::Inspect(a) => run_inspect_cmd(&open_store_readonly(&cli, None)?, a),
        Command::Doctor(a) => run_doctor_cmd(&open_store_readonly(&cli, None)?, a),
        Command::Export(a) => run_export_cmd(&open_store(&cli, None)?, a),
        Command::Import(a) => run_import_dispatch(&cli, a),
        Command::IngestSessions(a) => run_ingest_sessions_cmd(&cli, a),
        Command::Compact(a) => run_compact_cmd(&open_store(&cli, a.db.as_deref())?, a),
    }
}

fn run_ingest_sessions_cmd(cli: &Cli, a: &IngestSessionsArgs) -> Result<(), CliError> {
    let fmt = SessionFormat::parse(&a.format).ok_or_else(|| {
        err_arg(format!(
            "unsupported --format '{}' (expected jsonl|locomo|longmemeval|mab|mcp-transcript)",
            a.format
        ))
    })?;
    let input = std::fs::read_to_string(&a.input)
        .map_err(|e| err_arg(format!("failed to read {}: {e}", a.input.display())))?;
    let store = open_store(cli, a.db.as_deref())?;
    let cfg = BitemporalAblationConfig::from_env();
    let rep = store.ingest_sessions(&a.space, fmt, &input, &cfg)?;
    let out = json_obj!({
        "space_id": (a.space.clone()),
        "turns_ingested": (rep.turns_ingested as u64),
        "eav_atoms_derived": (rep.eav_atoms_derived as u64),
        "exemplars_mounted": (rep.exemplars_mounted as u64),
        "atoms_inserted": (rep.bulk_report.atoms_inserted),
        "atoms_superseded": (rep.bulk_report.atoms_superseded),
        "head_seq": (rep.bulk_report.head_seq),
    });
    if a.json {
        println!("{}", to_json_pretty(&out));
    } else {
        println!(
            "ingested {} turns ({} eav derived, {} exemplars, {} inserted, {} superseded, head_seq={})",
            rep.turns_ingested,
            rep.eav_atoms_derived,
            rep.exemplars_mounted,
            rep.bulk_report.atoms_inserted,
            rep.bulk_report.atoms_superseded,
            rep.bulk_report.head_seq
        );
    }
    Ok(())
}

fn run_serve_cmd(cli: &Cli, a: &ServeArgs) -> Result<(), CliError> {
    if a.max_in_flight == 0 {
        return Err(err_arg("--max-in-flight must be >= 1"));
    }
    if let Some(upstream) = a.uds_upstream.as_ref() {
        let Some(bind_addr) = a.bind else {
            return Err(err_arg("--uds-upstream requires --bind <addr>"));
        };
        let cfg = HttpBridgeConfig::new(bind_addr, upstream.clone())
            .with_allowed_hosts(a.allowed_hosts.clone())
            .with_auth_token(a.auth_token.clone())
            .with_allow_non_loopback(a.allow_non_loopback)
            .with_max_in_flight(a.max_in_flight)
            .apply_env()?;
        return norma_server::serve_http_bridge(cfg).map_err(CliError::from);
    }

    let store = Arc::new(open_store(cli, None)?);
    let socket_path = a
        .uds
        .clone()
        .unwrap_or_else(|| store.config().data_dir.join("norma.sock"));
    let uds_cfg = UdsConfig::new(socket_path.clone()).with_max_in_flight(a.max_in_flight);

    if let Some(bind_addr) = a.bind {
        let uds_handle = norma_server::spawn_uds(store, uds_cfg)?;
        let cfg = HttpBridgeConfig::new(bind_addr, socket_path)
            .with_allowed_hosts(a.allowed_hosts.clone())
            .with_auth_token(a.auth_token.clone())
            .with_allow_non_loopback(a.allow_non_loopback)
            .with_max_in_flight(a.max_in_flight)
            .apply_env()?;
        let bridge_res = norma_server::serve_http_bridge(cfg);
        let _ = uds_handle.shutdown();
        return bridge_res.map_err(CliError::from);
    }

    norma_server::serve_uds(store, uds_cfg).map_err(CliError::from)
}
