use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use norma_core::Redactor;

use crate::epistemic::parity::{ProjectionParityReport, verify_projection_parity};
use crate::epistemic::{EpistemicError, EpistemicResult, EpistemicState};
use crate::fs_perm::{atomic_write_0600, check_permissions, ensure_dir_0700, ensure_file_0600};
use crate::jsonl_io::{ExportReport, ImportReport, export_jsonl, import_jsonl};
use crate::ledger::{ChainVerifyReport, EventRecord, StreamingMerkleHasher, compute_record_hash};
use crate::native_db::catalog::{
    RootCatalog, SPACES_DIR_NAME, copy_catalog_space_files, verify_catalog_space_files,
};
use crate::native_db::space::SpaceState;
use crate::native_db::wal_codec::{GLOBAL_SEQ_FILE_NAME, WAL_SHARDS_DIR_NAME};
use crate::native_db::xproc::LOCK_FILE_NAME;
use crate::native_db::{
    BLOBS_FILE_NAME, BackupReport, DoctorReport, META_FILE_NAME, NativeDb, SEGMENT_FILE_NAME,
    WAL_FILE_NAME, lock_err,
};
use crate::segment::Nmg1SegmentReader;

impl NativeDb {
    pub fn verify_space_chain(&self, space_id: &str) -> EpistemicResult<ChainVerifyReport> {
        let _xg = self.inner.enter_xproc_read()?;
        let _wg = self
            .inner
            .write_gate
            .read()
            .map_err(|_| lock_err("write_gate"))?;
        let sp = space_id.trim();
        let shard_arc = self
            .inner
            .get_shard(sp)?
            .ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })?;
        let mut shard = shard_arc.write_exclusive()?;
        if !self.inner.ensure_shard_materialized(&mut shard)? {
            return Err(EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            });
        }
        self.inner.ensure_shard_events_loaded(&mut shard)?;
        let space = shard.state_ref().ok_or_else(|| EpistemicError::NotFound {
            entity: "space",
            id: sp.to_owned(),
        })?;
        Ok(space.epistemic.ledger().verify_chain())
    }

    pub fn verify_chain(&self) -> EpistemicResult<ChainVerifyReport> {
        let _xg = self.inner.enter_xproc_read()?;
        let _wg = self
            .inner
            .write_gate
            .write()
            .map_err(|_| lock_err("write_gate"))?;
        self.inner.ensure_all_spaces_events_loaded()?;
        let shards = self.inner.snapshot_shards_sorted()?;

        let mut total_events = 0u64;
        let mut max_head_seq = 0u64;
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"norma:nmg1:multi_chain:v1\0");
        let mut single_hash = None;
        let mut checked_spaces = 0usize;

        for (sid, arc) in &shards {
            let shard = arc.read().map_err(|_| lock_err("shard"))?;
            let Some(ref space) = shard.state else {
                continue;
            };
            checked_spaces = checked_spaces.saturating_add(1);
            let report = space.epistemic.ledger().verify_chain();
            if !report.valid {
                return Ok(ChainVerifyReport {
                    valid: false,
                    event_count: report.event_count,
                    head_seq: report.head_seq,
                    head_event_hash: report.head_event_hash,
                    broken_at_seq: report.broken_at_seq,
                    reason: Some(format!(
                        "space '{sid}': {}",
                        report.reason.unwrap_or_else(|| "invalid chain".into())
                    )),
                });
            }
            total_events = total_events.saturating_add(report.event_count);
            max_head_seq = max_head_seq.max(report.head_seq);
            hasher.update(sid.as_bytes());
            hasher.update(&[0u8]);
            hasher.update(&report.head_event_hash);
            single_hash = Some(report.head_event_hash);
        }

        let head_event_hash = match checked_spaces {
            0 => [0u8; 32],
            1 => single_hash.unwrap_or([0u8; 32]),
            _ => *hasher.finalize().as_bytes(),
        };
        Ok(ChainVerifyReport {
            valid: true,
            event_count: total_events,
            head_seq: max_head_seq,
            head_event_hash,
            broken_at_seq: None,
            reason: None,
        })
    }

    pub fn verify_projection_parity(
        &self,
        space_id: Option<&str>,
    ) -> EpistemicResult<ProjectionParityReport> {
        let _xg = self.inner.enter_xproc_read()?;
        let _wg = self
            .inner
            .write_gate
            .write()
            .map_err(|_| lock_err("write_gate"))?;
        if let Some(sp) = space_id.map(str::trim).filter(|s| !s.is_empty()) {
            let shard_arc = self
                .inner
                .get_shard(sp)?
                .ok_or_else(|| EpistemicError::NotFound {
                    entity: "space",
                    id: sp.to_owned(),
                })?;
            let mut shard = shard_arc.write_exclusive()?;
            if !self.inner.ensure_shard_materialized(&mut shard)? {
                return Err(EpistemicError::NotFound {
                    entity: "space",
                    id: sp.to_owned(),
                });
            }
            self.inner.ensure_shard_events_loaded(&mut shard)?;
            let space = shard.state_ref().ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: sp.to_owned(),
            })?;
            return verify_projection_parity(&space.epistemic);
        }

        self.inner.ensure_all_spaces_events_loaded()?;
        let shards = self.inner.snapshot_shards_sorted()?;

        let mut events_replayed = 0u64;
        let mut live_atom_count = 0usize;
        let mut replayed_atom_count = 0usize;
        let mut live_active_atom_count = 0usize;
        let mut replayed_active_atom_count = 0usize;
        let mut live_active_merkle = StreamingMerkleHasher::new();
        let mut replayed_active_merkle = StreamingMerkleHasher::new();
        let mut live_ledger_merkle = StreamingMerkleHasher::new();
        let mut replayed_ledger_merkle = StreamingMerkleHasher::new();

        for (sid, arc) in shards {
            let shard = arc.read().map_err(|_| lock_err("shard"))?;
            let Some(ref space) = shard.state else {
                continue;
            };
            let rep = verify_projection_parity(&space.epistemic)?;
            if !rep.parity_ok {
                return Ok(ProjectionParityReport {
                    first_mismatch: Some(format!(
                        "space '{sid}': {}",
                        rep.first_mismatch
                            .unwrap_or_else(|| "projection parity mismatch".into())
                    )),
                    ..rep
                });
            }
            events_replayed = events_replayed.saturating_add(rep.events_replayed);
            live_atom_count = live_atom_count.saturating_add(rep.live_atom_count);
            replayed_atom_count = replayed_atom_count.saturating_add(rep.replayed_atom_count);
            live_active_atom_count =
                live_active_atom_count.saturating_add(rep.live_active_atom_count);
            replayed_active_atom_count =
                replayed_active_atom_count.saturating_add(rep.replayed_active_atom_count);
            live_active_merkle.push(rep.live_active_merkle_root);
            replayed_active_merkle.push(rep.replayed_active_merkle_root);
            live_ledger_merkle.push(rep.live_ledger_merkle_root);
            replayed_ledger_merkle.push(rep.replayed_ledger_merkle_root);
        }

        Ok(ProjectionParityReport {
            parity_ok: true,
            events_replayed,
            live_atom_count,
            replayed_atom_count,
            live_active_atom_count,
            replayed_active_atom_count,
            live_active_merkle_root: live_active_merkle.finalize(),
            replayed_active_merkle_root: replayed_active_merkle.finalize(),
            live_ledger_merkle_root: live_ledger_merkle.finalize(),
            replayed_ledger_merkle_root: replayed_ledger_merkle.finalize(),
            first_mismatch: None,
        })
    }

    pub fn doctor_check(&self) -> EpistemicResult<DoctorReport> {
        let _xg = self.inner.enter_xproc_read()?;
        let mut issues = Vec::new();
        let dir = &self.inner.data_dir;
        let mut permissions_ok = true;

        if let Err(err) = check_permissions(dir) {
            permissions_ok = false;
            issues.push(format!("data_dir permissions: {err}"));
        }
        for name in [
            SEGMENT_FILE_NAME,
            WAL_FILE_NAME,
            GLOBAL_SEQ_FILE_NAME,
            BLOBS_FILE_NAME,
            META_FILE_NAME,
            LOCK_FILE_NAME,
        ] {
            let p = dir.join(name);
            if p.exists()
                && let Err(err) = check_permissions(&p)
            {
                permissions_ok = false;
                issues.push(format!("{name} permissions: {err}"));
            }
        }

        let wal_shards_dir = dir.join(WAL_SHARDS_DIR_NAME);
        if wal_shards_dir.exists() {
            if let Err(err) = check_permissions(&wal_shards_dir) {
                permissions_ok = false;
                issues.push(format!("wal_shards dir permissions: {err}"));
            }
            if let Ok(entries) = fs::read_dir(&wal_shards_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && let Err(err) = check_permissions(&p)
                    {
                        permissions_ok = false;
                        issues.push(format!("wal shard {:?} permissions: {err}", p.file_name()));
                    }
                }
            }
        }

        let spaces_dir = dir.join(SPACES_DIR_NAME);
        if spaces_dir.exists() {
            if let Err(err) = check_permissions(&spaces_dir) {
                permissions_ok = false;
                issues.push(format!("spaces dir permissions: {err}"));
            }
            if let Ok(entries) = fs::read_dir(&spaces_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && let Err(err) = check_permissions(&p)
                    {
                        permissions_ok = false;
                        issues.push(format!("space file {:?} permissions: {err}", p.file_name()));
                    }
                }
            }
        }

        let seg_path = dir.join(SEGMENT_FILE_NAME);
        let segment_ok = if seg_path.exists() {
            match Nmg1SegmentReader::open(&seg_path) {
                Ok(reader) => match reader.verify_all() {
                    Ok(()) => match RootCatalog::try_load_from_segment(&reader) {
                        Ok(Some(cat)) => match verify_catalog_space_files(dir, &cat, true) {
                            Ok(()) => true,
                            Err(err) => {
                                issues.push(format!("space segment integrity failed: {err}"));
                                false
                            }
                        },
                        Ok(None) => true,
                        Err(err) => {
                            issues.push(format!("segment catalog decode failed: {err}"));
                            false
                        }
                    },
                    Err(err) => {
                        issues.push(format!("segment integrity failed: {err}"));
                        false
                    }
                },
                Err(err) => {
                    issues.push(format!("segment open failed: {err}"));
                    false
                }
            }
        } else {
            true
        };

        let persisted_wal_bytes = self.wal_persisted_bytes();
        let pending_wal_bytes = self.wal_pending_bytes();
        let total_wal_bytes = persisted_wal_bytes.saturating_add(pending_wal_bytes);
        let wal_ok = total_wal_bytes <= self.inner.config.wal_checkpoint_threshold_bytes;
        if !wal_ok {
            issues.push(format!(
                "wal bytes {total_wal_bytes} (persisted={persisted_wal_bytes}, pending={pending_wal_bytes}) exceeds threshold {}",
                self.inner.config.wal_checkpoint_threshold_bytes
            ));
        }

        let event_chain = self.verify_chain()?;
        if !event_chain.valid {
            issues.push(format!(
                "event chain invalid at {:?}: {:?}",
                event_chain.broken_at_seq, event_chain.reason
            ));
        }

        let parity = self.verify_projection_parity(None)?;
        let projection_parity_ok = parity.parity_ok;
        if !projection_parity_ok {
            issues.push(format!(
                "projection parity failed: {:?}",
                parity.first_mismatch
            ));
        }

        let redactor_self_test_ok = match Redactor::global().self_test() {
            Ok(()) => true,
            Err(err) => {
                issues.push(format!("redactor self_test failed: {err}"));
                false
            }
        };

        let healthy = permissions_ok
            && segment_ok
            && wal_ok
            && event_chain.valid
            && projection_parity_ok
            && redactor_self_test_ok;

        Ok(DoctorReport {
            healthy,
            permissions_ok,
            segment_ok,
            wal_ok,
            persisted_wal_bytes,
            pending_wal_bytes,
            event_chain,
            projection_parity_ok,
            redactor_self_test_ok,
            issues,
        })
    }

    pub fn backup_to(&self, dest_dir: impl AsRef<Path>) -> EpistemicResult<BackupReport> {
        let mut xg = self.inner.enter_xproc_write()?;
        let dst = dest_dir.as_ref().to_path_buf();
        ensure_dir_0700(&dst)?;
        let ckpt = self.checkpoint_compact()?;
        xg.mark_mutated();

        let _ckpt_guard = self
            .inner
            .checkpoint_lock
            .lock()
            .map_err(|_| lock_err("checkpoint_lock"))?;

        let src_seg = self.inner.data_dir.join(SEGMENT_FILE_NAME);
        let dst_seg = dst.join(SEGMENT_FILE_NAME);
        let seg_raw = fs::read(&src_seg)?;
        atomic_write_0600(&dst_seg, &seg_raw)?;

        let mut total_seg_bytes = seg_raw.len() as u64;
        let dst_reader = Nmg1SegmentReader::open(&dst_seg)?;
        dst_reader.verify_all()?;
        if let Some(cat) = RootCatalog::try_load_from_segment(&dst_reader)? {
            let copied_spaces_bytes = copy_catalog_space_files(&self.inner.data_dir, &dst, &cat)?;
            verify_catalog_space_files(&dst, &cat, true)?;
            total_seg_bytes = total_seg_bytes.saturating_add(copied_spaces_bytes);
        }

        let src_blobs = self.inner.data_dir.join(BLOBS_FILE_NAME);
        let blobs_bytes = if src_blobs.exists() {
            let b = fs::read(&src_blobs)?;
            atomic_write_0600(&dst.join(BLOBS_FILE_NAME), &b)?;
            b.len() as u64
        } else {
            0
        };

        let src_meta = self.inner.data_dir.join(META_FILE_NAME);
        if src_meta.exists() {
            let m = fs::read(&src_meta)?;
            atomic_write_0600(&dst.join(META_FILE_NAME), &m)?;
        }

        atomic_write_0600(&dst.join(WAL_FILE_NAME), &[])?;

        Ok(BackupReport {
            dest_dir: dst,
            segment_bytes: total_seg_bytes,
            blobs_bytes,
            space_count: ckpt.spaces_written,
            checkpoint_seq: ckpt.checkpoint_seq,
            merkle_root: ckpt.merkle_root,
            integrity_ok: true,
        })
    }

    pub fn export_jsonl(
        &self,
        dest: impl AsRef<Path>,
        space_filter: Option<&str>,
    ) -> EpistemicResult<ExportReport> {
        let _xg = self.inner.enter_xproc_read()?;
        let _wg = self
            .inner
            .write_gate
            .write()
            .map_err(|_| lock_err("write_gate"))?;
        let dest_path = dest.as_ref();
        let sp = space_filter.map(str::trim).filter(|s| !s.is_empty());

        if let Some(target_sp) = sp {
            let shard_arc =
                self.inner
                    .get_shard(target_sp)?
                    .ok_or_else(|| EpistemicError::NotFound {
                        entity: "space",
                        id: target_sp.to_owned(),
                    })?;
            let mut shard = shard_arc.write_exclusive()?;
            if !self.inner.ensure_shard_materialized(&mut shard)? {
                return Err(EpistemicError::NotFound {
                    entity: "space",
                    id: target_sp.to_owned(),
                });
            }
            self.inner.ensure_shard_events_loaded(&mut shard)?;
            let space = shard.state_ref().ok_or_else(|| EpistemicError::NotFound {
                entity: "space",
                id: target_sp.to_owned(),
            })?;
            let report = export_jsonl(&space.epistemic, dest_path, Some(target_sp))?;
            ensure_file_0600(dest_path)?;
            return Ok(report);
        }

        self.inner.ensure_all_spaces_events_loaded()?;
        let combined = build_combined_epistemic_view(self)?;
        let report = export_jsonl(&combined, dest_path, None)?;
        ensure_file_0600(dest_path)?;
        Ok(report)
    }

    pub fn import_jsonl(&self, src: impl AsRef<Path>) -> EpistemicResult<ImportReport> {
        let mut xg = self.inner.enter_xproc_write()?;
        let (imported, report) = import_jsonl(src.as_ref())?;

        let mut events_by_space: BTreeMap<String, Vec<EventRecord>> = BTreeMap::new();
        for ev in imported.ledger().records() {
            events_by_space
                .entry(ev.space_id.clone())
                .or_default()
                .push(ev.clone());
        }

        let redact_mode = self.inner.config.redact_mode;
        for (sid, meta) in imported.spaces() {
            let mut ep = EpistemicState::new().with_redact_mode(redact_mode);
            ep.ensure_space(sid, meta.created_at_ms);

            let mut seq = 0u64;
            let mut prev_hash = [0u8; 32];
            if let Some(ev_list) = events_by_space.remove(sid) {
                for mut ev in ev_list {
                    seq = seq.saturating_add(1);
                    ev.event_seq = seq;
                    ev.prev_hash = prev_hash;
                    ev.event_hash = compute_record_hash(&ev)?;
                    prev_hash = ev.event_hash;
                    let ops = ev.payload.ops.clone();
                    let ts = ev.created_at_ms;
                    ep.ledger_mut().push_verified(ev)?;
                    ep.advance_space_head(sid, seq, ts);
                    ep.apply_replay_ops(&ops, seq, ts);
                }
            }
            let mut frame_ids = Vec::new();
            for frame in imported.frames().frames_for_space(sid) {
                frame_ids.push(frame.frame_id.clone());
                ep.register_frame(frame.clone())?;
            }
            let atom_ids: Vec<String> = ep.atoms().keys().cloned().collect();
            let mut space = SpaceState::from_epistemic_state(sid.clone(), ep, None, Vec::new())?;
            space.dirty = true;
            space.sync_soa_atoms(&atom_ids)?;
            let summary = space.summary();

            let shard_arc = self.inner.get_or_create_shard(sid)?;
            {
                let mut shard = shard_arc.write_exclusive()?;
                shard.summary = summary;
                shard.set_state(space);
            }
            self.inner.index_atom_space(&atom_ids, sid)?;
            for fid in frame_ids {
                self.inner.index_frame_space(&fid, sid)?;
            }
        }

        let _ = self.checkpoint_compact()?;
        xg.mark_mutated();
        Ok(report)
    }
}

fn build_combined_epistemic_view(db: &NativeDb) -> EpistemicResult<EpistemicState> {
    let mut combined = EpistemicState::new();
    let mut all_events: Vec<EventRecord> = Vec::new();
    for (sid, arc) in db.inner.snapshot_shards_sorted()? {
        let shard = arc.read().map_err(|_| lock_err("shard"))?;
        let Some(space) = shard.state_ref() else {
            continue;
        };
        if let Some(meta) = space.epistemic.spaces().get(&sid) {
            combined.ensure_space(&sid, meta.created_at_ms);
        }
        for atom in space.epistemic.atoms().values() {
            combined.upsert_atom_state(atom.clone());
        }
        for edge in space.epistemic.supersession_edges().values() {
            combined.add_supersession_edge_state(edge.clone());
        }
        for frame in space.epistemic.frames().all_frames() {
            combined.register_frame(frame.clone())?;
        }
        all_events.extend(space.epistemic.ledger().records().iter().cloned());
    }
    all_events.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.space_id.cmp(&b.space_id))
            .then_with(|| a.event_seq.cmp(&b.event_seq))
    });
    let mut seq = 0u64;
    let mut prev_hash = [0u8; 32];
    for mut ev in all_events {
        seq = seq.saturating_add(1);
        ev.event_seq = seq;
        ev.prev_hash = prev_hash;
        ev.event_hash = compute_record_hash(&ev)?;
        prev_hash = ev.event_hash;
        let sp = ev.space_id.clone();
        let ts = ev.created_at_ms;
        combined.ledger_mut().push_verified(ev)?;
        combined.advance_space_head(&sp, seq, ts);
    }
    Ok(combined)
}
