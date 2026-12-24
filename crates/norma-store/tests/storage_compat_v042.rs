use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use norma_core::{
    AtomKind, AtomValue, Cardinality, EpistemicTier, GuardPolarity, LifecycleState, ScopeKey,
    WitnessKind,
};
use norma_engine::{EngineError, GLOBAL_SEQ_FILE_NAME};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::config::{NMG1_META_FILE, NMG1_SEGMENT_FILE};
use norma_store::{
    AssertRequest, CompileRequest, DurabilityMode, NormaStore, RecallRequest, StatusRequest,
    StoreConfig, StoreError, TempDirGuard, ensure_dir_0700, ensure_file_0600,
};

const FIXTURE_VERSION_TAG: &str = "v0.4.2";
const SPACE_ID: &str = "compat-v042";
const FIXED_BASE_MS: i64 = 1_750_000_000_000;
const HARD_PIN_RULE: &str = "never bind plaintext HTTP on external interface";
const HARD_PIN_REDIRECT: &str = "require loopback TLS termination";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("v0.4.2-snapshot")
}

fn copy_fixture_to_tempdir(label: &str) -> TempDirGuard {
    let src = fixture_dir();
    assert!(
        src.join(NMG1_SEGMENT_FILE).is_file(),
        "missing frozen {FIXTURE_VERSION_TAG} snapshot fixture at {}",
        src.display()
    );
    let dst = TempDirGuard::new(label).expect("create temp dir for snapshot copy");
    ensure_dir_0700(dst.path()).expect("chmod 0700 temp dir");

    for file in [NMG1_SEGMENT_FILE, NMG1_META_FILE] {
        let from = src.join(file);
        if from.is_file() {
            let to = dst.path().join(file);
            fs::copy(&from, &to).expect("copy top-level snapshot file");
            ensure_file_0600(&to).expect("chmod 0600 copied snapshot file");
        }
    }

    let src_spaces = src.join("spaces");
    if src_spaces.is_dir() {
        let dst_spaces = dst.path().join("spaces");
        ensure_dir_0700(&dst_spaces).expect("create spaces dir 0700");
        for entry in fs::read_dir(&src_spaces).expect("read fixture spaces dir") {
            let entry = entry.expect("read spaces dir entry");
            let path = entry.path();
            if path.is_file() {
                let to = dst_spaces.join(entry.file_name());
                fs::copy(&path, &to).expect("copy space snapshot file");
                ensure_file_0600(&to).expect("chmod 0600 space snapshot file");
            }
        }
    }
    dst
}

fn hash_snapshot_files(dir: &Path) -> BTreeMap<String, String> {
    let mut hashes = BTreeMap::new();
    for file in [NMG1_SEGMENT_FILE, NMG1_META_FILE] {
        let p = dir.join(file);
        if p.is_file() {
            let bytes = fs::read(&p).expect("read snapshot file for hash");
            hashes.insert(file.to_string(), blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let spaces_dir = dir.join("spaces");
    if spaces_dir.is_dir() {
        for entry in fs::read_dir(&spaces_dir).expect("read spaces dir for hash") {
            let entry = entry.expect("spaces dir entry");
            let p = entry.path();
            if p.is_file() {
                let rel = format!("spaces/{}", entry.file_name().to_string_lossy());
                let bytes = fs::read(&p).expect("read space file for hash");
                hashes.insert(rel, blake3::hash(&bytes).to_hex().to_string());
            }
        }
    }
    hashes
}

fn assert_v042_snapshot_contents(store: &NormaStore) {
    let atoms = store
        .list_all_atoms_in_space(SPACE_ID)
        .expect("list all atoms in compat-v042");
    assert_eq!(
        atoms.len(),
        4,
        "expected 4 synthetic atoms in v0.4.2 fixture"
    );

    let mut id_9090 = None;
    let mut cg_9090 = None;
    let mut cg_7070 = None;
    let mut saw_8080_superseded = false;
    let mut saw_hard_pin_guard = false;

    for atom in &atoms {
        match &atom.kind {
            AtomKind::State {
                subject,
                slot,
                value: AtomValue::Literal(val),
                ..
            } if subject == "svc:api" && slot == "port" => match val.as_str() {
                "8080" => {
                    assert_eq!(atom.status, LifecycleState::Superseded);
                    assert!(atom.superseded_by.is_some());
                    saw_8080_superseded = true;
                }
                "9090" => {
                    assert_eq!(atom.status, LifecycleState::Contested);
                    assert!(atom.conflict_group.is_some());
                    id_9090 = Some(atom.atom_id.clone());
                    cg_9090 = atom.conflict_group.clone();
                }
                "7070" => {
                    assert_eq!(atom.status, LifecycleState::Contested);
                    assert!(atom.conflict_group.is_some());
                    cg_7070 = atom.conflict_group.clone();
                }
                other => panic!("unexpected svc:api.port value: {other}"),
            },
            AtomKind::Guard {
                target,
                polarity,
                rule,
                redirect,
                hard_pin,
            } => {
                assert_eq!(target, "svc:api");
                assert_eq!(*polarity, GuardPolarity::Forbid);
                assert_eq!(rule, HARD_PIN_RULE);
                assert_eq!(redirect.as_deref(), Some(HARD_PIN_REDIRECT));
                assert!(*hard_pin);
                assert_eq!(atom.status, LifecycleState::Active);
                assert_eq!(atom.tier, EpistemicTier::E3Axiom);
                assert!(atom.is_hard_pin());
                saw_hard_pin_guard = true;
            }
            other => panic!("unexpected atom kind in v0.4.2 fixture: {other:?}"),
        }
    }

    assert!(saw_8080_superseded, "8080 superseded fact missing");
    assert!(saw_hard_pin_guard, "pinned hard constraint missing");
    assert!(id_9090.is_some(), "9090 atom missing");
    assert!(cg_9090.is_some(), "9090 conflict_group missing");
    assert_eq!(cg_9090, cg_7070, "9090 and 7070 must share conflict_group");

    let atom_8080 = atoms
        .iter()
        .find(|a| matches!(&a.kind, AtomKind::State { value: AtomValue::Literal(v), .. } if v == "8080"))
        .expect("locate 8080 atom");
    assert_eq!(
        atom_8080.superseded_by.as_deref(),
        id_9090.as_deref(),
        "8080 must point superseded_by -> 9090"
    );

    let status = store
        .status(StatusRequest {
            space_id: Some(SPACE_ID.to_string()),
            list_contested: true,
            limit: 16,
            ..StatusRequest::default()
        })
        .expect("status compat-v042");
    assert_eq!(status.total_atoms, 4);
    assert_eq!(status.contested_atoms.len(), 2);

    let mut recall_req = RecallRequest::new(SPACE_ID, "svc:api port");
    recall_req.limit = 16;
    recall_req.now_ms = Some(FIXED_BASE_MS + 10_000);
    let recall = store.recall(&recall_req).expect("recall svc:api port");
    assert!(
        recall.hits.iter().any(|h| h.clause.contains("9090")),
        "recall must return 9090; hits={:?}",
        recall.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );
    assert!(
        recall.hits.iter().any(|h| h.clause.contains("7070")),
        "recall must return 7070; hits={:?}",
        recall.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );
    assert!(
        recall.hits.iter().all(|h| !h.clause.contains("8080")),
        "recall must not resurrect superseded 8080"
    );

    let mut compile_req = CompileRequest::new(SPACE_ID);
    compile_req.query = "svc:api port".to_string();
    compile_req.active_symbols = vec!["svc:api".to_string()];
    compile_req.budget_tokens = 1_500;
    compile_req.now_ms = Some(FIXED_BASE_MS + 10_000);
    let compiled = store.compile(compile_req).expect("compile svc:api port");
    assert!(
        compiled.full_text.contains("!CONFLICT"),
        "compiled context must emit !CONFLICT:\n{}",
        compiled.full_text
    );
    assert!(
        compiled.full_text.contains("\"9090\"") && compiled.full_text.contains("\"7070\""),
        "compiled conflict must include 9090 and 7070:\n{}",
        compiled.full_text
    );
    assert!(
        compiled.full_text.contains("PROBE_REQUIRED"),
        "compiled conflict must require probe:\n{}",
        compiled.full_text
    );
    assert!(
        !compiled.full_text.contains("\"8080\""),
        "compiled context must not resurrect superseded 8080:\n{}",
        compiled.full_text
    );
    assert!(
        compiled.prefix_block.contains(HARD_PIN_RULE)
            && compiled.prefix_block.contains(HARD_PIN_REDIRECT),
        "pinned hard constraint must stay in [FROZEN_PREFIX]:\n{}",
        compiled.prefix_block
    );
}

#[test]
#[ignore = "manual fixture generator for freezing the v0.4.2 synthetic snapshot"]
fn regenerate_v042_snapshot_fixture() {
    let build_dir = TempDirGuard::new("gen-v042-snapshot").expect("create generator tempdir");
    {
        let store = NormaStore::open(
            StoreConfig::new(build_dir.path())
                .with_durability(DurabilityMode::Normal)
                .with_read_pool_size(1),
        )
        .expect("open generator store");

        let mut req_8080 = AssertRequest::new(
            SPACE_ID,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:api".to_string(),
                slot: "port".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("8080".to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        req_8080.session_id = "compat-v042-s1".to_string();
        req_8080.evidence_ref = "compat:v042:port:8080".to_string();
        req_8080.now_ms = Some(FIXED_BASE_MS + 1);
        let resp_8080 = store.assert_atom(req_8080).expect("assert 8080");

        let mut req_9090 = AssertRequest::new(
            SPACE_ID,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:api".to_string(),
                slot: "port".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("9090".to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        req_9090.session_id = "compat-v042-s2".to_string();
        req_9090.evidence_ref = "compat:v042:port:9090".to_string();
        req_9090.supersedes_id = Some(resp_8080.atom.atom_id.clone());
        req_9090.now_ms = Some(FIXED_BASE_MS + 2);
        let resp_9090 = store.assert_atom(req_9090).expect("assert 9090");
        assert!(resp_9090.superseded_ids.contains(&resp_8080.atom.atom_id));

        let mut req_7070 = AssertRequest::new(
            SPACE_ID,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:api".to_string(),
                slot: "port".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("7070".to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        req_7070.session_id = "compat-v042-s3".to_string();
        req_7070.evidence_ref = "compat:v042:port:7070".to_string();
        req_7070.read_cut_seq = 0;
        req_7070.now_ms = Some(FIXED_BASE_MS + 3);
        let resp_7070 = store.assert_atom(req_7070).expect("assert 7070");
        assert!(resp_7070.contested_conflict_group.is_some());

        let mut req_guard = AssertRequest::new(
            SPACE_ID,
            ScopeKey::global(),
            AtomKind::Guard {
                target: "svc:api".to_string(),
                polarity: GuardPolarity::Forbid,
                rule: HARD_PIN_RULE.to_string(),
                redirect: Some(HARD_PIN_REDIRECT.to_string()),
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        req_guard.session_id = "compat-v042-s4".to_string();
        req_guard.evidence_ref = "compat:v042:guard:tls".to_string();
        req_guard.now_ms = Some(FIXED_BASE_MS + 4);
        let resp_guard = store.assert_atom(req_guard).expect("assert pinned guard");
        assert!(resp_guard.atom.is_hard_pin());

        store.refresh_snapshot().expect("checkpoint v0.4.2 fixture");
        assert_v042_snapshot_contents(&store);
    }

    let out = fixture_dir();
    fs::create_dir_all(&out).expect("create fixture dir");
    let out_spaces = out.join("spaces");
    if out_spaces.exists() {
        fs::remove_dir_all(&out_spaces).expect("clean old fixture spaces dir");
    }

    for file in [NMG1_SEGMENT_FILE, NMG1_META_FILE] {
        let src_file = build_dir.path().join(file);
        assert!(
            src_file.is_file(),
            "expected generated snapshot file {}",
            src_file.display()
        );
        fs::copy(&src_file, out.join(file)).expect("copy generated top-level snapshot file");
    }
    let gen_spaces = build_dir.path().join("spaces");
    if gen_spaces.is_dir() {
        fs::create_dir_all(&out_spaces).expect("create fixture spaces dir");
        for entry in fs::read_dir(&gen_spaces).expect("read generated spaces") {
            let entry = entry.expect("generated space entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("nmgs") {
                fs::copy(&path, out_spaces.join(entry.file_name()))
                    .expect("copy generated space file");
            }
        }
    }
}

#[test]
fn v042_frozen_snapshot_reopens_readonly_without_loss_or_mutation() {
    let copy = copy_fixture_to_tempdir("compat-v042-ro");
    let hashes_before = hash_snapshot_files(copy.path());
    assert!(
        hashes_before.contains_key(NMG1_SEGMENT_FILE) && hashes_before.len() >= 2,
        "expected segment + space snapshot files, got {hashes_before:?}"
    );

    {
        let store =
            NormaStore::open_readonly_dir(copy.path()).expect("readonly open v0.4.2 snapshot");
        assert_v042_snapshot_contents(&store);

        let report = store.doctor().expect("doctor on readonly v0.4.2 snapshot");
        assert!(
            report.healthy
                && report.segment_integrity_ok
                && report.event_chain.valid
                && report.projection_parity_ok
                && report.persisted_wal_bytes == 0
                && report.pending_wal_bytes == 0,
            "unexpected doctor failure: {report:?}"
        );
    }

    let hashes_after = hash_snapshot_files(copy.path());
    assert_eq!(
        hashes_before, hashes_after,
        "readonly reopen must not mutate frozen snapshot files"
    );
}

#[test]
fn v042_frozen_snapshot_reopens_readwrite_and_persists_new_writes_losslessly() {
    let copy = copy_fixture_to_tempdir("compat-v042-rw");
    {
        let store = NormaStore::open_dir(copy.path()).expect("read-write open v0.4.2 snapshot");
        assert_v042_snapshot_contents(&store);

        let mut extra = AssertRequest::new(
            SPACE_ID,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:api".to_string(),
                slot: "region".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("ap-east-1".to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        extra.session_id = "compat-v042-rw-s5".to_string();
        extra.evidence_ref = "compat:v042:region:ap-east-1".to_string();
        extra.now_ms = Some(FIXED_BASE_MS + 100);
        store.assert_atom(extra).expect("append fact after reopen");
        let doc_pre = store.doctor().expect("doctor before rw checkpoint");
        assert!(
            doc_pre.healthy && doc_pre.persisted_wal_bytes > 0 && doc_pre.pending_wal_bytes == 0,
            "unexpected pre-checkpoint doctor report: {doc_pre:?}"
        );
        store
            .refresh_snapshot()
            .expect("checkpoint after read-write continuation");
        let doc_post = store.doctor().expect("doctor after rw checkpoint");
        assert!(
            doc_post.healthy
                && doc_post.persisted_wal_bytes == 0
                && doc_post.pending_wal_bytes == 0,
            "unexpected post-checkpoint doctor report: {doc_post:?}"
        );
    }

    let reopened = NormaStore::open_readonly_dir(copy.path()).expect("reopen after rw checkpoint");
    let doc_ro = reopened.doctor().expect("doctor on reopened rw snapshot");
    assert!(
        doc_ro.healthy && doc_ro.persisted_wal_bytes == 0 && doc_ro.pending_wal_bytes == 0,
        "unexpected reopened doctor report: {doc_ro:?}"
    );
    let atoms = reopened
        .list_all_atoms_in_space(SPACE_ID)
        .expect("list atoms after rw continuation");
    assert_eq!(atoms.len(), 5, "all 4 original atoms + 1 new atom expected");
    assert!(
        atoms.iter().any(|a| matches!(
            &a.kind,
            AtomKind::State {
                subject,
                slot,
                value: AtomValue::Literal(v),
                ..
            } if subject == "svc:api" && slot == "region" && v == "ap-east-1"
        )),
        "new atom missing after checkpoint"
    );

    let mut creq = CompileRequest::new(SPACE_ID);
    creq.query = "svc:api port".to_string();
    creq.active_symbols = vec!["svc:api".to_string()];
    creq.budget_tokens = 1_500;
    creq.now_ms = Some(FIXED_BASE_MS + 20_000);
    let comp = reopened.compile(creq).expect("compile after rw checkpoint");
    assert!(comp.full_text.contains("!CONFLICT"));
    assert!(comp.full_text.contains("\"9090\"") && comp.full_text.contains("\"7070\""));
    assert!(!comp.full_text.contains("\"8080\""));
    assert!(comp.prefix_block.contains(HARD_PIN_RULE));
}

#[test]
fn v042_snapshot_rejects_tampered_magic_with_rebuild_required_error() {
    let copy = copy_fixture_to_tempdir("compat-v042-bad-magic");
    let seg_path = copy.path().join(NMG1_SEGMENT_FILE);
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&seg_path)
            .expect("open seg for magic tamper");
        f.seek(SeekFrom::Start(0)).expect("seek 0");
        f.write_all(b"BAD!").expect("overwrite segment magic");
        f.sync_all().expect("sync tampered seg");
    }

    for (mode, res) in [
        ("readonly", NormaStore::open_readonly_dir(copy.path())),
        ("readwrite", NormaStore::open_dir(copy.path())),
    ] {
        let err = match res {
            Ok(_) => panic!("{mode} open must reject tampered magic"),
            Err(err) => err,
        };
        assert!(
            matches!(err, StoreError::Engine(EngineError::InvalidMagic(m)) if m == *b"BAD!"),
            "{mode} open returned unexpected error: {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("incompatible storage format") && msg.contains("rebuild required"),
            "{mode} error message must explain incompatibility/rebuild: {msg}"
        );
    }
}

#[test]
fn v042_snapshot_rejects_unsupported_format_version_with_rebuild_required_error() {
    let copy = copy_fixture_to_tempdir("compat-v042-bad-ver");
    let seg_path = copy.path().join(NMG1_SEGMENT_FILE);
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&seg_path)
            .expect("open seg for version tamper");
        f.seek(SeekFrom::Start(4)).expect("seek version offset");
        f.write_all(&99u16.to_le_bytes())
            .expect("overwrite segment version");
        f.sync_all().expect("sync tampered seg");
    }

    for (mode, res) in [
        ("readonly", NormaStore::open_readonly_dir(copy.path())),
        ("readwrite", NormaStore::open_dir(copy.path())),
    ] {
        let err = match res {
            Ok(_) => panic!("{mode} open must reject unsupported format version"),
            Err(err) => err,
        };
        assert!(
            matches!(err, StoreError::Engine(EngineError::UnsupportedVersion(99))),
            "{mode} open returned unexpected error: {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("incompatible storage format") && msg.contains("rebuild required"),
            "{mode} error message must explain incompatibility/rebuild: {msg}"
        );
    }
}

#[test]
fn v042_snapshot_rejects_truncated_segment_and_space_tails_without_silent_loss() {
    // 1) Non-page-aligned tail truncation of nmg1.seg
    let copy_unaligned = copy_fixture_to_tempdir("compat-v042-trunc-unaligned");
    let seg_unaligned = copy_unaligned.path().join(NMG1_SEGMENT_FILE);
    let orig_len = fs::metadata(&seg_unaligned).expect("seg meta").len();
    assert!(orig_len >= 4096);
    OpenOptions::new()
        .write(true)
        .open(&seg_unaligned)
        .expect("open seg")
        .set_len(orig_len - 64)
        .expect("truncate seg by 64 bytes");
    let err = match NormaStore::open_readonly_dir(copy_unaligned.path()) {
        Ok(_) => panic!("unaligned truncated seg must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, StoreError::Engine(EngineError::UnalignedOffset { .. })),
        "expected UnalignedOffset for non-page-aligned tail truncation, got {err:?}"
    );
    assert!(
        err.to_string().contains("rebuild required"),
        "expected rebuild guidance in error: {err}"
    );

    // 2) Sub-page / page-aligned tail truncation of nmg1.seg
    let copy_short = copy_fixture_to_tempdir("compat-v042-trunc-page");
    let seg_short = copy_short.path().join(NMG1_SEGMENT_FILE);
    let target_len = if orig_len >= 8192 {
        orig_len - 4096
    } else {
        128
    };
    OpenOptions::new()
        .write(true)
        .open(&seg_short)
        .expect("open seg")
        .set_len(target_len)
        .expect("truncate seg tail");
    let err = match NormaStore::open_readonly_dir(copy_short.path()) {
        Ok(_) => panic!("truncated seg must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, StoreError::Engine(EngineError::TruncatedInput { .. })),
        "expected TruncatedInput for truncated seg tail, got {err:?}"
    );
    assert!(
        err.to_string().contains("rebuild required"),
        "expected rebuild guidance in error: {err}"
    );

    // 3) Sub-page header truncation of nmg1.seg (truncated to 128 bytes)
    let copy_tiny = copy_fixture_to_tempdir("compat-v042-trunc-tiny");
    let seg_tiny = copy_tiny.path().join(NMG1_SEGMENT_FILE);
    OpenOptions::new()
        .write(true)
        .open(&seg_tiny)
        .expect("open seg")
        .set_len(128)
        .expect("truncate seg to 128 bytes");
    let err = match NormaStore::open_readonly_dir(copy_tiny.path()) {
        Ok(_) => panic!("sub-page truncated seg must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, StoreError::Engine(EngineError::TruncatedInput { .. })),
        "expected TruncatedInput for sub-page truncated seg, got {err:?}"
    );
    assert!(
        err.to_string().contains("rebuild required"),
        "expected rebuild guidance in error: {err}"
    );

    // 4) In-place payload corruption inside data page must fail checksum verification explicitly
    let copy_corrupt = copy_fixture_to_tempdir("compat-v042-data-corrupt");
    let seg_corrupt = copy_corrupt.path().join(NMG1_SEGMENT_FILE);
    assert!(
        orig_len >= 8192,
        "expected multi-page segment (header + space data page), got {orig_len} bytes"
    );
    {
        let mut raw = fs::read(&seg_corrupt).expect("read seg for payload tamper");
        raw[4096] ^= 0xFF;
        fs::write(&seg_corrupt, &raw).expect("write tampered data page");
    }
    let store = NormaStore::open_readonly_dir(copy_corrupt.path())
        .expect("lazy header open succeeds before tampered space page is read");
    let err = store
        .list_all_atoms_in_space(SPACE_ID)
        .expect_err("reading tampered data page must fail checksum verification");
    assert!(
        matches!(err, StoreError::Engine(EngineError::CorruptChecksum { .. })),
        "expected CorruptChecksum for tampered space data page, got {err:?}"
    );
    assert!(
        err.to_string().contains("rebuild required"),
        "expected rebuild guidance in error: {err}"
    );
}

fn copy_dir_for_crash(src: &Path, dst: &Path) {
    ensure_dir_0700(dst).expect("create crash copy dir 0700");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("src dir entry");
        let name = entry.file_name();
        if name == "nmg1.lock" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if from.is_dir() {
            copy_dir_for_crash(&from, &to);
        } else if from.is_file() {
            fs::copy(&from, &to).expect("copy live crash file");
            ensure_file_0600(&to).expect("chmod 0600 crash file");
        }
    }
}

#[test]
fn v042_frozen_snapshot_bulk_ingest_doctor_checkpoint_and_crash_reopen() {
    let copy = copy_fixture_to_tempdir("compat-v042-crash-live");
    let crash_clean = TempDirGuard::new("compat-v042-crash-clean").expect("crash clean tempdir");
    let crash_corrupt_tail =
        TempDirGuard::new("compat-v042-crash-tail").expect("crash tail tempdir");

    {
        let store = NormaStore::open(
            StoreConfig::new(copy.path())
                .with_durability(DurabilityMode::BulkIngest)
                .with_read_pool_size(1),
        )
        .expect("open v0.4.2 snapshot in BulkIngest mode");
        assert_v042_snapshot_contents(&store);

        let initial_doc = store.doctor().expect("initial doctor on v0.4.2 snapshot");
        assert!(
            initial_doc.healthy
                && initial_doc.persisted_wal_bytes == 0
                && initial_doc.pending_wal_bytes == 0,
            "unexpected initial doctor report: {initial_doc:?}"
        );

        let mut items = Vec::new();
        for i in 0..8usize {
            let mut inp = BulkAtomInput::new(
                SPACE_ID,
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("svc:compat-{i}"),
                    slot: "state".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("live-{i}")),
                },
                WitnessKind::ToolReceipt,
            );
            inp.session_id = format!("compat-bulk-s-{i}");
            inp.evidence_ref = format!("compat:v042:bulk:{i}");
            inp.now_ms = Some(FIXED_BASE_MS + 1_000 + i as i64);
            items.push(BulkIngestItem::Atom(Box::new(inp)));
        }
        for i in 0..6usize {
            let mut inp = BulkAtomInput::new(
                "compat-v042-extra",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("extra:node-{i}"),
                    slot: "tier".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("t-{i}")),
                },
                WitnessKind::ToolReceipt,
            );
            inp.session_id = format!("compat-extra-s-{i}");
            inp.evidence_ref = format!("compat:v042:extra:{i}");
            inp.now_ms = Some(FIXED_BASE_MS + 2_000 + i as i64);
            items.push(BulkIngestItem::Atom(Box::new(inp)));
        }

        let rep = store
            .ingest_batch(items)
            .expect("bulk ingest onto v0.4.2 snapshot");
        assert_eq!(rep.atoms_inserted, 14);

        // Batch-end flush must leave zero pending WAL bytes and non-zero persisted WAL bytes.
        let doc_after_bulk = store.doctor().expect("doctor after bulk ingest");
        assert!(
            doc_after_bulk.healthy
                && doc_after_bulk.persisted_wal_bytes > 0
                && doc_after_bulk.pending_wal_bytes == 0,
            "unexpected doctor after bulk ingest: {doc_after_bulk:?}"
        );

        // Snapshot the live directory BEFORE any checkpoint to simulate abrupt crash.
        copy_dir_for_crash(copy.path(), crash_clean.path());
        copy_dir_for_crash(copy.path(), crash_corrupt_tail.path());

        // Inject a partial corrupt tail into global_seq.log on the second crash copy.
        let gseq_tail_path = crash_corrupt_tail.path().join(GLOBAL_SEQ_FILE_NAME);
        if gseq_tail_path.is_file() {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&gseq_tail_path)
                .expect("open gseq for tail injection");
            f.write_all(&[0xABu8; 37]).expect("append corrupt tail");
            f.sync_data().expect("sync corrupt tail");
        }
    }

    for (label, dir) in [
        ("crash-clean", crash_clean.path()),
        ("crash-corrupt-gseq-tail", crash_corrupt_tail.path()),
    ] {
        let recovered = NormaStore::open_dir(dir).expect("reopen v0.4.2 after crash");
        let doc_rec = recovered.doctor().expect("doctor after crash reopen");
        assert!(
            doc_rec.healthy
                && doc_rec.segment_integrity_ok
                && doc_rec.event_chain.valid
                && doc_rec.projection_parity_ok,
            "{label}: doctor unhealthy after crash reopen: {doc_rec:?}"
        );
        let legacy_space_atoms = recovered
            .list_all_atoms_in_space(SPACE_ID)
            .expect("list legacy space atoms after crash");
        assert_eq!(
            legacy_space_atoms.len(),
            4 + 8,
            "{label}: expected 4 v0.4.2 + 8 new atoms"
        );
        let extra_atoms = recovered
            .list_all_atoms_in_space("compat-v042-extra")
            .expect("list extra space atoms after crash");
        assert_eq!(
            extra_atoms.len(),
            6,
            "{label}: expected 6 extra space atoms"
        );

        let mut creq = CompileRequest::new(SPACE_ID);
        creq.query = "svc:api port".to_string();
        creq.active_symbols = vec!["svc:api".to_string()];
        creq.budget_tokens = 1_500;
        creq.now_ms = Some(FIXED_BASE_MS + 30_000);
        let comp = recovered
            .compile(creq)
            .expect("compile legacy conflict after crash reopen");
        assert!(comp.full_text.contains("!CONFLICT"));
        assert!(comp.full_text.contains("\"9090\"") && comp.full_text.contains("\"7070\""));
        assert!(!comp.full_text.contains("\"8080\""));
        assert!(comp.prefix_block.contains(HARD_PIN_RULE));

        // Checkpoint the recovered store and verify clean readonly reopen + doctor.
        recovered
            .refresh_snapshot()
            .expect("checkpoint recovered v0.4.2 store");
        let doc_ckpt = recovered.doctor().expect("doctor after crash checkpoint");
        assert!(
            doc_ckpt.healthy
                && doc_ckpt.persisted_wal_bytes == 0
                && doc_ckpt.pending_wal_bytes == 0,
            "{label}: doctor after checkpoint failed: {doc_ckpt:?}"
        );
        drop(recovered);

        let ro = NormaStore::open_readonly_dir(dir).expect("readonly reopen after crash ckpt");
        assert_eq!(
            ro.list_all_atoms_in_space(SPACE_ID)
                .expect("list legacy space ro")
                .len(),
            12
        );
        assert_eq!(
            ro.list_all_atoms_in_space("compat-v042-extra")
                .expect("list extra space ro")
                .len(),
            6
        );
        let ro_doc = ro.doctor().expect("readonly doctor after crash checkpoint");
        assert!(
            ro_doc.healthy && ro_doc.persisted_wal_bytes == 0 && ro_doc.pending_wal_bytes == 0,
            "{label}: readonly doctor failed: {ro_doc:?}"
        );
    }
}
