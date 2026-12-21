use std::collections::BTreeMap;
use std::path::PathBuf;

use norma_core::{JsonValue, ToJson};
use norma_store::importers::{
    AgentsSourceConfig, DEFAULT_MAX_BLOB_BYTES, ImportConfig, NowledgeSourceConfig,
    SourceImportStats, import_all,
};
use norma_store::{DoctorReport, NormaStore};

use crate::bench::IsolatedTempDir;
use crate::cli::{
    Cli, ImportArgs, ImportFormat, build_store_config_with_db, parse_loopback_http_url,
};
use crate::error::CliError;
use crate::format::print_universal_import_summary;

use super::{emit_json, emit_output, err_arg, err_chk, open_store};

#[derive(Debug)]
pub struct SourceImportOutput {
    pub stats: SourceImportStats,
    pub atoms_per_sec: f64,
}

impl ToJson for SourceImportOutput {
    fn to_json(&self) -> JsonValue {
        let mut m = match self.stats.to_json() {
            JsonValue::Object(map) => map,
            _ => BTreeMap::new(),
        };
        m.insert("atoms_per_sec".into(), self.atoms_per_sec.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Debug)]
pub struct UniversalImportOutput {
    pub dry_run: bool,
    pub db_path: PathBuf,
    pub sources: Vec<SourceImportOutput>,
    pub total_docs: u64,
    pub total_sessions: u64,
    pub total_atoms_inserted: u64,
    pub total_atoms_superseded: u64,
    pub total_atoms_deduped: u64,
    pub total_blobs_inserted: u64,
    pub total_blobs_deduped: u64,
    pub total_blob_bytes: u64,
    pub total_skipped_deduped: u64,
    pub total_skipped_excluded: u64,
    pub total_redact_hits: u64,
    pub total_nonfatal_errors: u64,
    pub elapsed_ms: u64,
    pub atoms_per_sec: f64,
    pub docs_per_sec: f64,
    pub sessions_per_sec: f64,
    pub doctor: DoctorReport,
}

impl ToJson for UniversalImportOutput {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("dry_run".into(), self.dry_run.to_json());
        m.insert(
            "db_path".into(),
            self.db_path.display().to_string().to_json(),
        );
        m.insert("sources".into(), self.sources.to_json());
        m.insert("total_docs".into(), self.total_docs.to_json());
        m.insert("total_sessions".into(), self.total_sessions.to_json());
        m.insert(
            "total_atoms_inserted".into(),
            self.total_atoms_inserted.to_json(),
        );
        m.insert(
            "total_atoms_superseded".into(),
            self.total_atoms_superseded.to_json(),
        );
        m.insert(
            "total_atoms_deduped".into(),
            self.total_atoms_deduped.to_json(),
        );
        m.insert(
            "total_blobs_inserted".into(),
            self.total_blobs_inserted.to_json(),
        );
        m.insert(
            "total_blobs_deduped".into(),
            self.total_blobs_deduped.to_json(),
        );
        m.insert("total_blob_bytes".into(), self.total_blob_bytes.to_json());
        m.insert(
            "total_skipped_deduped".into(),
            self.total_skipped_deduped.to_json(),
        );
        m.insert(
            "total_skipped_excluded".into(),
            self.total_skipped_excluded.to_json(),
        );
        m.insert("total_redact_hits".into(), self.total_redact_hits.to_json());
        m.insert(
            "total_nonfatal_errors".into(),
            self.total_nonfatal_errors.to_json(),
        );
        m.insert("elapsed_ms".into(), self.elapsed_ms.to_json());
        m.insert("atoms_per_sec".into(), self.atoms_per_sec.to_json());
        m.insert("docs_per_sec".into(), self.docs_per_sec.to_json());
        m.insert("sessions_per_sec".into(), self.sessions_per_sec.to_json());
        m.insert("doctor".into(), self.doctor.to_json());
        JsonValue::Object(m)
    }
}

pub(crate) fn build_universal_import_config(a: &ImportArgs) -> Result<ImportConfig, CliError> {
    let corpus = a.all
        || a.nowledge
        || a.agents
        || a.nowledge_url.is_some()
        || a.nowledge_content_db.is_some()
        || a.max_blob_bytes.is_some();
    if a.input.is_some() && corpus {
        return Err(err_arg(
            "--in (JSONL snapshot mode) cannot be combined with universal corpus flags (--all/--nowledge/--agents)",
        ));
    }
    if a.max_blob_bytes == Some(0) {
        return Err(err_arg("--max-blob-bytes must be >= 1"));
    }
    let run_all = a.all || !(a.nowledge || a.agents);

    let nowledge = (run_all || a.nowledge)
        .then(|| -> Result<_, CliError> {
            let parsed = a
                .nowledge_url
                .as_deref()
                .map(parse_loopback_http_url)
                .transpose()?;
            if let Some(ref db) = a.nowledge_content_db {
                let mut c = NowledgeSourceConfig::offline_db_only(db.clone());
                if let Some(Some(url)) = parsed {
                    (c.api_base_url, c.include_api) = (Some(url), true);
                }
                return Ok(c);
            }
            Ok(match parsed {
                None => NowledgeSourceConfig::host_defaults(),
                Some(None) => NowledgeSourceConfig {
                    api_base_url: None,
                    include_api: false,
                    ..NowledgeSourceConfig::host_defaults()
                },
                Some(Some(u)) if u == "http://127.0.0.1:14242" => {
                    NowledgeSourceConfig::host_defaults()
                }
                Some(Some(u)) => NowledgeSourceConfig {
                    content_db_path: None,
                    working_memory_dir: None,
                    api_base_url: Some(u),
                    spaces: vec!["default".into()],
                    http_timeout_ms: 5_000,
                    include_threads: false,
                    include_chunks: false,
                    include_api: true,
                },
            })
        })
        .transpose()?;

    Ok(ImportConfig {
        nowledge,
        agents: (run_all || a.agents).then(AgentsSourceConfig::host_defaults),
        chunk_size: norma_store::bulk::DEFAULT_BULK_CHUNK_SIZE,
        max_blob_bytes: a.max_blob_bytes.unwrap_or(DEFAULT_MAX_BLOB_BYTES),
    })
}

pub(crate) fn execute_universal_import(
    store: &NormaStore,
    config: &ImportConfig,
    _custom_max_blob: bool,
    dry_run: bool,
    db_path: PathBuf,
) -> Result<UniversalImportOutput, CliError> {
    let s = import_all(store, config)?;
    let (atoms_per_sec, docs_per_sec, sessions_per_sec) =
        (s.atoms_per_sec(), s.docs_per_sec(), s.sessions_per_sec());
    Ok(UniversalImportOutput {
        dry_run,
        db_path,
        sources: s
            .sources
            .into_iter()
            .map(|stats| SourceImportOutput {
                atoms_per_sec: stats.atoms_per_sec(),
                stats,
            })
            .collect(),
        total_docs: s.total_docs,
        total_sessions: s.total_sessions,
        total_atoms_inserted: s.total_atoms_inserted,
        total_atoms_superseded: s.total_atoms_superseded,
        total_atoms_deduped: s.total_atoms_deduped,
        total_blobs_inserted: s.total_blobs_inserted,
        total_blobs_deduped: s.total_blobs_deduped,
        total_blob_bytes: s.total_blob_bytes,
        total_skipped_deduped: s.total_skipped_deduped,
        total_skipped_excluded: s.total_skipped_excluded,
        total_redact_hits: s.total_redact_hits,
        total_nonfatal_errors: s.total_nonfatal_errors,
        elapsed_ms: s.elapsed_ms,
        atoms_per_sec,
        docs_per_sec,
        sessions_per_sec,
        doctor: store.doctor()?,
    })
}

fn run_import_inner(store: &NormaStore, a: &ImportArgs, db_path: PathBuf) -> Result<(), CliError> {
    let icfg = build_universal_import_config(a)?;
    if let Some(ref p) = a.input {
        return match a.format {
            ImportFormat::Jsonl => emit_json(&store.import_jsonl(p, a.verify_only || a.dry_run)?),
        };
    }
    let out =
        execute_universal_import(store, &icfg, a.max_blob_bytes.is_some(), a.dry_run, db_path)?;
    emit_output(a.json, &out, print_universal_import_summary)?;
    if !out.doctor.healthy {
        return Err(err_chk(
            "norma import post-import doctor check reported unhealthy storage",
        ));
    }
    Ok(())
}

pub(super) fn run_import_dispatch(cli: &Cli, a: &ImportArgs) -> Result<(), CliError> {
    if a.input.is_some() || !a.dry_run {
        return run_import_cmd(&open_store(cli, a.db.as_deref())?, a);
    }
    let tcfg = build_store_config_with_db(cli, a.db.as_deref())?;
    let tmp = IsolatedTempDir::create("norma-import-dry-run")?;
    run_import_inner(&open_store(cli, Some(tmp.path()))?, a, tcfg.db_path())
}

pub(crate) fn run_import_cmd(store: &NormaStore, a: &ImportArgs) -> Result<(), CliError> {
    run_import_inner(store, a, store.db_path().to_path_buf())
}
