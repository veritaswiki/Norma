use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use norma_core::Redactor;
use norma_core::hex::encode as hex_encode;
use norma_engine::jsonl_io;
use norma_engine::segment::Nmg1SegmentReader;

use crate::NormaStore;
use crate::config::{NMG1_BLOBS_FILE, NMG1_META_FILE, NMG1_SEGMENT_FILE, NMG1_WAL_FILE};
use crate::derived_cache::global_event_stats_for;
use crate::error::StoreError;
use crate::fs_guard::{
    check_dir_and_db_permissions, ensure_dir_0700, ensure_file_0600, open_or_create_file_0600,
    tighten_db_and_sidecars_0600,
};
use crate::projection::mint_ulid;

macro_rules! report_struct {
    ($($v:vis struct $n:ident { $($f:ident : $t:ty),* $(,)? })+) => {
        $(#[derive(Clone, Debug, PartialEq, Eq)] $v struct $n { $($v $f: $t,)* })+
    };
}

report_struct! {
    pub struct ChainVerifyReport {
        valid: bool,
        event_count: u64,
        head_seq: u64,
        head_event_hash_hex: String,
        broken_at_seq: Option<u64>,
        reason: Option<String>,
    }
    pub struct ProjectionParityReport {
        parity_ok: bool,
        events_replayed: u64,
        live_atom_count: usize,
        replayed_atom_count: usize,
        live_projection_hash: String,
        replayed_projection_hash: String,
        first_mismatch: Option<String>,
    }
    pub struct DoctorReport {
        healthy: bool,
        permissions_ok: bool,
        wal_ok: bool,
        persisted_wal_bytes: u64,
        pending_wal_bytes: u64,
        projection_parity_ok: bool,
        segment_integrity_ok: bool,
        event_chain: ChainVerifyReport,
        redactor_self_test_ok: bool,
        issues: Vec<String>,
    }
    pub struct BackupReport {
        dest_path: PathBuf,
        byte_len: u64,
        event_count: u64,
        head_seq: u64,
        integrity_ok: bool,
    }
    pub struct ExportReport {
        dest_path: PathBuf,
        event_count: u64,
        byte_len: u64,
        head_event_hash_hex: String,
        stream_blake3: String,
    }
    pub struct ImportReport {
        verify_only: bool,
        events_imported: u64,
        spaces_count: usize,
        atoms_count: u64,
        stream_blake3: String,
        integrity_ok: bool,
    }
    pub struct CompactReport {
        dry_run: bool,
        keep_events: bool,
        before_bytes: u64,
        after_bytes: u64,
        reclaimed_bytes: u64,
        events_before: u64,
        events_after: u64,
        blobs_swept: u64,
        stale_payloads_pruned: u64,
        merkle_root_hex: String,
        integrity_ok: bool,
        permissions_ok: bool,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompactRequest {
    pub dry_run: bool,
    pub keep_events: bool,
    pub prune_diagnostic_logs: bool,
}

fn dir_storage_bytes(dir: &Path) -> u64 {
    let mut total: u64 = [
        NMG1_SEGMENT_FILE,
        NMG1_WAL_FILE,
        NMG1_BLOBS_FILE,
        NMG1_META_FILE,
        norma_engine::GLOBAL_SEQ_FILE_NAME,
    ]
    .iter()
    .filter_map(|name| fs::metadata(dir.join(name)).ok().map(|m| m.len()))
    .sum();
    for sub in ["spaces", norma_engine::WAL_SHARDS_DIR_NAME] {
        if let Ok(entries) = fs::read_dir(dir.join(sub)) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    total
}

fn map_chain_report(rep: norma_engine::ledger::ChainVerifyReport) -> ChainVerifyReport {
    ChainVerifyReport {
        valid: rep.valid,
        event_count: rep.event_count,
        head_seq: rep.head_seq,
        head_event_hash_hex: hex_encode(&rep.head_event_hash),
        broken_at_seq: rep.broken_at_seq,
        reason: rep.reason,
    }
}

fn atomic_copy_0600(src: &Path, dst: &Path) -> Result<u64, StoreError> {
    if let Some(parent) = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && !p.exists())
    {
        ensure_dir_0700(parent)?;
    }
    let raw = fs::read(src)?;
    let mut os = dst.as_os_str().to_os_string();
    os.push(format!(".bak.{}.tmp", mint_ulid()));
    let tmp = PathBuf::from(os);
    let mut f = open_or_create_file_0600(&tmp, true)?;
    f.write_all(&raw)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, dst)?;
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty())
        && let Ok(d) = File::open(parent)
    {
        let _ = d.sync_all();
    }
    ensure_file_0600(dst)?;
    Ok(raw.len() as u64)
}

impl NormaStore {
    pub fn verify_event_chain(&self) -> Result<ChainVerifyReport, StoreError> {
        let mut rep = map_chain_report(self.db.verify_chain()?);
        if let Some((g_head, g_count)) = global_event_stats_for(&self.db, None)? {
            rep.head_seq = rep.head_seq.max(g_head);
            rep.event_count = g_count;
        }
        Ok(rep)
    }

    pub fn rebuild_projection_and_verify(&self) -> Result<ProjectionParityReport, StoreError> {
        let rep = self.db.verify_projection_parity(None)?;
        Ok(ProjectionParityReport {
            parity_ok: rep.parity_ok,
            events_replayed: rep.events_replayed,
            live_atom_count: rep.live_atom_count,
            replayed_atom_count: rep.replayed_atom_count,
            live_projection_hash: hex_encode(&rep.live_active_merkle_root),
            replayed_projection_hash: hex_encode(&rep.replayed_active_merkle_root),
            first_mismatch: rep.first_mismatch,
        })
    }

    pub fn doctor(&self) -> Result<DoctorReport, StoreError> {
        let mut issues = Vec::new();
        let dir_perm_ok = crate::fs_guard::check_dir_and_optional_db_permissions(
            &self.config.data_dir,
            &self.db_path,
        )
        .map_err(|e| issues.push(format!("permissions: {e}")))
        .is_ok();
        let eng = self.db.doctor_check()?;
        for issue in &eng.issues {
            if !issues.contains(issue) {
                issues.push(issue.clone());
            }
        }
        let redactor_ok = Redactor::global()
            .self_test()
            .map_err(|m| issues.push(format!("redactor self_test failed: {m}")))
            .is_ok();
        let permissions_ok = dir_perm_ok && eng.permissions_ok;
        let mut event_chain = map_chain_report(eng.event_chain);
        if let Some((g_head, g_count)) = global_event_stats_for(&self.db, None)? {
            event_chain.head_seq = event_chain.head_seq.max(g_head);
            event_chain.event_count = g_count;
        }
        let healthy = permissions_ok
            && eng.segment_ok
            && eng.wal_ok
            && eng.projection_parity_ok
            && event_chain.valid
            && redactor_ok;
        Ok(DoctorReport {
            healthy,
            permissions_ok,
            wal_ok: eng.wal_ok,
            persisted_wal_bytes: eng.persisted_wal_bytes,
            pending_wal_bytes: eng.pending_wal_bytes,
            projection_parity_ok: eng.projection_parity_ok,
            segment_integrity_ok: eng.segment_ok,
            event_chain,
            redactor_self_test_ok: redactor_ok,
            issues,
        })
    }

    pub fn backup_nmg1(&self, dest: &Path) -> Result<BackupReport, StoreError> {
        let ckpt = self.db.checkpoint_compact()?;
        let _ = tighten_db_and_sidecars_0600(&self.db_path);
        let chain = self.db.verify_chain()?;
        if !chain.valid {
            return Err(StoreError::IntegrityFailed(format!(
                "backup event chain invalid at {:?}: {:?}",
                chain.broken_at_seq, chain.reason
            )));
        }

        let is_dir_target = dest.is_dir() || dest.extension().is_none();
        if is_dir_target {
            let rep = self.db.backup_to(dest)?;
            return Ok(BackupReport {
                dest_path: dest.to_path_buf(),
                byte_len: rep.segment_bytes.saturating_add(rep.blobs_bytes),
                event_count: chain.event_count,
                head_seq: chain.head_seq.max(ckpt.checkpoint_seq),
                integrity_ok: rep.integrity_ok,
            });
        }

        let src_seg = self.config.data_dir.join(NMG1_SEGMENT_FILE);
        let byte_len = atomic_copy_0600(&src_seg, dest)?;
        Nmg1SegmentReader::open(dest)
            .and_then(|r| r.verify_all())
            .map_err(|e| StoreError::IntegrityFailed(format!("backup segment verify: {e}")))?;

        Ok(BackupReport {
            dest_path: dest.to_path_buf(),
            byte_len,
            event_count: chain.event_count,
            head_seq: chain.head_seq.max(ckpt.checkpoint_seq),
            integrity_ok: true,
        })
    }

    pub fn export_jsonl(
        &self,
        dest: &Path,
        space_filter: Option<&str>,
    ) -> Result<ExportReport, StoreError> {
        if let Some(parent) = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && !p.exists())
        {
            ensure_dir_0700(parent)?;
        }
        let rep = self.db.export_jsonl(dest, space_filter)?;
        ensure_file_0600(dest)?;
        Ok(ExportReport {
            dest_path: dest.to_path_buf(),
            event_count: rep.event_count,
            byte_len: rep.byte_len,
            head_event_hash_hex: hex_encode(&rep.head_event_hash),
            stream_blake3: hex_encode(&rep.stream_blake3),
        })
    }

    pub fn import_jsonl(&self, src: &Path, verify_only: bool) -> Result<ImportReport, StoreError> {
        if verify_only {
            let (_, rep) = jsonl_io::import_jsonl(src)?;
            return Ok(ImportReport {
                verify_only: true,
                events_imported: rep.events_imported,
                spaces_count: rep.spaces_count,
                atoms_count: rep.atoms_count as u64,
                stream_blake3: hex_encode(&rep.stream_blake3),
                integrity_ok: rep.integrity_ok,
            });
        }
        let rep = self.db.import_jsonl(src)?;
        let _ = self.db.checkpoint_compact()?;
        self.cache.invalidate_all();
        let _ = self.db.bump_catalog_epoch();
        Ok(ImportReport {
            verify_only: false,
            events_imported: rep.events_imported,
            spaces_count: rep.spaces_count,
            atoms_count: rep.atoms_count as u64,
            stream_blake3: hex_encode(&rep.stream_blake3),
            integrity_ok: rep.integrity_ok,
        })
    }

    pub fn compact(&self, req: CompactRequest) -> Result<CompactReport, StoreError> {
        let before_bytes = dir_storage_bytes(&self.config.data_dir);
        let chain_before = self.db.verify_chain()?;
        let events_before = chain_before.event_count;

        if req.dry_run {
            let parity = self.db.verify_projection_parity(None)?;
            let perms_ok =
                check_dir_and_db_permissions(&self.config.data_dir, &self.db_path).is_ok();
            return Ok(CompactReport {
                dry_run: true,
                keep_events: req.keep_events,
                before_bytes,
                after_bytes: before_bytes,
                reclaimed_bytes: 0,
                events_before,
                events_after: events_before,
                blobs_swept: 0,
                stale_payloads_pruned: 0,
                merkle_root_hex: hex_encode(&parity.live_active_merkle_root),
                integrity_ok: chain_before.valid && parity.parity_ok,
                permissions_ok: perms_ok,
            });
        }

        let blobs_swept = self.sweep_unreferenced_blobs_safe()?;
        let ckpt = self.db.checkpoint_compact()?;
        let _ = tighten_db_and_sidecars_0600(&self.config.data_dir.join(NMG1_SEGMENT_FILE));
        self.cache.invalidate_all();
        let _ = self.db.bump_catalog_epoch();

        let chain_after = self.db.verify_chain()?;
        let parity_after = self.db.verify_projection_parity(None)?;
        let perms_ok = check_dir_and_db_permissions(&self.config.data_dir, &self.db_path).is_ok();
        let after_bytes = dir_storage_bytes(&self.config.data_dir);

        Ok(CompactReport {
            dry_run: false,
            keep_events: req.keep_events,
            before_bytes,
            after_bytes,
            reclaimed_bytes: before_bytes.saturating_sub(after_bytes),
            events_before,
            events_after: chain_after.event_count,
            blobs_swept,
            stale_payloads_pruned: 0,
            merkle_root_hex: hex_encode(&ckpt.merkle_root),
            integrity_ok: chain_after.valid && parity_after.parity_ok,
            permissions_ok: perms_ok,
        })
    }
}
