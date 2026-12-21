use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;

use norma_store::{TempDirGuard, ensure_dir_0700};

pub struct TempWorkDir {
    inner: TempDirGuard,
}

impl TempWorkDir {
    pub fn new(prefix: &str) -> Result<Self, String> {
        let dir = TempDirGuard::new(&format!("norma-eval-{prefix}"))
            .map_err(|e| format!("failed to create tempdir: {e}"))?;
        ensure_dir_0700(dir.path())
            .map_err(|e| format!("failed to harden tempdir to 0700: {e}"))?;
        Ok(Self { inner: dir })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        self.inner.path()
    }
}

pub struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    #[must_use]
    pub const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    pub fn child_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    pub fn sigkill_and_wait(&mut self) -> Result<std::process::ExitStatus, String> {
        let Some(mut child) = self.child.take() else {
            return Err("child already consumed".to_string());
        };
        let _ = child.kill();
        child
            .wait()
            .map_err(|e| format!("failed to wait on killed child: {e}"))
    }

    pub fn wait(mut self) -> Result<std::process::ExitStatus, String> {
        let Some(mut child) = self.child.take() else {
            return Err("child already consumed".to_string());
        };
        child
            .wait()
            .map_err(|e| format!("failed to wait on child: {e}"))
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn locate_norma_binary() -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("NORMA_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Ok(p);
        }
    }

    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        let td = PathBuf::from(target_dir);
        for profile in ["release", "debug"] {
            let cand = td.join(profile).join("norma");
            if cand.is_file() {
                return Ok(fs::canonicalize(&cand).unwrap_or(cand));
            }
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_release = manifest_dir.join("../../target/release/norma");
    if workspace_release.is_file() {
        return Ok(fs::canonicalize(&workspace_release).unwrap_or(workspace_release));
    }

    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..5 {
            let Some(dir) = cur else {
                break;
            };
            let cand = dir.join("norma");
            if cand.is_file() {
                return Ok(fs::canonicalize(&cand).unwrap_or(cand));
            }
            cur = dir.parent();
        }
    }

    let workspace_debug = manifest_dir.join("../../target/debug/norma");
    if workspace_debug.is_file() {
        return Ok(fs::canonicalize(&workspace_debug).unwrap_or(workspace_debug));
    }

    Err(format!(
        "compiled norma binary not found (expected {} — run `cargo build --release -p norma-cli`)",
        workspace_release.display()
    ))
}

#[must_use]
pub fn read_vm_rss_kib() -> Option<u64> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let num = rest.split_whitespace().next()?;
            return num.parse::<u64>().ok();
        }
    }
    None
}
