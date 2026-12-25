#[allow(unused_imports)]
use std::fs;
#[allow(unused_imports)]
use std::io::{Read, Write};
#[allow(unused_imports)]
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
#[allow(unused_imports)]
use std::path::{Path, PathBuf};

#[allow(unused_imports)]
use norma_core::{
    AtomKind, AtomValue, BlobKind, GuardPolarity, WitnessKind, json_obj, to_json_string,
};
#[allow(unused_imports)]
use norma_store::{DurabilityMode, NormaStore, PutBlobRequest, StoreConfig};

#[allow(unused_imports)]
use crate::bench::{
    DEFAULT_SCALING_THREADS, IsolatedTempDir, compute_phase_stats, parse_vm_rss_kib,
    read_vm_rss_kib, run_bench,
};
#[allow(unused_imports)]
use crate::cli::{
    BenchArgs, Cli, CliAtomKind, CliCardinality, CliDurability, CliValueType, Command,
    CompileFormat, DoctorArgs, ExportArgs, ExportFormat, ImportArgs, ImportFormat, InspectArgs,
    RecallArgs, build_atom_kind, build_recall_scope, parse_atom_value, parse_compact_step,
    parse_loopback_http_url, parse_prefix_ratio_milli, parse_witness_kind, resolve_data_dir_with,
    resolve_data_dir_with_db,
};
#[allow(unused_imports)]
use crate::commands::{
    build_doctor_output, build_inspect_output, build_recall_output, build_universal_import_config,
    dispatch, execute_universal_import, probe_uds_socket, run_assert_cmd, run_compile_cmd,
    run_deref_cmd, run_export_cmd, run_import_cmd, run_recall_cmd,
};

#[test]
fn recall_cli_returns_hits_scores_blob_refs_and_elapsed_us() {
    let dir = IsolatedTempDir::create("norma-cli-recall").expect("create temp dir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");

    let blob_meta = store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".to_string(),
            kind: BlobKind::DiagnosticLog,
            hint: "sqlite_wal_trace".to_string(),
            data: b"PRAGMA journal_mode=WAL verified on 127.0.0.1:19420".to_vec(),
            actor_harness: "cli".to_string(),
            actor_agent: "test".to_string(),
            session_id: "s-1".to_string(),
            now_ms: None,
        })
        .expect("put_blob");

    let assert_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "infra-lab",
        "--workspace",
        "ws-main",
        "--repo",
        "norma",
        "--kind",
        "state",
        "--subject",
        "svc:norma_daemon",
        "--slot",
        "bind_addr",
        "--value",
        "127.0.0.1:19420",
        "--witness",
        "tool_receipt",
        "--blob-id",
        &blob_meta.blob_id,
    ])
    .expect("parse assert");
    if let Command::Assert(ref args) = assert_cli.command {
        run_assert_cmd(&store, args).expect("assert state with blob");
    }

    let other_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "team-doc",
        "--kind",
        "state",
        "--subject",
        "svc:norma_daemon",
        "--slot",
        "bind_addr",
        "--value",
        "127.0.0.1:19420",
        "--witness",
        "tool_receipt",
    ])
    .expect("parse other assert");
    if let Command::Assert(ref args) = other_cli.command {
        run_assert_cmd(&store, args).expect("assert other space");
    }

    let scope = build_recall_scope(Some("ws=ws-main;repo=norma"), None, None, None, None);
    assert_eq!(scope.workspace.as_deref(), Some("ws-main"));
    assert_eq!(scope.repo.as_deref(), Some("norma"));

    let recall_args = RecallArgs {
        query: "svc:norma_daemon 127.0.0.1:19420".to_string(),
        space: "infra-lab".to_string(),
        scope: Some("ws=ws-main;repo=norma".to_string()),
        workspace: None,
        repo: None,
        task: None,
        session: None,
        symbols: vec!["svc:norma_daemon".to_string()],
        limit: 5,
        include_quarantine: false,
        check_file_anchors: false,
        workspace_dir: None,
        explain: false,
        question_date: None,
        reference_timestamp_ms: None,
        db: None,
        json: true,
    };
    let out = build_recall_output(&store, &recall_args).expect("build recall output");
    assert_eq!(out.space_id, "infra-lab");
    assert_eq!(out.hits.len(), 1);
    assert!(out.hits[0].score_milli > 0);
    assert!(out.hits[0].blob_refs.contains(&blob_meta.blob_id));
    assert_eq!(out.hits[0].blobs.len(), 1);
    assert_eq!(out.hits[0].blobs[0].blob_id, blob_meta.blob_id);

    run_recall_cmd(&store, &recall_args).expect("recall json");
    let text_args = RecallArgs {
        json: false,
        ..recall_args
    };
    run_recall_cmd(&store, &text_args).expect("recall text");

    let bad_args = RecallArgs {
        limit: 0,
        ..text_args
    };
    assert!(build_recall_output(&store, &bad_args).is_err());

    let bad_date_args = RecallArgs {
        limit: 5,
        question_date: Some("2023-02-30".to_string()),
        ..bad_args
    };
    assert!(build_recall_output(&store, &bad_date_args).is_err());
}

#[test]
fn universal_import_cli_synthetic_fixture_dry_run_live_and_recall() {
    let target_dir = IsolatedTempDir::create("norma-cli-import-target").expect("target dir");
    let target_db = target_dir.path().join("nmg1.seg");

    assert_eq!(
        resolve_data_dir_with_db(Some(Path::new("/tmp/x/nmg1.seg")), None).expect("nmg1.seg"),
        PathBuf::from("/tmp/x")
    );
    assert_eq!(
        resolve_data_dir_with_db(Some(Path::new("/tmp/x/norma.db")), None).expect("norma.db"),
        PathBuf::from("/tmp/x")
    );
    assert_eq!(
        resolve_data_dir_with_db(Some(Path::new("/tmp/x")), None).expect("dir"),
        PathBuf::from("/tmp/x")
    );
    assert!(resolve_data_dir_with_db(Some(Path::new("/tmp/x/custom.db")), None).is_err());

    assert_eq!(parse_loopback_http_url("none").expect("none"), None);
    assert_eq!(
        parse_loopback_http_url("http://127.0.0.1:14242/").expect("loopback"),
        Some("http://127.0.0.1:14242".to_string())
    );
    assert!(parse_loopback_http_url("https://evil.example.com").is_err());
    assert!(parse_loopback_http_url("http://127.0.0.1.evil.com:14242").is_err());

    let conflict_cli =
        Cli::try_parse_from(["norma", "import", "--in", "/tmp/snap.jsonl", "--nowledge"])
            .expect("parse conflict");
    if let Command::Import(ref args) = conflict_cli.command {
        assert!(build_universal_import_config(args).is_err());
    }

    let canary_aws = ["AK", "IA", "IOSF", "ODNN7", "EXAMPLE"].concat();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock nmem");
    let mock_port = listener.local_addr().expect("mock addr").port();
    let mock_aws = canary_aws.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..40 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = [0_u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let req_path = req_str
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            if req_path == "/__stop" {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
                break;
            }
            let body = match req_path {
                "/spaces" => r#"{"spaces":[{"id":"infra-lab"}]}"#.to_string(),
                p if p.starts_with("/memories?space_id=infra-lab") => to_json_string(&json_obj!({
                    "memories": [{
                        "id": "m-cli-1",
                        "title": "Norma Port Policy",
                        "content": (format!("Norma daemon binds strictly 127.0.0.1:19420. leak={mock_aws}")),
                        "space_id": "infra-lab",
                        "unit_type": "decision",
                        "lifecycle_state": "active",
                        "is_latest": true,
                        "is_crystal": false,
                        "created_at": "2026-12-01T00:00:00Z"
                    }],
                    "pagination": {"limit": 100u64, "offset": 0u64, "total": 1u64, "has_more": false}
                })),
                p if p.starts_with("/memories?") => {
                    r#"{"memories":[],"pagination":{"limit":100,"offset":0,"total":0,"has_more":false}}"#
                        .to_string()
                }
                "/settings/rules" => r#"{"rules":[]}"#.to_string(),
                "/skills" => r#"{"skills":[]}"#.to_string(),
                p if p.starts_with("/sources?") => r#"{"sources":[],"total":0}"#.to_string(),
                "/library/wiki-index" => r#"{"communities":[]}"#.to_string(),
                p if p.starts_with("/agent/working-memory") => r#"{"exists":false}"#.to_string(),
                _ => "{}".to_string(),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let mock_url = format!("http://127.0.0.1:{mock_port}");

    let dry_cli = Cli::try_parse_from([
        "norma",
        "import",
        "--nowledge",
        "--db",
        target_db.to_str().expect("db str"),
        "--nowledge-url",
        &mock_url,
        "--max-blob-bytes",
        "65536",
        "--dry-run",
        "--json",
    ])
    .expect("parse dry-run import");
    dispatch(dry_cli).expect("dry-run import succeeds");
    assert!(
        !target_db.exists(),
        "--dry-run must never create or mutate target nmg1.seg"
    );

    let live_cli = Cli::try_parse_from([
        "norma",
        "import",
        "--nowledge",
        "--db",
        target_db.to_str().expect("db str"),
        "--nowledge-url",
        &mock_url,
        "--max-blob-bytes",
        "65536",
        "--json",
    ])
    .expect("parse live import");
    dispatch(live_cli).expect("live import succeeds");
    assert!(
        target_db.exists(),
        "live import must create target nmg1.seg"
    );

    let solo_dir = IsolatedTempDir::create("norma-cli-import-nmem-solo").expect("solo dir");
    let solo_store = NormaStore::open(StoreConfig::new(solo_dir.path())).expect("open solo");
    let solo_cli =
        Cli::try_parse_from(["norma", "import", "--nowledge", "--nowledge-url", &mock_url])
            .expect("parse solo nmem");
    if let Command::Import(ref args) = solo_cli.command {
        let cfg = build_universal_import_config(args).expect("nmem cfg");
        let rep = execute_universal_import(
            &solo_store,
            &cfg,
            false,
            false,
            solo_store.db_path().to_path_buf(),
        )
        .expect("solo import_nowledge");
        assert!(rep.doctor.healthy);
        assert!(rep.total_docs >= 1);
        assert!(rep.total_atoms_inserted >= 1);
        assert!(rep.total_redact_hits >= 1);
    }

    if let Ok(mut s) = std::net::TcpStream::connect(format!("127.0.0.1:{mock_port}")) {
        let _ =
            s.write_all(b"GET /__stop HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    }
    let _ = server.join();

    let imported_store = NormaStore::open(StoreConfig::new(target_dir.path())).expect("reopen");
    assert!(imported_store.doctor().expect("doctor").healthy);

    let db_bytes = fs::read(&target_db).expect("read nmg1.seg");
    assert!(
        !db_bytes
            .windows(canary_aws.len())
            .any(|w| w == canary_aws.as_bytes()),
        "raw canary secret must never exist in imported nmg1.seg"
    );

    let recalled = build_recall_output(
        &imported_store,
        &RecallArgs {
            query: "127.0.0.1:19420 Norma Port Policy".to_string(),
            space: "infra-lab".to_string(),
            scope: None,
            workspace: None,
            repo: None,
            task: None,
            session: None,
            symbols: Vec::new(),
            limit: 5,
            include_quarantine: false,
            check_file_anchors: false,
            workspace_dir: None,
            explain: false,
            question_date: None,
            reference_timestamp_ms: None,
            db: None,
            json: true,
        },
    )
    .expect("recall imported");
    assert!(
        !recalled.hits.is_empty(),
        "recall should retrieve imported Nowledge Mem atom"
    );
    assert!(
        !recalled.hits[0].blob_refs.is_empty(),
        "imported atom should carry provenance @blob ref"
    );
}
