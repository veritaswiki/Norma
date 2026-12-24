use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{EngineError, EngineResult};

pub const DIR_MODE_0700: u32 = 0o700;
pub const FILE_MODE_0600: u32 = 0o600;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn ensure_dir_0700(path: &Path) -> EngineResult<()> {
    if path.exists() {
        let meta = fs::metadata(path)?;
        if !meta.is_dir() {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "expected directory path").into(),
            );
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(DIR_MODE_0700)
                .create(path)?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(path)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(DIR_MODE_0700))?;
    }
    Ok(())
}

pub fn ensure_file_0600(path: &Path) -> EngineResult<()> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected regular file").into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(FILE_MODE_0600))?;
    }
    Ok(())
}

pub fn check_permissions(path: &Path) -> EngineResult<()> {
    let meta = fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if meta.is_dir() {
            if mode != DIR_MODE_0700 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("directory mode {mode:04o} != 0700"),
                )
                .into());
            }
            return Ok(());
        }
        if meta.is_file() {
            if mode != FILE_MODE_0600 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("file mode {mode:04o} != 0600"),
                )
                .into());
            }
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported file type").into())
    }
    #[cfg(not(unix))]
    {
        if meta.is_dir() || meta.is_file() {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported file type").into())
        }
    }
}

pub fn open_rw_file_0600(path: &Path) -> EngineResult<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        ensure_dir_0700(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(FILE_MODE_0600);
    }
    let file = opts.open(path)?;
    ensure_file_0600(path)?;
    Ok(file)
}

pub fn sync_parent_dir(path: &Path) -> EngineResult<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let dir_path = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    #[cfg(unix)]
    {
        let dir = File::open(dir_path)?;
        dir.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir_path;
    }
    Ok(())
}

pub fn atomic_write_0600(path: &Path, data: &[u8]) -> EngineResult<()> {
    atomic_write_0600_opts(path, data, true)
}

pub fn atomic_write_0600_opts(path: &Path, data: &[u8], sync: bool) -> EngineResult<()> {
    atomic_write_file_0600_opts(path, sync, |file| {
        file.write_all(data)?;
        Ok(())
    })
}

pub fn atomic_write_file_0600_opts<F, T>(path: &Path, sync: bool, write_fn: F) -> EngineResult<T>
where
    F: FnOnce(&mut File) -> EngineResult<T>,
{
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        ensure_dir_0700(parent)?;
    }
    let tmp_path = unique_temp_sibling(path)?;
    let write_res = (|| -> EngineResult<T> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(FILE_MODE_0600);
        }
        let mut file = opts.open(&tmp_path)?;
        let out = write_fn(&mut file)?;
        if sync {
            file.sync_all()?;
        }
        drop(file);
        ensure_file_0600(&tmp_path)?;
        fs::rename(&tmp_path, path)?;
        if sync {
            sync_parent_dir(path)?;
        }
        Ok(out)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn unique_temp_sibling(path: &Path) -> EngineResult<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid target file path"))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!(".{file_name}.{pid}.{seq}.tmp");
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if parent.as_os_str().is_empty() {
        Ok(PathBuf::from(tmp_name))
    } else {
        Ok(parent.join(tmp_name))
    }
}

#[cfg(unix)]
pub fn pread_exact(file: &File, mut buf: &mut [u8], mut offset: u64) -> EngineResult<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        match file.read_at(buf, offset) {
            Ok(0) => {
                return Err(EngineError::TruncatedInput {
                    expected: buf.len(),
                    actual: 0,
                });
            }
            Ok(n) => {
                let delta =
                    u64::try_from(n).map_err(|_| EngineError::CapacityOverflow("pread offset"))?;
                offset = offset
                    .checked_add(delta)
                    .ok_or(EngineError::CapacityOverflow("pread offset"))?;
                buf = buf
                    .get_mut(n..)
                    .ok_or(EngineError::CapacityOverflow("pread slice"))?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn pread_exact(file: &File, buf: &mut [u8], offset: u64) -> EngineResult<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.read_exact(buf)?;
    Ok(())
}
