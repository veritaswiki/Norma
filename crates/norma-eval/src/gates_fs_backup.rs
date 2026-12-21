//! Gate `G10` — FS Permissions (`0700`/`0600`) & Atomic Backup/Restore Roundtrip.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use norma_core::{AtomKind, AtomValue, Cardinality, GuardPolarity, ScopeKey, WitnessKind};
use norma_store::{
    AssertRequest, CompileRequest, NormaStore, StatusRequest, ensure_file_0600, sidecar_shm_path,
    sidecar_wal_path,
};

use crate::eval_json as json;

use crate::harness::{GateOutcome, GateResult, TempWorkDir, execute_gate};

#[cfg(unix)]
fn stat_mode_and_uid(path: &Path) -> Result<(u32, u32), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("symlink_metadata {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{} must not be a symlink", path.display()));
    }
    Ok((meta.mode() & 0o777, meta.uid()))
}

#[cfg(not(unix))]
fn stat_mode_and_uid(_path: &Path) -> Result<(u32, u32), String> {
    Ok((0o600, 0))
}

#[cfg(unix)]
fn self_uid() -> Result<u32, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata("/proc/self").map_err(|e| format!("stat /proc/self: {e}"))?;
    Ok(meta.uid())
}

#[cfg(not(unix))]
fn self_uid() -> Result<u32, String> {
    Ok(0)
}

/// `G10` — Verifies exact `0700`/`0600` FS permissions on data dir, NMG1 segment, WAL, SHM, and backups,
/// runs `backup_nmg1` and `export_jsonl` during active writes, and verifies fresh-dir restore
/// roundtrip parity (`prefix_hash`, active atom count, valid event hash chain, `doctor().healthy`).
#[must_use]
pub fn run_g10() -> GateResult {
    execute_gate(
        "G10",
        "FS Permissions (0700/0600) & Atomic Backup/Restore Roundtrip",
        || {
            let src_dir = TempWorkDir::new("g10-src")?;
            let backup_dir = TempWorkDir::new("g10-backups")?;
            let restore_jsonl_dir = TempWorkDir::new("g10-restore-jsonl")?;
            let restore_nmg1_dir = TempWorkDir::new("g10-restore-nmg1")?;

            let uid = self_uid()?;
            let store = Arc::new(
                NormaStore::open_dir(src_dir.path())
                    .map_err(|e| format!("open source store: {e}"))?,
            );
            let space = "g10-backup";

            // Seed pinned E3 guards + E2 atoms so prefix_hash is non-trivial and WAL/SHM exist.
            for i in 0..5usize {
                store
                    .assert_atom(AssertRequest::new(
                        space,
                        ScopeKey::global(),
                        AtomKind::Guard {
                            target: format!("inv:fs_guard_{i:02}"),
                            polarity: GuardPolarity::Require,
                            rule: format!("enforce_0700_0600_rule_{i}"),
                            redirect: None,
                            hard_pin: true,
                        },
                        WitnessKind::PrincipalDirective,
                    ))
                    .map_err(|e| format!("seed guard {i}: {e}"))?;
            }
            for i in 0..40usize {
                store
                    .assert_atom(AssertRequest::new(
                        space,
                        ScopeKey {
                            workspace: Some(format!("ws-{}", i % 3)),
                            repo: Some("norma".to_string()),
                            task: None,
                            session: None,
                        },
                        AtomKind::State {
                            subject: format!("svc:state_{i:02}"),
                            slot: "val".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Int(i64::try_from(i * 11).unwrap_or(0)),
                        },
                        WitnessKind::ToolReceipt,
                    ))
                    .map_err(|e| format!("seed state {i}: {e}"))?;
            }

            // 1. Stat data dir (0700), norma.db / -wal / -shm (0600).
            let db_path = store.db_path().to_path_buf();
            let wal_path = sidecar_wal_path(&db_path);
            let shm_path = sidecar_shm_path(&db_path);

            let (dir_mode, dir_uid) = stat_mode_and_uid(src_dir.path())?;
            let (db_mode, db_uid) = stat_mode_and_uid(&db_path)?;
            let wal_stat = if wal_path.exists() {
                Some(stat_mode_and_uid(&wal_path)?)
            } else {
                None
            };
            let shm_stat = if shm_path.exists() {
                Some(stat_mode_and_uid(&shm_path)?)
            } else {
                None
            };

            if dir_mode != 0o700 || dir_uid != uid {
                return Ok(GateOutcome::fail(
                    json!({ "dir_mode": format!("{dir_mode:04o}"), "dir_uid": dir_uid, "expected_uid": uid }),
                    format!("data dir permissions invalid: mode={dir_mode:04o}, uid={dir_uid}"),
                ));
            }
            if db_mode != 0o600 || db_uid != uid {
                return Ok(GateOutcome::fail(
                    json!({ "db_mode": format!("{db_mode:04o}"), "db_uid": db_uid }),
                    format!("norma.db permissions invalid: mode={db_mode:04o}, uid={db_uid}"),
                ));
            }
            if let Some((m, u)) = wal_stat
                && (m != 0o600 || u != uid)
            {
                return Ok(GateOutcome::fail(
                    json!({ "wal_mode": format!("{m:04o}"), "wal_uid": u }),
                    format!("norma.db-wal permissions invalid: mode={m:04o}, uid={u}"),
                ));
            }
            if let Some((m, u)) = shm_stat
                && (m != 0o600 || u != uid)
            {
                return Ok(GateOutcome::fail(
                    json!({ "shm_mode": format!("{m:04o}"), "shm_uid": u }),
                    format!("norma.db-shm permissions invalid: mode={m:04o}, uid={u}"),
                ));
            }

            // 2. Run `backup_nmg1` and `export_jsonl` concurrently DURING active writes!
            let stop_writer = Arc::new(AtomicBool::new(false));
            let live_writes_done = Arc::new(AtomicUsize::new(0));
            let writer_err = Arc::new(std::sync::Mutex::new(None::<String>));

            let writer_handle = {
                let st = Arc::clone(&store);
                let stop = Arc::clone(&stop_writer);
                let cnt = Arc::clone(&live_writes_done);
                let err_slot = Arc::clone(&writer_err);
                thread::spawn(move || {
                    let mut k = 0usize;
                    while !stop.load(Ordering::Relaxed) {
                        let req = AssertRequest::new(
                            space,
                            ScopeKey::global(),
                            AtomKind::State {
                                subject: format!("svc:live_w_{k:04}"),
                                slot: "seq".to_string(),
                                cardinality: Cardinality::Single,
                                value: AtomValue::Int(i64::try_from(k).unwrap_or(0)),
                            },
                            WitnessKind::ToolReceipt,
                        );
                        if let Err(e) = st.assert_atom(req) {
                            if let Ok(mut g) = err_slot.lock()
                                && g.is_none()
                            {
                                *g = Some(format!("concurrent live write #{k}: {e}"));
                            }
                            break;
                        }
                        cnt.fetch_add(1, Ordering::Relaxed);
                        k += 1;
                        thread::sleep(Duration::from_millis(2));
                    }
                })
            };

            // Give writer a brief head start so writes are actively in flight.
            thread::sleep(Duration::from_millis(15));

            let live_bak_path = backup_dir.path().join("live_backup.db");
            let live_jsonl_path = backup_dir.path().join("live_export.jsonl");

            let live_bak_report = store
                .backup_nmg1(&live_bak_path)
                .map_err(|e| format!("concurrent backup_nmg1: {e}"))?;
            let live_jsonl_report = store
                .export_jsonl(&live_jsonl_path, None)
                .map_err(|e| format!("concurrent export_jsonl: {e}"))?;

            stop_writer.store(true, Ordering::Relaxed);
            let _ = writer_handle.join();

            if let Some(we) = writer_err.lock().ok().and_then(|g| g.clone()) {
                return Err(we);
            }

            let (live_bak_mode, live_bak_uid) = stat_mode_and_uid(&live_bak_path)?;
            let (live_jsonl_mode, live_jsonl_uid) = stat_mode_and_uid(&live_jsonl_path)?;
            if live_bak_mode != 0o600
                || live_bak_uid != uid
                || live_jsonl_mode != 0o600
                || live_jsonl_uid != uid
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "live_bak_mode": format!("{live_bak_mode:04o}"),
                        "live_jsonl_mode": format!("{live_jsonl_mode:04o}"),
                    }),
                    "concurrent backup/export files did not have strict 0600 permissions",
                ));
            }

            // Verify concurrent JSONL snapshot passes verify_only check cleanly.
            let verify_only_dir = TempWorkDir::new("g10-verify-only")?;
            let verify_store = NormaStore::open_dir(verify_only_dir.path())
                .map_err(|e| format!("open verify_only store: {e}"))?;
            let vo_rep = verify_store
                .import_jsonl(&live_jsonl_path, true)
                .map_err(|e| format!("verify_only live jsonl: {e}"))?;
            if !vo_rep.integrity_ok || vo_rep.events_imported != live_jsonl_report.event_count {
                return Ok(GateOutcome::fail(
                    json!({ "verify_only": vo_rep }),
                    "live concurrent JSONL export failed verify_only integrity check",
                ));
            }

            // 3. Quiescent snapshot & full roundtrip equivalence (both JSONL import & NMG1 backup).
            let src_compile = store
                .compile(CompileRequest::new(space))
                .map_err(|e| format!("source compile: {e}"))?;
            let src_status = store
                .status(StatusRequest {
                    space_id: Some(space.to_string()),
                    ..StatusRequest::default()
                })
                .map_err(|e| format!("source status: {e}"))?;
            let src_active = src_status
                .counts_by_status
                .get("active")
                .copied()
                .unwrap_or(0);

            let final_jsonl = backup_dir.path().join("final_export.jsonl");
            let final_bak = backup_dir.path().join("final_backup.db");
            let final_jsonl_rep = store
                .export_jsonl(&final_jsonl, None)
                .map_err(|e| format!("final export_jsonl: {e}"))?;
            let final_bak_rep = store
                .backup_nmg1(&final_bak)
                .map_err(|e| format!("final backup_nmg1: {e}"))?;

            let (final_jsonl_mode, _) = stat_mode_and_uid(&final_jsonl)?;
            let (final_bak_mode, _) = stat_mode_and_uid(&final_bak)?;
            if final_jsonl_mode != 0o600 || final_bak_mode != 0o600 {
                return Ok(GateOutcome::fail(
                    json!({
                        "final_jsonl_mode": format!("{final_jsonl_mode:04o}"),
                        "final_bak_mode": format!("{final_bak_mode:04o}"),
                    }),
                    "final backup/export files did not have strict 0600 permissions",
                ));
            }

            // Restore A: JSONL import into fresh 0700 dir.
            let restored_jsonl_store = NormaStore::open_dir(restore_jsonl_dir.path())
                .map_err(|e| format!("open restore_jsonl_dir: {e}"))?;
            let import_rep = restored_jsonl_store
                .import_jsonl(&final_jsonl, false)
                .map_err(|e| format!("import_jsonl into fresh dir: {e}"))?;

            let rj_compile = restored_jsonl_store
                .compile(CompileRequest::new(space))
                .map_err(|e| format!("restored jsonl compile: {e}"))?;
            let rj_status = restored_jsonl_store
                .status(StatusRequest {
                    space_id: Some(space.to_string()),
                    ..StatusRequest::default()
                })
                .map_err(|e| format!("restored jsonl status: {e}"))?;
            let rj_active = rj_status
                .counts_by_status
                .get("active")
                .copied()
                .unwrap_or(0);
            let rj_chain = restored_jsonl_store
                .verify_event_chain()
                .map_err(|e| format!("restored jsonl chain: {e}"))?;
            let rj_doc = restored_jsonl_store
                .doctor()
                .map_err(|e| format!("restored jsonl doctor: {e}"))?;
            let rj_parity = restored_jsonl_store
                .rebuild_projection_and_verify()
                .map_err(|e| format!("restored jsonl parity: {e}"))?;

            let restored_db_path = restore_nmg1_dir
                .path()
                .join(norma_store::config::NMG1_SEGMENT_FILE);
            fs::copy(&final_bak, &restored_db_path)
                .map_err(|e| format!("copy nmg1 backup: {e}"))?;
            ensure_file_0600(&restored_db_path)
                .map_err(|e| format!("chmod restored nmg1 backup: {e}"))?;

            let restored_nmg1_store = NormaStore::open_dir(restore_nmg1_dir.path())
                .map_err(|e| format!("open restore_nmg1_dir: {e}"))?;
            let rs_compile = restored_nmg1_store
                .compile(CompileRequest::new(space))
                .map_err(|e| format!("restored nmg1 compile: {e}"))?;
            let rs_status = restored_nmg1_store
                .status(StatusRequest {
                    space_id: Some(space.to_string()),
                    ..StatusRequest::default()
                })
                .map_err(|e| format!("restored nmg1 status: {e}"))?;
            let rs_active = rs_status
                .counts_by_status
                .get("active")
                .copied()
                .unwrap_or(0);
            let rs_chain = restored_nmg1_store
                .verify_event_chain()
                .map_err(|e| format!("restored nmg1 chain: {e}"))?;
            let rs_doc = restored_nmg1_store
                .doctor()
                .map_err(|e| format!("restored nmg1 doctor: {e}"))?;

            let jsonl_match = rj_compile.prefix_hash == src_compile.prefix_hash
                && rj_active == src_active
                && rj_chain.valid
                && rj_doc.healthy
                && rj_parity.parity_ok;
            let nmg1_match = rs_compile.prefix_hash == src_compile.prefix_hash
                && rs_active == src_active
                && rs_chain.valid
                && rs_doc.healthy;

            let metrics = json!({
                "permissions": {
                    "data_dir": format!("{dir_mode:04o}"),
                    "norma_db": format!("{db_mode:04o}"),
                    "norma_db_wal": wal_stat.map(|(m, _)| format!("{m:04o}")),
                    "norma_db_shm": shm_stat.map(|(m, _)| format!("{m:04o}")),
                    "live_backup_db": format!("{live_bak_mode:04o}"),
                    "live_export_jsonl": format!("{live_jsonl_mode:04o}"),
                    "final_backup_db": format!("{final_bak_mode:04o}"),
                    "final_export_jsonl": format!("{final_jsonl_mode:04o}"),
                },
                "concurrent_live_writes": live_writes_done.load(Ordering::Relaxed),
                "live_backup_events": live_bak_report.event_count,
                "live_jsonl_events": live_jsonl_report.event_count,
                "final_export_events": final_jsonl_rep.event_count,
                "final_backup_events": final_bak_rep.event_count,
                "imported_events": import_rep.events_imported,
                "source_active_atoms": src_active,
                "jsonl_restored_active_atoms": rj_active,
                "nmg1_restored_active_atoms": rs_active,
                "source_prefix_hash": src_compile.prefix_hash,
                "jsonl_restored_prefix_hash": rj_compile.prefix_hash,
                "nmg1_restored_prefix_hash": rs_compile.prefix_hash,
                "jsonl_restore_ok": jsonl_match,
                "nmg1_restore_ok": nmg1_match,
            });

            if jsonl_match && nmg1_match {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "0700/0600 permissions verified across dir/NMG1/WAL/SHM/backups; concurrent + quiescent backup/export/import roundtrip matched prefix_hash, active count ({src_active}), hash chain & doctor=healthy"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G10 restore parity failed: jsonl_match={jsonl_match} (active {rj_active}/{src_active}, doc={}, chain={}), nmg1_match={nmg1_match} (active {rs_active}/{src_active}, doc={}, chain={})",
                        rj_doc.healthy, rj_chain.valid, rs_doc.healthy, rs_chain.valid
                    ),
                ))
            }
        },
    )
}
