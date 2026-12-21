#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, Instant};

use norma_core::{Anchor, AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::{
    AssertRequest, CompileRequest, DurabilityMode, NormaStore, RecallRequest, StoreConfig,
    TransitionAction, TransitionRequest,
};

const MAX_FILE_ANCHOR_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_ANCHOR_PROBES: usize = 256;

fn open_temp_store() -> (norma_store::TempDirGuard, NormaStore) {
    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store =
        NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal))
            .expect("open store");
    (dir, store)
}

fn assert_anchored_state(
    store: &NormaStore,
    space_id: &str,
    subject: &str,
    value: &str,
    anchors: Vec<Anchor>,
) -> String {
    let mut req = AssertRequest::new(
        space_id,
        ScopeKey::global(),
        AtomKind::State {
            subject: subject.to_owned(),
            slot: "state".to_owned(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.to_owned()),
        },
        WitnessKind::FileHash,
    );
    req.anchors = anchors;
    store.assert_atom(req).expect("assert atom").atom.atom_id
}

fn write_sparse_file(path: &Path, size: u64) {
    let file = File::create(path).expect("create sparse file");
    file.set_len(size).expect("set sparse file length");
}

#[test]
fn oversized_file_anchor_fails_closed_without_oom_while_exact_limit_passes() {
    let (dir, store) = open_temp_store();
    let space = "anchor-bounds-size";

    let exact_path = dir.path().join("exact_4mib.bin");
    let exact_bytes = vec![0x42u8; usize::try_from(MAX_FILE_ANCHOR_BYTES).expect("4 MiB usize")];
    fs::write(&exact_path, &exact_bytes).expect("write exact 4 MiB file");
    let exact_hex = blake3::hash(&exact_bytes).to_hex().to_string();

    let over_one_path = dir.path().join("over_by_one.bin");
    write_sparse_file(&over_one_path, MAX_FILE_ANCHOR_BYTES + 1);
    let mut over_one_hasher = blake3::Hasher::new();
    over_one_hasher.update(&vec![
        0u8;
        usize::try_from(MAX_FILE_ANCHOR_BYTES + 1)
            .expect("4 MiB + 1")
    ]);
    let over_one_hex = over_one_hasher.finalize().to_hex().to_string();

    let huge_sparse_path = dir.path().join("huge_sparse_64mib.bin");
    write_sparse_file(&huge_sparse_path, 64 * 1024 * 1024);

    assert_anchored_state(
        &store,
        space,
        "cfg:exact_4mib",
        "size_probe_exact_ok",
        vec![Anchor::FileDigest {
            path: exact_path.to_string_lossy().into_owned(),
            blake3_hex: format!("b3:{exact_hex}"),
        }],
    );
    assert_anchored_state(
        &store,
        space,
        "cfg:over_one",
        "size_probe_over_one",
        vec![Anchor::FileDigest {
            path: over_one_path.to_string_lossy().into_owned(),
            blake3_hex: over_one_hex,
        }],
    );
    assert_anchored_state(
        &store,
        space,
        "cfg:huge_sparse",
        "size_probe_huge_sparse",
        vec![Anchor::FileDigest {
            path: huge_sparse_path.to_string_lossy().into_owned(),
            blake3_hex: exact_hex,
        }],
    );

    let started = Instant::now();
    let mut req = RecallRequest::new(space, "size_probe");
    req.check_file_anchors = true;
    req.now_ms = Some(10_000);
    let resp = store.recall(&req).expect("recall with size bounds");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "bounded probe must finish quickly"
    );

    let clauses: Vec<&str> = resp.hits.iter().map(|h| h.clause.as_str()).collect();
    assert_eq!(
        clauses.len(),
        1,
        "only exact 4 MiB file should survive: {clauses:?}"
    );
    assert!(clauses[0].contains("size_probe_exact_ok"));
}

#[cfg(unix)]
#[test]
fn file_anchor_symlink_and_fifo_are_rejected_and_check_disabled_skips_fs() {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let (dir, store) = open_temp_store();
    let space = "anchor-bounds-unix";

    let target_file = dir.path().join("real_target.conf");
    fs::write(&target_file, b"valid_content\n").expect("write target");
    let valid_hex = blake3::hash(b"valid_content\n").to_hex().to_string();

    let symlink_path = dir.path().join("link_target.conf");
    symlink(&target_file, &symlink_path).expect("create symlink");

    let fifo_path = dir.path().join("blocking.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo must succeed");

    let missing_path = dir.path().join("nonexistent.conf");

    assert_anchored_state(
        &store,
        space,
        "cfg:regular",
        "unix_probe_regular",
        vec![Anchor::FileDigest {
            path: target_file.to_string_lossy().into_owned(),
            blake3_hex: valid_hex.clone(),
        }],
    );
    assert_anchored_state(
        &store,
        space,
        "cfg:symlink",
        "unix_probe_symlink",
        vec![Anchor::FileDigest {
            path: symlink_path.to_string_lossy().into_owned(),
            blake3_hex: valid_hex.clone(),
        }],
    );
    assert_anchored_state(
        &store,
        space,
        "cfg:fifo",
        "unix_probe_fifo",
        vec![Anchor::FileDigest {
            path: fifo_path.to_string_lossy().into_owned(),
            blake3_hex: valid_hex.clone(),
        }],
    );
    assert_anchored_state(
        &store,
        space,
        "cfg:missing",
        "unix_probe_missing",
        vec![Anchor::FileDigest {
            path: missing_path.to_string_lossy().into_owned(),
            blake3_hex: valid_hex,
        }],
    );

    let start_disabled = Instant::now();
    let mut req_off = RecallRequest::new(space, "unix_probe");
    req_off.check_file_anchors = false;
    req_off.now_ms = Some(10_000);
    let resp_off = store.recall(&req_off).expect("recall disabled");
    assert!(
        start_disabled.elapsed() < Duration::from_secs(2),
        "disabled check must not block on FIFO"
    );
    assert_eq!(
        resp_off.hits.len(),
        4,
        "check_file_anchors=false must skip all fs checks"
    );

    let start_enabled = Instant::now();
    let mut req_on = RecallRequest::new(space, "unix_probe");
    req_on.check_file_anchors = true;
    req_on.now_ms = Some(10_000);
    let resp_on = store.recall(&req_on).expect("recall enabled");
    assert!(
        start_enabled.elapsed() < Duration::from_secs(2),
        "FIFO anchor must fail-closed without blocking"
    );
    assert_eq!(resp_on.hits.len(), 1, "only regular file should pass");
    assert!(resp_on.hits[0].clause.contains("unix_probe_regular"));
}

#[test]
fn file_anchor_deduplication_shares_probe_budget_and_probe_cap_fails_closed() {
    let (dir, store) = open_temp_store();

    let shared_space = "anchor-dedup-shared";
    let shared_missing = dir.path().join("shared_missing.conf");
    let mut valid_files = Vec::new();
    for i in 0..4 {
        let p = dir.path().join(format!("shared_valid_{i}.conf"));
        let body = format!("valid_{i}\n");
        fs::write(&p, body.as_bytes()).expect("write valid file");
        let hex = blake3::hash(body.as_bytes()).to_hex().to_string();
        valid_files.push((p, hex));
    }

    for i in 0..MAX_FILE_ANCHOR_PROBES {
        assert_anchored_state(
            &store,
            shared_space,
            &format!("cfg:shared_miss:{i}"),
            "budget_probe_token",
            vec![Anchor::FileDigest {
                path: shared_missing.to_string_lossy().into_owned(),
                blake3_hex: "0000".to_owned(),
            }],
        );
    }
    for (i, (p, hex)) in valid_files.iter().enumerate() {
        assert_anchored_state(
            &store,
            shared_space,
            &format!("cfg:shared_ok:{i}"),
            "budget_probe_token",
            vec![Anchor::FileDigest {
                path: p.to_string_lossy().into_owned(),
                blake3_hex: hex.clone(),
            }],
        );
    }

    let mut req_shared = RecallRequest::new(shared_space, "budget_probe_token");
    req_shared.check_file_anchors = true;
    req_shared.limit = 64;
    req_shared.now_ms = Some(20_000);
    let resp_shared = store.recall(&req_shared).expect("recall shared dedup");
    assert_eq!(
        resp_shared.hits.len(),
        4,
        "256 atoms sharing 1 missing path must consume only 1 probe slot"
    );

    let cap_space = "anchor-probe-cap";
    for i in 0..MAX_FILE_ANCHOR_PROBES {
        let p = dir.path().join(format!("distinct_miss_{i}.conf"));
        assert_anchored_state(
            &store,
            cap_space,
            &format!("cfg:cap_miss:{i}"),
            "cap_probe_token",
            vec![Anchor::FileDigest {
                path: p.to_string_lossy().into_owned(),
                blake3_hex: "0000".to_owned(),
            }],
        );
    }
    for (i, (p, hex)) in valid_files.iter().enumerate() {
        assert_anchored_state(
            &store,
            cap_space,
            &format!("cfg:cap_ok:{i}"),
            "cap_probe_token",
            vec![Anchor::FileDigest {
                path: p.to_string_lossy().into_owned(),
                blake3_hex: hex.clone(),
            }],
        );
    }

    let mut req_cap = RecallRequest::new(cap_space, "cap_probe_token");
    req_cap.check_file_anchors = true;
    req_cap.limit = 64;
    req_cap.now_ms = Some(20_000);
    let resp_cap = store.recall(&req_cap).expect("recall probe cap");
    assert!(
        resp_cap.hits.is_empty(),
        "paths beyond MAX_FILE_ANCHOR_PROBES must fail-closed as drifted, got {}",
        resp_cap.hits.len()
    );
}

#[test]
fn file_anchor_drift_semantics_quarantine_and_space_isolation_remain_intact() {
    let (dir, store) = open_temp_store();
    let space_a = "anchor-sem-a";
    let space_b = "anchor-sem-b";

    let rel_name = "relative_tracked.conf";
    let rel_path = dir.path().join(rel_name);
    fs::write(&rel_path, b"v=1\n").expect("write relative file");
    let hex_v1 = blake3::hash(b"v=1\n").to_hex().to_string();

    assert_anchored_state(
        &store,
        space_a,
        "cfg:rel_a",
        "sem_probe_alpha",
        vec![Anchor::FileDigest {
            path: rel_name.to_owned(),
            blake3_hex: format!("b3:{hex_v1}"),
        }],
    );
    assert_anchored_state(
        &store,
        space_b,
        "cfg:rel_b",
        "sem_probe_alpha",
        vec![Anchor::FileDigest {
            path: rel_name.to_owned(),
            blake3_hex: hex_v1.clone(),
        }],
    );

    let quar_id = assert_anchored_state(
        &store,
        space_a,
        "cfg:quar_a",
        "sem_probe_quarantine",
        vec![Anchor::FileDigest {
            path: rel_path.to_string_lossy().into_owned(),
            blake3_hex: hex_v1,
        }],
    );
    store
        .transition_atom(TransitionRequest {
            space_id: space_a.to_owned(),
            atom_id: quar_id,
            expected_rev: None,
            action: TransitionAction::Quarantine,
            witness_kind: WitnessKind::FileHash,
            evidence_ref: String::new(),
            reason: Some("verify quarantine anchor probe".to_owned()),
            actor_harness: "test".to_owned(),
            actor_agent: "test".to_owned(),
            session_id: "default".to_owned(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: Some(15_000),
        })
        .expect("quarantine atom");

    let mut req_a = RecallRequest::new(space_a, "sem_probe_alpha");
    req_a.check_file_anchors = true;
    req_a.include_quarantine = true;
    req_a.now_ms = Some(15_000);
    let resp_a = store.recall(&req_a).expect("recall space a fresh");
    assert!(resp_a.hits.iter().all(|h| h.atom.space_id == space_a));
    assert!(
        resp_a
            .hits
            .iter()
            .any(|h| h.clause.contains("sem_probe_alpha"))
    );
    assert!(
        resp_a
            .hits
            .iter()
            .any(|h| h.clause.contains("sem_probe_quarantine"))
    );

    let mut comp_ok = CompileRequest::new(space_a);
    comp_ok.check_file_anchors = true;
    comp_ok.now_ms = Some(15_000);
    assert!(
        store
            .compile(comp_ok)
            .expect("compile fresh")
            .full_text
            .contains("sem_probe_alpha")
    );

    fs::write(&rel_path, b"v=2_drifted\n").expect("mutate tracked file");

    let mut req_drifted = RecallRequest::new(space_a, "sem_probe_alpha");
    req_drifted.check_file_anchors = true;
    req_drifted.include_quarantine = true;
    req_drifted.now_ms = Some(15_000);
    let resp_drifted = store.recall(&req_drifted).expect("recall drifted");
    assert!(
        resp_drifted.hits.is_empty(),
        "mutated file must exclude both active and quarantine atoms"
    );

    let mut comp_drifted = CompileRequest::new(space_a);
    comp_drifted.check_file_anchors = true;
    comp_drifted.now_ms = Some(15_000);
    assert!(
        !store
            .compile(comp_drifted)
            .expect("compile drifted")
            .full_text
            .contains("sem_probe_alpha")
    );
}
