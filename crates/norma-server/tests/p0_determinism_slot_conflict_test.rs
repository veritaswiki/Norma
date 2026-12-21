#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use norma_core::{JsonValue, json_obj, parse_json, to_json_string};
use norma_server::McpDispatcher;
use norma_store::{DurabilityMode, NormaStore, StoreConfig, TempDirGuard};

fn open_store(db_path: &Path) -> Arc<NormaStore> {
    Arc::new(
        NormaStore::open(StoreConfig::new(db_path).with_durability(DurabilityMode::Normal))
            .expect("open store"),
    )
}

fn call_tool(dispatcher: &McpDispatcher, tool: &str, args: JsonValue) -> JsonValue {
    let req = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": { "name": tool, "arguments": args }
    });
    dispatcher
        .handle_json_rpc(req, "test-harness", "p0-test", "sess-p0")
        .expect("json-rpc response")
}

fn payload(resp: &JsonValue) -> JsonValue {
    assert!(
        resp.get("error").is_none() && resp["result"]["isError"].as_bool() != Some(true),
        "unexpected mcp error: {resp}"
    );
    let text = resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("mcp tool text");
    parse_json(text).expect("parse payload json")
}

fn assert_state(
    dispatcher: &McpDispatcher,
    space: &str,
    repo: Option<&str>,
    subject: &str,
    slot: &str,
    value: &str,
) -> JsonValue {
    let mut args = json_obj!({
        "space_id": space,
        "kind": "state",
        "subject": subject,
        "slot": slot,
        "value": value,
        "witness_kind": "tool_receipt",
        "evidence_ref": "run:p0"
    });
    if let Some(r) = repo
        && let Some(obj) = args.as_object_mut()
    {
        obj.insert("repo".into(), JsonValue::from(r));
    }
    payload(&call_tool(dispatcher, "mem_assert", args))
}

fn compile(
    dispatcher: &McpDispatcher,
    space: &str,
    repo: Option<&str>,
    query: &str,
    report: bool,
) -> JsonValue {
    let mut args = json_obj!({
        "space_id": space,
        "query": query,
        "max_tokens": 512u32,
        "include_evidence_report": report
    });
    if let Some(r) = repo
        && let Some(obj) = args.as_object_mut()
    {
        obj.insert("repo".into(), JsonValue::from(r));
    }
    payload(&call_tool(dispatcher, "mem_compile", args))
}

#[test]
fn p0_1_reopen_parity_and_fresh_ingest_determinism() {
    let dir = TempDirGuard::new("p0_1_reopen_parity").expect("tempdir");
    let db_path = dir.path().join("parity.db");
    let space = "p0-parity";

    let (s1_default, s1_report);
    {
        let store = open_store(&db_path);
        let disp = McpDispatcher::new(Arc::clone(&store));
        assert_state(&disp, space, None, "session", "expiry", "tok10000001");
        assert_state(&disp, space, None, "log", "rotation", "tok10000002");
        assert_state(&disp, space, None, "scheduler", "quorum", "tok10000003");
        s1_default = compile(&disp, space, None, "image compression", false);
        s1_report = compile(&disp, space, None, "scheduler quorum", true);
    }

    let reopened = open_store(&db_path);
    let disp = McpDispatcher::new(Arc::clone(&reopened));
    let s2_default = compile(&disp, space, None, "image compression", false);
    let s2_report = compile(&disp, space, None, "scheduler quorum", true);

    assert_eq!(s1_default["full_text"], s2_default["full_text"]);
    assert_eq!(s1_report["full_text"], s2_report["full_text"]);
    assert_eq!(s1_report["evidence_report"], s2_report["evidence_report"]);
    assert!(
        !s2_default["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("tok10000001")
    );
    assert!(
        !s2_default["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("tok10000002")
    );

    let mut compiled_bodies = Vec::new();
    for run in 0..3 {
        let d = TempDirGuard::new(&format!("p0_1b_run_{run}")).expect("tempdir");
        let st = open_store(&d.path().join("lme.db"));
        let dp = McpDispatcher::new(Arc::clone(&st));
        for i in 0..16 {
            let _ = payload(&call_tool(
                &dp,
                "mem_assert",
                json_obj!({
                    "space_id": "lme",
                    "kind": "state",
                    "subject": (format!("session:s{i}:user")),
                    "slot": (format!("turn_{}", i + 1)),
                    "value": (format!("ordinary turn {i} discussing weather and travel plans")),
                    "cardinality": "set",
                    "witness_kind": "tool_receipt",
                    "evidence_ref": (format!("s{i}#1"))
                }),
            ));
        }
        let hex_miss = st
            .recall(&norma_store::RecallRequest::new(
                "lme",
                "river facade bedside feedback decaf beef",
            ))
            .expect("recall");
        assert_eq!(hex_miss.hits.len(), 0);
        let c = compile(&dp, "lme", None, "weather travel plans", false);
        let lines: Vec<String> = c["delta_block"]
            .as_str()
            .unwrap_or("")
            .lines()
            .filter(|l| !l.starts_with("[SCOPED") && !l.starts_with("[/SCOPED"))
            .map(|l| l.split_once("] ").map_or(l, |(_, r)| r).to_owned())
            .collect();
        assert!(!lines.is_empty());
        compiled_bodies.push(lines);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(compiled_bodies[0], compiled_bodies[1]);
    assert_eq!(compiled_bodies[1], compiled_bodies[2]);
}

#[test]
fn p0_2_near_miss_multi_slot_disjoint_and_anchor_sufficiency() {
    let dir = TempDirGuard::new("p0_2_slot_isolation").expect("tempdir");
    let store = open_store(&dir.path().join("slots.db"));
    let disp = McpDispatcher::new(Arc::clone(&store));
    let space = "p0-slots";

    assert_state(&disp, space, None, "scheduler", "heartbeat", "tok20000001");
    assert_state(&disp, space, None, "scheduler", "quorum", "tok20000002");
    assert_state(&disp, space, None, "scheduler", "drain", "tok20000003");
    assert_state(
        &disp,
        space,
        None,
        "gateway",
        "timeout-shadow",
        "tok20000004",
    );
    assert_state(
        &disp,
        space,
        None,
        "gateway-shadow",
        "timeout",
        "tok20000005",
    );
    assert_state(&disp, space, None, "session", "expiry", "tok20000006");

    for q in [
        "scheduler quorum",
        "What is the current scheduler quorum setting?",
    ] {
        let p_def = compile(&disp, space, None, q, false);
        let p_rep = compile(&disp, space, None, q, true);
        assert_eq!(p_def["full_text"], p_rep["full_text"]);
        let txt = p_rep["full_text"].as_str().unwrap_or("");
        assert!(txt.contains("tok20000002"), "missing target value for {q}");
        assert!(
            !txt.contains("tok20000001"),
            "leaked sibling heartbeat for {q}"
        );
        assert!(!txt.contains("tok20000003"), "leaked sibling drain for {q}");
        assert_eq!(p_rep["evidence_report"]["sufficient"].as_bool(), Some(true));
        assert_eq!(
            p_rep["evidence_report"]["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(false)
        );
    }

    for q in [
        "gateway timeout",
        "What is the current gateway timeout setting?",
        "image compression",
    ] {
        let p_def = compile(&disp, space, None, q, false);
        let p_rep = compile(&disp, space, None, q, true);
        assert_eq!(p_def["full_text"], p_rep["full_text"]);
        let txt = p_rep["full_text"].as_str().unwrap_or("");
        assert!(!txt.contains("tok20000004"), "near-miss leak for {q}");
        assert!(!txt.contains("tok20000005"), "near-miss leak for {q}");
        assert!(
            !txt.contains("tok20000006"),
            "suffix-collision leak for {q}"
        );
        assert_eq!(
            p_rep["evidence_report"]["sufficient"].as_bool(),
            Some(false)
        );
        assert_eq!(
            p_rep["evidence_report"]["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(true)
        );
    }
}

#[test]
fn p0_3_shadow_zero_leak_and_fork_unified_value_free_directive() {
    let dir = TempDirGuard::new("p0_3_conflict_unified").expect("tempdir");
    let store = open_store(&dir.path().join("conflict.db"));
    let disp = McpDispatcher::new(Arc::clone(&store));
    let space = "p0-conflict";

    assert_state(&disp, space, None, "release", "owner", "tok30000001");
    assert_state(&disp, space, None, "release", "owner", "tok30000002");
    assert_state(
        &disp,
        space,
        Some("local"),
        "release",
        "owner",
        "tok30000003",
    );

    assert_state(&disp, space, None, "replica", "region", "tok30000004");
    assert_state(&disp, space, None, "replica", "region", "tok30000005");

    for q in [
        "release owner",
        "What is the current release owner setting?",
    ] {
        let p_def = compile(&disp, space, Some("local"), q, false);
        let p_rep = compile(&disp, space, Some("local"), q, true);
        assert_eq!(p_def["full_text"], p_rep["full_text"]);
        let txt = p_rep["full_text"].as_str().unwrap_or("");
        assert!(txt.contains("tok30000003"));
        assert!(!txt.contains("tok30000001"));
        assert!(!txt.contains("tok30000002"));
        assert!(!txt.contains("[!CONFLICT"));
        assert_eq!(p_rep["evidence_report"]["sufficient"].as_bool(), Some(true));
        assert_eq!(
            p_rep["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(0)
        );
    }

    for q in [
        "replica region",
        "What is the current replica region setting?",
    ] {
        let p_def = compile(&disp, space, Some("local"), q, false);
        let p_rep = compile(&disp, space, Some("local"), q, true);
        assert_eq!(p_def["full_text"], p_rep["full_text"]);
        assert_eq!(p_def["delta_block"], p_rep["delta_block"]);
        assert_eq!(p_def["prefix_block"], p_rep["prefix_block"]);
        assert_eq!(p_def["prefix_hash"], p_rep["prefix_hash"]);
        assert_eq!(p_def["delta_exposed"].as_array().map(Vec::len), Some(0));
        assert_eq!(p_rep["delta_exposed"].as_array().map(Vec::len), Some(0));

        let full = p_rep["full_text"].as_str().unwrap_or("");
        assert!(full.contains(
            "[!CONFLICT slot=replica.region status=CONTESTED count=2 => ARBITRATION_REQUIRED]"
        ));
        let wire = to_json_string(&p_rep);
        assert!(!wire.contains("tok30000004"));
        assert!(!wire.contains("tok30000005"));
        assert_eq!(
            p_rep["evidence_report"]["sufficient"].as_bool(),
            Some(false)
        );
        assert_eq!(
            p_rep["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(2)
        );
        assert_eq!(
            p_rep["evidence_report"]["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(false)
        );
    }
}
