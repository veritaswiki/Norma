#![forbid(unsafe_code)]

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

use norma_core::compiler::shared_wire_prefix_bytes;
use norma_core::{
    AtomKind, AtomValue, Cardinality, FromJson, GuardPolarity, JsonValue, ScopeKey, WitnessKind,
    json_obj, parse_json, to_json_string,
};
use norma_server::schemas::tool_definitions;
use norma_server::{
    MAX_REQUEST_BODY_BYTES, McpDispatcher, STATUS_OK, UDS_IO_TIMEOUT, UdsConfig, UdsOpcode,
    read_nrm2_frame, spawn_uds, write_nrm2_frame,
};
use norma_store::{
    AssertRequest, CompileRequest, CompileResponse, NormaStore, StoreConfig, TempDirGuard,
};

fn open_temp_store(tmp: &TempDirGuard, name: &str) -> NormaStore {
    let Ok(store) = NormaStore::open(StoreConfig::new(tmp.path().join(name))) else {
        panic!("failed to open temp store {name}");
    };
    store
}

fn seed_hard_pinned_guard(store: &NormaStore, space: &str, target: &str, rule: &str, now_ms: i64) {
    let Ok(_) = store.assert_atom(AssertRequest {
        space_id: space.into(),
        scope: ScopeKey::global(),
        kind: AtomKind::Guard {
            target: target.into(),
            polarity: GuardPolarity::Require,
            rule: rule.into(),
            redirect: None,
            hard_pin: true,
        },
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "ce02:guard".into(),
        actor_harness: "ce02".into(),
        actor_agent: "tester".into(),
        session_id: "seed".into(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(now_ms),
    }) else {
        panic!("failed to seed hard-pinned guard {target}");
    };
}

fn seed_state(store: &NormaStore, space: &str, subject: &str, value: &str, now_ms: i64) {
    let Ok(_) = store.assert_atom(AssertRequest {
        space_id: space.into(),
        scope: ScopeKey::global(),
        kind: AtomKind::State {
            subject: subject.into(),
            slot: "status".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.into()),
        },
        witness_kind: WitnessKind::ToolReceipt,
        evidence_ref: "ce02:state".into(),
        actor_harness: "ce02".into(),
        actor_agent: "tester".into(),
        session_id: "seed".into(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(now_ms),
    }) else {
        panic!("failed to seed state {subject}");
    };
}

fn seed_kv_space(store: &NormaStore, space: &str) {
    let guards = [
        (
            "svc:ce02_guard_0",
            "enforce_byte_identical_frozen_prefix_before_dynamic_tail_pulse_for_kv_cache_phase_lock_0",
        ),
        (
            "svc:ce02_guard_1",
            "forbid_volatile_seq_tokens_lease_or_timestamp_headers_preceding_frozen_prefix_block_1",
        ),
        (
            "svc:ce02_guard_2",
            "require_blake3_prefix_hash_short_circuit_when_known_prefix_hash_matches_current_epoch_2",
        ),
        (
            "svc:ce02_guard_3",
            "require_deterministic_canonical_ordering_across_repeated_compile_turns_in_same_epoch_3",
        ),
        (
            "svc:ce02_guard_4",
            "require_lazy_handles_and_scoped_delta_to_occupy_only_the_dynamic_tail_after_prefix_4",
        ),
    ];
    for (idx, (target, rule)) in guards.iter().enumerate() {
        seed_hard_pinned_guard(
            store,
            space,
            target,
            rule,
            10_000 + i64::try_from(idx).unwrap_or(0),
        );
    }
    seed_state(store, space, "svc:delta_alpha", "alpha_route_ready", 10_100);
    seed_state(store, space, "svc:delta_beta", "beta_route_ready", 10_101);
    seed_state(store, space, "svc:delta_gamma", "gamma_route_ready", 10_102);
}

#[test]
fn kv_wire_split_and_prompt_place_frozen_prefix_at_byte_zero() {
    let Ok(tmp) = TempDirGuard::new("ce02_split") else {
        panic!("tempdir failed");
    };
    let store = open_temp_store(&tmp, "ce02_split");
    seed_kv_space(&store, "ce02-space");

    let mut req = CompileRequest::new("ce02-space");
    req.query = "svc:delta_alpha alpha_route_ready".into();
    req.budget_tokens = 1024;
    req.prefix_ratio_milli = 800;
    req.now_ms = Some(20_000);
    let Ok(resp) = store.compile(req) else {
        panic!("compile failed");
    };

    let (prefix, dynamic_tail) = resp.kv_wire_split();
    assert!(!prefix.is_empty());
    assert!(prefix.starts_with("[FROZEN_PREFIX]"));
    assert!(!prefix.contains("=== NORM/1"));
    assert!(!prefix.contains("seq="));
    assert!(!prefix.contains("tokens="));
    assert!(!prefix.contains("frame_id"));
    assert!(dynamic_tail.starts_with("=== NORM/1"));
    assert!(dynamic_tail.contains("[SCOPED_DELTA]"));

    let prompt = resp.kv_wire_prompt();
    assert!(prompt.starts_with("[FROZEN_PREFIX]"));
    assert_eq!(prompt, format!("{prefix}\n{dynamic_tail}"));

    assert_eq!(
        CompileResponse::shared_wire_prefix_ratio_milli("", ""),
        1_000
    );
    assert_eq!(
        CompileResponse::shared_wire_prefix_ratio_milli("abc", "abc"),
        1_000
    );
    assert_eq!(
        CompileResponse::shared_wire_prefix_ratio_milli("abcde", "abcdx"),
        800
    );
    assert_eq!(
        CompileResponse::shared_wire_prefix_ratio_milli("xyz", "abc"),
        0
    );
}

#[test]
fn same_epoch_distinct_queries_preserve_wire_prefix_above_80_percent() {
    let Ok(tmp) = TempDirGuard::new("ce02_ratio") else {
        panic!("tempdir failed");
    };
    let store = open_temp_store(&tmp, "ce02_ratio");
    seed_kv_space(&store, "ce02-space");

    let queries = [
        "svc:delta_alpha alpha_route_ready",
        "svc:delta_beta beta_route_ready",
        "svc:delta_gamma gamma_route_ready",
    ];
    let mut responses = Vec::with_capacity(queries.len());
    for (idx, q) in queries.iter().enumerate() {
        let mut req = CompileRequest::new("ce02-space");
        req.query = (*q).into();
        req.budget_tokens = 1024;
        req.prefix_ratio_milli = 800;
        req.now_ms = Some(30_000 + i64::try_from(idx).unwrap_or(0) * 1_000);
        let Ok(resp) = store.compile(req) else {
            panic!("compile failed for query {q}");
        };
        responses.push(resp);
    }

    let first = &responses[0];
    let (p0, _) = first.kv_wire_split();
    let w0 = first.kv_wire_prompt();
    assert!(p0.starts_with("[FROZEN_PREFIX]"));
    assert!(w0.starts_with("[FROZEN_PREFIX]"));

    for other in responses.iter().skip(1) {
        assert_ne!(first.frame_id, other.frame_id);
        assert_eq!(first.prefix_hash, other.prefix_hash);
        let (pi, _) = other.kv_wire_split();
        assert_eq!(p0, pi);
        let wi = other.kv_wire_prompt();
        assert!(wi.starts_with("[FROZEN_PREFIX]"));
        let ratio = CompileResponse::shared_wire_prefix_ratio_milli(&w0, &wi);
        assert!(
            ratio >= 800,
            "expected shared wire prefix ratio >= 800 milli, got {ratio}"
        );
    }
}

#[test]
fn known_prefix_hash_short_circuits_cleanly() {
    let Ok(tmp) = TempDirGuard::new("ce02_sc") else {
        panic!("tempdir failed");
    };
    let store = open_temp_store(&tmp, "ce02_short_circuit");
    seed_kv_space(&store, "ce02-space");

    let mut req1 = CompileRequest::new("ce02-space");
    req1.query = "svc:delta_alpha".into();
    req1.budget_tokens = 1024;
    req1.prefix_ratio_milli = 800;
    req1.now_ms = Some(40_000);
    let Ok(r1) = store.compile(req1) else {
        panic!("initial compile failed");
    };
    assert!(!r1.prefix_unchanged);
    assert!(!r1.prefix_block.is_empty());

    let mut req2 = CompileRequest::new("ce02-space");
    req2.query = "svc:delta_beta".into();
    req2.budget_tokens = 1024;
    req2.prefix_ratio_milli = 800;
    req2.known_prefix_hash = Some(r1.prefix_hash.clone());
    req2.now_ms = Some(41_000);
    let Ok(r2) = store.compile(req2) else {
        panic!("short-circuit compile failed");
    };
    assert!(r2.prefix_unchanged);
    assert!(r2.prefix_block.is_empty());
    let (prefix2, tail2) = r2.kv_wire_split();
    assert!(prefix2.is_empty());
    assert!(tail2.starts_with("=== NORM/1"));
    assert_eq!(r2.kv_wire_prompt(), tail2);
}

#[test]
fn mem_compile_schema_documents_kv_phase_lock_contract() {
    let defs = tool_definitions();
    let Some(compile_tool) = defs
        .iter()
        .find(|v| v.get("name").and_then(JsonValue::as_str) == Some("mem_compile"))
    else {
        panic!("mem_compile missing from tool_definitions");
    };
    let desc = compile_tool
        .get("description")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(desc.contains("prefix_block"));
    assert!(desc.contains("handles_block"));
    assert!(desc.contains("delta_block"));
    assert!(desc.contains("known_prefix_hash"));
}

fn seed_dense_kv_space(store: &NormaStore, space: &str) {
    for idx in 0..16usize {
        let target = format!("svc:ce02_wire_guard_{idx:02}");
        let rule = format!(
            "enforce_canonical_frozen_prefix_byte_order_zero_volatile_header_before_prefix_block_invariant_{idx:02}"
        );
        seed_hard_pinned_guard(
            store,
            space,
            &target,
            &rule,
            20_000 + i64::try_from(idx).unwrap_or(0),
        );
    }
    seed_state(store, space, "svc:turn_alpha", "alpha_ok", 20_100);
    seed_state(store, space, "svc:turn_beta", "beta_ok", 20_101);
    seed_state(store, space, "svc:turn_gamma", "gamma_ok", 20_102);
    seed_state(store, space, "svc:turn_delta", "delta_ok", 20_103);
}

fn wire_frozen_prefix_end_offset(raw_json: &str) -> usize {
    let Some(prefix_key_pos) = raw_json.find("\"prefix_block\":\"[FROZEN_PREFIX]") else {
        panic!("wire JSON missing canonical prefix_block at start: {raw_json}");
    };
    for volatile_key in [
        "\"frame_id\":",
        "\"tokens_used\":",
        "\"handles_block\":",
        "\"delta_block\":",
        "\"full_text\":",
    ] {
        if let Some(vpos) = raw_json.find(volatile_key) {
            assert!(
                vpos > prefix_key_pos,
                "volatile key {volatile_key} at {vpos} preceded prefix_block at {prefix_key_pos}"
            );
        }
    }
    let Some(tail_rel) = raw_json
        .get(prefix_key_pos..)
        .and_then(|s| s.find("[/FROZEN_PREFIX]\""))
    else {
        panic!("wire JSON missing closing [/FROZEN_PREFIX]\"");
    };
    prefix_key_pos + tail_rel + "[/FROZEN_PREFIX]\"".len()
}

fn post_uds_compile(sock_path: &Path, req_id: u64, body: &JsonValue) -> String {
    let payload = to_json_string(body);
    let mut stream = UnixStream::connect(sock_path).expect("connect uds");
    let _ = stream.set_read_timeout(Some(UDS_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(UDS_IO_TIMEOUT));
    write_nrm2_frame(
        &mut stream,
        UdsOpcode::Compile as u16,
        0,
        0,
        req_id,
        payload.as_bytes(),
    )
    .expect("write uds frame");
    let (hdr, resp_bytes) = read_nrm2_frame(&mut stream, MAX_REQUEST_BODY_BYTES)
        .expect("read uds frame")
        .expect("uds frame");
    assert_eq!(hdr.status_code, STATUS_OK);
    String::from_utf8(resp_bytes).expect("utf8 UDS body")
}

fn call_mcp_compile_raw(dispatcher: &McpDispatcher, id: i64, space: &str, query: &str) -> String {
    let req = json_obj!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": "mem_compile",
            "arguments": {
                "space_id": space,
                "query": query,
                "max_tokens": 2048u32,
                "prefix_ratio": 0.8f64
            }
        }
    });
    let Some(resp) = dispatcher.handle_json_rpc(req, "ce02-harness", "ce02-agent", "ce02-session")
    else {
        panic!("MCP tools/call returned None");
    };
    assert_eq!(resp["result"]["isError"].as_bool(), Some(false));
    let Some(text) = resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
    else {
        panic!("MCP tools/call missing content[0].text: {resp}");
    };
    text.to_owned()
}

#[test]
fn uds_and_mcp_wire_payloads_lock_frozen_prefix_90pct_and_rebase_atomically() {
    let Ok(tmp) = TempDirGuard::new("ce02_uds_mcp_wire") else {
        panic!("tempdir failed");
    };
    let store = Arc::new(open_temp_store(&tmp, "ce02_uds_mcp_wire"));
    seed_dense_kv_space(&store, "ce02-wire");

    let sock_path = tmp.path().join("norma.sock");
    let Ok(handle) = spawn_uds(Arc::clone(&store), UdsConfig::new(&sock_path)) else {
        panic!("spawn_uds failed");
    };
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    let queries = [
        "svc:turn_alpha alpha_ok",
        "svc:turn_beta beta_ok",
        "svc:turn_gamma gamma_ok",
    ];
    let mut uds_raws = Vec::with_capacity(queries.len());
    let mut mcp_raws = Vec::with_capacity(queries.len());
    for (idx, q) in queries.iter().enumerate() {
        let uds_body = post_uds_compile(
            &sock_path,
            idx as u64 + 1,
            &json_obj!({
                "space_id": "ce02-wire",
                "query": (*q),
                "max_tokens": 2048u32,
                "prefix_ratio": 0.8f64
            }),
        );
        uds_raws.push(uds_body);
        let mcp_body = call_mcp_compile_raw(
            &dispatcher,
            i64::try_from(idx + 1).unwrap_or(1),
            "ce02-wire",
            q,
        );
        mcp_raws.push(mcp_body);
    }

    let uds_prefix_bytes = wire_frozen_prefix_end_offset(&uds_raws[0]);
    let mcp_prefix_bytes = wire_frozen_prefix_end_offset(&mcp_raws[0]);
    assert_eq!(uds_prefix_bytes, mcp_prefix_bytes);
    assert_eq!(
        uds_raws[0].get(..uds_prefix_bytes),
        mcp_raws[0].get(..mcp_prefix_bytes),
        "UDS and MCP wire frozen prefixes must be byte-for-byte identical"
    );

    let decode_compile = |raw: &str, label: &str| -> CompileResponse {
        let v = parse_json(raw).unwrap_or_else(|e| panic!("parse {label} JSON failed: {e}"));
        CompileResponse::from_json(&v)
            .unwrap_or_else(|e| panic!("decode {label} CompileResponse failed: {e}"))
    };
    let uds_resp_0 = decode_compile(&uds_raws[0], "uds_raws[0]");
    let mcp_resp_0 = decode_compile(&mcp_raws[0], "mcp_raws[0]");
    let uds_prompt_0 = uds_resp_0.kv_wire_prompt();
    let mcp_prompt_0 = mcp_resp_0.kv_wire_prompt();

    for i in 1..queries.len() {
        let uds_shared = shared_wire_prefix_bytes(uds_raws[0].as_bytes(), uds_raws[i].as_bytes());
        assert!(
            uds_shared >= uds_prefix_bytes,
            "UDS wire_shared_prefix_bytes ({uds_shared}) < wire_prefix_bytes ({uds_prefix_bytes})"
        );
        let mcp_shared = shared_wire_prefix_bytes(mcp_raws[0].as_bytes(), mcp_raws[i].as_bytes());
        assert!(
            mcp_shared >= mcp_prefix_bytes,
            "MCP wire_shared_prefix_bytes ({mcp_shared}) < wire_prefix_bytes ({mcp_prefix_bytes})"
        );

        let uds_resp_i = decode_compile(&uds_raws[i], &format!("uds_raws[{i}]"));
        let mcp_resp_i = decode_compile(&mcp_raws[i], &format!("mcp_raws[{i}]"));
        assert_ne!(uds_resp_0.frame_id, uds_resp_i.frame_id);
        assert_eq!(uds_resp_0.prefix_hash, uds_resp_i.prefix_hash);
        assert_eq!(mcp_resp_0.prefix_hash, mcp_resp_i.prefix_hash);

        let uds_ratio = CompileResponse::shared_wire_prefix_ratio_milli(
            &uds_prompt_0,
            &uds_resp_i.kv_wire_prompt(),
        );
        let mcp_ratio = CompileResponse::shared_wire_prefix_ratio_milli(
            &mcp_prompt_0,
            &mcp_resp_i.kv_wire_prompt(),
        );
        assert!(
            uds_ratio >= 900,
            "expected UDS multi-turn KV wire prefix ratio >= 900 milli, got {uds_ratio}"
        );
        assert!(
            mcp_ratio >= 900,
            "expected MCP multi-turn KV wire prefix ratio >= 900 milli, got {mcp_ratio}"
        );
    }

    seed_hard_pinned_guard(
        &store,
        "ce02-wire",
        "svc:ce02_wire_guard_rebase",
        "atomic_epoch_rebase_advances_prefix_hash_and_relocks_new_epoch_prefix",
        20_200,
    );

    let rebase_uds_a = post_uds_compile(
        &sock_path,
        10,
        &json_obj!({
            "space_id": "ce02-wire",
            "query": "svc:turn_alpha alpha_ok",
            "max_tokens": 2048u32,
            "prefix_ratio": 0.8f64
        }),
    );
    let rebase_uds_b = post_uds_compile(
        &sock_path,
        11,
        &json_obj!({
            "space_id": "ce02-wire",
            "query": "svc:turn_delta delta_ok",
            "max_tokens": 2048u32,
            "prefix_ratio": 0.8f64
        }),
    );
    let rebase_mcp_a =
        call_mcp_compile_raw(&dispatcher, 10, "ce02-wire", "svc:turn_alpha alpha_ok");
    let rebase_mcp_b =
        call_mcp_compile_raw(&dispatcher, 11, "ce02-wire", "svc:turn_delta delta_ok");

    let r_ha = decode_compile(&rebase_uds_a, "rebase_uds_a");
    let r_hb = decode_compile(&rebase_uds_b, "rebase_uds_b");
    assert_ne!(r_ha.prefix_hash, uds_resp_0.prefix_hash);
    assert_eq!(r_ha.prefix_hash, r_hb.prefix_hash);

    let new_uds_pfx = wire_frozen_prefix_end_offset(&rebase_uds_a);
    let new_mcp_pfx = wire_frozen_prefix_end_offset(&rebase_mcp_a);
    assert_eq!(new_uds_pfx, new_mcp_pfx);
    assert!(
        shared_wire_prefix_bytes(rebase_uds_a.as_bytes(), rebase_uds_b.as_bytes()) >= new_uds_pfx
    );
    assert!(
        shared_wire_prefix_bytes(rebase_mcp_a.as_bytes(), rebase_mcp_b.as_bytes()) >= new_mcp_pfx
    );
    let rebase_ratio = CompileResponse::shared_wire_prefix_ratio_milli(
        &r_ha.kv_wire_prompt(),
        &r_hb.kv_wire_prompt(),
    );
    assert!(
        rebase_ratio >= 900,
        "expected post-rebase KV wire prefix ratio >= 900 milli, got {rebase_ratio}"
    );

    handle.shutdown().expect("shutdown uds");
}
