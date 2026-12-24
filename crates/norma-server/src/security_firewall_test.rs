use std::collections::BTreeSet;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use norma_core::{
    AtomKind, AtomValue, Cardinality, JsonValue, ScopeKey, WitnessKind, json_obj, parse_json,
    parse_json_slice, to_json_string,
};
use norma_store::{AssertRequest, MAX_DEREF_BYTES, NormaStore, StoreConfig, TempDirGuard};

use crate::auth_policy::{
    AuthFailure, AuthPolicyTable, CallerContext, ScopedKeyRecord, SpacePermission,
};
use crate::firewall::{ServerMetrics, inspect_ingress_text, scrub_egress_json, scrub_text_unified};
use crate::mcp_dispatch::{
    JSONRPC_FORBIDDEN, JSONRPC_SECRET_REJECTED, MAX_DEREF_HANDLES, McpDispatcher, current_unix_ms,
};
use crate::service::batch::MAX_UDS_ASSERT_BATCH_ITEMS;
use crate::service::uds_ops::{run_assert_batch_op, run_compile_op, run_deref_op, run_status_op};
use crate::service::{NormaService, ServiceError};
use crate::stdio::{StdioConfig, run_stdio_io};
use crate::uds::{
    MAX_UDS_FRAME_BYTES, Nrm2Header, STATUS_PAYLOAD_TOO_LARGE, STATUS_SECRET_REJECTED,
    UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame, spawn_uds, write_nrm2_frame,
};
use crate::{MAX_REQUEST_BODY_BYTES, MCP_PROTOCOL_VERSION};

fn synthetic_aws_canary() -> String {
    ["AKIA", "IOSFODNN7", "EXAMPLE"].concat()
}

fn synthetic_gh_canary() -> String {
    ["ghp", "_", &"x".repeat(36)].concat()
}

fn synthetic_secret_placeholder() -> String {
    ["@secret", ":local/stripe_api_key"].concat()
}

fn open_seeded_store() -> (TempDirGuard, Arc<NormaStore>, String, String, String) {
    let dir = TempDirGuard::new("norma_sec_fw").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open store"));
    let wb = store
        .assert_atom(AssertRequest::new(
            "team-doc",
            ScopeKey::global(),
            AtomKind::State {
                subject: "wb:svc".into(),
                slot: "host".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("team-doc-secret-topology".into()),
            },
            WitnessKind::ToolReceipt,
        ))
        .expect("seed team-doc");
    let ops = store
        .assert_atom(AssertRequest::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: "ops:svc".into(),
                slot: "host".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("infra-lab-private-topology".into()),
            },
            WitnessKind::ToolReceipt,
        ))
        .expect("seed infra-lab");
    let ops_blob = store
        .put_blob(norma_store::PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: norma_core::BlobKind::DiagnosticLog,
            hint: "ops-private-log".into(),
            data: b"infra-lab internal kernel trace".to_vec(),
            actor_harness: "test".into(),
            actor_agent: "seed".into(),
            session_id: "seed".into(),
            now_ms: None,
        })
        .expect("seed ops blob");
    (
        dir,
        store,
        wb.atom.atom_id,
        ops.atom.atom_id,
        ops_blob.blob_id,
    )
}

fn rpc_with_caller(
    disp: &McpDispatcher,
    caller: &CallerContext,
    metrics: Option<&Arc<ServerMetrics>>,
    body: JsonValue,
) -> JsonValue {
    disp.handle_json_rpc_with_caller(body, "sec-test", "agent", "sess", caller, metrics.cloned())
        .expect("rpc resp")
}

#[test]
fn f1_f2_auth_policy_enforced_expiry_and_revocation() {
    let now = current_unix_ms();
    let tok_ok = ["nk", "_ok_", "1122"].concat();
    let tok_exp = ["nk", "_exp_", "3344"].concat();
    let tok_rev = ["nk", "_rev_", "5566"].concat();

    let rec_ok = ScopedKeyRecord::from_plaintext_token(
        "k_ok",
        &tok_ok,
        vec!["team-doc".into()],
        vec![SpacePermission::Read, SpacePermission::Write],
        true,
    );
    let mut rec_exp = ScopedKeyRecord::from_plaintext_token(
        "k_exp",
        &tok_exp,
        vec!["team-doc".into()],
        vec![SpacePermission::Read],
        false,
    );
    rec_exp.expires_at_ms = Some(now - 1);
    let mut rec_rev = ScopedKeyRecord::from_plaintext_token(
        "k_rev",
        &tok_rev,
        vec!["team-doc".into()],
        vec![SpacePermission::Read],
        false,
    );
    rec_rev.revoked = true;

    let table = AuthPolicyTable::enforced(vec![rec_ok, rec_exp, rec_rev]);
    assert!(table.is_enforced());
    assert!(table.authenticate_bearer(&tok_ok, now).is_ok());
    assert_eq!(
        table.authenticate_bearer(&tok_exp, now),
        Err(AuthFailure::Expired)
    );
    assert_eq!(
        table.authenticate_bearer(&tok_rev, now),
        Err(AuthFailure::Revoked)
    );
    assert_eq!(
        table.authenticate_bearer("nk_wrong_9999", now),
        Err(AuthFailure::MissingOrInvalid)
    );
}

#[test]
fn f3_f4_f5_f6_space_isolation_non_enumeration_idor_and_write_denial() {
    let (_dir, store, wb_atom_id, ops_atom_id, ops_blob_id) = open_seeded_store();
    let disp = McpDispatcher::new(Arc::clone(&store));
    let metrics = Arc::new(ServerMetrics::new());

    let wb_caller = CallerContext {
        key_id: "wb_ro".into(),
        allowed_spaces: BTreeSet::from(["team-doc".into()]),
        allow_all_spaces: false,
        permissions: BTreeSet::from([SpacePermission::Read]),
        strict_ingress_reject: true,
    };

    let cross_compile = rpc_with_caller(
        &disp,
        &wb_caller,
        Some(&metrics),
        json_obj!({
            "jsonrpc": "2.0",
            "id": 1i64,
            "method": "tools/call",
            "params": {
                "name": "mem_compile",
                "arguments": { "space_id": "infra-lab", "query": "topology" }
            }
        }),
    );
    assert_eq!(
        cross_compile
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_FORBIDDEN)
    );

    let cross_deref = rpc_with_caller(
        &disp,
        &wb_caller,
        Some(&metrics),
        json_obj!({
            "jsonrpc": "2.0",
            "id": 2i64,
            "method": "tools/call",
            "params": {
                "name": "mem_deref",
                "arguments": { "atom_ids": [ops_atom_id], "blob_ids": [ops_blob_id] }
            }
        }),
    );
    assert_eq!(
        cross_deref
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_FORBIDDEN)
    );

    let wb_status = rpc_with_caller(
        &disp,
        &wb_caller,
        Some(&metrics),
        json_obj!({
            "jsonrpc": "2.0",
            "id": 3i64,
            "method": "tools/call",
            "params": { "name": "mem_status", "arguments": {} }
        }),
    );
    let wb_status_str = to_json_string(&wb_status);
    assert!(!wb_status_str.contains("infra-lab"));
    assert!(wb_status_str.contains("team-doc"));

    let ro_write = rpc_with_caller(
        &disp,
        &wb_caller,
        Some(&metrics),
        json_obj!({
            "jsonrpc": "2.0",
            "id": 4i64,
            "method": "tools/call",
            "params": {
                "name": "mem_assert",
                "arguments": {
                    "space_id": "team-doc",
                    "kind": "state",
                    "subject": "s",
                    "slot": "k",
                    "value": "denied",
                    "witness_kind": "tool_receipt"
                }
            }
        }),
    );
    assert_eq!(
        ro_write.pointer("/error/code").and_then(JsonValue::as_i64),
        Some(JSONRPC_FORBIDDEN)
    );

    let ok_deref = rpc_with_caller(
        &disp,
        &wb_caller,
        Some(&metrics),
        json_obj!({
            "jsonrpc": "2.0",
            "id": 5i64,
            "method": "tools/call",
            "params": {
                "name": "mem_deref",
                "arguments": { "atom_ids": [wb_atom_id] }
            }
        }),
    );
    assert!(ok_deref.get("error").is_none());

    let snap = metrics.snapshot();
    assert!(snap["space_denied_total"].as_u64().unwrap_or(0) >= 3);
}

#[test]
fn f7_f8_bidirectional_redaction_firewall_ingress_and_egress() {
    let (_dir, store, _, _, _) = open_seeded_store();
    let disp = McpDispatcher::new(Arc::clone(&store));
    let metrics = Arc::new(ServerMetrics::new());
    let strict_admin = CallerContext::local_admin_with_strict(true);

    let aws = synthetic_aws_canary();
    let gh = synthetic_gh_canary();
    let ph = synthetic_secret_placeholder();

    for (idx, canary) in [aws.clone(), gh.clone(), ph.clone()].iter().enumerate() {
        let resp = rpc_with_caller(
            &disp,
            &strict_admin,
            Some(&metrics),
            json_obj!({
                "jsonrpc": "2.0",
                "id": (10 + idx as i64),
                "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": "team-doc",
                        "kind": "state",
                        "subject": "canary",
                        "slot": "tok",
                        "value": (canary.as_str()),
                        "witness_kind": "tool_receipt"
                    }
                }
            }),
        );
        assert_eq!(
            resp.pointer("/error/code").and_then(JsonValue::as_i64),
            Some(JSONRPC_SECRET_REJECTED)
        );
        assert!(!to_json_string(&resp).contains(canary));
    }

    assert!(inspect_ingress_text("value", &aws, true).is_err());
    let batch_body = to_json_string(&json_obj!({
        "space_id": "team-doc",
        "items": [{
            "kind": "state",
            "subject": "b",
            "slot": "s",
            "value": (gh.as_str())
        }]
    }));
    let batch_err =
        run_assert_batch_op(&store, &strict_admin, Some(&metrics), batch_body.as_bytes())
            .expect_err("strict batch must reject secret");
    assert!(matches!(batch_err, ServiceError::SecretRejected(_)));
    assert!(
        metrics.snapshot()["redaction_firewall_hits_total"]
            .as_u64()
            .unwrap_or(0)
            >= 4
    );
}

#[test]
fn pr53_mcp_attribution_verdict_and_learning_edge_write_gate_fail_closed() {
    let dir = TempDirGuard::new("norma_pr53").expect("tempdir");
    let store = Arc::new(NormaStore::open(StoreConfig::new(dir.path())).expect("open store"));
    let disp = McpDispatcher::new(Arc::clone(&store));
    let caller = CallerContext::local_admin_with_strict(true);

    for (idx, (witness, verdict)) in [
        ("tool_receipt", "confounded"),
        ("tool_receipt", "no_entry"),
        ("principal_directive", "confounded"),
        ("principal_directive", "no_entry"),
    ]
    .iter()
    .enumerate()
    {
        let parsed = rpc_with_caller(
            &disp,
            &caller,
            None,
            json_obj!({
                "jsonrpc": "2.0",
                "id": (10 + idx as i64),
                "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": "team-doc",
                        "kind": "guard",
                        "target": "pr53_blocked",
                        "polarity": "forbid",
                        "rule": "unattributed_promotion",
                        "redirect": "require_attributed_verdict",
                        "witness_kind": (*witness),
                        "attribution_verdict": (*verdict),
                        "learning_failure_pattern": "flaky_ci",
                        "learning_root_cause": "confounded_noise",
                        "learning_splitter_rule_update": "gate_e2_writes"
                    }
                }
            }),
        );
        assert_eq!(parsed["result"]["isError"].as_bool(), Some(true));
    }

    let missing_verdict = rpc_with_caller(
        &disp,
        &caller,
        None,
        json_obj!({
            "jsonrpc": "2.0",
            "id": 20i64,
            "method": "tools/call",
            "params": {
                "name": "mem_assert",
                "arguments": {
                    "space_id": "team-doc",
                    "kind": "guard",
                    "target": "pr53_missing_v",
                    "polarity": "require",
                    "rule": "always_attribute",
                    "witness_kind": "tool_receipt",
                    "learning_failure_pattern": "missing_verdict",
                    "learning_root_cause": "omitted_param",
                    "learning_splitter_rule_update": "reject_e2_without_verdict"
                }
            }
        }),
    );
    assert_eq!(missing_verdict["result"]["isError"].as_bool(), Some(true));

    let partial = rpc_with_caller(
        &disp,
        &caller,
        None,
        json_obj!({
            "jsonrpc": "2.0",
            "id": 21i64,
            "method": "tools/call",
            "params": {
                "name": "mem_assert",
                "arguments": {
                    "space_id": "team-doc",
                    "kind": "guard",
                    "target": "pr53_partial",
                    "polarity": "require",
                    "rule": "complete_edge",
                    "witness_kind": "tool_receipt",
                    "attribution_verdict": "attributed",
                    "learning_failure_pattern": "partial_edge",
                    "learning_root_cause": "missing_third_field"
                }
            }
        }),
    );
    assert_eq!(partial["result"]["isError"].as_bool(), Some(true));

    let synth_secret = synthetic_gh_canary();
    let secret_json = rpc_with_caller(
        &disp,
        &caller,
        None,
        json_obj!({
            "jsonrpc": "2.0",
            "id": 22i64,
            "method": "tools/call",
            "params": {
                "name": "mem_assert",
                "arguments": {
                    "space_id": "team-doc",
                    "kind": "guard",
                    "target": "pr53_secret",
                    "polarity": "require",
                    "rule": "no_secrets",
                    "witness_kind": "tool_receipt",
                    "attribution_verdict": "attributed",
                    "learning_failure_pattern": "leak_attempt",
                    "learning_root_cause": (synth_secret.clone()),
                    "learning_splitter_rule_update": "block_secret"
                }
            }
        }),
    );
    assert_eq!(
        secret_json["error"]["code"].as_i64(),
        Some(JSONRPC_SECRET_REJECTED)
    );
    assert!(!to_json_string(&secret_json).contains(&synth_secret));

    let pre = store
        .status(norma_store::StatusRequest {
            space_id: Some("team-doc".into()),
            ..Default::default()
        })
        .expect("pre status");
    assert_eq!(pre.total_atoms, 0);

    let ok_json = rpc_with_caller(
        &disp,
        &caller,
        None,
        json_obj!({
            "jsonrpc": "2.0",
            "id": 23i64,
            "method": "tools/call",
            "params": {
                "name": "mem_assert",
                "arguments": {
                    "space_id": "team-doc",
                    "kind": "guard",
                    "target": "pr53_valid",
                    "polarity": "forbid",
                    "rule": "promote_without_attribution",
                    "redirect": "verify_causal_attribution_first",
                    "witness_kind": "tool_receipt",
                    "attribution_verdict": "attributed",
                    "learning_failure_pattern": "spurious_rule_drift",
                    "learning_root_cause": "missing_causal_verdict_gate",
                    "learning_splitter_rule_update": "enforce_attributed_learning_edge_for_e2_e3"
                }
            }
        }),
    );
    assert_ne!(ok_json["result"]["isError"].as_bool(), Some(true));
    let post = store
        .status(norma_store::StatusRequest {
            space_id: Some("team-doc".into()),
            ..Default::default()
        })
        .expect("post status");
    assert_eq!(post.total_atoms, 1);
}

#[test]
fn f13_fail_closed_malformed_scoped_key_and_f14_escalation_defense() {
    let tok = ["nk", "_malformed_", "9090"].concat();
    let now = current_unix_ms();
    for rec in [
        ScopedKeyRecord::from_plaintext_token("k_no_perms", &tok, ["team-doc".into()], [], true),
        ScopedKeyRecord::from_plaintext_token(
            "k_no_spaces",
            &tok,
            Vec::<String>::new(),
            [SpacePermission::Read],
            true,
        ),
        ScopedKeyRecord::from_plaintext_token(
            "   ",
            &tok,
            ["team-doc".into()],
            [SpacePermission::Read],
            true,
        ),
    ] {
        let pol = AuthPolicyTable::enforced(vec![rec]);
        assert_eq!(
            pol.authenticate_bearer(&tok, now),
            Err(AuthFailure::MissingOrInvalid)
        );
    }

    let (_dir, store, _wb_id, ops_atom_id, _ops_blob_id) = open_seeded_store();
    let disp = McpDispatcher::new(Arc::clone(&store));
    let wb_rwt = CallerContext {
        key_id: "wb_rwt".into(),
        allowed_spaces: BTreeSet::from(["team-doc".into()]),
        allow_all_spaces: false,
        permissions: BTreeSet::from([
            SpacePermission::Read,
            SpacePermission::Write,
            SpacePermission::Transition,
        ]),
        strict_ingress_reject: true,
    };

    let cross_transition = rpc_with_caller(
        &disp,
        &wb_rwt,
        None,
        json_obj!({
            "jsonrpc": "2.0",
            "id": 1i64,
            "method": "tools/call",
            "params": {
                "name": "mem_transition",
                "arguments": {
                    "space_id": "infra-lab",
                    "atom_id": ops_atom_id,
                    "action": "retract",
                    "witness_kind": "tool_receipt"
                }
            }
        }),
    );
    assert_eq!(
        cross_transition
            .pointer("/error/code")
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_FORBIDDEN)
    );

    let dummy_cache = std::sync::Mutex::new(None);
    let (st_val, _) =
        run_status_op(&store, &wb_rwt, None, &dummy_cache, "/tmp/n.sock").expect("status");
    assert!(!to_json_string(&st_val).contains("infra-lab"));
}

#[test]
fn f15_uds_and_mcp_stdio_bidirectional_redaction_parity() {
    let dir = TempDirGuard::new("norma_f15_redaction").expect("tempdir");
    let store = Arc::new(
        NormaStore::open(
            StoreConfig::new(dir.path()).with_redact_mode(norma_core::RedactMode::StrictReject),
        )
        .expect("open"),
    );
    let sock_path = dir.path().join("norma.sock");
    let handle = spawn_uds(
        Arc::clone(&store),
        UdsConfig::new(&sock_path).with_strict_ingress_reject(true),
    )
    .expect("spawn_uds");

    let gh = synthetic_gh_canary();
    let req = to_json_string(&json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": {
            "name": "mem_assert",
            "arguments": {
                "space_id": "team-doc",
                "kind": "state",
                "subject": "sec",
                "slot": "k",
                "value": (gh.as_str()),
                "witness_kind": "tool_receipt"
            }
        }
    }));

    let mut s = UnixStream::connect(&sock_path).expect("connect");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    write_nrm2_frame(&mut s, UdsOpcode::ToolCall as u16, 0, 0, 1, req.as_bytes()).expect("write");
    let (hdr, body) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read")
        .expect("frame");
    assert_eq!(hdr.status_code, STATUS_SECRET_REJECTED);
    assert!(!String::from_utf8_lossy(&body).contains(&gh));
    drop(s);
    handle.shutdown().expect("shutdown");

    let stdio_in = format!("{req}\n");
    let mut stdio_out = Vec::new();
    run_stdio_io(
        store,
        StdioConfig::default(),
        BufReader::new(stdio_in.as_bytes()),
        &mut stdio_out,
    )
    .expect("stdio");
    let stdio_text = String::from_utf8(stdio_out).expect("utf8");
    let stdio_val = parse_json(stdio_text.trim()).expect("stdio json");
    assert_eq!(
        stdio_val.pointer("/error/code").and_then(JsonValue::as_i64),
        Some(JSONRPC_SECRET_REJECTED)
    );
    assert!(!stdio_text.contains(&gh));
}

#[test]
fn f16_oversized_frame_batch_and_deref_handle_bounds_rejected() {
    let (_dir, store, _, _, _) = open_seeded_store();
    let caller = CallerContext::local_admin();
    let sock_dir = TempDirGuard::new("norma_f16_uds").expect("tempdir");
    let sock_path = sock_dir.path().join("norma.sock");
    let handle = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)).expect("spawn_uds");

    let mut s = UnixStream::connect(&sock_path).expect("connect");
    let _ = s.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(UDS_IO_TIMEOUT));
    let hdr_big = Nrm2Header::new(
        UdsOpcode::Compile as u16,
        0,
        0,
        u32::try_from(MAX_REQUEST_BODY_BYTES + 64).expect("len"),
        1,
    );
    std::io::Write::write_all(&mut s, &hdr_big.encode()).expect("write hdr");
    std::io::Write::flush(&mut s).expect("flush");
    let (hdr, _) = read_nrm2_frame(&mut s, MAX_REQUEST_BODY_BYTES)
        .expect("read")
        .expect("frame");
    assert_eq!(hdr.status_code, STATUS_PAYLOAD_TOO_LARGE);
    drop(s);
    handle.shutdown().expect("shutdown");

    assert_eq!(MAX_UDS_FRAME_BYTES, 16 * 1024 * 1024);

    let too_many_items: Vec<JsonValue> = (0..=MAX_UDS_ASSERT_BATCH_ITEMS)
        .map(|i| {
            json_obj!({
                "kind": "state",
                "subject": (format!("s_{i}")),
                "slot": "k",
                "value": "v"
            })
        })
        .collect();
    let batch_raw = to_json_string(&json_obj!({
        "space_id": "team-doc",
        "items": (JsonValue::Array(too_many_items))
    }));
    assert!(run_assert_batch_op(&store, &caller, None, batch_raw.as_bytes()).is_err());

    let too_many_ids: Vec<JsonValue> = (0..=MAX_DEREF_HANDLES)
        .map(|i| JsonValue::String(format!("id_{i}")))
        .collect();
    let deref_raw = to_json_string(&json_obj!({
        "atom_ids": (JsonValue::Array(too_many_ids)),
        "byte_limit": (MAX_DEREF_BYTES as u64)
    }));
    assert!(run_deref_op(&store, &caller, None, deref_raw.as_bytes()).is_err());

    let bad_compile = run_compile_op(
        &store,
        &Arc::new(crate::embed_spi::EmbedSpiClient::disabled()),
        &caller,
        None,
        b"{bad",
    );
    assert!(bad_compile.is_err());
    let _ = parse_json_slice(b"{}").expect("ok");
}

#[test]
fn f17_formal_property_invariants_zero_bypass_redaction_and_space_isolation() {
    let canaries = [
        synthetic_aws_canary(),
        synthetic_gh_canary(),
        synthetic_secret_placeholder(),
        ["sk", "-", "proj-", &"a".repeat(32)].concat(),
    ];
    for idx in 0..64usize {
        let canary = &canaries[idx % canaries.len()];
        let text = format!("prefix_{idx} {canary} suffix_{idx}");
        let scrubbed = scrub_text_unified(&text);
        assert!(
            !scrubbed.contains(canary.as_str()),
            "zero-bypass invariant violated for text idx={idx}"
        );

        let mut payload = json_obj!({
            "nested": [
                { "msg": (text.clone()) },
                { "err": (format!("error: {canary}")) }
            ]
        });
        scrub_egress_json(&mut payload, None, "prop-key", "prop-scope");
        assert!(
            !to_json_string(&payload).contains(canary.as_str()),
            "zero-bypass invariant violated for json idx={idx}"
        );
    }

    let universe = ["team-doc", "infra-lab", "sim", "global", "scratch"];
    let all_perms = [
        SpacePermission::Read,
        SpacePermission::Write,
        SpacePermission::Transition,
    ];
    for mask in 1u8..32u8 {
        let allowed_spaces: BTreeSet<String> = universe
            .iter()
            .enumerate()
            .filter(|(bit, _)| (mask & (1 << bit)) != 0)
            .map(|(_, s)| (*s).to_string())
            .collect();
        for pmask in 1u8..8u8 {
            let permissions: BTreeSet<SpacePermission> = all_perms
                .iter()
                .enumerate()
                .filter(|(bit, _)| (pmask & (1 << bit)) != 0)
                .map(|(_, p)| *p)
                .collect();
            let caller = CallerContext {
                key_id: format!("prop_{mask}_{pmask}"),
                allowed_spaces: allowed_spaces.clone(),
                allow_all_spaces: false,
                permissions: permissions.clone(),
                strict_ingress_reject: true,
            };
            for sp in universe {
                for perm in all_perms {
                    let expected = allowed_spaces.contains(sp) && permissions.contains(&perm);
                    assert_eq!(
                        caller.require(sp, perm).is_ok(),
                        expected,
                        "space-isolation invariant violated for mask={mask} pmask={pmask} sp={sp}"
                    );
                }
            }
            let filtered =
                caller.filter_spaces(universe.iter().map(|s| (*s).to_string()).collect());
            assert!(filtered.iter().all(|s| allowed_spaces.contains(s)));
            assert_eq!(filtered.len(), allowed_spaces.len());
        }
    }

    assert_eq!(MCP_PROTOCOL_VERSION, "2025-03-26");
    assert!(
        NormaService::new(&open_seeded_store().1, &CallerContext::local_admin(), None)
            .req_perm(None, SpacePermission::Read)
            .is_ok()
    );
}
