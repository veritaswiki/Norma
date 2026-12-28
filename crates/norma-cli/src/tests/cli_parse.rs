#[allow(unused_imports)]
use std::fs;
#[allow(unused_imports)]
use std::io::{Read, Write};
#[allow(unused_imports)]
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
#[allow(unused_imports)]
use std::path::{Path, PathBuf};

#[allow(unused_imports)]
use norma_core::{AtomKind, AtomValue, BlobKind, GuardPolarity, WitnessKind};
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
    RecallArgs, ServeArgs, build_atom_kind, build_recall_scope, parse_atom_value,
    parse_compact_step, parse_loopback_http_url, parse_prefix_ratio_milli, parse_question_date_ms,
    parse_witness_kind, resolve_data_dir_with, resolve_data_dir_with_db, resolve_temporal_anchor,
};
#[allow(unused_imports)]
use crate::commands::{
    build_doctor_output, build_inspect_output, build_recall_output, build_universal_import_config,
    dispatch, execute_universal_import, probe_uds_socket, run_assert_cmd, run_compile_cmd,
    run_deref_cmd, run_export_cmd, run_import_cmd, run_recall_cmd,
};

#[test]
fn cli_parses_all_ten_subcommands_and_global_flags() {
    let cases: &[&[&str]] = &[
        &[
            "norma",
            "--data-dir",
            "/tmp/norma-test",
            "--durability",
            "full",
            "--strict-reject-secrets",
            "serve",
            "--uds",
            "/tmp/norma-test.sock",
            "--max-in-flight",
            "32",
        ],
        &[
            "norma",
            "mcp",
            "--harness",
            "codex",
            "--agent",
            "worker-1",
            "--session",
            "s-42",
        ],
        &[
            "norma",
            "compile",
            "--space",
            "infra-lab",
            "--workspace",
            "ws1",
            "--repo",
            "norma",
            "--task",
            "t1",
            "--session",
            "s1",
            "--symbol",
            "svc:api",
            "--symbol",
            "db:sqlite",
            "--query",
            "SQLITE_BUSY",
            "--max-tokens",
            "1200",
            "--prefix-ratio",
            "0.40",
            "--include-quarantine",
            "--format",
            "json",
        ],
        &[
            "norma",
            "recall",
            "SQLITE_BUSY wal",
            "--space",
            "infra-lab",
            "--scope",
            "ws=ws1;repo=norma",
            "--limit",
            "10",
            "--json",
        ],
        &[
            "norma",
            "assert",
            "--space",
            "infra-lab",
            "--kind",
            "state",
            "--subject",
            "svc:norma",
            "--slot",
            "bind_addr",
            "--cardinality",
            "single",
            "--value",
            "127.0.0.1:19420",
            "--value-type",
            "literal",
            "--witness",
            "tool_receipt",
            "--evidence-ref",
            "test:1",
            "--lease-seconds",
            "3600",
            "--json",
        ],
        &[
            "norma",
            "deref",
            "--atom",
            "@atom:01ABCDEF",
            "--blob",
            "@blob:b3:0123456789ab",
            "--byte-offset",
            "16",
            "--byte-limit",
            "4096",
            "--include-provenance",
            "--include-quarantined",
            "--include-superseded",
        ],
        &[
            "norma",
            "inspect",
            "--space",
            "infra-lab",
            "--quarantined",
            "--contested",
            "--drifted",
            "--events",
            "25",
            "--verify-chain",
            "--verify-projection",
        ],
        &["norma", "doctor", "--uds", "/tmp/norma-test.sock", "--json"],
        &[
            "norma",
            "bench",
            "--records",
            "100",
            "--edges",
            "200",
            "--concurrency",
            "2",
            "--iterations",
            "20",
            "--json",
        ],
        &[
            "norma",
            "export",
            "--out",
            "/tmp/out.jsonl",
            "--format",
            "jsonl",
            "--space",
            "infra-lab",
        ],
        &[
            "norma",
            "import",
            "--in",
            "/tmp/out.jsonl",
            "--format",
            "jsonl",
            "--verify-only",
        ],
        &[
            "norma",
            "import",
            "--all",
            "--db",
            "/tmp/norma-import/norma.db",
            "--nowledge-url",
            "http://127.0.0.1:14242",
            "--nowledge-content-db",
            "/tmp/content.db",
            "--max-blob-bytes",
            "65536",
            "--dry-run",
            "--json",
        ],
        &["norma", "import", "--nowledge", "--agents"],
        &["norma", "compact", "--prune-diagnostic-logs"],
        &[
            "norma",
            "compact",
            "--dry-run",
            "--keep-events",
            "--prune-diagnostic-logs",
            "--json",
        ],
        &["norma", "bench", "--threads", "1,4,8,16,32", "--json"],
    ];

    for argv in cases {
        let parsed = Cli::try_parse_from(*argv).expect("expected valid CLI parse");
        if argv[0] == "norma" && argv[1] == "--data-dir" {
            assert_eq!(parsed.durability, CliDurability::Full);
            assert!(parsed.strict_reject_secrets);
        }
    }
}

#[test]
fn data_dir_resolution_precedence() {
    let explicit = resolve_data_dir_with(Some(PathBuf::from("/custom/dir")), |_| {
        Some("/ignored".to_string())
    })
    .expect("explicit dir should resolve");
    assert_eq!(explicit, PathBuf::from("/custom/dir"));

    let xdg = resolve_data_dir_with(None, |k| match k {
        "XDG_DATA_HOME" => Some("/xdg/home".to_string()),
        "HOME" => Some("/home/user".to_string()),
        _ => None,
    })
    .expect("XDG_DATA_HOME should resolve");
    assert_eq!(xdg, PathBuf::from("/xdg/home/norma"));

    let home = resolve_data_dir_with(None, |k| match k {
        "HOME" => Some("/srv/fixture".to_string()),
        _ => None,
    })
    .expect("HOME should resolve");
    assert_eq!(home, PathBuf::from("/srv/fixture/.local/share/norma"));
}

#[test]
fn value_step_ratio_and_atom_kind_parsers() {
    assert_eq!(parse_prefix_ratio_milli(0.45).expect("valid ratio"), 450);
    assert!(parse_prefix_ratio_milli(-0.1).is_err());
    assert!(parse_prefix_ratio_milli(0.85).is_err());
    assert!(parse_prefix_ratio_milli(f64::NAN).is_err());

    assert_eq!(
        parse_atom_value(CliValueType::Int, "42").expect("int"),
        AtomValue::Int(42)
    );
    assert!(parse_atom_value(CliValueType::Int, "not-an-int").is_err());
    assert_eq!(
        parse_atom_value(CliValueType::Bool, "true").expect("bool"),
        AtomValue::Bool(true)
    );
    assert_eq!(
        parse_atom_value(CliValueType::Sym, "svc:norma").expect("sym"),
        AtomValue::Sym("svc:norma".to_string())
    );
    assert_eq!(
        parse_atom_value(CliValueType::BlobRef, "b3:deadbeef").expect("blob_ref"),
        AtomValue::BlobRef("b3:deadbeef".to_string())
    );

    let step_with_expect = parse_compact_step("cargo test => ok").expect("step with expect");
    assert_eq!(step_with_expect.cmd, "cargo test");
    assert_eq!(step_with_expect.expect.as_deref(), Some("ok"));

    let step_plain = parse_compact_step("PRAGMA journal_mode=WAL").expect("plain step");
    assert_eq!(step_plain.cmd, "PRAGMA journal_mode=WAL");
    assert_eq!(step_plain.expect, None);
    assert!(parse_compact_step("   ").is_err());

    assert_eq!(
        parse_witness_kind("tool_receipt").expect("witness"),
        WitnessKind::ToolReceipt
    );
    assert!(parse_witness_kind("bogus_witness").is_err());

    let cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "s",
        "--kind",
        "operator",
        "--domain",
        "db:sqlite",
        "--postcondition",
        "ok",
        "--step",
        "s1",
        "--step",
        "s2",
        "--step",
        "s3",
        "--step",
        "s4",
        "--step",
        "s5",
    ])
    .expect("native parse");
    if let Command::Assert(args) = cli.command {
        assert!(build_atom_kind(&args).is_err());
    } else {
        panic!("expected Assert command");
    }

    let cli_guard = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "s",
        "--kind",
        "guard",
        "--target",
        "plugin:iris",
        "--rule",
        "mutate",
    ])
    .expect("native parse");
    if let Command::Assert(args) = cli_guard.command {
        assert!(build_atom_kind(&args).is_err());
    } else {
        panic!("expected Assert command");
    }
}

#[test]
fn serve_parses_http_bridge_and_sidecar_flags() {
    let cli = Cli::try_parse_from([
        "norma",
        "serve",
        "--bind",
        "127.0.0.1:19420",
        "--uds",
        "/tmp/norma-nmg2.sock",
        "--uds-upstream",
        "/tmp/norma-upstream.sock",
        "--allowed-host",
        "gateway.example.test:8445",
        "--allow-non-loopback",
        "--max-in-flight",
        "32",
    ])
    .expect("parse serve flags");
    match cli.command {
        Command::Serve(a) => {
            assert_eq!(
                a.bind.map(|b| b.to_string()).as_deref(),
                Some("127.0.0.1:19420")
            );
            assert_eq!(a.uds.as_deref(), Some(Path::new("/tmp/norma-nmg2.sock")));
            assert_eq!(
                a.uds_upstream.as_deref(),
                Some(Path::new("/tmp/norma-upstream.sock"))
            );
            assert_eq!(
                a.allowed_hosts,
                vec!["gateway.example.test:8445".to_string()]
            );
            assert!(a.allow_non_loopback);
            assert_eq!(a.max_in_flight, 32);
        }
        other => panic!("expected Serve, got {other:?}"),
    }
}

#[test]
fn serve_args_debug_redacts_auth_token() {
    let synthetic_token = "canary-serve-auth-token-9f8e7d6c5b4a".to_string();
    let args = ServeArgs {
        uds: Some(PathBuf::from("/tmp/norma-nmg2.sock")),
        uds_upstream: None,
        bind: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 19420)),
        allowed_hosts: vec!["127.0.0.1:19420".to_string()],
        auth_token: Some(synthetic_token.clone()),
        allow_non_loopback: false,
        max_in_flight: 32,
    };

    let dbg = format!("{args:?}");
    assert!(!dbg.contains(&synthetic_token));
    assert!(!dbg.contains("norma-nmg2.sock"));
    assert!(!dbg.contains("127.0.0.1"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(dbg.contains("auth_token: Some(\"[REDACTED]\")"));
    assert!(dbg.contains("max_in_flight: 32"));

    let cmd_dbg = format!("{:?}", Command::Serve(args));
    assert!(!cmd_dbg.contains(&synthetic_token));
    assert!(cmd_dbg.contains("[REDACTED]"));

    let cli = Cli::try_parse_from(["norma", "serve", "--auth-token", &synthetic_token])
        .expect("parse serve with --auth-token");
    let cli_dbg = format!("{cli:?}");
    assert!(!cli_dbg.contains(&synthetic_token));
    assert!(cli_dbg.contains("[REDACTED]"));

    let args_none = ServeArgs {
        uds: None,
        uds_upstream: None,
        bind: None,
        allowed_hosts: Vec::new(),
        auth_token: None,
        allow_non_loopback: false,
        max_in_flight: 64,
    };
    let dbg_none = format!("{args_none:?}");
    assert!(dbg_none.contains("auth_token: None"));
    assert!(!dbg_none.contains("REDACTED"));
}

#[test]
fn durability_flag_help_and_bulk_ingest_parsing() {
    let usage = Cli::usage_text();
    assert!(
        usage.contains("--durability <normal|full|bulk-ingest>"),
        "usage must document normal|full|bulk-ingest: {usage}"
    );

    let default_cli = Cli::try_parse_from(["norma", "inspect"]).expect("default durability");
    assert_eq!(default_cli.durability, CliDurability::Normal);
    assert_eq!(
        DurabilityMode::from(default_cli.durability),
        DurabilityMode::Normal
    );

    let full_cli =
        Cli::try_parse_from(["norma", "--durability", "full", "inspect"]).expect("full durability");
    assert_eq!(full_cli.durability, CliDurability::Full);
    assert_eq!(
        DurabilityMode::from(full_cli.durability),
        DurabilityMode::Full
    );

    let bulk_cli = Cli::try_parse_from(["norma", "--durability", "bulk-ingest", "inspect"])
        .expect("bulk-ingest durability");
    assert_eq!(bulk_cli.durability, CliDurability::BulkIngest);
    assert_eq!(
        DurabilityMode::from(bulk_cli.durability),
        DurabilityMode::BulkIngest
    );

    let bulk_eq_cli = Cli::try_parse_from(["norma", "--durability=bulk_ingest", "inspect"])
        .expect("bulk_ingest alias");
    assert_eq!(bulk_eq_cli.durability, CliDurability::BulkIngest);

    let err = Cli::try_parse_from(["norma", "--durability", "unsafe-fast", "inspect"])
        .expect_err("invalid durability must fail");
    assert!(err.to_string().contains("normal|full|bulk-ingest"));
}

#[test]
fn temporal_anchor_flags_parse_and_resolve_for_compile_recall_and_explain() {
    let (iso, ms) = parse_question_date_ms("2023-05-25").expect("iso date");
    assert_eq!(iso, "2023-05-25");
    assert_eq!(ms, 1_684_972_800_000_i64);

    let (iso_dt, ms_dt) = parse_question_date_ms(" 2023-05-25T14:30:00Z ").expect("iso datetime");
    assert_eq!(iso_dt, "2023-05-25");
    assert_eq!(ms_dt, 1_684_972_800_000_i64);

    assert!(parse_question_date_ms("").is_err());
    assert!(parse_question_date_ms("   ").is_err());
    assert!(parse_question_date_ms("2023-02-30").is_err());
    assert!(parse_question_date_ms("2023-05-25junk").is_err());
    assert!(parse_question_date_ms("not-a-date").is_err());

    assert_eq!(
        resolve_temporal_anchor(Some("2023-05-25"), None).expect("derived ms"),
        (Some("2023-05-25".to_string()), Some(1_684_972_800_000_i64))
    );
    assert_eq!(
        resolve_temporal_anchor(Some("2023-05-25"), Some(1_684_999_999_000_i64))
            .expect("explicit ms preserved"),
        (Some("2023-05-25".to_string()), Some(1_684_999_999_000_i64))
    );
    assert_eq!(
        resolve_temporal_anchor(None, Some(1_684_972_800_000_i64)).expect("ms only"),
        (None, Some(1_684_972_800_000_i64))
    );

    let compile_cli = Cli::try_parse_from([
        "norma",
        "compile",
        "--space",
        "default",
        "--query",
        "two months ago",
        "--question-date",
        "2023-05-25",
        "--reference-timestamp-ms",
        "1684972800000",
    ])
    .expect("parse compile temporal flags");
    match compile_cli.command {
        Command::Compile(a) => {
            assert_eq!(a.question_date.as_deref(), Some("2023-05-25"));
            assert_eq!(a.reference_timestamp_ms, Some(1_684_972_800_000_i64));
        }
        other => panic!("expected Compile, got {other:?}"),
    }

    let recall_cli = Cli::try_parse_from([
        "norma",
        "recall",
        "two months ago",
        "--space",
        "default",
        "--question-date=2023-05-25",
        "--reference-timestamp-ms=1684972800000",
    ])
    .expect("parse recall temporal flags");
    match recall_cli.command {
        Command::Recall(a) => {
            assert_eq!(a.question_date.as_deref(), Some("2023-05-25"));
            assert_eq!(a.reference_timestamp_ms, Some(1_684_972_800_000_i64));
        }
        other => panic!("expected Recall, got {other:?}"),
    }

    let explain_cli = Cli::try_parse_from([
        "norma",
        "explain",
        "two months ago",
        "--space",
        "default",
        "--question-date",
        "2023-05-25",
        "--reference-timestamp-ms",
        "1684972800000",
    ])
    .expect("parse explain temporal flags");
    match explain_cli.command {
        Command::Explain(a) => {
            assert_eq!(a.question_date.as_deref(), Some("2023-05-25"));
            assert_eq!(a.reference_timestamp_ms, Some(1_684_972_800_000_i64));
        }
        other => panic!("expected Explain, got {other:?}"),
    }

    assert!(
        Cli::try_parse_from([
            "norma",
            "compile",
            "--reference-timestamp-ms",
            "not-a-timestamp",
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from([
            "norma",
            "recall",
            "q",
            "--reference-timestamp-ms",
            "not-a-timestamp",
        ])
        .is_err()
    );
}
