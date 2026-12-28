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

#[test]
fn debug_summary_omits_queries_and_workspace_identifiers() {
    let mut recall = RecallRequest::new("private-space", "private-query");
    recall.workspace_dir = Some("private-path".into());
    recall.session_id = Some("private-session".into());
    recall
        .external_semantic_seeds
        .push(("private-seed".into(), 1));
    let mut compile = CompileRequest::new(recall.space_id.clone());
    compile.query = recall.query.clone();
    compile.session_id = "private-session".into();
    compile.workspace_dir = recall.workspace_dir.clone();
    compile.external_semantic_seeds = recall.external_semantic_seeds.clone();
    for text in [format!("{recall:?}"), format!("{compile:#?}")] {
        assert!(!text.contains("private-"));
        assert!(text.contains("check_file_anchors"));
    }
}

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

#[test]
fn external_store_workspace_dir_resolves_relative_anchors_and_detects_drift() {
    let (store_dir, store) = open_temp_store();
    let ws_dir = norma_store::TempDirGuard::new("norma-ws-external").expect("ws tempdir");
    let space = "external-ws-anchors";

    let rel_path = "cfg/app.toml";
    let ws_file = ws_dir.path().join(rel_path);
    fs::create_dir_all(ws_file.parent().expect("ws parent")).expect("mkdir ws cfg");
    fs::write(&ws_file, b"mode = \"strict\"\n").expect("write ws file");

    // Decoy file in store_dir with matching original content: explicit workspace_dir must NOT fall
    // back to data_dir once ws_file mutates.
    let decoy_file = store_dir.path().join(rel_path);
    fs::create_dir_all(decoy_file.parent().expect("decoy parent")).expect("mkdir decoy cfg");
    fs::write(&decoy_file, b"mode = \"strict\"\n").expect("write decoy file");

    let digest = norma_store::resolve_and_hash_file_anchor(rel_path, Some(ws_dir.path()))
        .expect("hash relative file against workspace_dir");
    assert_eq!(
        digest,
        blake3::hash(b"mode = \"strict\"\n").to_hex().to_string()
    );

    assert_anchored_state(
        &store,
        space,
        "svc:app",
        "ws_anchor_live_value",
        vec![Anchor::FileDigest {
            path: rel_path.to_owned(),
            blake3_hex: digest.clone(),
        }],
    );

    // Hard-pinned guard to verify prefix-eligible uncached compile path also honors workspace_dir.
    let mut guard_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::Guard {
            target: "ws:deploy".to_owned(),
            polarity: norma_core::GuardPolarity::Require,
            rule: "ws_anchor_pinned_guard".to_owned(),
            redirect: None,
            hard_pin: true,
        },
        WitnessKind::FileHash,
    );
    guard_req.anchors = vec![Anchor::FileDigest {
        path: rel_path.to_owned(),
        blake3_hex: digest.clone(),
    }];
    store.assert_atom(guard_req).expect("assert pinned guard");

    // Traversal escape anchor must fail closed even when target exists outside workspace_dir.
    let outside_file = ws_dir
        .path()
        .parent()
        .expect("ws parent")
        .join("norma_outside_escape_probe.tmp");
    fs::write(&outside_file, b"outside\n").expect("write outside");
    let outside_hex = blake3::hash(b"outside\n").to_hex().to_string();
    assert_anchored_state(
        &store,
        space,
        "svc:escape",
        "ws_anchor_escape_value",
        vec![Anchor::FileDigest {
            path: "../norma_outside_escape_probe.tmp".to_owned(),
            blake3_hex: outside_hex,
        }],
    );

    // Before mutation: workspace_dir matches ws_file, so live + pinned survive; escape is excluded.
    let mut rec_ok = RecallRequest::new(space, "ws_anchor");
    rec_ok.check_file_anchors = true;
    rec_ok.workspace_dir = Some(ws_dir.path().to_path_buf());
    rec_ok.now_ms = Some(10_000);
    let resp_ok = store.recall(&rec_ok).expect("recall before drift");
    assert!(
        resp_ok
            .hits
            .iter()
            .any(|h| h.clause.contains("ws_anchor_live_value"))
    );
    assert!(
        !resp_ok
            .hits
            .iter()
            .any(|h| h.clause.contains("ws_anchor_escape_value")),
        "parent-dir traversal anchor must fail closed"
    );

    let mut comp_ok = CompileRequest::new(space);
    comp_ok.query = "ws_anchor_live_value".to_owned();
    comp_ok.check_file_anchors = true;
    comp_ok.workspace_dir = Some(ws_dir.path().to_path_buf());
    comp_ok.now_ms = Some(10_000);
    let comp_ok_resp = store.compile(comp_ok).expect("compile before drift");
    assert!(comp_ok_resp.full_text.contains("ws_anchor_live_value"));
    assert!(comp_ok_resp.full_text.contains("ws_anchor_pinned_guard"));

    // Mutate file in workspace_dir while leaving store_dir decoy untouched.
    fs::write(&ws_file, b"mode = \"drifted\"\n").expect("mutate ws file");

    let mut rec_drifted = RecallRequest::new(space, "ws_anchor_live_value");
    rec_drifted.check_file_anchors = true;
    rec_drifted.workspace_dir = Some(ws_dir.path().to_path_buf());
    rec_drifted.now_ms = Some(10_000);
    let resp_drifted = store.recall(&rec_drifted).expect("recall after drift");
    assert!(
        resp_drifted.hits.is_empty(),
        "external workspace drift must exclude atom even when store_dir has stale decoy"
    );

    let exp = store
        .explain_recall(&rec_drifted)
        .expect("explain after drift");
    assert!(
        exp.excluded
            .iter()
            .any(|e| e.reason == norma_store::ExclusionReason::Drifted),
        "explain_recall must classify drifted external-workspace anchor as Drifted"
    );

    let mut empty_q = RecallRequest::new(space, "");
    empty_q.check_file_anchors = true;
    empty_q.workspace_dir = Some(ws_dir.path().to_path_buf());
    empty_q.now_ms = Some(10_000);
    assert!(
        store
            .recall(&empty_q)
            .expect("empty query recall after drift")
            .hits
            .is_empty()
    );

    let mut comp_drifted = CompileRequest::new(space);
    comp_drifted.query = "ws_anchor_live_value".to_owned();
    comp_drifted.check_file_anchors = true;
    comp_drifted.workspace_dir = Some(ws_dir.path().to_path_buf());
    comp_drifted.now_ms = Some(10_000);
    let comp_drifted_resp = store.compile(comp_drifted).expect("compile after drift");
    assert!(!comp_drifted_resp.full_text.contains("ws_anchor_live_value"));
    assert!(
        !comp_drifted_resp
            .full_text
            .contains("ws_anchor_pinned_guard")
    );

    // Invalid / nonexistent workspace_dir must fail explicitly.
    let mut bad_ws = CompileRequest::new(space);
    bad_ws.check_file_anchors = true;
    bad_ws.workspace_dir = Some(ws_dir.path().join("does-not-exist"));
    assert!(store.compile(bad_ws).is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let ws_symlink = store_dir.path().join("ws_link");
        symlink(ws_dir.path(), &ws_symlink).expect("symlink ws");
        let mut sym_req = RecallRequest::new(space, "ws_anchor");
        sym_req.check_file_anchors = true;
        sym_req.workspace_dir = Some(ws_symlink);
        assert!(
            store.recall(&sym_req).is_err(),
            "symlink workspace_dir must be rejected"
        );

        // Absolute path with an intermediate symlink directory must be rejected by both
        // resolve_and_hash_file_anchor and check_file_anchors recall/compile.
        let real_sub = ws_dir.path().join("real_sub");
        fs::create_dir_all(&real_sub).expect("create real_sub");
        let real_target = real_sub.join("abs_target.conf");
        fs::write(&real_target, b"abs-symlink-dir-v1").expect("write real_target");
        let sym_sub = ws_dir.path().join("sym_sub");
        symlink(&real_sub, &sym_sub).expect("symlink intermediate dir");
        let abs_via_symlink = sym_sub.join("abs_target.conf");
        let abs_via_symlink_str = abs_via_symlink.to_string_lossy().into_owned();
        let abs_digest = blake3::hash(b"abs-symlink-dir-v1").to_hex().to_string();

        assert!(
            norma_store::resolve_and_hash_file_anchor(&abs_via_symlink_str, None).is_err(),
            "absolute path through intermediate symlink directory must be rejected"
        );

        let mut abs_req = norma_store::AssertRequest::new(
            space,
            norma_core::ScopeKey::global(),
            norma_core::AtomKind::State {
                subject: "cfg:abs_sym_dir".into(),
                slot: "val".into(),
                cardinality: norma_core::Cardinality::Single,
                value: norma_core::AtomValue::Literal("abs_sym_dir_token".into()),
            },
            norma_core::WitnessKind::FileHash,
        );
        abs_req.anchors = vec![Anchor::FileDigest {
            path: abs_via_symlink_str,
            blake3_hex: abs_digest,
        }];
        store.assert_atom(abs_req).expect("assert abs sym dir");
        let mut abs_sym_recall = RecallRequest::new(space, "abs_sym_dir_token");
        abs_sym_recall.check_file_anchors = true;
        let abs_sym_resp = store.recall(&abs_sym_recall).expect("recall abs sym dir");
        assert!(
            abs_sym_resp.hits.is_empty(),
            "absolute path through intermediate symlink dir must be treated as drifted/excluded"
        );
    }

    let _ = fs::remove_file(&outside_file);
}

#[test]
fn uppercase_file_digest_is_consistent_across_recall_compile_and_lint() {
    let (_dir, store) = open_temp_store();
    let ws = norma_store::TempDirGuard::new("anchor-case").expect("workspace");
    let space = "anchor-case";
    let file = ws.path().join("config.txt");
    fs::write(&file, b"active").expect("write config");
    let hex = blake3::hash(b"active").to_hex().to_ascii_uppercase();
    let digest = format!("b3:{hex}");
    norma_store::validate_file_anchor_path_and_digest("config.txt", &digest, Some(ws.path()))
        .expect("uppercase hex input is valid");
    assert_anchored_state(
        &store,
        space,
        "svc:config",
        "upper_case_value",
        vec![Anchor::FileDigest {
            path: "config.txt".into(),
            blake3_hex: digest,
        }],
    );
    let mut recall = RecallRequest::new(space, "upper_case_value");
    recall.check_file_anchors = true;
    recall.workspace_dir = Some(ws.path().to_owned());
    let mut compile = CompileRequest::new(space);
    compile.query = recall.query.clone();
    compile.check_file_anchors = true;
    compile.workspace_dir = recall.workspace_dir.clone();
    for matches in [true, false] {
        if !matches {
            fs::write(&file, b"changed").expect("change config");
        }
        let hits = store.recall(&recall).expect("recall").hits;
        assert_eq!(hits.len(), usize::from(matches));
        let ctx = store.compile(compile.clone()).expect("compile");
        assert_eq!(ctx.full_text.contains("upper_case_value"), matches);
        let lint = store
            .lint_workspace(ws.path(), Some(space), None)
            .expect("lint");
        assert_eq!(lint.file_anchor_drifts.len(), usize::from(!matches));
    }
}
