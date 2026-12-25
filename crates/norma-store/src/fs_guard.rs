use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::{NMG1_BLOBS_FILE, NMG1_META_FILE, NMG1_SEGMENT_FILE, NMG1_WAL_FILE};
use crate::error::StoreError;

fn is_nmg1_seg(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == NMG1_SEGMENT_FILE)
}

fn sibling_or_suffix(db_path: &Path, nmg1_name: &str, legacy_suffix: &str) -> PathBuf {
    if is_nmg1_seg(db_path) {
        return db_path
            .parent()
            .map_or_else(|| PathBuf::from(nmg1_name), |p| p.join(nmg1_name));
    }
    let mut os = db_path.as_os_str().to_os_string();
    os.push(legacy_suffix);
    PathBuf::from(os)
}

#[must_use]
pub fn sidecar_wal_path(db_path: &Path) -> PathBuf {
    sibling_or_suffix(db_path, NMG1_WAL_FILE, "-wal")
}

#[must_use]
pub fn sidecar_shm_path(db_path: &Path) -> PathBuf {
    sibling_or_suffix(db_path, NMG1_BLOBS_FILE, "-shm")
}

#[must_use]
pub fn sidecar_field_path(db_path: &Path) -> PathBuf {
    if is_nmg1_seg(db_path) {
        return db_path.to_path_buf();
    }
    sibling_or_suffix(db_path, NMG1_SEGMENT_FILE, ".field")
}

fn db_sidecars(db_path: &Path) -> Vec<PathBuf> {
    let mut out = vec![sidecar_wal_path(db_path), sidecar_shm_path(db_path)];
    if is_nmg1_seg(db_path)
        && let Some(dir) = db_path.parent()
    {
        out.push(dir.join(NMG1_META_FILE));
    } else {
        out.push(sidecar_field_path(db_path));
    }
    out
}

fn perm_err(path: &Path, reason: impl Into<String>) -> StoreError {
    StoreError::PermissionDenied {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

#[cfg(unix)]
pub fn current_process_uid() -> Result<u32, StoreError> {
    Ok(norma_sys::current_euid())
}

#[cfg(unix)]
fn check_entry(
    p: &Path,
    uid: u32,
    dir: bool,
    req: u32,
    required: bool,
    fix: bool,
) -> Result<(), StoreError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let kind = if dir { "directory" } else { "file" };
    let err = |msg: String| perm_err(p, msg);
    let meta = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(err(format!("failed to read {kind} metadata: {e}"))),
    };
    if meta.file_type().is_symlink() || (if dir { !meta.is_dir() } else { !meta.is_file() }) {
        let msg = if dir {
            "data directory must be a real directory, not a file or symlink"
        } else {
            "target must be a regular file, not a directory or symlink"
        };
        return Err(perm_err(p, msg));
    }
    if meta.uid() != uid {
        return Err(err(format!(
            "{kind} owner UID {} does not match process UID {uid}",
            meta.uid()
        )));
    }
    let mode = meta.mode() & 0o777;
    if mode != req {
        if !fix {
            return Err(err(format!(
                "expected {kind} mode {req:04o}, found {mode:04o}"
            )));
        }
        fs::set_permissions(p, fs::Permissions::from_mode(req)).map_err(|e| {
            err(format!(
                "failed to tighten {kind} mode {mode:04o} -> {req:04o}: {e}"
            ))
        })?;
        let after = fs::symlink_metadata(p)
            .map_err(|e| err(format!("failed to verify {kind} mode after chmod: {e}")))?
            .mode()
            & 0o777;
        if after != req {
            return Err(err(format!(
                "{kind} mode remained {after:04o} after chmod {req:04o}"
            )));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_entry(
    p: &Path,
    _uid: u32,
    dir: bool,
    _req_mode: u32,
    required: bool,
    _fix: bool,
) -> Result<(), StoreError> {
    match fs::metadata(p) {
        Ok(m) if !dir && !m.is_file() => Err(perm_err(p, "expected regular file")),
        Ok(_) => Ok(()),
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StoreError::Io(e)),
    }
}

fn proc_uid() -> Result<u32, StoreError> {
    #[cfg(unix)]
    {
        static UID: OnceLock<u32> = OnceLock::new();
        if let Some(&u) = UID.get() {
            return Ok(u);
        }
        let u = current_process_uid()?;
        let _ = UID.set(u);
        Ok(u)
    }
    #[cfg(not(unix))]
    {
        Ok(0)
    }
}

pub fn ensure_dir_0700(path: &Path) -> Result<(), StoreError> {
    let uid = proc_uid()?;
    if fs::symlink_metadata(path).is_err() {
        let mut b = fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(path).map_err(|e| {
            perm_err(
                path,
                format!("failed to create directory with 0700 mode: {e}"),
            )
        })?;
    }
    check_entry(path, uid, true, 0o700, true, true)
}

pub fn ensure_file_0600(path: &Path) -> Result<(), StoreError> {
    check_entry(path, proc_uid()?, false, 0o600, true, true)
}

pub fn open_or_create_file_0600(path: &Path, truncate: bool) -> Result<File, StoreError> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(truncate);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .map_err(|e| perm_err(path, format!("failed to open/create 0600 file: {e}")))?;
    ensure_file_0600(path)?;
    Ok(file)
}

pub fn check_dir_and_db_permissions(data_dir: &Path, db_path: &Path) -> Result<(), StoreError> {
    check_dir_and_db_permissions_inner(data_dir, db_path, true)
}

pub(crate) fn check_dir_and_optional_db_permissions(
    data_dir: &Path,
    db_path: &Path,
) -> Result<(), StoreError> {
    check_dir_and_db_permissions_inner(data_dir, db_path, false)
}

fn check_dir_and_db_permissions_inner(
    data_dir: &Path,
    db_path: &Path,
    db_required: bool,
) -> Result<(), StoreError> {
    let uid = proc_uid()?;
    check_entry(data_dir, uid, true, 0o700, true, false)?;
    check_entry(db_path, uid, false, 0o600, db_required, false)?;
    for sc in db_sidecars(db_path) {
        check_entry(&sc, uid, false, 0o600, false, false)?;
    }
    Ok(())
}

pub(crate) fn tighten_db_and_sidecars_0600(db_path: &Path) -> Result<(), StoreError> {
    let uid = proc_uid()?;
    check_entry(db_path, uid, false, 0o600, false, true)?;
    if is_nmg1_seg(db_path)
        && let Some(dir) = db_path.parent()
    {
        for name in [NMG1_WAL_FILE, NMG1_BLOBS_FILE, NMG1_META_FILE] {
            check_entry(&dir.join(name), uid, false, 0o600, false, true)?;
        }
        return Ok(());
    }
    for sc in db_sidecars(db_path) {
        check_entry(&sc, uid, false, 0o600, false, true)?;
    }
    Ok(())
}
