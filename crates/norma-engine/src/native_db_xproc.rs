use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

use norma_sys::shm::ShmEpochPage;

use crate::epistemic::{EpistemicError, EpistemicResult};
use crate::fs_perm::ensure_file_0600;
use crate::native_db::{NativeDbInner, lock_err};

pub(crate) const LOCK_FILE_NAME: &str = "nmg1.lock";
static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

struct XProcState {
    file: File,
    active_writers: usize,
    held_mode: u8,
    local_epoch: u64,
    pending_bump: bool,
    instance_id: u64,
}

pub(crate) struct CrossProcSync {
    state: Mutex<XProcState>,
    active_readers: AtomicUsize,
    held_mode_atomic: AtomicU8,
    epoch_page: ShmEpochPage,
    local_epoch: AtomicU64,
    instance_id: u64,
}

pub(crate) struct XProcReadGuard<'a> {
    inner: &'a NativeDbInner,
    locked: bool,
}

pub(crate) struct XProcWriteGuard<'a> {
    inner: &'a NativeDbInner,
    mutated: bool,
}

impl<'a> XProcWriteGuard<'a> {
    pub(crate) fn mark_mutated(&mut self) {
        self.mutated = true;
    }
}

impl CrossProcSync {
    pub(crate) fn open_locked(data_dir: &Path) -> EpistemicResult<Self> {
        let lock_path = data_dir.join(LOCK_FILE_NAME);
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
        let instance_id = (u64::from(std::process::id()) << 32)
            | NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            state: Mutex::new(XProcState {
                file,
                active_writers: 0,
                held_mode: 1,
                local_epoch,
                pending_bump: false,
                instance_id,
            }),
            active_readers: AtomicUsize::new(0),
            held_mode_atomic: AtomicU8::new(1),
            epoch_page,
            local_epoch: AtomicU64::new(local_epoch),
            instance_id,
        })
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
            let _ = st.file.unlock();
            st.held_mode = 0;
            self.held_mode_atomic.store(0, Ordering::Release);
        }
    }
}

impl NativeDbInner {
    #[inline]
    pub(crate) fn check_xproc_hot(&self) -> EpistemicResult<Option<XProcReadGuard<'_>>> {
        let disk_ep = self.xproc.epoch_page.load_epoch();
        let local_ep = self.xproc.local_epoch.load(Ordering::Acquire);
        if disk_ep != local_ep && self.xproc.epoch_page.load_writer_id() != self.xproc.instance_id {
            return Ok(Some(self.enter_xproc_read()?));
        }
        Ok(None)
    }

    pub(crate) fn enter_xproc_read(&self) -> EpistemicResult<XProcReadGuard<'_>> {
        let disk_ep = self.xproc.epoch_page.load_epoch();
        let local_ep = self.xproc.local_epoch.load(Ordering::Acquire);
        if disk_ep == local_ep || self.xproc.epoch_page.load_writer_id() == self.xproc.instance_id {
            self.xproc.active_readers.fetch_add(1, Ordering::AcqRel);
            let d2 = self.xproc.epoch_page.load_epoch();
            let l2 = self.xproc.local_epoch.load(Ordering::Acquire);
            if d2 == l2 || self.xproc.epoch_page.load_writer_id() == self.xproc.instance_id {
                return Ok(XProcReadGuard {
                    inner: self,
                    locked: false,
                });
            }
            self.xproc.active_readers.fetch_sub(1, Ordering::AcqRel);
        }
        let mut st = self.xproc.state.lock().map_err(|_| lock_err("xproc"))?;
        if st.held_mode == 0 {
            st.file.lock_shared().map_err(EpistemicError::from)?;
            let disk_epoch = self.xproc.epoch_page.load_epoch();
            if disk_epoch != st.local_epoch {
                if let Err(err) = self.reload_from_disk_locked() {
                    let _ = st.file.unlock();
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
        let mut st = self.xproc.state.lock().map_err(|_| lock_err("xproc"))?;
        match st.held_mode {
            0 => {
                st.file.lock().map_err(EpistemicError::from)?;
                let disk_epoch = self.xproc.epoch_page.load_epoch();
                if disk_epoch != st.local_epoch {
                    if let Err(err) = self.reload_from_disk_locked() {
                        let _ = st.file.unlock();
                        return Err(err);
                    }
                    st.local_epoch = disk_epoch;
                    self.xproc.local_epoch.store(disk_epoch, Ordering::Release);
                }
                st.held_mode = 2;
                self.xproc.held_mode_atomic.store(2, Ordering::Release);
            }
            1 => {
                st.file.lock().map_err(EpistemicError::from)?;
                let disk_epoch = self.xproc.epoch_page.load_epoch();
                if disk_epoch != st.local_epoch {
                    if let Err(err) = self.reload_from_disk_locked() {
                        let _ = st.file.unlock();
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
                let _ = st.file.unlock();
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
                self.inner.xproc.epoch_page.store_writer_id(st.instance_id);
                self.inner.xproc.epoch_page.store_epoch(next_ep);
                st.local_epoch = next_ep;
                self.inner
                    .xproc
                    .local_epoch
                    .store(next_ep, Ordering::Release);
                st.pending_bump = false;
            }
            if self.inner.xproc.active_readers.load(Ordering::Acquire) == 0 {
                let _ = st.file.unlock();
                st.held_mode = 0;
                self.inner
                    .xproc
                    .held_mode_atomic
                    .store(0, Ordering::Release);
            } else if st.file.lock_shared().is_ok() {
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
            st.file.lock_shared().map_err(EpistemicError::from)?;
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
}
