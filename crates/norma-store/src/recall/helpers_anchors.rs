use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use norma_core::{Anchor, Atom};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_HAS_FILE_ANCHOR};

// INVARIANT: Bounded regular-file anchor probe cap (4 MiB per file, 256 unique paths per request).
const MAX_FILE_ANCHOR_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_ANCHOR_PROBES: usize = 256;

pub(super) fn resolve_anchor_path(path: &str, dir: &Path) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() || std::fs::symlink_metadata(p).is_ok() {
        p.to_path_buf()
    } else {
        dir.join(p)
    }
}

fn probe_single_file_anchor(path: &Path) -> Option<blake3::Hash> {
    let smeta = std::fs::symlink_metadata(path).ok()?;
    if smeta.file_type().is_symlink()
        || !smeta.file_type().is_file()
        || smeta.len() > MAX_FILE_ANCHOR_BYTES
    {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.file_type().is_file() || fmeta.len() > MAX_FILE_ANCHOR_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if smeta.dev() != fmeta.dev() || smeta.ino() != fmeta.ino() {
            return None;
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
                    return None;
                }
                if let Some(chunk) = buf.get(..n) {
                    hasher.update(chunk);
                }
            }
            Err(_) => return None,
        }
    }
    Some(hasher.finalize())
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
    dir: &Path,
    probes: &BTreeMap<PathBuf, Option<blake3::Hash>>,
) -> bool {
    atom.anchors.iter().any(|a| {
        let Anchor::FileDigest { path, blake3_hex } = a else {
            return false;
        };
        let exp = blake3_hex.strip_prefix("b3:").unwrap_or(blake3_hex);
        let resolved = resolve_anchor_path(path, dir);
        probes
            .get(&resolved)
            .and_then(Option::as_ref)
            .is_none_or(|h| h.to_hex().as_str() != exp)
    })
}

pub(super) fn collect_file_anchor_probes(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    data_dir: &Path,
) -> BTreeMap<PathBuf, Option<blake3::Hash>> {
    let mut paths = BTreeSet::new();
    for idx in 0..soa.len() {
        let f = soa.flag(idx);
        if (f & SOA_FLAG_HAS_FILE_ANCHOR) != 0
            && let Some(atom) = soa
                .atom_id_at(idx as DocId)
                .and_then(|aid| ep.get_atom(aid))
        {
            for anc in &atom.anchors {
                if let Anchor::FileDigest { path, .. } = anc {
                    paths.insert(resolve_anchor_path(path, data_dir));
                }
            }
        }
    }
    probe_file_anchors_batch(&paths)
}
