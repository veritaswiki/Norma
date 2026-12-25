use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use norma_core::{Anchor, Atom};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_HAS_FILE_ANCHOR};
use crate::error::StoreError;

// INVARIANT: Bounded regular-file anchor probe cap (4 MiB per file, 256 unique paths per request).
const MAX_FILE_ANCHOR_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_ANCHOR_PROBES: usize = 256;

pub(crate) fn validate_workspace_dir(workspace_dir: Option<&Path>) -> Result<(), StoreError> {
    let Some(dir) = workspace_dir else {
        return Ok(());
    };
    if dir.as_os_str().is_empty()
        || dir
            .to_str()
            .is_some_and(|s| s.trim().is_empty() || s.contains('\0'))
    {
        return Err(StoreError::InvalidInput(
            "workspace_dir must not be empty".to_string(),
        ));
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|_| {
        StoreError::InvalidInput(format!(
            "workspace directory does not exist or is not accessible: '{}'",
            dir.display()
        ))
    })?;
    if meta.file_type().is_symlink() {
        return Err(StoreError::InvalidInput(format!(
            "workspace directory must not be a symlink: '{}'",
            dir.display()
        )));
    }
    if !meta.is_dir() {
        return Err(StoreError::InvalidInput(format!(
            "workspace directory is not a directory: '{}'",
            dir.display()
        )));
    }
    Ok(())
}

pub(crate) fn resolve_safe_relative(base: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                has_normal = true;
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    return None;
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    has_normal.then_some(cur)
}

fn check_relative_cwd_no_symlink(rel: &Path) -> Option<PathBuf> {
    let mut cur = PathBuf::new();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                has_normal = true;
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    return None;
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    has_normal.then_some(rel.to_path_buf())
}

pub(crate) fn check_absolute_no_symlink(p: &Path) -> Option<PathBuf> {
    let mut cur = PathBuf::new();
    let mut has_normal = false;
    for comp in p.components() {
        match comp {
            Component::Prefix(pre) => cur.push(pre.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(part) => {
                has_normal = true;
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    return None;
                }
            }
        }
    }
    has_normal.then_some(cur)
}

pub(super) fn resolve_anchor_path(
    path: &str,
    workspace_dir: Option<&Path>,
    data_dir: &Path,
) -> Option<PathBuf> {
    if path.trim().is_empty() || path.contains('\0') {
        return None;
    }
    let p = Path::new(path);
    if p.is_absolute() {
        return check_absolute_no_symlink(p);
    }
    if let Some(ws) = workspace_dir {
        return resolve_safe_relative(ws, p);
    }
    if std::fs::symlink_metadata(p).is_ok() {
        check_relative_cwd_no_symlink(p)
    } else {
        resolve_safe_relative(data_dir, p)
    }
}

pub(crate) fn hash_regular_file_checked(path: &Path) -> Result<blake3::Hash, String> {
    let smeta = std::fs::symlink_metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    if smeta.file_type().is_symlink() {
        return Err("path is a symlink".to_string());
    }
    if !smeta.file_type().is_file() {
        return Err("path is not a regular file".to_string());
    }
    if smeta.len() > MAX_FILE_ANCHOR_BYTES {
        return Err(format!("file exceeds {MAX_FILE_ANCHOR_BYTES} byte cap"));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let fmeta = file.metadata().map_err(|e| format!("fstat failed: {e}"))?;
    if !fmeta.file_type().is_file() {
        return Err("opened path is not a regular file".to_string());
    }
    if fmeta.len() > MAX_FILE_ANCHOR_BYTES {
        return Err(format!("file exceeds {MAX_FILE_ANCHOR_BYTES} byte cap"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if smeta.dev() != fmeta.dev() || smeta.ino() != fmeta.ino() {
            return Err("file changed concurrently during anchor hash (TOCTOU)".to_string());
        }
    }
    let mut limited = file.take(MAX_FILE_ANCHOR_BYTES.saturating_add(1));
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        match limited.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if total > MAX_FILE_ANCHOR_BYTES {
                    return Err(format!("file exceeds {MAX_FILE_ANCHOR_BYTES} byte cap"));
                }
                if let Some(chunk) = buf.get(..n) {
                    hasher.update(chunk);
                }
            }
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    Ok(hasher.finalize())
}

pub fn resolve_and_hash_file_anchor(
    anchor_path: &str,
    workspace_dir: Option<&Path>,
) -> Result<String, StoreError> {
    let trimmed = anchor_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(StoreError::InvalidInput(
            "anchor_file must not be empty".to_string(),
        ));
    }
    validate_workspace_dir(workspace_dir)?;
    let p = Path::new(trimmed);
    let resolved = if p.is_absolute() {
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(StoreError::InvalidInput(format!(
                "anchor_file must not contain parent-dir traversal ('..'): '{trimmed}'"
            )));
        }
        check_absolute_no_symlink(p).ok_or_else(|| {
            StoreError::InvalidInput(format!("anchor_file '{trimmed}' traverses a symlink"))
        })?
    } else {
        let owned_cwd;
        let base = match workspace_dir {
            Some(ws) => ws,
            None => {
                owned_cwd = std::env::current_dir()?;
                owned_cwd.as_path()
            }
        };
        resolve_safe_relative(base, p).ok_or_else(|| {
            StoreError::InvalidInput(format!(
                "anchor_file '{trimmed}' escapes workspace or traverses a symlink"
            ))
        })?
    };
    let digest = hash_regular_file_checked(&resolved).map_err(|reason| {
        StoreError::InvalidInput(format!(
            "failed to hash anchor_file '{}' (resolved '{}'): {reason}",
            trimmed,
            resolved.display()
        ))
    })?;
    Ok(digest.to_hex().to_string())
}

pub fn validate_file_anchor_path_and_digest(
    anchor_path: &str,
    anchor_digest: &str,
    workspace_dir: Option<&Path>,
) -> Result<(), StoreError> {
    let trimmed = anchor_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(StoreError::InvalidInput(
            "anchor_file must not be empty or contain NUL bytes".to_string(),
        ));
    }
    let trimmed_digest = anchor_digest.trim();
    let raw_hex = trimmed_digest.strip_prefix("b3:").unwrap_or(trimmed_digest);
    if raw_hex.len() != 64 || !raw_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StoreError::InvalidInput(
            "anchor_digest must be a 64-character hex BLAKE3 digest".to_string(),
        ));
    }
    validate_workspace_dir(workspace_dir)?;
    let p = Path::new(trimmed);
    if p.is_absolute() {
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(StoreError::InvalidInput(format!(
                "anchor_file must not contain parent-dir traversal ('..'): '{trimmed}'"
            )));
        }
        if check_absolute_no_symlink(p).is_none() {
            return Err(StoreError::InvalidInput(format!(
                "anchor_file '{trimmed}' traverses a symlink"
            )));
        }
    } else if let Some(ws) = workspace_dir {
        if resolve_safe_relative(ws, p).is_none() {
            return Err(StoreError::InvalidInput(format!(
                "anchor_file '{trimmed}' escapes workspace or traverses a symlink"
            )));
        }
    } else if check_relative_cwd_no_symlink(p).is_none() {
        return Err(StoreError::InvalidInput(format!(
            "anchor_file '{trimmed}' must not contain parent-dir traversal ('..') or traverse a symlink"
        )));
    }
    Ok(())
}

fn probe_single_file_anchor(path: &Path) -> Option<blake3::Hash> {
    hash_regular_file_checked(path).ok()
}

pub(super) fn probe_file_anchors_batch(
    paths: &BTreeSet<PathBuf>,
) -> BTreeMap<PathBuf, Option<blake3::Hash>> {
    let mut out = BTreeMap::new();
    for path in paths.iter().take(MAX_FILE_ANCHOR_PROBES) {
        out.insert(path.clone(), probe_single_file_anchor(path));
    }
    out
}

pub(super) fn atom_files_drifted_from_batch(
    atom: &Atom,
    workspace_dir: Option<&Path>,
    data_dir: &Path,
    probes: &BTreeMap<PathBuf, Option<blake3::Hash>>,
) -> bool {
    atom.anchors.iter().any(|a| {
        let Anchor::FileDigest { path, blake3_hex } = a else {
            return false;
        };
        let exp = blake3_hex.strip_prefix("b3:").unwrap_or(blake3_hex);
        let Some(resolved) = resolve_anchor_path(path, workspace_dir, data_dir) else {
            return true;
        };
        probes
            .get(&resolved)
            .and_then(Option::as_ref)
            .is_none_or(|h| h.to_hex().as_str() != exp)
    })
}

pub(super) fn collect_file_anchor_paths(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    workspace_dir: Option<&Path>,
    data_dir: &Path,
) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    for idx in 0..soa.len() {
        let f = soa.flag(idx);
        if (f & SOA_FLAG_HAS_FILE_ANCHOR) != 0
            && let Some(atom) = soa
                .atom_id_at(idx as DocId)
                .and_then(|aid| ep.get_atom(aid))
        {
            for anc in &atom.anchors {
                if let Anchor::FileDigest { path, .. } = anc
                    && let Some(resolved) = resolve_anchor_path(path, workspace_dir, data_dir)
                {
                    paths.insert(resolved);
                }
            }
        }
    }
    paths
}

pub(super) fn collect_file_anchor_probes(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    workspace_dir: Option<&Path>,
    data_dir: &Path,
) -> BTreeMap<PathBuf, Option<blake3::Hash>> {
    let paths = collect_file_anchor_paths(soa, ep, workspace_dir, data_dir);
    probe_file_anchors_batch(&paths)
}
