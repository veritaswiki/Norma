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
use norma_server::{UdsConfig, spawn_uds};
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
fn end_to_end_cli_store_workflow_and_export_import() {
    let dir = IsolatedTempDir::create("norma-cli-e2e").expect("create temp dir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");

    let state_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "infra-lab",
        "--kind",
        "state",
        "--subject",
        "svc:norma",
        "--slot",
        "port",
        "--cardinality",
        "single",
        "--value",
        "19420",
        "--value-type",
        "int",
        "--witness",
        "tool_receipt",
        "--lease-seconds",
        "3600",
    ])
    .expect("parse state assert");
    if let Command::Assert(ref args) = state_cli.command {
        assert_eq!(args.kind, CliAtomKind::State);
        assert_eq!(args.cardinality, CliCardinality::Single);
        run_assert_cmd(&store, args).expect("assert state");
    }

    let guard_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "infra-lab",
        "--kind",
        "guard",
        "--target",
        "plugin:demo-addon-*",
        "--polarity",
        "forbid",
        "--rule",
        "mutate|reinstall",
        "--redirect",
        "read_only_inspect",
        "--hard-pin",
        "--witness",
        "principal_directive",
    ])
    .expect("parse guard assert");
    if let Command::Assert(ref args) = guard_cli.command {
        let kind = build_atom_kind(args).expect("build guard kind");
        assert!(matches!(
            kind,
            AtomKind::Guard {
                polarity: GuardPolarity::Forbid,
                hard_pin: true,
                ..
            }
        ));
        run_assert_cmd(&store, args).expect("assert guard");
    }

    let op_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        "infra-lab",
        "--kind",
        "operator",
        "--domain",
        "db:sqlite",
        "--match-term",
        "SQLITE_BUSY",
        "--step",
        "PRAGMA journal_mode=WAL => wal",
        "--postcondition",
        "wal_ready",
        "--witness",
        "test_pass",
    ])
    .expect("parse op assert");
    if let Command::Assert(ref args) = op_cli.command {
        run_assert_cmd(&store, args).expect("assert operator");
    }

    let compile_cli = Cli::try_parse_from([
        "norma",
        "compile",
        "--space",
        "infra-lab",
        "--symbol",
        "svc:norma",
        "--query",
        "SQLITE_BUSY",
        "--format",
        "json",
    ])
    .expect("parse compile");
    if let Command::Compile(ref args) = compile_cli.command {
        assert_eq!(args.format, CompileFormat::Json);
        run_compile_cmd(&store, args).expect("compile json");
    }

    let inspect_out = build_inspect_output(
        &store,
        &InspectArgs {
            space: Some("infra-lab".to_string()),
            atom: None,
            quarantined: true,
            contested: true,
            drifted: true,
            events: 20,
            verify_chain: true,
            verify_projection: true,
        },
    )
    .expect("inspect");
    assert_eq!(inspect_out.status.total_atoms, 3);
    assert!(
        inspect_out
            .chain_verify
            .as_ref()
            .expect("chain verify")
            .valid
    );
    assert!(
        inspect_out
            .projection_verify
            .as_ref()
            .expect("projection verify")
            .parity_ok
    );

    let first_atom_id = inspect_out
        .events
        .first()
        .expect("at least one event")
        .atom_id
        .clone();
    let short_handle = format!("@atom:{}", &first_atom_id[..8.min(first_atom_id.len())]);
    let deref_cli = Cli::try_parse_from([
        "norma",
        "deref",
        "--space",
        "infra-lab",
        "--atom",
        &short_handle,
        "--include-provenance",
    ])
    .expect("parse deref");
    if let Command::Deref(ref args) = deref_cli.command {
        run_deref_cmd(&store, args).expect("deref");
    }

    let avail_sock = dir.path().join("available.sock");
    let doc_out = build_doctor_output(
        &store,
        &DoctorArgs {
            uds: Some(avail_sock),
            workspace: None,
            space: None,
            json: true,
        },
    )
    .expect("doctor");
    assert!(doc_out.healthy);
    assert_eq!(doc_out.uds_probe.status, "available");

    let jsonl_path = dir.path().join("snapshot.jsonl");
    run_export_cmd(
        &store,
        &ExportArgs {
            out: jsonl_path.clone(),
            format: ExportFormat::Jsonl,
            space: Some("infra-lab".to_string()),
            include_superseded: false,
        },
    )
    .expect("export jsonl");
    run_import_cmd(
        &store,
        &ImportArgs {
            input: Some(jsonl_path),
            format: ImportFormat::Jsonl,
            verify_only: true,
            all: false,
            nowledge: false,
            agents: false,
            db: None,
            nowledge_url: None,
            nowledge_content_db: None,
            max_blob_bytes: None,
            dry_run: false,
            json: false,
        },
    )
    .expect("verify-only import");

    let bak_path = dir.path().join("backup.seg");
    assert!(
        run_export_cmd(
            &store,
            &ExportArgs {
                out: bak_path.clone(),
                format: ExportFormat::Nmg1Backup,
                space: Some("infra-lab".to_string()),
                include_superseded: false,
            }
        )
        .is_err()
    );
    run_export_cmd(
        &store,
        &ExportArgs {
            out: bak_path,
            format: ExportFormat::Nmg1Backup,
            space: None,
            include_superseded: false,
        },
    )
    .expect("nmg1 backup");
}

#[test]
fn doctor_probes_uds_socket_cleanly() {
    let dir = IsolatedTempDir::create("norma-cli-uds-probe").expect("create temp dir");
    let store = std::sync::Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open"));
    let sock_path = dir.path().join("norma.sock");
    assert_eq!(probe_uds_socket(&sock_path).status, "available");
    let handle = spawn_uds(store, UdsConfig::new(&sock_path)).expect("spawn uds");
    let probe = probe_uds_socket(&sock_path);
    assert_eq!(probe.status, "running");
    handle.shutdown().expect("shutdown uds");
}

#[test]
fn bench_runs_isolated_and_reports_percentiles_and_rss() {
    let report = run_bench(
        &BenchArgs {
            records: 40,
            edges: 80,
            concurrency: 2,
            iterations: 20,
            threads: DEFAULT_SCALING_THREADS.to_vec(),
            json: true,
        },
        DurabilityMode::Normal,
    )
    .expect("small bench run");

    assert_eq!(report.seeded_atoms, 40);
    assert!(report.seeded_edges >= 40);
    assert_eq!(report.recall.iterations, 20);
    assert_eq!(report.compile.iterations, 20);
    assert_eq!(report.deref.iterations, 20);
    assert_eq!(report.assert.iterations, 20);
    assert!(report.recall.p50_us <= report.recall.p95_us);
    assert!(report.recall.p95_us <= report.recall.p99_us);
    assert!(report.recall.p99_us <= report.recall.max_us);
    assert!(report.recall.ops_per_sec > 0.0);
    assert!(report.compile.p50_ms <= report.compile.p95_ms);
    assert!(report.compile.p95_ms <= report.compile.p99_ms);
    assert!(report.compile.p99_ms <= report.compile.max_ms);
    assert!(report.compile.p50_us <= report.compile.p95_us);
    assert!(report.compile.ops_per_sec > 0.0);

    let swept_threads: Vec<usize> = report.scaling.iter().map(|pt| pt.threads).collect();
    assert_eq!(swept_threads, vec![1, 4, 8, 16, 32]);
    for pt in &report.scaling {
        assert!(pt.recall.iterations >= 20);
        assert!(pt.compile.iterations >= 20);
        assert!(pt.recall.ops_per_sec > 0.0);
        assert!(pt.compile.ops_per_sec > 0.0);
        assert!(pt.recall.p50_us <= pt.recall.p99_us);
        assert!(pt.compile.p50_us <= pt.compile.p99_us);
    }

    if cfg!(target_os = "linux") {
        assert!(report.vm_rss_kib.is_some());
        assert!(read_vm_rss_kib().unwrap_or(0) > 0);
    }

    let sample_status = "Name:\tnorma\nVmPeak:\t   50000 kB\nVmRSS:\t   18432 kB\n";
    assert_eq!(parse_vm_rss_kib(sample_status), Some(18_432));

    let mut samples = vec![500, 100, 900, 200, 300, 400, 800, 700, 600, 1000];
    let stats = compute_phase_stats(&mut samples, 0.1);
    assert_eq!(stats.iterations, 10);
    assert!((stats.p50_ms - 0.5).abs() < 1e-6);
    assert!((stats.p95_ms - 1.0).abs() < 1e-6);
    assert!((stats.p99_ms - 1.0).abs() < 1e-6);
    assert!((stats.p50_us - 500.0).abs() < 1e-6);
    assert!((stats.p99_us - 1000.0).abs() < 1e-6);
}
