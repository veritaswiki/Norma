#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use norma_core::{JsonValue, json_obj, parse_json, to_json_string};
use norma_server::{
    AuthPolicyTable, CallerContext, McpDispatcher, ScopedKeyRecord, SpacePermission,
};
use norma_store::{DurabilityMode, NormaStore, StoreConfig, TempDirGuard};

fn open_store_at(db_path: &Path) -> Arc<NormaStore> {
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
        .handle_json_rpc(req, "test-harness", "conflict-test", "sess-conflict")
        .expect("json-rpc response")
}

fn call_tool_as(
    dispatcher: &McpDispatcher,
    caller: &CallerContext,
    tool: &str,
    args: JsonValue,
) -> JsonValue {
    let req = json_obj!({
        "jsonrpc": "2.0",
        "id": 1i64,
        "method": "tools/call",
        "params": { "name": tool, "arguments": args }
    });
    dispatcher
        .handle_json_rpc_with_caller(
            req,
            "test-harness",
            "conflict-test",
            "sess-conflict",
            caller,
            None,
        )
        .expect("json-rpc response")
}

fn is_mcp_error(resp: &JsonValue) -> bool {
    resp.get("error").is_some() || resp["result"]["isError"].as_bool() == Some(true)
}

fn extract_payload(resp: &JsonValue) -> JsonValue {
    assert!(!is_mcp_error(resp), "unexpected mcp error: {resp}");
    let text = resp["result"]["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
        .expect("mcp tool text payload");
    parse_json(text).expect("parse tool json payload")
}

fn assert_state(
    dispatcher: &McpDispatcher,
    space: &str,
    subject: &str,
    slot: &str,
    value: &str,
) -> JsonValue {
    extract_payload(&call_tool(
        dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space,
            "kind": "state",
            "subject": subject,
            "slot": slot,
            "value": value,
            "witness_kind": "tool_receipt",
            "evidence_ref": "run:check"
        }),
    ))
}

fn compile_with_report(dispatcher: &McpDispatcher, space: &str, query: &str) -> JsonValue {
    call_tool(
        dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": query,
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    )
}

fn contested_derefs(report: &JsonValue) -> Vec<&JsonValue> {
    report["recommended_derefs"]
        .as_array()
        .expect("recommended_derefs array")
        .iter()
        .filter(|d| d["kind"].as_str() == Some("contested_conflict"))
        .collect()
}

fn assert_no_atoms_exposed(payload: &JsonValue) {
    assert_eq!(payload["pinned_prefix"].as_array().map(Vec::len), Some(0));
    assert_eq!(payload["delta_exposed"].as_array().map(Vec::len), Some(0));
}

#[test]
fn contested_single_state_writes_2_to_6_report_arbitration_and_survive_restart() {
    let dir = TempDirGuard::new("compile_conflict_2_to_6").expect("tempdir");
    let db_path = dir.path().join("conflict.db");
    let space = "plain";
    let values: Vec<String> = (1..=6)
        .map(|n| format!("opaque_release_val_{n:02}"))
        .collect();

    let mut expected_cg = String::new();
    {
        let store = open_store_at(&db_path);
        let dispatcher = McpDispatcher::new(Arc::clone(&store));

        let a1 = assert_state(&dispatcher, space, "artifact", "retention", &values[0]);
        assert_eq!(a1["atom"]["status"].as_str(), Some("active"));

        let c1 = extract_payload(&compile_with_report(
            &dispatcher,
            space,
            "artifact retention",
        ));
        assert!(c1["full_text"].as_str().unwrap_or("").contains(&values[0]));
        assert_eq!(c1["evidence_report"]["sufficient"].as_bool(), Some(true));
        assert_eq!(
            c1["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(0)
        );
        assert!(contested_derefs(&c1["evidence_report"]).is_empty());

        for (idx, val) in values.iter().enumerate().skip(1) {
            let write_num = (idx + 1) as u64;
            let aw = assert_state(&dispatcher, space, "artifact", "retention", val);
            assert_eq!(aw["atom"]["status"].as_str(), Some("contested"));
            let cg = aw["atom"]["conflict_group"]
                .as_str()
                .expect("conflict_group")
                .to_owned();
            if expected_cg.is_empty() {
                expected_cg = cg;
            } else {
                assert_eq!(cg, expected_cg);
            }

            let p_no_flag = extract_payload(&call_tool(
                &dispatcher,
                "mem_compile",
                json_obj!({
                    "space_id": space,
                    "query": "artifact retention",
                    "max_tokens": 512u32
                }),
            ));
            assert!(p_no_flag.get("evidence_report").is_none());
            assert_no_atoms_exposed(&p_no_flag);

            let raw_opt_in = compile_with_report(&dispatcher, space, "artifact retention");
            let serialized = to_json_string(&raw_opt_in);
            for secret_val in &values {
                assert!(
                    !serialized.contains(secret_val),
                    "must never leak contested value {secret_val} on write #{write_num}"
                );
            }
            let p = extract_payload(&raw_opt_in);
            assert_no_atoms_exposed(&p);
            assert_eq!(p["full_text"], p_no_flag["full_text"]);
            assert_eq!(p["prefix_block"], p_no_flag["prefix_block"]);
            assert_eq!(p["delta_block"], p_no_flag["delta_block"]);
            assert_eq!(p["prefix_hash"], p_no_flag["prefix_hash"]);

            let rep = &p["evidence_report"];
            assert_eq!(rep["sufficient"].as_bool(), Some(false));
            assert_eq!(
                rep["epistemic_signal"]["contested_count"].as_u64(),
                Some(write_num)
            );
            assert_eq!(
                rep["epistemic_signal"]["active_evidence_count"].as_u64(),
                Some(0)
            );
            assert_eq!(
                rep["epistemic_signal"]["abstention_recommended"].as_bool(),
                Some(false)
            );
            let cderefs = contested_derefs(rep);
            assert_eq!(cderefs.len(), 1);
            assert_eq!(
                cderefs[0]["target_id"].as_str(),
                Some(format!("conflict_group:{expected_cg}").as_str())
            );
            assert_eq!(
                cderefs[0]["reason"].as_str(),
                Some(format!("contested_slot_requires_arbitration:atoms={write_num}").as_str())
            );
            let followups = rep["suggested_followup_queries"]
                .as_array()
                .expect("followups");
            assert!(followups.iter().any(|q| {
                q.as_str()
                    .is_some_and(|s| s.contains("mem_status(list_contested=true)"))
            }));
        }

        let dotted = extract_payload(&compile_with_report(
            &dispatcher,
            space,
            "artifact.retention",
        ));
        let dotted_rep_json = to_json_string(&dotted["evidence_report"]);
        for secret_val in &values {
            assert!(!dotted_rep_json.contains(secret_val));
        }
        assert_eq!(
            dotted["evidence_report"]["sufficient"].as_bool(),
            Some(false)
        );
        assert_eq!(
            dotted["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(6)
        );
        assert_eq!(contested_derefs(&dotted["evidence_report"]).len(), 1);

        let via_sym = extract_payload(&call_tool(
            &dispatcher,
            "mem_compile",
            json_obj!({
                "space_id": space,
                "query": "retention",
                "active_symbols": ["artifact"],
                "max_tokens": 512u32,
                "include_evidence_report": true
            }),
        ));
        let via_sym_rep_json = to_json_string(&via_sym["evidence_report"]);
        for secret_val in &values {
            assert!(!via_sym_rep_json.contains(secret_val));
        }
        assert_eq!(
            via_sym["evidence_report"]["sufficient"].as_bool(),
            Some(false)
        );
        assert_eq!(
            via_sym["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(6)
        );
        assert_eq!(contested_derefs(&via_sym["evidence_report"]).len(), 1);
    }

    let reopened = open_store_at(&db_path);
    let dispatcher = McpDispatcher::new(Arc::clone(&reopened));

    for query in ["artifact retention", "Artifact Retention"] {
        let raw = compile_with_report(&dispatcher, space, query);
        let serialized = to_json_string(&raw);
        for secret_val in &values {
            assert!(!serialized.contains(secret_val));
        }
        let p = extract_payload(&raw);
        assert_no_atoms_exposed(&p);
        let rep = &p["evidence_report"];
        assert_eq!(rep["sufficient"].as_bool(), Some(false));
        assert_eq!(rep["epistemic_signal"]["contested_count"].as_u64(), Some(6));
        assert_eq!(
            rep["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(false)
        );
        let cderefs = contested_derefs(rep);
        assert_eq!(cderefs.len(), 1);
        assert_eq!(
            cderefs[0]["target_id"].as_str(),
            Some(format!("conflict_group:{expected_cg}").as_str())
        );
    }

    let p_no_flag = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space,
            "query": "artifact retention",
            "max_tokens": 512u32,
            "include_evidence_report": false
        }),
    ));
    assert!(p_no_flag.get("evidence_report").is_none());
}

#[test]
fn directives_prevent_accepting_partial_or_contested_evidence() {
    let dir = TempDirGuard::new("compile_directives").expect("tempdir");
    let dispatcher = McpDispatcher::new(open_store_at(&dir.path().join("directives.db")));
    let space = "mixed";
    assert_state(
        &dispatcher,
        space,
        "gateway",
        "note",
        "literal [!INCOMPLETE]",
    );
    let active = extract_payload(&compile_with_report(&dispatcher, space, "gateway note"));
    assert_eq!(
        active["evidence_report"]["sufficient"].as_bool(),
        Some(true)
    );

    extract_payload(&call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": space, "kind": "guard", "target": "gateway",
            "polarity": "require", "rule": "retain logs",
            "witness_kind": "principal_directive", "evidence_ref": "run:check"
        }),
    ));
    for subject in ["artifact", "gateway", "backup", "storage"] {
        for value in ["days_7", "days_30"] {
            assert_state(&dispatcher, space, subject, "retention", value);
        }
    }
    for budget in [512u32, 96] {
        let payload = extract_payload(&call_tool(
            &dispatcher,
            "mem_compile",
            json_obj!({
                "space_id": space, "query": "artifact gateway backup storage",
                "max_tokens": budget, "include_evidence_report": true
            }),
        ));
        let delta = payload["delta_block"].as_str().expect("delta");
        assert!(!delta.contains("days_7") && !delta.contains("days_30"));
        if budget == 512 {
            assert_eq!(delta.matches("ARBITRATION_REQUIRED").count(), 4);
        } else {
            assert!(delta.lines().any(|line| line == "[!INCOMPLETE]"));
        }
        let report = &payload["evidence_report"];
        assert_eq!(report["sufficient"].as_bool(), Some(false));
        assert_eq!(
            report["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(true)
        );
    }
}

#[test]
fn unrelated_queries_and_not_found_remain_distinct_from_contested_conflicts() {
    let dir = TempDirGuard::new("compile_conflict_unrelated").expect("tempdir");
    let store = open_store_at(&dir.path().join("unrelated.db"));
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "mixed";

    assert_state(&dispatcher, space, "artifact", "retention", "days_7");
    assert_state(&dispatcher, space, "artifact", "retention", "days_30");
    assert_state(&dispatcher, space, "gateway", "timeout", "5000ms");

    let unrelated = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": space, "query": "gateway timeout", "active_symbols": ["artifact.retention"],
            "include_evidence_report": true
        }),
    ));
    assert!(contested_derefs(&unrelated["evidence_report"]).is_empty());

    for q in ["totally_missing slot", "artifact owner", "artifact"] {
        let p = extract_payload(&compile_with_report(&dispatcher, space, q));
        let rep = &p["evidence_report"];
        assert_eq!(rep["epistemic_signal"]["contested_count"].as_u64(), Some(0));
        assert_eq!(
            rep["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(true)
        );
        assert!(contested_derefs(rep).is_empty());
    }

    let active_hit = extract_payload(&compile_with_report(&dispatcher, space, "gateway timeout"));
    assert!(
        active_hit["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("5000ms")
    );
    assert_eq!(
        active_hit["evidence_report"]["sufficient"].as_bool(),
        Some(true)
    );
    assert_eq!(
        active_hit["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(0)
    );
    assert!(contested_derefs(&active_hit["evidence_report"]).is_empty());
}

#[test]
fn cross_space_cross_scope_and_scoped_caller_isolation() {
    let dir = TempDirGuard::new("compile_conflict_isolation").expect("tempdir");
    let store = open_store_at(&dir.path().join("isolation.db"));
    let dispatcher = McpDispatcher::new(Arc::clone(&store));

    assert_state(
        &dispatcher,
        "space-a",
        "artifact",
        "retention",
        "secret_a_1",
    );
    assert_state(
        &dispatcher,
        "space-a",
        "artifact",
        "retention",
        "secret_a_2",
    );
    assert_state(&dispatcher, "global", "artifact", "retention", "secret_g_1");
    assert_state(&dispatcher, "global", "artifact", "retention", "secret_g_2");

    let space_b = extract_payload(&compile_with_report(
        &dispatcher,
        "space-b",
        "artifact retention",
    ));
    assert_eq!(
        space_b["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(0)
    );
    assert_eq!(
        space_b["evidence_report"]["epistemic_signal"]["abstention_recommended"].as_bool(),
        Some(true)
    );
    assert!(contested_derefs(&space_b["evidence_report"]).is_empty());

    let tok_b = ["conflict", "scoped", "reader", "b"].join("-");
    let policy = AuthPolicyTable::enforced(vec![ScopedKeyRecord::from_plaintext_token(
        "reader_b",
        &tok_b,
        vec!["space-b".into()],
        vec![SpacePermission::Read],
        true,
    )]);
    let caller_b = policy
        .authenticate_bearer(&tok_b, 1_000_000)
        .expect("authenticate scoped caller");

    let cross_forbidden = call_tool_as(
        &dispatcher,
        &caller_b,
        "mem_compile",
        json_obj!({
            "space_id": "space-a",
            "query": "artifact retention",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    );
    assert!(is_mcp_error(&cross_forbidden));

    let omitted_space = call_tool_as(
        &dispatcher,
        &caller_b,
        "mem_compile",
        json_obj!({
            "query": "artifact retention",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    );
    let omitted_serialized = to_json_string(&omitted_space);
    assert!(!omitted_serialized.contains("secret_g_1"));
    assert!(!omitted_serialized.contains("secret_g_2"));
    let omitted_payload = extract_payload(&omitted_space);
    assert_eq!(
        omitted_payload["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(0)
    );
    assert!(contested_derefs(&omitted_payload["evidence_report"]).is_empty());

    for val in ["priv_sess_v1", "priv_sess_v2"] {
        let _ = extract_payload(&call_tool(
            &dispatcher,
            "mem_assert",
            json_obj!({
                "space_id": "scoped-sp",
                "workspace": "ws-alpha",
                "session": "sess-private-99",
                "kind": "state",
                "subject": "vault",
                "slot": "mode",
                "value": val,
                "witness_kind": "tool_receipt",
                "evidence_ref": "run:scoped"
            }),
        ));
    }

    for args in [
        json_obj!({
            "space_id": "scoped-sp",
            "query": "vault mode",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
        json_obj!({
            "space_id": "scoped-sp",
            "workspace": "ws-alpha",
            "session": "sess-other-00",
            "query": "vault mode",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
        json_obj!({
            "space_id": "scoped-sp",
            "workspace": "ws-beta",
            "session": "sess-private-99",
            "query": "vault mode",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    ] {
        let raw = call_tool(&dispatcher, "mem_compile", args);
        let txt = to_json_string(&raw);
        assert!(!txt.contains("priv_sess_v1"));
        assert!(!txt.contains("priv_sess_v2"));
        assert!(!txt.contains("sess-private-99"));
        let p = extract_payload(&raw);
        assert_eq!(
            p["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(0)
        );
        assert!(contested_derefs(&p["evidence_report"]).is_empty());
    }

    let matching_scope_raw = call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": "scoped-sp",
            "workspace": "ws-alpha",
            "session": "sess-private-99",
            "query": "vault mode",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    );
    let matching_txt = to_json_string(&matching_scope_raw);
    assert!(!matching_txt.contains("priv_sess_v1"));
    assert!(!matching_txt.contains("priv_sess_v2"));
    let matching_p = extract_payload(&matching_scope_raw);
    assert_eq!(
        matching_p["evidence_report"]["sufficient"].as_bool(),
        Some(false)
    );
    assert_eq!(
        matching_p["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(2)
    );
    assert_eq!(contested_derefs(&matching_p["evidence_report"]).len(), 1);

    for val in ["repo_a_conflict_1", "repo_a_conflict_2"] {
        let _ = extract_payload(&call_tool(
            &dispatcher,
            "mem_assert",
            json_obj!({
                "space_id": "sibling-sp",
                "repo": "repo-a",
                "kind": "state",
                "subject": "deploy",
                "slot": "strategy",
                "value": val,
                "witness_kind": "tool_receipt",
                "evidence_ref": "run:repo-a"
            }),
        ));
    }
    let _ = extract_payload(&call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": "sibling-sp",
            "repo": "repo-b",
            "kind": "state",
            "subject": "deploy",
            "slot": "strategy",
            "value": "canary_repo_b",
            "witness_kind": "tool_receipt",
            "evidence_ref": "run:repo-b"
        }),
    ));

    let sibling_b = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": "sibling-sp",
            "repo": "repo-b",
            "query": "deploy strategy",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    ));
    let sibling_b_txt = to_json_string(&sibling_b);
    assert!(!sibling_b_txt.contains("repo_a_conflict_1"));
    assert!(!sibling_b_txt.contains("repo_a_conflict_2"));
    assert!(
        sibling_b["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("canary_repo_b")
    );
    assert_eq!(
        sibling_b["evidence_report"]["sufficient"].as_bool(),
        Some(true)
    );
    assert_eq!(
        sibling_b["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(0)
    );
    assert!(contested_derefs(&sibling_b["evidence_report"]).is_empty());

    let sibling_a = extract_payload(&call_tool(
        &dispatcher,
        "mem_compile",
        json_obj!({
            "space_id": "sibling-sp",
            "repo": "repo-a",
            "query": "deploy strategy",
            "max_tokens": 512u32,
            "include_evidence_report": true
        }),
    ));
    assert_eq!(
        sibling_a["evidence_report"]["sufficient"].as_bool(),
        Some(false)
    );
    assert_eq!(
        sibling_a["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(2)
    );
    assert_eq!(contested_derefs(&sibling_a["evidence_report"]).len(), 1);
}

#[test]
fn more_specific_active_state_shadows_parent_conflict() {
    let dir = TempDirGuard::new("scope-override").expect("tempdir");
    let dispatcher = McpDispatcher::new(open_store_at(&dir.path().join("override.db")));
    for value in ["north", "south"] {
        assert_state(&dispatcher, "scope", "runner", "region", value);
    }
    let _ = extract_payload(&call_tool(
        &dispatcher,
        "mem_assert",
        json_obj!({
            "space_id": "scope", "kind": "state", "repo": "local", "subject": "runner",
            "slot": "region", "value": "west", "witness_kind": "tool_receipt", "evidence_ref": "run:override"
        }),
    ));
    let query = |repo: &str| {
        extract_payload(&call_tool(
            &dispatcher,
            "mem_compile",
            json_obj!({
                "space_id": "scope", "repo": repo, "query": "runner region", "include_evidence_report": true
            }),
        ))
    };
    let local = query("local");
    assert!(local["full_text"].as_str().expect("frame").contains("west"));
    assert!(contested_derefs(&local["evidence_report"]).is_empty());
    assert_eq!(
        contested_derefs(&query("other")["evidence_report"]).len(),
        1
    );
}

#[test]
fn resolved_conflict_clears_report_warning_before_and_after_restart() {
    let dir = TempDirGuard::new("compile_conflict_resolved").expect("tempdir");
    let db_path = dir.path().join("resolved.db");
    let space = "resolve-sp";

    {
        let store = open_store_at(&db_path);
        let dispatcher = McpDispatcher::new(Arc::clone(&store));

        for n in 1..=6 {
            assert_state(
                &dispatcher,
                space,
                "replica",
                "region",
                &format!("region_fork_{n}"),
            );
        }

        let before = extract_payload(&compile_with_report(&dispatcher, space, "replica region"));
        assert_eq!(
            before["evidence_report"]["sufficient"].as_bool(),
            Some(false)
        );
        assert_eq!(
            before["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(6)
        );
        assert_eq!(contested_derefs(&before["evidence_report"]).len(), 1);

        let st = extract_payload(&call_tool(
            &dispatcher,
            "mem_status",
            json_obj!({ "space_id": space, "list_contested": true }),
        ));
        assert_eq!(st["counts_by_status"]["contested"].as_u64(), Some(6));
        let head_seq = st["head_seq"].as_u64().expect("head_seq");

        let resolved = extract_payload(&call_tool(
            &dispatcher,
            "mem_assert",
            json_obj!({
                "space_id": space,
                "kind": "state",
                "subject": "replica",
                "slot": "region",
                "value": "ap-northeast-1-final",
                "witness_kind": "tool_receipt",
                "evidence_ref": "run:arbitrated",
                "read_cut_seq": head_seq
            }),
        ));
        assert_eq!(resolved["atom"]["status"].as_str(), Some("active"));
        assert_eq!(resolved["superseded_ids"].as_array().map(Vec::len), Some(6));

        let after = extract_payload(&compile_with_report(&dispatcher, space, "replica region"));
        let full = after["full_text"].as_str().unwrap_or("");
        assert!(full.contains("ap-northeast-1-final"));
        for n in 1..=6 {
            assert!(!full.contains(&format!("region_fork_{n}")));
        }
        assert_eq!(after["evidence_report"]["sufficient"].as_bool(), Some(true));
        assert_eq!(
            after["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(0)
        );
        assert_eq!(
            after["evidence_report"]["epistemic_signal"]["active_evidence_count"].as_u64(),
            Some(1)
        );
        assert!(contested_derefs(&after["evidence_report"]).is_empty());
    }

    let reopened = open_store_at(&db_path);
    let dispatcher = McpDispatcher::new(Arc::clone(&reopened));
    let post_restart = extract_payload(&compile_with_report(&dispatcher, space, "replica region"));
    assert!(
        post_restart["full_text"]
            .as_str()
            .unwrap_or("")
            .contains("ap-northeast-1-final")
    );
    assert_eq!(
        post_restart["evidence_report"]["sufficient"].as_bool(),
        Some(true)
    );
    assert_eq!(
        post_restart["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
        Some(0)
    );
    assert!(contested_derefs(&post_restart["evidence_report"]).is_empty());
}

#[test]
fn twelve_field_six_write_matrix_matches_only_contested_fields_across_restart() {
    let dir = TempDirGuard::new("compile_conflict_12x6").expect("tempdir");
    let db_path = dir.path().join("matrix12x6.db");
    let space = "plain12";
    let fields = [
        ("artifact", "retention"),
        ("gateway", "timeout"),
        ("replica", "region"),
        ("database", "backup"),
        ("runner", "concurrency"),
        ("cache", "eviction"),
        ("log", "rotation"),
        ("mail", "delivery"),
        ("deploy", "approval"),
        ("payments", "retry"),
        ("metrics", "sampling"),
        ("session", "expiry"),
    ];
    let mut all_vals = Vec::with_capacity(72);

    {
        let store = open_store_at(&db_path);
        let dispatcher = McpDispatcher::new(Arc::clone(&store));
        for (i, &(subj, slot)) in fields.iter().enumerate() {
            for j in 0..6usize {
                let v = format!("release{}", 100 + 10 * i + j);
                assert_state(&dispatcher, space, subj, slot, &v);
                all_vals.push(v);
            }
        }
        let st = extract_payload(&call_tool(
            &dispatcher,
            "mem_status",
            json_obj!({ "space_id": space }),
        ));
        assert_eq!(st["counts_by_status"]["contested"].as_u64(), Some(72));
    }

    let reopened = open_store_at(&db_path);
    let dispatcher = McpDispatcher::new(Arc::clone(&reopened));
    for &(subj, slot) in &fields {
        let q = format!("{subj} {slot}");
        let no_flag = extract_payload(&call_tool(
            &dispatcher,
            "mem_compile",
            json_obj!({
                "space_id": space,
                "query": (q.as_str()),
                "max_tokens": 512u32
            }),
        ));
        assert!(no_flag.get("evidence_report").is_none());
        assert_no_atoms_exposed(&no_flag);

        let raw = compile_with_report(&dispatcher, space, &q);
        let wire = to_json_string(&raw);
        for v in &all_vals {
            assert!(!wire.contains(v), "leaked value {v} for query '{q}'");
        }
        let p = extract_payload(&raw);
        assert_no_atoms_exposed(&p);
        assert_eq!(p["full_text"], no_flag["full_text"]);
        assert_eq!(p["evidence_report"]["sufficient"].as_bool(), Some(false));
        assert_eq!(
            p["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(6)
        );
        assert_eq!(
            p["evidence_report"]["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(false)
        );
        let cderefs = contested_derefs(&p["evidence_report"]);
        assert_eq!(cderefs.len(), 1);
        assert_eq!(
            cderefs[0]["reason"].as_str(),
            Some("contested_slot_requires_arbitration:atoms=6")
        );
    }

    let many = extract_payload(&compile_with_report(
        &dispatcher,
        space,
        "artifact.retention gateway.timeout replica.region database.backup",
    ));
    assert!(
        many["evidence_report"]["recommended_derefs"]
            .as_array()
            .expect("hints")
            .len()
            <= 3
    );
    for unrelated in ["billing currency", "artifact owner", "unknown field"] {
        let p = extract_payload(&compile_with_report(&dispatcher, space, unrelated));
        assert_eq!(
            p["evidence_report"]["epistemic_signal"]["contested_count"].as_u64(),
            Some(0)
        );
        assert_eq!(
            p["evidence_report"]["epistemic_signal"]["abstention_recommended"].as_bool(),
            Some(true)
        );
        assert!(contested_derefs(&p["evidence_report"]).is_empty());
    }
}
