use std::fs;
use std::path::{Path, PathBuf};

use norma_core::{LifecycleState, format_atom_clause};
use norma_store::config::{
    NMG1_AUX_FILE, NMG1_BLOBS_FILE, NMG1_META_FILE, NMG1_SEGMENT_FILE, NMG1_WAL_FILE,
};
use norma_store::{NormaStore, ensure_file_0600};

pub(super) use super::db_stream::stream_corpus_samples_readonly;
use super::types::InspectedAtom;

pub(super) fn resolve_db_arg(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    if path.is_dir() {
        let seg = path.join(NMG1_SEGMENT_FILE);
        if seg.is_file() {
            return Ok((path.to_path_buf(), seg));
        }
        let wal = path.join(NMG1_WAL_FILE);
        if wal.is_file() {
            return Ok((path.to_path_buf(), seg));
        }
        return Err(format!(
            "--db directory '{}' does not contain {NMG1_SEGMENT_FILE}",
            path.display()
        ));
    }
    if path.is_file() {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        return Ok((dir, path.to_path_buf()));
    }
    Err(format!("--db path '{}' does not exist", path.display()))
}

fn sync_optional_sidecar(src: &Path, dst: &Path, label: &str) -> Result<(), String> {
    if src.is_file() {
        fs::copy(src, dst).map_err(|e| format!("failed to copy {label} sidecar: {e}"))?;
        ensure_file_0600(dst).map_err(|e| format!("chmod 0600 cloned {label}: {e}"))?;
    } else if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    Ok(())
}

pub(super) fn clone_db_readonly_to_workdir(
    source_db: &Path,
    dest_dir: &Path,
) -> Result<(), String> {
    let source_dir = if source_db.is_dir() {
        source_db.to_path_buf()
    } else {
        source_db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    let dest_seg = dest_dir.join(NMG1_SEGMENT_FILE);
    if source_db.is_file() {
        fs::copy(source_db, &dest_seg).map_err(|e| {
            format!(
                "failed to copy source db '{}' to '{}': {e}",
                source_db.display(),
                dest_seg.display()
            )
        })?;
        ensure_file_0600(&dest_seg).map_err(|e| format!("chmod 0600 cloned db: {e}"))?;
    } else {
        sync_optional_sidecar(
            &source_dir.join(NMG1_SEGMENT_FILE),
            &dest_seg,
            NMG1_SEGMENT_FILE,
        )?;
    }
    for name in [
        NMG1_WAL_FILE,
        NMG1_BLOBS_FILE,
        NMG1_META_FILE,
        NMG1_AUX_FILE,
    ] {
        sync_optional_sidecar(&source_dir.join(name), &dest_dir.join(name), name)?;
    }
    Ok(())
}

pub(super) fn open_store_readonly_from_path(db_path: &Path) -> Result<NormaStore, String> {
    let (dir, _) = resolve_db_arg(db_path)?;
    NormaStore::open_readonly_dir(&dir)
        .map_err(|e| format!("open readonly NMG1 store '{}': {e}", dir.display()))
}

pub fn inspect_active_atoms_readonly(db_path: &Path) -> Result<Vec<InspectedAtom>, String> {
    let store = open_store_readonly_from_path(db_path)?;
    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces summary: {e}"))?;
    let mut out = Vec::new();
    for sp in spaces {
        let atoms = store
            .list_all_atoms_in_space(&sp.space_id)
            .map_err(|e| format!("list atoms in space '{}': {e}", sp.space_id))?;
        for atom in atoms {
            if atom.status != LifecycleState::Active {
                continue;
            }
            let clause = format_atom_clause(&atom);
            out.push(InspectedAtom {
                atom_id: atom.atom_id,
                space_id: atom.space_id,
                scope: atom.scope,
                kind: atom.kind,
                clause,
                status: atom.status.as_str().to_owned(),
                tier: atom.tier.as_str().to_owned(),
                token_len: u32::from(atom.token_len),
                deref_blobs: atom.deref_blobs,
            });
        }
    }
    Ok(out)
}

pub(super) fn count_blobs_readonly(db_path: &Path) -> Result<usize, String> {
    let store = open_store_readonly_from_path(db_path)?;
    Ok(store.blob_count())
}
