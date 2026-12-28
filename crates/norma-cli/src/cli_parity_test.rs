use std::collections::BTreeSet;
use std::sync::Arc;

use norma_core::{JsonValue, ToJson, json_obj, parse_json, to_json_string};
use norma_server::{McpDispatcher, UdsConfig, spawn_uds};
use norma_store::{CompileRequest, DerefRequest, NormaStore, StoreConfig};

use crate::bench::IsolatedTempDir;
use crate::cli::{
    Cli, Command, CompileArgs, CompileFormat, DerefArgs, DoctorArgs, RecallArgs, ScopeArgs,
};
use crate::commands::{
    build_doctor_output, build_recall_output, dispatch, probe_uds_socket, run_assert_cmd,
    run_compile_cmd, run_deref_cmd,
};

#[test]
fn debug_summary_omits_cli_input_and_paths() {
    let cli = Cli::try_parse_from([
        "norma",
        "--data-dir",
        "private-store",
        "recall",
        "private-query",
        "--space",
        "private-space",
    ])
    .expect("parse synthetic recall");
    for text in [format!("{cli:?}"), format!("{cli:#?}")] {
        assert!(!text.contains("private-"));
        assert!(text.contains("durability"));
        assert!(text.contains("Recall"));
    }
    assert!(!format!("{:?}", cli.command).contains("private-"));
}

#[test]
fn doctor_json_schema_and_uds_probe_parity() {
    let dir = IsolatedTempDir::create("norma-cli-parity-doctor").expect("create temp dir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open store"));
    let avail_sock = dir.path().join("available.sock");

    let out = build_doctor_output(
        &store,
        &DoctorArgs {
            uds: Some(avail_sock.clone()),
            workspace: None,
            space: None,
            json: true,
        },
    )
    .expect("build_doctor_output");

    let val = out.to_json();
    let obj = val.as_object().expect("top-level JSON object");
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected_keys: BTreeSet<&str> = ["healthy", "data_dir", "db_path", "storage", "uds_probe"]
        .into_iter()
        .collect();
    assert_eq!(actual_keys, expected_keys);

    assert_eq!(val["healthy"].as_bool(), Some(true));
    assert_eq!(
        val["data_dir"].as_str(),
        Some(dir.path().to_str().expect("dir str"))
    );
    assert!(
        val["db_path"]
            .as_str()
            .is_some_and(|p| p.ends_with("nmg1.seg"))
    );

    let storage = &val["storage"];
    assert_eq!(storage["permissions_ok"].as_bool(), Some(true));
    assert_eq!(storage["wal_ok"].as_bool(), Some(true));
    assert_eq!(storage["projection_parity_ok"].as_bool(), Some(true));
    assert_eq!(storage["segment_integrity_ok"].as_bool(), Some(true));
    assert_eq!(storage["event_chain"]["valid"].as_bool(), Some(true));
    assert_eq!(storage["redactor_self_test_ok"].as_bool(), Some(true));

    let uds_probe = &val["uds_probe"];
    assert_eq!(
        uds_probe["socket_path"].as_str(),
        Some(avail_sock.to_string_lossy().as_ref())
    );
    assert_eq!(uds_probe["status"].as_str(), Some("available"));
    assert!(uds_probe["detail"].as_str().is_some_and(|d| !d.is_empty()));

    let live_sock = dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&live_sock)).expect("spawn_uds");
    let live_probe = probe_uds_socket(&live_sock);
    assert_eq!(live_probe.status, "running");
    assert!(
        live_probe
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("NORM/1-BIN"))
    );
    handle.shutdown().expect("shutdown uds");

    let cli = Cli::try_parse_from([
        "norma",
        "--data-dir",
        dir.path().to_str().expect("dir str"),
        "doctor",
        "--uds",
        &avail_sock.to_string_lossy(),
        "--json",
    ])
    .expect("parse doctor cli");
    dispatch(cli).expect("dispatch doctor --json");
}

#[test]
fn auto_blob_cli_recall_compile_and_deref_parity() {
    let dir = IsolatedTempDir::create("norma-cli-parity-blob").expect("create temp dir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open store"));
    let space = "cli-blob-parity";

    let canary_secret = ["ghp", "_", &"a9B8c7D6e5F4".repeat(3)].concat();
    let tail_sentinel = "cli_blob_tail_sentinel_7741";
    let body_segments = (0..110usize)
        .map(|i| format!("parity_segment_{i:03}_telemetry"))
        .collect::<Vec<_>>()
        .join(" ");
    let oversized_value =
        format!("cli_parity_manifest_anchor {canary_secret} {body_segments} {tail_sentinel}");

    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let mcp_resp = dispatcher
        .handle_json_rpc(
            json_obj!({
                "jsonrpc": "2.0",
                "id": 1i64,
                "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": space,
                        "kind": "state",
                        "subject": "svc:cli_parity",
                        "slot": "manifest",
                        "value": oversized_value,
                        "witness_kind": "tool_receipt",
                        "auto_offload_blob": true
                    }
                }
            }),
            "cli-parity-harness",
            "cli-parity-agent",
            "sess-parity-1",
        )
        .expect("mcp mem_assert response");

    assert!(mcp_resp.get("error").is_none());
    assert_ne!(mcp_resp["result"]["isError"].as_bool(), Some(true));
    assert!(!to_json_string(&mcp_resp).contains(&canary_secret));

    let payload_text = mcp_resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c0| c0["text"].as_str())
        .expect("mcp tool text payload");
    let payload: JsonValue = parse_json(payload_text).expect("parse mcp payload");
    let blob_id = payload["atom"]["deref_blobs"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(JsonValue::as_str)
        .expect("offloaded blob_id")
        .to_string();
    assert!(!blob_id.is_empty());

    let recall_out = build_recall_output(
        &store,
        &RecallArgs {
            query: "cli_parity_manifest_anchor svc:cli_parity".to_string(),
            space: space.to_string(),
            scope: None,
            workspace: None,
            repo: None,
            task: None,
            session: None,
            symbols: vec!["svc:cli_parity".to_string()],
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
    .expect("build_recall_output");
    assert!(!recall_out.hits.is_empty());
    assert!(recall_out.hits[0].blob_refs.contains(&blob_id));

    let compile_args = CompileArgs {
        scope: ScopeArgs {
            space: space.to_string(),
            workspace: None,
            repo: None,
            task: None,
            session: None,
        },
        symbols: vec!["svc:cli_parity".to_string()],
        query: "cli_parity_manifest_anchor".to_string(),
        max_tokens: 1_500,
        prefix_ratio: 0.45,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        check_file_anchors: false,
        workspace_dir: None,
        question_date: None,
        reference_timestamp_ms: None,
        format: CompileFormat::Json,
    };
    run_compile_cmd(&store, &compile_args).expect("run_compile_cmd");

    let mut compile_req = CompileRequest::new(space.to_string());
    compile_req.query = "cli_parity_manifest_anchor".to_string();
    compile_req.active_symbols = vec!["svc:cli_parity".to_string()];
    let compiled = store.compile(compile_req).expect("store.compile");
    assert!(!compiled.full_text.contains(&canary_secret));

    let deref_args = DerefArgs {
        space: Some(space.to_string()),
        atoms: Vec::new(),
        blobs: vec![blob_id.clone()],
        byte_offset: 0,
        byte_limit: 8_192,
        include_provenance: false,
        include_quarantined: false,
        include_superseded: false,
    };
    run_deref_cmd(&store, &deref_args).expect("run_deref_cmd");

    let deref_resp = store
        .deref(DerefRequest {
            space_id: Some(space.to_string()),
            atom_ids: Vec::new(),
            blob_ids: vec![blob_id.clone()],
            byte_offset: 0,
            byte_limit: 8_192,
            include_provenance: false,
            include_quarantined: false,
            include_superseded: false,
            ..DerefRequest::default()
        })
        .expect("store.deref");
    assert_eq!(deref_resp.blobs.len(), 1);
    let blob_text = deref_resp.blobs[0]
        .text_utf8
        .as_deref()
        .expect("utf8 blob text");
    assert!(blob_text.contains(tail_sentinel));
    assert!(!blob_text.contains(&canary_secret));
    assert!(blob_text.contains("[REDACTED"));

    let assert_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        space,
        "--kind",
        "state",
        "--subject",
        "svc:cli_blob_ref_check",
        "--slot",
        "artifact_pointer",
        "--value-type",
        "blob_ref",
        "--value",
        &blob_id,
        "--blob-id",
        &blob_id,
        "--witness",
        "tool_receipt",
        "--json",
    ])
    .expect("parse blob_ref assert");
    if let Command::Assert(ref args) = assert_cli.command {
        run_assert_cmd(&store, args).expect("run_assert_cmd with blob_ref");
    } else {
        panic!("expected Assert command");
    }

    let ref_recall = build_recall_output(
        &store,
        &RecallArgs {
            query: "svc:cli_blob_ref_check artifact_pointer".to_string(),
            space: space.to_string(),
            scope: None,
            workspace: None,
            repo: None,
            task: None,
            session: None,
            symbols: vec!["svc:cli_blob_ref_check".to_string()],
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
    .expect("recall blob_ref atom");
    let matched = ref_recall
        .hits
        .iter()
        .find(|h| h.blob_refs.contains(&blob_id));
    assert!(matched.is_some());
}

#[test]
fn cli_compile_recall_explain_temporal_anchor_parity() {
    let dir = IsolatedTempDir::create("norma-cli-parity-temporal").expect("create temp dir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    let space = "cli-temporal-parity";

    let target_cli = Cli::try_parse_from([
        "norma",
        "assert",
        "--space",
        space,
        "--kind",
        "state",
        "--subject",
        "session:s1:user",
        "--slot",
        "content",
        "--value",
        "[2023-03-25 | s1 | user] I bought a vintage Leica rangefinder camera at the market.",
        "--witness",
        "tool_receipt",
    ])
    .expect("parse target assert");
    if let Command::Assert(ref args) = target_cli.command {
        run_assert_cmd(&store, args).expect("assert target");
    }

    for i in 0..16usize {
        let sess = format!("pad_{i:02}");
        let subject = format!("session:{sess}:user");
        let val = format!(
            "[2023-01-{:02} | {sess} | user] Note {i:02}: I bought standard studio notebook item_{i:02}.",
            (i % 28) + 1
        );
        let pad_cli = Cli::try_parse_from([
            "norma",
            "assert",
            "--space",
            space,
            "--kind",
            "state",
            "--subject",
            &subject,
            "--slot",
            "content",
            "--value",
            &val,
            "--witness",
            "tool_receipt",
        ])
        .expect("parse pad assert");
        if let Command::Assert(ref args) = pad_cli.command {
            run_assert_cmd(&store, args).expect("assert pad");
        }
    }

    let recall_cli = Cli::try_parse_from([
        "norma",
        "recall",
        "What did I buy two months ago?",
        "--space",
        space,
        "--question-date",
        "2023-05-25",
        "--limit",
        "5",
        "--json",
    ])
    .expect("parse recall with question-date");
    if let Command::Recall(ref args) = recall_cli.command {
        let out = build_recall_output(&store, args).expect("recall with question-date");
        assert!(!out.hits.is_empty());
        assert!(
            format!("{:?}", out.hits[0].atom).contains("vintage Leica"),
            "question-date should rank 2023-03-25 hit first: {:?}",
            out.hits[0].atom
        );
    } else {
        panic!("expected Recall command");
    }

    let explain_cli = Cli::try_parse_from([
        "norma",
        "--data-dir",
        dir.path().to_str().expect("dir str"),
        "explain",
        "What did I buy two months ago?",
        "--space",
        space,
        "--reference-timestamp-ms",
        "1684972800000",
        "--limit",
        "5",
        "--json",
    ])
    .expect("parse explain with reference-timestamp-ms");
    dispatch(explain_cli).expect("dispatch explain with reference-timestamp-ms");

    let compile_cli = Cli::try_parse_from([
        "norma",
        "--data-dir",
        dir.path().to_str().expect("dir str"),
        "compile",
        "--space",
        space,
        "--query",
        "What did I buy two months ago?",
        "--question-date",
        "2023-05-25",
        "--max-tokens",
        "350",
        "--prefix-ratio",
        "0.0",
        "--format",
        "json",
    ])
    .expect("parse compile with question-date");
    dispatch(compile_cli).expect("dispatch compile with question-date");
}
