use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use norma_core::{AtomKind, GuardPolarity, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, CompileRequest, NormaStore, StoreConfig, TempDirGuard};

fn collect_file_fingerprints(root: &Path) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                out.insert(rel, (meta.len(), meta.modified().ok()));
            }
        }
    }
    out
}

#[test]
fn readonly_open_and_compile_leave_wal_epoch_and_file_mtimes_unchanged() {
    let dir = TempDirGuard::new("readonly_zero_mut").expect("tempdir");

    // Seed a guard with hard_pin (so compile produces a non-empty FROZEN_PREFIX with a new prefix_hash
    // that has NOT yet been synced to AuxSpacePrefix on disk!).
    {
        let writer = NormaStore::open(StoreConfig::new(dir.path())).expect("open rw");
        let mut req = AssertRequest::new(
            "guard_space",
            ScopeKey::global(),
            AtomKind::Guard {
                target: "deploy".into(),
                polarity: GuardPolarity::Forbid,
                rule: "never push directly to main".into(),
                redirect: Some("open a pull request".into()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        req.evidence_ref = "policy:v1".into();
        writer.assert_atom(req).expect("assert guard");
    }

    // Brief sleep so any accidental file write would produce a strictly newer mtime.
    std::thread::sleep(Duration::from_millis(25));

    let before_files = collect_file_fingerprints(dir.path());
    let ro = NormaStore::open_readonly_dir(dir.path()).expect("open readonly");
    let before_wal = ro.wal_bytes();
    let before_epoch = ro.xproc_epoch();

    let mut creq = CompileRequest::new("guard_space");
    creq.query = "deploy main".into();
    let compiled = ro.compile(creq).expect("readonly compile");
    assert!(
        compiled
            .prefix_block
            .contains("never push directly to main"),
        "expected hard_pin guard in FROZEN_PREFIX, got: {}",
        compiled.prefix_block
    );
    assert!(!compiled.prefix_hash.is_empty());

    let after_wal = ro.wal_bytes();
    let after_epoch = ro.xproc_epoch();
    drop(ro);

    let after_files = collect_file_fingerprints(dir.path());
    assert_eq!(
        before_wal, after_wal,
        "readonly compile must not change wal_bytes()"
    );
    assert_eq!(
        before_epoch, after_epoch,
        "readonly compile must not bump xproc epoch"
    );
    assert_eq!(
        before_files, after_files,
        "readonly open/compile/drop must not create, modify, or touch store file mtimes"
    );
}

#[test]
fn readonly_open_on_empty_dir_creates_no_files() {
    let dir = TempDirGuard::new("readonly_empty_dir").expect("tempdir");
    assert!(collect_file_fingerprints(dir.path()).is_empty());

    let ro = NormaStore::open_readonly_dir(dir.path()).expect("open readonly on empty dir");
    let creq = CompileRequest::new("default");
    let compiled = ro.compile(creq).expect("compile empty");
    assert!(compiled.prefix_block.is_empty());
    let doc = ro.doctor().expect("doctor on empty readonly dir");
    assert!(doc.healthy, "empty 0700 dir should be healthy: {doc:?}");
    drop(ro);

    assert!(
        collect_file_fingerprints(dir.path()).is_empty(),
        "readonly open/compile/doctor on empty dir must create zero files"
    );
}

#[test]
fn readonly_observes_writer_updates_after_empty_open_and_with_readonly_lockfile() {
    // Part A: Read-only open on an empty dir lazily attaches nmg1.lock once a writer initializes it.
    {
        let dir = TempDirGuard::new("readonly_lazy_attach").expect("tempdir");
        let ro = NormaStore::open_readonly_dir(dir.path()).expect("open readonly empty");
        assert!(
            ro.compile(CompileRequest::new("lazy_sp"))
                .expect("empty compile")
                .prefix_block
                .is_empty()
        );
        assert!(collect_file_fingerprints(dir.path()).is_empty());

        let writer = NormaStore::open(StoreConfig::new(dir.path())).expect("open writer");
        let mut g1 = AssertRequest::new(
            "lazy_sp",
            ScopeKey::global(),
            AtomKind::Guard {
                target: "release".into(),
                polarity: GuardPolarity::Forbid,
                rule: "lazy guard v1".into(),
                redirect: Some("follow release checklist".into()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        g1.evidence_ref = "lazy:v1".into();
        let r1 = writer.assert_atom(g1).expect("assert v1");

        let c1 = ro
            .compile(CompileRequest::new("lazy_sp"))
            .expect("ro compile after v1");
        assert!(
            c1.prefix_block.contains("lazy guard v1"),
            "readonly handle must lazily attach nmg1.lock and see v1: {}",
            c1.prefix_block
        );

        let mut g2 = AssertRequest::new(
            "lazy_sp",
            ScopeKey::global(),
            AtomKind::Guard {
                target: "release".into(),
                polarity: GuardPolarity::Forbid,
                rule: "lazy guard v2".into(),
                redirect: Some("follow release checklist".into()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        g2.supersedes_id = Some(r1.atom.atom_id);
        g2.evidence_ref = "lazy:v2".into();
        writer.assert_atom(g2).expect("assert v2");

        let c2 = ro
            .compile(CompileRequest::new("lazy_sp"))
            .expect("ro compile after v2");
        assert!(
            c2.prefix_block.contains("lazy guard v2") && !c2.prefix_block.contains("lazy guard v1"),
            "attached readonly handle must observe subsequent v2 update: {}",
            c2.prefix_block
        );
    }

    // Part B: Read-only open observes writer updates even when nmg1.lock is chmod 0400 (non-writable).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDirGuard::new("readonly_0400_lock").expect("tempdir");
        let writer = NormaStore::open(StoreConfig::new(dir.path())).expect("open writer");
        let mut g1 = AssertRequest::new(
            "ro_lock_sp",
            ScopeKey::global(),
            AtomKind::Guard {
                target: "deploy".into(),
                polarity: GuardPolarity::Forbid,
                rule: "lock0400 guard v1".into(),
                redirect: Some("follow release checklist".into()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        g1.evidence_ref = "ro:v1".into();
        let r1 = writer.assert_atom(g1).expect("assert v1");

        let lock_path = dir.path().join("nmg1.lock");
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o400)).expect("chmod 0400");

        let ro = NormaStore::open_readonly_dir(dir.path()).expect("open readonly with 0400 lock");
        let c1 = ro
            .compile(CompileRequest::new("ro_lock_sp"))
            .expect("ro compile v1");
        assert!(c1.prefix_block.contains("lock0400 guard v1"));

        let mut g2 = AssertRequest::new(
            "ro_lock_sp",
            ScopeKey::global(),
            AtomKind::Guard {
                target: "deploy".into(),
                polarity: GuardPolarity::Forbid,
                rule: "lock0400 guard v2".into(),
                redirect: Some("follow release checklist".into()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        g2.supersedes_id = Some(r1.atom.atom_id);
        g2.evidence_ref = "ro:v2".into();
        writer.assert_atom(g2).expect("assert v2");

        let c2 = ro
            .compile(CompileRequest::new("ro_lock_sp"))
            .expect("ro compile v2");
        assert!(
            c2.prefix_block.contains("lock0400 guard v2")
                && !c2.prefix_block.contains("lock0400 guard v1"),
            "readonly handle on 0400 nmg1.lock must observe writer update via PROT_READ MAP_SHARED: {}",
            c2.prefix_block
        );

        let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(unix)]
#[test]
fn doctor_enforces_data_dir_symlink_and_mode_checks_when_segment_absent() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let real_dir = TempDirGuard::new("doctor_no_seg_real").expect("tempdir");
    let link_parent = TempDirGuard::new("doctor_no_seg_link").expect("tempdir");
    let link_dir = link_parent.path().join("symlink_data_dir");
    symlink(real_dir.path(), &link_dir).expect("symlink data_dir");

    let ro_sym = NormaStore::open_readonly_dir(&link_dir).expect("open readonly symlink dir");
    let doc_sym = ro_sym
        .doctor()
        .expect("doctor on symlink dir without nmg1.seg");
    assert!(
        !doc_sym.permissions_ok && !doc_sym.healthy,
        "doctor must reject symlink data_dir even when nmg1.seg is absent: {doc_sym:?}"
    );

    fs::set_permissions(real_dir.path(), fs::Permissions::from_mode(0o755)).expect("chmod 0755");
    let ro_perm = NormaStore::open_readonly_dir(real_dir.path()).expect("open readonly 0755 dir");
    let doc_perm = ro_perm
        .doctor()
        .expect("doctor on 0755 dir without nmg1.seg");
    assert!(
        !doc_perm.permissions_ok && !doc_perm.healthy,
        "doctor must reject 0755 data_dir even when nmg1.seg is absent: {doc_perm:?}"
    );
    let _ = fs::set_permissions(real_dir.path(), fs::Permissions::from_mode(0o700));
}
