use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use norma_sys::shm::ShmEpochPage;

use crate::epistemic::{EpistemicError, EpistemicResult};
use crate::fs_perm::ensure_file_0600;
use crate::native_db::{NativeDbInner, lock_err};

pub(crate) const LOCK_FILE_NAME: &str = "nmg1.lock";
static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

struct XProcState {
    file: Option<File>,
    active_writers: usize,
    held_mode: u8,
    local_epoch: u64,
    pending_bump: bool,
    instance_id: u64,
}

pub(crate) struct CrossProcSync {
    lock_path: PathBuf,
    state: Mutex<XProcState>,
    active_readers: AtomicUsize,
    held_mode_atomic: AtomicU8,
    // A reader opened before the first writer has no page. Attach once,
    // after reloading under the shared file lock. Writers always start attached.
    epoch_page: OnceLock<ShmEpochPage>,
    local_epoch: AtomicU64,
    instance_id: u64,
}

pub(crate) struct XProcReadGuard<'a> {
    inner: &'a NativeDbInner,
    locked: bool,
}

pub(crate) struct XProcWriteGuard<'a> {
    inner: &'a NativeDbInner,
    epoch_page: &'a ShmEpochPage,
    mutated: bool,
}

impl<'a> XProcWriteGuard<'a> {
    pub(crate) fn mark_mutated(&mut self) {
        self.mutated = true;
    }
}

impl CrossProcSync {
    fn try_open_ro_epoch(lock_path: &Path) -> EpistemicResult<Option<(File, ShmEpochPage)>> {
        let file = match File::open(lock_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        file.lock_shared().map_err(EpistemicError::from)?;
        match ShmEpochPage::from_file_ro(file.try_clone()?) {
            Ok(ep) => Ok(Some((file, ep))),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                let _ = file.unlock();
                Ok(None)
            }
            Err(e) => {
                let _ = file.unlock();
                Err(e.into())
            }
        }
    }

    pub(crate) fn open_locked_with_mode(data_dir: &Path, read_only: bool) -> EpistemicResult<Self> {
        let lock_path = data_dir.join(LOCK_FILE_NAME);
        let instance_id = (u64::from(std::process::id()) << 32)
            | NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        if read_only {
            let (file, epoch_page, held_mode) = match Self::try_open_ro_epoch(&lock_path)? {
                Some((f, ep)) => (Some(f), OnceLock::from(ep), 1u8),
                None => (None, OnceLock::new(), 0u8),
            };
            let local_epoch = epoch_page.get().map_or(0, ShmEpochPage::load_epoch);
            return Ok(Self {
                lock_path,
                state: Mutex::new(XProcState {
                    file,
                    active_writers: 0,
                    held_mode,
                    local_epoch,
                    pending_bump: false,
                    instance_id,
                }),
                active_readers: AtomicUsize::new(0),
                held_mode_atomic: AtomicU8::new(held_mode),
                epoch_page,
                local_epoch: AtomicU64::new(local_epoch),
                instance_id,
            });
        }
        let (file, created) = match OpenOptions::new().read(true).write(true).open(&lock_path) {
            Ok(f) => (f, false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut opts = OpenOptions::new();
                opts.read(true).write(true).create(true).truncate(false);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(crate::fs_perm::FILE_MODE_0600);
                }
                (opts.open(&lock_path)?, true)
            }
            Err(e) => return Err(e.into()),
        };
        if created {
            ensure_file_0600(&lock_path)?;
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if (file.metadata()?.permissions().mode() & 0o777) != 0o600 {
                    ensure_file_0600(&lock_path)?;
                }
            }
            #[cfg(not(unix))]
            ensure_file_0600(&lock_path)?;
        }
        file.lock_shared().map_err(EpistemicError::from)?;
        let epoch_page = ShmEpochPage::from_file(file.try_clone()?)?;
        let local_epoch = epoch_page.load_epoch();
        Ok(Self {
            lock_path,
            state: Mutex::new(XProcState {
                file: Some(file),
                active_writers: 0,
                held_mode: 1,
                local_epoch,
                pending_bump: false,
                instance_id,
            }),
            active_readers: AtomicUsize::new(0),
            held_mode_atomic: AtomicU8::new(1),
            epoch_page: OnceLock::from(epoch_page),
            local_epoch: AtomicU64::new(local_epoch),
            instance_id,
        })
    }

    pub(crate) fn load_epoch(&self) -> u64 {
        self.epoch_page.get().map_or(0, ShmEpochPage::load_epoch)
    }

    pub(crate) fn finish_open_lock(&self) {
        let mut st = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if st.held_mode != 0
            && self.active_readers.load(Ordering::Acquire) == 0
            && st.active_writers == 0
        {
            if let Some(ref f) = st.file {
                let _ = f.unlock();
            }
            st.held_mode = 0;
            self.held_mode_atomic.store(0, Ordering::Release);
        }
    }
}

impl NativeDbInner {
    #[inline]
    pub(crate) fn check_xproc_hot(&self) -> EpistemicResult<Option<XProcReadGuard<'_>>> {
        let Some(ep) = self.xproc.epoch_page.get() else {
            return Ok(Some(self.enter_xproc_read()?));
        };
        let disk_ep = ep.load_epoch();
        let local_ep = self.xproc.local_epoch.load(Ordering::Acquire);
        if disk_ep != local_ep && ep.load_writer_id() != self.xproc.instance_id {
            return Ok(Some(self.enter_xproc_read()?));
        }
        Ok(None)
    }

    pub(crate) fn enter_xproc_read(&self) -> EpistemicResult<XProcReadGuard<'_>> {
        if let Some(ep) = self.xproc.epoch_page.get() {
            let disk_ep = ep.load_epoch();
            let local_ep = self.xproc.local_epoch.load(Ordering::Acquire);
            if disk_ep == local_ep || ep.load_writer_id() == self.xproc.instance_id {
                self.xproc.active_readers.fetch_add(1, Ordering::AcqRel);
                let d2 = ep.load_epoch();
                let l2 = self.xproc.local_epoch.load(Ordering::Acquire);
                if d2 == l2 || ep.load_writer_id() == self.xproc.instance_id {
                    return Ok(XProcReadGuard {
                        inner: self,
                        locked: false,
                    });
                }
                self.xproc.active_readers.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let mut st = self.xproc.state.lock().map_err(|_| lock_err("xproc"))?;
        if self.xproc.epoch_page.get().is_none() {
            if let Some((f, ep)) = CrossProcSync::try_open_ro_epoch(&self.xproc.lock_path)? {
                let disk_epoch = ep.load_epoch();
                if let Err(err) = self.reload_from_disk_locked() {
                    let _ = f.unlock();
                    return Err(err);
                }
                st.file = Some(f);
                st.local_epoch = disk_epoch;
                self.xproc.local_epoch.store(disk_epoch, Ordering::Release);
                st.held_mode = 1;
                self.xproc.held_mode_atomic.store(1, Ordering::Release);
                // Publish only once the state is ready for lock-free readers.
                self.xproc.epoch_page.get_or_init(|| ep);
            } else {
                self.xproc.active_readers.fetch_add(1, Ordering::AcqRel);
                return Ok(XProcReadGuard {
                    inner: self,
                    locked: false,
                });
            }
        } else if st.held_mode == 0 {
            if let Some(ref f) = st.file {
                f.lock_shared().map_err(EpistemicError::from)?;
            }
            let disk_epoch = self.xproc.load_epoch();
            if disk_epoch != st.local_epoch {
                if let Err(err) = self.reload_from_disk_locked() {
                    if let Some(ref f) = st.file {
                        let _ = f.unlock();
                    }
                    return Err(err);
                }
                st.local_epoch = disk_epoch;
                self.xproc.local_epoch.store(disk_epoch, Ordering::Release);
            }
            st.held_mode = 1;
            self.xproc.held_mode_atomic.store(1, Ordering::Release);
        }
        self.xproc.active_readers.fetch_add(1, Ordering::AcqRel);
        Ok(XProcReadGuard {
            inner: self,
            locked: true,
        })
    }

    pub(crate) fn enter_xproc_write(&self) -> EpistemicResult<XProcWriteGuard<'_>> {
        if self.config.read_only {
            return Err(EpistemicError::InvalidInput(
                "cannot mutate a read-only database".into(),
            ));
        }
        let epoch_page = self
            .xproc
            .epoch_page
            .get()
            .ok_or_else(|| lock_err("missing writer epoch page"))?;
        let mut st = self.xproc.state.lock().map_err(|_| lock_err("xproc"))?;
        match st.held_mode {
            0 => {
                if let Some(ref f) = st.file {
                    f.lock().map_err(EpistemicError::from)?;
                }
                let disk_epoch = epoch_page.load_epoch();
                if disk_epoch != st.local_epoch {
                    if let Err(err) = self.reload_from_disk_locked() {
                        if let Some(ref f) = st.file {
                            let _ = f.unlock();
                        }
                        return Err(err);
                    }
                    st.local_epoch = disk_epoch;
                    self.xproc.local_epoch.store(disk_epoch, Ordering::Release);
                }
                st.held_mode = 2;
                self.xproc.held_mode_atomic.store(2, Ordering::Release);
            }
            1 => {
                if let Some(ref f) = st.file {
                    f.lock().map_err(EpistemicError::from)?;
                }
                let disk_epoch = epoch_page.load_epoch();
                if disk_epoch != st.local_epoch {
                    if let Err(err) = self.reload_from_disk_locked() {
                        if let Some(ref f) = st.file {
                            let _ = f.unlock();
                        }
                        st.held_mode = 0;
                        self.xproc.held_mode_atomic.store(0, Ordering::Release);
                        return Err(err);
                    }
                    st.local_epoch = disk_epoch;
                    self.xproc.local_epoch.store(disk_epoch, Ordering::Release);
                }
                st.held_mode = 2;
                self.xproc.held_mode_atomic.store(2, Ordering::Release);
            }
            _ => {}
        }
        st.active_writers = st.active_writers.saturating_add(1);
        Ok(XProcWriteGuard {
            inner: self,
            epoch_page,
            mutated: false,
        })
    }

    pub(crate) fn enter_xproc_flush(&self) -> EpistemicResult<XProcWriteGuard<'_>> {
        if self.config.read_only {
            return Err(EpistemicError::InvalidInput(
                "cannot flush WAL on a read-only database".into(),
            ));
        }
        let epoch_page = self
            .xproc
            .epoch_page
            .get()
            .ok_or_else(|| lock_err("missing writer epoch page"))?;
        let mut st = self.xproc.state.lock().map_err(|_| lock_err("xproc"))?;
        if st.held_mode != 2 {
            let prev_mode = st.held_mode;
            if let Some(ref f) = st.file {
                f.lock().map_err(EpistemicError::from)?;
            }
            let disk_epoch = epoch_page.load_epoch();
            if disk_epoch != st.local_epoch {
                if self.wal_pending_bytes_total() > 0 {
                    if prev_mode == 1 && st.file.as_ref().is_none_or(|f| f.lock_shared().is_ok()) {
                        st.held_mode = 1;
                        self.xproc.held_mode_atomic.store(1, Ordering::Release);
                    } else {
                        if let Some(ref f) = st.file {
                            let _ = f.unlock();
                        }
                        st.held_mode = 0;
                        self.xproc.held_mode_atomic.store(0, Ordering::Release);
                    }
                    return Err(EpistemicError::InvalidInput(format!(
                        "cannot flush buffered WAL frames: external epoch advanced ({} -> {disk_epoch})",
                        st.local_epoch
                    )));
                }
                if let Err(err) = self.reload_from_disk_locked() {
                    if let Some(ref f) = st.file {
                        let _ = f.unlock();
                    }
                    st.held_mode = 0;
                    self.xproc.held_mode_atomic.store(0, Ordering::Release);
                    return Err(err);
                }
                st.local_epoch = disk_epoch;
                self.xproc.local_epoch.store(disk_epoch, Ordering::Release);
            }
            st.held_mode = 2;
            self.xproc.held_mode_atomic.store(2, Ordering::Release);
        }
        st.active_writers = st.active_writers.saturating_add(1);
        Ok(XProcWriteGuard {
            inner: self,
            epoch_page,
            mutated: false,
        })
    }
}

impl Drop for XProcReadGuard<'_> {
    fn drop(&mut self) {
        let prev = self
            .inner
            .xproc
            .active_readers
            .fetch_sub(1, Ordering::AcqRel);
        if !self.locked && self.inner.xproc.held_mode_atomic.load(Ordering::Acquire) == 0 {
            return;
        }
        if prev == 1 && self.inner.xproc.held_mode_atomic.load(Ordering::Acquire) != 0 {
            let mut st = match self.inner.xproc.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if self.inner.xproc.active_readers.load(Ordering::Acquire) == 0
                && st.active_writers == 0
                && st.held_mode != 0
            {
                if let Some(ref f) = st.file {
                    let _ = f.unlock();
                }
                st.held_mode = 0;
                self.inner
                    .xproc
                    .held_mode_atomic
                    .store(0, Ordering::Release);
            }
        }
    }
}

impl Drop for XProcWriteGuard<'_> {
    fn drop(&mut self) {
        let mut st = match self.inner.xproc.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.mutated {
            st.pending_bump = true;
        }
        st.active_writers = st.active_writers.saturating_sub(1);
        if st.active_writers == 0 {
            if st.pending_bump {
                let next_ep = st.local_epoch.saturating_add(1);
                let ep = self.epoch_page;
                ep.store_writer_id(st.instance_id);
                ep.store_epoch(next_ep);
                st.local_epoch = next_ep;
                self.inner
                    .xproc
                    .local_epoch
                    .store(next_ep, Ordering::Release);
                st.pending_bump = false;
            }
            if self.inner.xproc.active_readers.load(Ordering::Acquire) == 0 {
                if let Some(ref f) = st.file {
                    let _ = f.unlock();
                }
                st.held_mode = 0;
                self.inner
                    .xproc
                    .held_mode_atomic
                    .store(0, Ordering::Release);
            } else if st.file.as_ref().is_none_or(|f| f.lock_shared().is_ok()) {
                st.held_mode = 1;
                self.inner
                    .xproc
                    .held_mode_atomic
                    .store(1, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_db::{GlobalEventInput, NativeDb, NativeDbConfig};
    use norma_core::{EventType, WitnessKind};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    static TEMP_CTR: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let id = TEMP_CTR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("norma_xproc_{prefix}_{}_{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_global_input(id: &str) -> GlobalEventInput {
        GlobalEventInput {
            space_id: "__global__".to_owned(),
            atom_id: String::new(),
            event_type: EventType::Assert,
            actor_harness: "norma".to_owned(),
            actor_session: "s1".to_owned(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            witness_kind: WitnessKind::ToolReceipt,
            witness_ref: String::new(),
            expected_rev: None,
            resulting_rev: 0,
            payload_json: format!(r#"{{"id":"{id}"}}"#),
            created_at_ms: 1_000,
            engine_seq: 0,
            engine_event_count: 0,
        }
    }

    #[test]
    fn detached_reader_needs_no_placeholder_page_or_lock_file() -> EpistemicResult<()> {
        let dir = temp_dir("detached");
        let reader = CrossProcSync::open_locked_with_mode(&dir, true)?;
        assert!(reader.epoch_page.get().is_none());
        assert_eq!(reader.load_epoch(), 0);
        assert!(!dir.join(LOCK_FILE_NAME).exists());
        let writer = CrossProcSync::open_locked_with_mode(&dir, false)?;
        assert!(writer.epoch_page.get().is_some());
        writer.finish_open_lock();
        drop(writer);
        drop(reader);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn sh_to_ex_upgrade_reloads_when_disk_epoch_advanced() -> EpistemicResult<()> {
        let dir = temp_dir("sh_ex");
        let db1 = NativeDb::open(&dir, NativeDbConfig::default())?;
        let db2 = NativeDb::open(&dir, NativeDbConfig::default())?;

        let seq1 = db2.append_global_event(make_global_input("ev-from-db2"))?;
        assert_eq!(seq1, 1);

        {
            let mut st = db1
                .inner
                .xproc
                .state
                .lock()
                .map_err(|_| lock_err("xproc"))?;
            if let Some(ref f) = st.file {
                f.lock_shared().map_err(EpistemicError::from)?;
            }
            st.held_mode = 1;
            assert_eq!(st.local_epoch, 0);
        }

        let mut wg = db1.inner.enter_xproc_write()?;
        wg.mutated = true;
        drop(wg);

        assert_eq!(db1.inner.xproc.local_epoch.load(Ordering::Acquire), 2);
        let aux = db1.inner.aux.read().map_err(|_| lock_err("aux"))?;
        assert_eq!(aux.last_global_seq, 1);
        drop(aux);

        let seq2 = db1.append_global_event(make_global_input("ev-from-db1"))?;
        assert_eq!(seq2, 2);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn concurrent_readers_and_sh_ex_writers_preserve_xproc_invariants() -> EpistemicResult<()> {
        let dir = temp_dir("race");
        let db1 = NativeDb::open(&dir, NativeDbConfig::default())?;
        let db2 = NativeDb::open(&dir, NativeDbConfig::default())?;

        std::thread::scope(|s| {
            let db1_r = &db1;
            let h_readers: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(move || {
                        for _ in 0..40 {
                            let rg = db1_r.inner.enter_xproc_read().expect("read guard");
                            std::thread::yield_now();
                            drop(rg);
                        }
                    })
                })
                .collect();

            let db1_w = &db1;
            let h_w1 = s.spawn(move || {
                for i in 0..15 {
                    let _ = db1_w
                        .append_global_event(make_global_input(&format!("w1-{i}")))
                        .expect("w1 append");
                }
            });

            let db2_w = &db2;
            let h_w2 = s.spawn(move || {
                for i in 0..15 {
                    let _ = db2_w
                        .append_global_event(make_global_input(&format!("w2-{i}")))
                        .expect("w2 append");
                }
            });

            for h in h_readers {
                h.join().expect("reader join");
            }
            h_w1.join().expect("w1 join");
            h_w2.join().expect("w2 join");
        });

        let _rg = db1.inner.enter_xproc_read()?;
        let aux1 = db1.inner.aux.read().map_err(|_| lock_err("aux"))?;
        assert_eq!(aux1.last_global_seq, 30);
        drop(aux1);
        drop(_rg);

        let st = db1
            .inner
            .xproc
            .state
            .lock()
            .map_err(|_| lock_err("xproc"))?;
        assert_eq!(db1.inner.xproc.active_readers.load(Ordering::Acquire), 0);
        assert_eq!(st.active_writers, 0);
        assert_eq!(st.held_mode, 0);
        drop(st);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn stale_epoch_flush_wal_and_sync_wal_rejected_without_corrupting_external_writes()
    -> EpistemicResult<()> {
        let dir = temp_dir("stale_flush");
        let bulk_cfg = NativeDbConfig {
            durability: crate::native_db::EngineDurabilityMode::BulkIngest,
            wal_checkpoint_threshold_bytes: 32 * 1024 * 1024,
            ..NativeDbConfig::default()
        };
        let db1 = NativeDb::open(&dir, bulk_cfg)?;
        let db2 = NativeDb::open(&dir, NativeDbConfig::default())?;

        for i in 0..4 {
            let mut req = crate::epistemic::AssertRequest::new(
                "sp_stale",
                norma_core::ScopeKey::global(),
                norma_core::AtomKind::State {
                    subject: format!("svc:db1:{i}"),
                    slot: "ver".into(),
                    cardinality: norma_core::Cardinality::Single,
                    value: norma_core::AtomValue::Literal(format!("v1-{i}")),
                },
                WitnessKind::PrincipalDirective,
            );
            req.now_ms = Some(1_000 + i64::from(i));
            db1.assert_atom(req)?;
        }
        assert!(
            db1.wal_pending_bytes() > 0,
            "expected buffered BulkIngest WAL frames"
        );
        let db1_local_before = db1.inner.xproc.local_epoch.load(Ordering::Acquire);

        // External handle writes durably to disk and advances disk epoch beyond db1's local_epoch.
        let mut ext_req = crate::epistemic::AssertRequest::new(
            "sp_stale",
            norma_core::ScopeKey::global(),
            norma_core::AtomKind::State {
                subject: "svc:db2:authoritative".into(),
                slot: "ver".into(),
                cardinality: norma_core::Cardinality::Single,
                value: norma_core::AtomValue::Literal("v2-ext".into()),
            },
            WitnessKind::PrincipalDirective,
        );
        ext_req.now_ms = Some(2_000);
        let ext_resp = db2.assert_atom(ext_req)?;
        let disk_epoch_after_db2 = db2.xproc_epoch();
        assert!(disk_epoch_after_db2 > db1_local_before);

        // db1.flush_wal() and db1.sync_wal() must reject stale-epoch flush and must NOT fast-forward local_epoch.
        assert!(
            db1.flush_wal().is_err(),
            "flush_wal must fail when external epoch advanced while pending frames exist"
        );
        assert!(
            db1.sync_wal().is_err(),
            "sync_wal must fail when external epoch advanced while pending frames exist"
        );
        assert_eq!(
            db1.inner.xproc.local_epoch.load(Ordering::Acquire),
            db1_local_before,
            "rejected flush must not fast-forward local_epoch over external writes"
        );
        assert_eq!(
            db2.xproc_epoch(),
            disk_epoch_after_db2,
            "rejected flush must not bump disk epoch"
        );

        // Clean flush with 0 pending bytes must NOT bump epoch.
        assert!(db2.flush_wal().is_ok());
        assert_eq!(
            db2.xproc_epoch(),
            disk_epoch_after_db2,
            "flush_wal with 0 pending bytes must not bump xproc epoch"
        );

        // Verify disk state is completely intact and healthy.
        let verify = NativeDb::open(&dir, NativeDbConfig::default())?;
        let doc = verify.doctor_check()?;
        assert!(
            doc.healthy,
            "store must remain healthy after rejected stale flush: {doc:?}"
        );
        assert!(
            verify.get_atom(&ext_resp.atom.atom_id)?.is_some(),
            "db2 authoritative write must remain intact"
        );

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
