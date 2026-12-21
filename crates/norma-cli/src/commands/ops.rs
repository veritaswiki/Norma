use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use norma_core::{Atom, EventRecord, JsonValue, Redactor, ToJson};
use norma_server::{
    MAX_REQUEST_BODY_BYTES, STATUS_OK, UDS_IO_TIMEOUT, UdsOpcode, read_nrm2_frame, write_nrm2_frame,
};
use norma_store::{
    ChainVerifyReport, CompactRequest, DerefRequest, DoctorReport, MAX_STATUS_LIST_LIMIT,
    NormaStore, ProjectionParityReport, StatusRequest, StatusResponse, WorkspaceLintReport,
};

use crate::cli::{CompactArgs, DoctorArgs, ExportArgs, ExportFormat, InspectArgs};
use crate::error::CliError;
use crate::format::print_doctor_summary;

use super::{emit_json, emit_output, err_arg, err_chk};

#[derive(Debug)]
pub struct InspectOutput {
    pub status: StatusResponse,
    pub atom: Option<Atom>,
    pub events: Vec<EventRecord>,
    pub chain_verify: Option<ChainVerifyReport>,
    pub projection_verify: Option<ProjectionParityReport>,
}

impl ToJson for InspectOutput {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("status".into(), self.status.to_json());
        if let Some(ref a) = self.atom {
            m.insert("atom".into(), a.to_json());
        }
        m.insert("events".into(), self.events.to_json());
        if let Some(ref c) = self.chain_verify {
            m.insert("chain_verify".into(), c.to_json());
        }
        if let Some(ref p) = self.projection_verify {
            m.insert("projection_verify".into(), p.to_json());
        }
        JsonValue::Object(m)
    }
}

#[derive(Debug)]
pub struct UdsProbeReport {
    pub socket_path: String,
    pub status: String,
    pub detail: Option<String>,
}

impl ToJson for UdsProbeReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("socket_path".into(), self.socket_path.to_json());
        m.insert("status".into(), self.status.to_json());
        if let Some(ref d) = self.detail {
            m.insert("detail".into(), d.to_json());
        }
        JsonValue::Object(m)
    }
}

#[derive(Debug)]
pub struct DoctorOutput {
    pub healthy: bool,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub storage: DoctorReport,
    pub uds_probe: UdsProbeReport,
    pub workspace_lint: Option<WorkspaceLintReport>,
}

impl ToJson for DoctorOutput {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("healthy".into(), self.healthy.to_json());
        m.insert(
            "data_dir".into(),
            self.data_dir.display().to_string().to_json(),
        );
        m.insert(
            "db_path".into(),
            self.db_path.display().to_string().to_json(),
        );
        m.insert("storage".into(), self.storage.to_json());
        m.insert("uds_probe".into(), self.uds_probe.to_json());
        if let Some(ref wl) = self.workspace_lint {
            m.insert("workspace_lint".into(), wl.to_json());
        }
        JsonValue::Object(m)
    }
}

pub(crate) fn build_inspect_output(
    store: &NormaStore,
    a: &InspectArgs,
) -> Result<InspectOutput, CliError> {
    let status = store.status(StatusRequest {
        space_id: a.space.clone(),
        list_quarantined: a.quarantined,
        list_contested: a.contested,
        list_drifted: a.drifted,
        limit: MAX_STATUS_LIST_LIMIT,
    })?;
    let atom = match a.atom.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => match store.get_atom(id)? {
            Some(found) => Some(found),
            None => store
                .deref(DerefRequest {
                    space_id: a.space.clone(),
                    atom_ids: vec![id.into()],
                    include_quarantined: true,
                    include_superseded: true,
                    ..DerefRequest::default()
                })?
                .atoms
                .into_iter()
                .next(),
        },
        None => None,
    };
    let filter = atom
        .as_ref()
        .map(|x| x.atom_id.as_str())
        .or(a.atom.as_deref());
    let events = if a.events > 0 {
        store.inspect_events(a.space.as_deref(), filter, a.events)?
    } else {
        Vec::new()
    };
    Ok(InspectOutput {
        status,
        atom,
        events,
        chain_verify: a
            .verify_chain
            .then(|| store.verify_event_chain())
            .transpose()?,
        projection_verify: a
            .verify_projection
            .then(|| store.rebuild_projection_and_verify())
            .transpose()?,
    })
}

pub(super) fn run_inspect_cmd(store: &NormaStore, a: &InspectArgs) -> Result<(), CliError> {
    let out = build_inspect_output(store, a)?;
    emit_json(&out)?;
    if out.chain_verify.as_ref().is_some_and(|c| !c.valid)
        || out.projection_verify.as_ref().is_some_and(|p| !p.parity_ok)
    {
        return Err(err_chk("ledger or projection verification failed"));
    }
    Ok(())
}

pub(crate) fn build_doctor_output(
    store: &NormaStore,
    a: &DoctorArgs,
) -> Result<DoctorOutput, CliError> {
    let storage = store.doctor()?;
    let workspace_lint = match a.workspace.as_deref() {
        Some(dir) => Some(store.lint_workspace(dir, a.space.as_deref(), None)?),
        None => None,
    };
    let sock = a
        .uds
        .clone()
        .unwrap_or_else(|| store.config().data_dir.join("norma.sock"));
    let healthy = storage.healthy && workspace_lint.as_ref().is_none_or(|w| w.clean);
    Ok(DoctorOutput {
        healthy,
        data_dir: store.config().data_dir.clone(),
        db_path: store.db_path().to_path_buf(),
        storage,
        uds_probe: probe_uds_socket(&sock),
        workspace_lint,
    })
}

pub(super) fn run_doctor_cmd(store: &NormaStore, a: &DoctorArgs) -> Result<(), CliError> {
    let out = build_doctor_output(store, a)?;
    emit_output(a.json, &out, print_doctor_summary)?;
    if !out.healthy {
        return Err(err_chk("norma doctor detected storage or security issues"));
    }
    Ok(())
}

pub(crate) fn probe_uds_socket(socket_path: &Path) -> UdsProbeReport {
    let mk = |s: &str, d: String| UdsProbeReport {
        socket_path: socket_path.display().to_string(),
        status: s.into(),
        detail: Some(d),
    };
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return mk("available", "UDS socket path is not currently bound".into());
        }
        Err(e) => return mk("error", format!("failed to inspect socket path: {e}")),
    };
    if meta.file_type().is_symlink() {
        return mk("unsafe_symlink", "socket path is a symlink".into());
    }
    if !meta.file_type().is_socket() {
        return mk(
            "invalid_path",
            "existing path is not a unix domain socket".into(),
        );
    }
    match UnixStream::connect(socket_path) {
        Ok(mut stream) => {
            let _ = stream.set_read_timeout(Some(UDS_IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(UDS_IO_TIMEOUT));
            if write_nrm2_frame(&mut stream, UdsOpcode::Ping as u16, 0, 0, 1, b"").is_ok()
                && let Ok(Some((hdr, body))) = read_nrm2_frame(&mut stream, MAX_REQUEST_BODY_BYTES)
                && hdr.status_code == STATUS_OK
            {
                let txt = String::from_utf8_lossy(&body);
                return mk(
                    "running",
                    format!(
                        "NORM/1-BIN Ping responded OK: {}",
                        Redactor::global().redact_text(&txt)
                    ),
                );
            }
            mk("running", "UDS socket accepted connection".into())
        }
        Err(e) => mk(
            "stale",
            format!("socket exists but did not accept connection: {e}"),
        ),
    }
}

pub(crate) fn run_export_cmd(store: &NormaStore, a: &ExportArgs) -> Result<(), CliError> {
    match a.format {
        ExportFormat::Jsonl => emit_json(&store.export_jsonl(&a.out, a.space.as_deref())?),
        ExportFormat::Nmg1Backup => {
            if a.space.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return Err(err_arg(
                    "--space filter is only supported with --format jsonl or markdown-wiki",
                ));
            }
            emit_json(&store.backup_nmg1(&a.out)?)
        }
        ExportFormat::MarkdownWiki => emit_json(&store.export_markdown_wiki(
            &a.out,
            a.space.as_deref(),
            a.include_superseded,
        )?),
    }
}

pub(super) fn run_compact_cmd(store: &NormaStore, a: &CompactArgs) -> Result<(), CliError> {
    let report = store.compact(CompactRequest {
        dry_run: a.dry_run,
        keep_events: a.keep_events,
        prune_diagnostic_logs: a.prune_diagnostic_logs,
    })?;
    emit_output(a.json, &report, |r| {
        println!(
            "before={} after={} reclaimed={} events={}->{} blobs_swept={} stale_payloads_pruned={} merkle_root={} integrity_ok={} permissions_ok={}",
            r.before_bytes,
            r.after_bytes,
            r.reclaimed_bytes,
            r.events_before,
            r.events_after,
            r.blobs_swept,
            r.stale_payloads_pruned,
            r.merkle_root_hex,
            r.integrity_ok,
            r.permissions_ok,
        );
    })
}
