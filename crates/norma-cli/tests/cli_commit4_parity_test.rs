#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use norma_core::{JsonValue, parse_json};
use norma_store::{NormaStore, StoreConfig, TempDirGuard};

fn norma_bin() -> &'static str {
    env!("CARGO_BIN_EXE_norma")
}

fn run_norma(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(norma_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("spawn norma cli")
}

fn run_norma_json(data_dir: &Path, args: &[&str]) -> JsonValue {
    let out = run_norma(data_dir, args);
    assert!(
        out.status.success(),
        "norma {:?} failed (rc={:?})\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    parse_json(stdout.trim()).expect("parse json stdout")
}

#[test]
fn cli_empty_space_doctor_workspace_returns_healthy_exit_zero() {
    let store_dir = TempDirGuard::new("norma-cli-empty-doc-store").expect("store tempdir");
    let ws_dir = TempDirGuard::new("norma-cli-empty-doc-ws").expect("ws tempdir");

    // Initialize store without writing any atoms.
    let store = NormaStore::open(StoreConfig::new(store_dir.path())).expect("init store");
    drop(store);

    fs::write(
        ws_dir.path().join("notes.md"),
        "---\ntitle: \"Notes\"\n---\n\nClean workspace.\n",
    )
    .expect("write markdown");

    let ws_str = ws_dir.path().to_string_lossy().to_string();
    let payload = run_norma_json(
        store_dir.path(),
        &[
            "doctor",
            "--workspace",
            &ws_str,
            "--space",
            "empty-space",
            "--json",
        ],
    );
    assert_eq!(payload["healthy"].as_bool(), Some(true));
    assert_eq!(payload["workspace_lint"]["clean"].as_bool(), Some(true));
    assert_eq!(payload["workspace_lint"]["total_issues"].as_u64(), Some(0));
    assert_eq!(
        payload["workspace_lint"]["space_filter"].as_str(),
        Some("empty-space")
    );
}

#[test]
fn cli_assert_compile_recall_transition_and_conflict_parity() {
    let store_dir = TempDirGuard::new("norma-cli-parity-store").expect("store tempdir");
    let ws_dir = TempDirGuard::new("norma-cli-parity-ws").expect("ws tempdir");
    let space = "cli-commit4";

    let rel_file = "cfg/service.toml";
    let ws_file = ws_dir.path().join(rel_file);
    fs::create_dir_all(ws_file.parent().expect("ws parent")).expect("mkdir cfg");
    fs::write(&ws_file, b"listen = 8080\n").expect("write cfg");
    let expected_hex = norma_store::resolve_and_hash_file_anchor(rel_file, Some(ws_dir.path()))
        .expect("hash initial cfg");
    assert_eq!(expected_hex.len(), 64);
    assert!(expected_hex.bytes().all(|b| b.is_ascii_hexdigit()));
    let ws_str = ws_dir.path().to_string_lossy().to_string();

    // 1. CLI assert with auto-hashed --anchor-file + --workspace-dir.
    let a1 = run_norma_json(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:api",
            "--slot",
            "port",
            "--value",
            "8080",
            "--witness",
            "file_hash",
            "--anchor-file",
            rel_file,
            "--workspace-dir",
            &ws_str,
            "--json",
        ],
    );
    let a1_id = a1["atom"]["atom_id"]
        .as_str()
        .expect("a1 atom_id")
        .to_string();
    let a1_seq = a1["event_seq"].as_u64().expect("a1 event_seq");
    assert_eq!(
        a1["atom"]["anchors"][0]["file_digest"]["path"].as_str(),
        Some(rel_file),
        "auto-hashed file anchor path must match"
    );
    assert_eq!(
        a1["atom"]["anchors"][0]["file_digest"]["blake3_hex"].as_str(),
        Some(expected_hex.as_str()),
        "auto-hashed BLAKE3 digest must match file contents"
    );

    // 2. CLI compile & recall with --check-file-anchors + --workspace-dir before drift.
    let comp_ok = run_norma_json(
        store_dir.path(),
        &[
            "compile",
            "--space",
            space,
            "--query",
            "svc:api port",
            "--check-file-anchors",
            "--workspace-dir",
            &ws_str,
            "--format",
            "json",
        ],
    );
    assert!(
        comp_ok["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("8080"))
    );

    let rec_ok = run_norma_json(
        store_dir.path(),
        &[
            "recall",
            "svc:api port",
            "--space",
            space,
            "--check-file-anchors",
            "--workspace-dir",
            &ws_str,
            "--json",
        ],
    );
    assert_eq!(rec_ok["hits"].as_array().map(Vec::len), Some(1));

    // Mutate file in workspace -> both CLI compile and recall exclude the drifted atom.
    fs::write(&ws_file, b"listen = 9090\n").expect("mutate cfg");
    let comp_drifted = run_norma_json(
        store_dir.path(),
        &[
            "compile",
            "--space",
            space,
            "--query",
            "svc:api port",
            "--check-file-anchors",
            "--workspace-dir",
            &ws_str,
            "--format",
            "json",
        ],
    );
    assert!(
        !comp_drifted["full_text"]
            .as_str()
            .is_some_and(|t| t.contains("8080"))
    );
    let rec_drifted = run_norma_json(
        store_dir.path(),
        &[
            "recall",
            "svc:api port",
            "--space",
            space,
            "--check-file-anchors",
            "--workspace-dir",
            &ws_str,
            "--json",
        ],
    );
    assert_eq!(rec_drifted["hits"].as_array().map(Vec::len), Some(0));

    // 3. CLI transition: drift -> reverify (auto-hashing updated file) -> promote -> retract.
    let tr_drift = run_norma_json(
        store_dir.path(),
        &[
            "transition",
            "--space",
            space,
            "--atom-id",
            &a1_id,
            "--action",
            "drift",
            "--reason",
            "file changed",
            "--json",
        ],
    );
    assert_eq!(tr_drift["atom"]["status"].as_str(), Some("drifted"));

    let tr_reverify = run_norma_json(
        store_dir.path(),
        &[
            "transition",
            "--space",
            space,
            "--atom-id",
            &a1_id,
            "--action",
            "reverify",
            "--witness",
            "file_hash",
            "--anchor-file",
            rel_file,
            "--workspace-dir",
            &ws_str,
            "--json",
        ],
    );
    assert_eq!(tr_reverify["atom"]["status"].as_str(), Some("active"));
    let updated_hex = norma_store::resolve_and_hash_file_anchor(rel_file, Some(ws_dir.path()))
        .expect("hash updated cfg");
    assert_ne!(updated_hex, expected_hex);
    assert_eq!(
        tr_reverify["atom"]["anchors"][0]["file_digest"]["blake3_hex"].as_str(),
        Some(updated_hex.as_str())
    );

    // Doctor workspace lint must also report 0 drifts after reverify.
    let doc_ok = run_norma_json(
        store_dir.path(),
        &["doctor", "--workspace", &ws_str, "--space", space, "--json"],
    );
    assert_eq!(doc_ok["healthy"].as_bool(), Some(true));
    assert_eq!(
        doc_ok["workspace_lint"]["file_anchor_drifts"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );

    // After reverify, --check-file-anchors passes again.
    let rec_reverified = run_norma_json(
        store_dir.path(),
        &[
            "recall",
            "svc:api port",
            "--space",
            space,
            "--check-file-anchors",
            "--workspace-dir",
            &ws_str,
            "--json",
        ],
    );
    assert_eq!(rec_reverified["hits"].as_array().map(Vec::len), Some(1));

    // 4. CLI assert with explicit --anchor-digest + --read-cut-seq cleanly supersedes a1.
    let seq_str = a1_seq
        .max(tr_reverify["event_seq"].as_u64().unwrap_or(0))
        .to_string();
    let a2 = run_norma_json(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:api",
            "--slot",
            "port",
            "--value",
            "9090",
            "--witness",
            "file_hash",
            "--read-cut-seq",
            &seq_str,
            "--anchor-file",
            rel_file,
            "--anchor-digest",
            &updated_hex,
            "--json",
        ],
    );
    assert!(a2["contested_conflict_group"].is_null());
    assert!(
        a2["superseded_ids"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(a1_id.as_str()))),
        "assert with current --read-cut-seq must supersede a1: {a2}"
    );

    // Stale read_cut_seq=0 write creates a contested fork, surfaced by CLI compile via --symbol.
    let a3 = run_norma_json(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:api",
            "--slot",
            "port",
            "--value",
            "7070",
            "--witness",
            "file_hash",
            "--read-cut-seq",
            "0",
            "--json",
        ],
    );
    assert!(
        a3["contested_conflict_group"].is_string(),
        "stale read-cut-seq=0 must trigger contested fork"
    );
    let conflict_comp = run_norma_json(
        store_dir.path(),
        &[
            "compile", "--space", space, "--symbol", "svc:api", "--query", "port", "--format",
            "json",
        ],
    );
    let conflict_text = conflict_comp["full_text"].as_str().unwrap_or("");
    assert!(
        conflict_text.contains("!CONFLICT") && conflict_text.contains("PROBE_REQUIRED"),
        "CLI compile must emit conflict directive via active_symbols: {conflict_text}"
    );

    // 5. CLI transition corroborate + promote + retract lifecycle check.
    let hyp1 = run_norma_json(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--session",
            "sess-a",
            "--kind",
            "state",
            "--subject",
            "svc:cache",
            "--slot",
            "policy",
            "--value",
            "lru",
            "--witness",
            "model_assertion",
            "--json",
        ],
    );
    let hyp2 = run_norma_json(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--session",
            "sess-b",
            "--kind",
            "state",
            "--subject",
            "svc:cache",
            "--slot",
            "policy_note",
            "--value",
            "lru-confirmed",
            "--witness",
            "model_assertion",
            "--json",
        ],
    );
    let hyp1_id = hyp1["atom"]["atom_id"].as_str().expect("hyp1 id");
    let seqs = format!(
        "{},{}",
        hyp1["event_seq"].as_u64().expect("seq1"),
        hyp2["event_seq"].as_u64().expect("seq2")
    );
    let corrob = run_norma_json(
        store_dir.path(),
        &[
            "transition",
            "--space",
            space,
            "--atom-id",
            hyp1_id,
            "--action",
            "corroborate",
            "--source-event-seqs",
            &seqs,
            "--session",
            "sess-b",
            "--json",
        ],
    );
    assert_eq!(corrob["atom"]["tier"].as_str(), Some("e1_corroborated"));
    assert_eq!(corrob["atom"]["status"].as_str(), Some("active"));

    let promoted = run_norma_json(
        store_dir.path(),
        &[
            "transition",
            "--space",
            space,
            "--atom-id",
            hyp1_id,
            "--action",
            "promote",
            "--target-tier",
            "e2_verified",
            "--witness",
            "test_pass",
            "--evidence-ref",
            "ci:green",
            "--json",
        ],
    );
    assert_eq!(promoted["atom"]["tier"].as_str(), Some("e2_verified"));

    let retracted = run_norma_json(
        store_dir.path(),
        &[
            "transition",
            "--space",
            space,
            "--atom-id",
            hyp1_id,
            "--action",
            "retract",
            "--reason",
            "cleanup",
            "--json",
        ],
    );
    assert_eq!(retracted["atom"]["status"].as_str(), Some("tombstone"));

    // 6. --anchor-file without --workspace-dir auto-hashes against CWD and rejects symlinks.
    let cwd_out = Command::new(norma_bin())
        .current_dir(ws_dir.path())
        .arg("--data-dir")
        .arg(store_dir.path())
        .args([
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:cwd_anchor",
            "--slot",
            "port",
            "--value",
            "9090",
            "--witness",
            "file_hash",
            "--anchor-file",
            rel_file,
            "--json",
        ])
        .output()
        .expect("spawn norma assert from cwd");
    assert!(
        cwd_out.status.success(),
        "CWD auto-hash assert failed: {}",
        String::from_utf8_lossy(&cwd_out.stderr)
    );
    let cwd_json = parse_json(
        String::from_utf8(cwd_out.stdout)
            .expect("utf8 cwd stdout")
            .trim(),
    )
    .expect("parse cwd json");
    assert_eq!(
        cwd_json["atom"]["anchors"][0]["file_digest"]["blake3_hex"].as_str(),
        Some(updated_hex.as_str())
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_path = ws_dir.path().join("cfg/symlink.toml");
        symlink(&ws_file, &sym_path).expect("create symlink");
        let sym_bad = run_norma(
            store_dir.path(),
            &[
                "assert",
                "--space",
                space,
                "--kind",
                "state",
                "--subject",
                "svc:sym_bad",
                "--slot",
                "x",
                "--value",
                "1",
                "--anchor-file",
                "cfg/symlink.toml",
                "--workspace-dir",
                &ws_str,
            ],
        );
        assert!(
            !sym_bad.status.success(),
            "symlink --anchor-file must be rejected"
        );
    }

    // 7. --anchor-digest without --anchor-file fails with non-zero exit.
    let bad = run_norma(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:bad",
            "--slot",
            "x",
            "--value",
            "1",
            "--anchor-digest",
            &updated_hex,
        ],
    );
    assert!(!bad.status.success());

    // 8. --anchor-file + --anchor-digest validates hex format, '..' traversal, and --workspace-dir.
    let bad_hex = run_norma(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:bad_hex",
            "--slot",
            "x",
            "--value",
            "1",
            "--anchor-file",
            rel_file,
            "--anchor-digest",
            "not-a-64-char-hex-digest",
        ],
    );
    assert!(
        !bad_hex.status.success(),
        "malformed --anchor-digest must fail"
    );

    let bad_parent = run_norma(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:bad_parent",
            "--slot",
            "x",
            "--value",
            "1",
            "--anchor-file",
            "../escape.conf",
            "--anchor-digest",
            &updated_hex,
        ],
    );
    assert!(
        !bad_parent.status.success(),
        "'..' traversal in --anchor-file with --anchor-digest must fail"
    );

    let bad_ws = run_norma(
        store_dir.path(),
        &[
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            "svc:bad_ws",
            "--slot",
            "x",
            "--value",
            "1",
            "--workspace-dir",
            ws_dir
                .path()
                .join("nonexistent-ws")
                .to_str()
                .expect("utf8 path"),
            "--anchor-file",
            rel_file,
            "--anchor-digest",
            &updated_hex,
        ],
    );
    assert!(
        !bad_ws.status.success(),
        "nonexistent --workspace-dir with --anchor-file + --anchor-digest must fail"
    );
}
