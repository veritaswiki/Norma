use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fs_perm::DIR_MODE_0700;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub struct TempDirGuard {
    path: PathBuf,
    keep: bool,
}

impl TempDirGuard {
    pub fn new(prefix: &str) -> io::Result<Self> {
        Self::new_in(&std::env::temp_dir(), prefix)
    }

    pub fn new_in(base: &Path, prefix: &str) -> io::Result<Self> {
        let clean_prefix: String = prefix
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        for _ in 0..64 {
            let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = if clean_prefix.is_empty() {
                format!("norma-{pid}-{nanos}-{seq}")
            } else {
                format!("{clean_prefix}-{pid}-{nanos}-{seq}")
            };
            let candidate = base.join(name);
            let create_res = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    fs::DirBuilder::new().mode(DIR_MODE_0700).create(&candidate)
                }
                #[cfg(not(unix))]
                {
                    fs::DirBuilder::new().create(&candidate)
                }
            };
            match create_res {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(&candidate, fs::Permissions::from_mode(DIR_MODE_0700))?;
                    }
                    return Ok(Self {
                        path: candidate,
                        keep: false,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exhausted unique temp dir attempts",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn into_path(mut self) -> PathBuf {
        self.keep = true;
        self.path.clone()
    }
}

impl AsRef<Path> for TempDirGuard {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempdir_guard_creates_0700_and_cleans_on_drop() -> io::Result<()> {
        let dir_path;
        {
            let guard = TempDirGuard::new("norma-test")?;
            dir_path = guard.path().to_path_buf();
            assert!(dir_path.is_dir());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&dir_path)?.permissions().mode() & 0o777;
                assert_eq!(mode, DIR_MODE_0700);
            }
            fs::write(dir_path.join("probe.txt"), b"ok")?;
        }
        assert!(!dir_path.exists());
        Ok(())
    }

    #[test]
    fn tempdir_guard_into_path_preserves_dir() -> io::Result<()> {
        let guard = TempDirGuard::new("norma-keep")?;
        let kept = guard.into_path();
        assert!(kept.is_dir());
        fs::remove_dir_all(&kept)?;
        Ok(())
    }
}
