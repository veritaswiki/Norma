use norma_core::{AtomKind, AtomValue, Cardinality, Redactor, ScopeKey, WitnessKind};
use norma_store::bulk::BulkIngestItem;
use norma_store::importers::distill::{
    DEFAULT_MAX_BLOB_BYTES, SessionInput, SessionTurn, distill_session, extract_technical_literals,
};
use norma_store::{AssertRequest, CompileRequest, NormaStore, StoreConfig};

#[test]
fn ce03_late_turn_high_entropy_kernels_and_blob_hints_survive_distillation() {
    let mut turns = Vec::new();
    for i in 0..16usize {
        turns.push(SessionTurn {
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
            text: format!(
                "Routine early check iter_{i:02} with log_item_{i:02} and casual discussion."
            ),
            tool_name: None,
        });
    }
    turns.push(SessionTurn {
        role: "assistant".to_string(),
        text: "Final anchor: cluster-node-7f9a switched to release v4.18.2 on 10.44.88.12:27410 effective 2026-12-08 with p99=14.5ms.".to_string(),
        tool_name: None,
    });

    let item = distill_session(SessionInput {
        agent_family: "codex".to_string(),
        session_id: "ce03-late-turn-01".to_string(),
        space_id: Some("infra-lab".to_string()),
        workspace: Some("/srv/cluster".to_string()),
        title: "Cluster Cutover".to_string(),
        created_at_ms: Some(1_765_100_000_000),
        turns,
        exclude_from_distillation: false,
        max_blob_bytes: 2_048,
    })
    .expect("distilled session");

    let BulkIngestItem::DocumentWithAtoms { blob, atoms } = &item else {
        panic!("expected DocumentWithAtoms");
    };

    assert!(
        blob.hint.contains("10.44.88.12:27410") || blob.hint.contains("cluster-node-7f9a"),
        "expected late-turn high-entropy literal in @blob hint: {}",
        blob.hint
    );
    let blob_text = String::from_utf8_lossy(&blob.data);
    assert!(
        blob_text.contains("cluster-node-7f9a") && blob_text.contains("v4.18.2"),
        "expected late-turn tail preserved in capped @blob"
    );

    let all_clauses: String = atoms
        .iter()
        .map(|a| norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(&a.kind)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_clauses.contains("cluster-node-7f9a") && all_clauses.contains("v4.18.2"),
        "expected late-turn assistant factual anchor preserved in distilled atoms: {all_clauses}"
    );

    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    store.ingest_batch(vec![item]).expect("ingest session");
    store.refresh_snapshot().expect("refresh snapshot");

    let mut creq = CompileRequest::new("infra-lab");
    creq.target_scope.workspace = Some("/srv/cluster".to_string());
    creq.query = "cluster-node-7f9a v4.18.2".to_string();
    creq.budget_tokens = 1_200;
    let cresp = store.compile(creq).expect("compile");
    assert!(
        cresp.full_text.contains("cluster-node-7f9a"),
        "compiled context must surface late-turn kernel: {}",
        cresp.full_text
    );
    assert!(
        !cresp.emitted_blobs.is_empty() && !cresp.handles_block.is_empty(),
        "compiled context must expose @blob lazy pointer handle"
    );
}

#[test]
fn ce03_redundant_distractors_are_pruned_and_zero_caps_fail_closed() {
    assert!(
        extract_technical_literals("bind 10.1.2.3:8080 /srv/app/bin", 0).is_empty(),
        "zero literal limit must fail closed"
    );

    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    let space = "ce03-diet";

    for i in 0..14usize {
        store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("telemetry:dup_{i:02}"),
                    slot: "status".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(
                        "routine background heartbeat telemetry probe status healthy nominal idle"
                            .to_string(),
                    ),
                },
                WitnessKind::Corroboration,
            ))
            .expect("seed distractor");
    }

    for i in 0..6usize {
        store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: "svc:shared_slot".to_string(),
                    slot: "note".to_string(),
                    cardinality: Cardinality::Set,
                    value: AtomValue::Literal(format!(
                        "shared slot telemetry routine probe heartbeat entry_{i:02}"
                    )),
                },
                WitnessKind::Corroboration,
            ))
            .expect("seed same-slot set distractor");
    }

    let needle = store
        .assert_atom(AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:unique_anchor".to_string(),
                slot: "endpoint".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(
                    "telemetry probe gateway 10.77.66.55:19942 release v9.3.1".to_string(),
                ),
            },
            WitnessKind::ToolReceipt,
        ))
        .expect("seed needle");
    store.refresh_snapshot().expect("refresh snapshot");

    let mut zero_req = CompileRequest::new(space);
    zero_req.query = "telemetry probe".to_string();
    zero_req.budget_tokens = 0;
    assert!(
        store.compile(zero_req).is_err(),
        "zero budget_tokens must fail closed"
    );

    let mut req = CompileRequest::new(space);
    req.query = "telemetry probe".to_string();
    req.budget_tokens = 900;
    let resp = store.compile(req).expect("compile");

    assert!(resp.tokens_used <= 900);
    assert!(
        resp.delta_exposed
            .iter()
            .any(|(id, _)| id == &needle.atom.atom_id),
        "distinct high-entropy needle must survive alongside pruned distractors"
    );
    assert!(
        resp.delta_exposed.len() <= 5,
        "redundant distractors must be pruned instead of inflating compiled context; exposed={}",
        resp.delta_exposed.len()
    );
}

#[test]
fn ce03_dynamic_runtime_canaries_never_leak_into_distilled_atoms_or_hints() {
    let canary_a = ["dyn", "-cnry-", "91827364"].concat();
    let canary_b = ["dyn", "_sess_", "56473829"].concat();
    assert!(!Redactor::global().contains_secret(&canary_a));
    assert!(!Redactor::global().contains_secret(&canary_b));

    let secret_a = format!("Authorization: Bearer {canary_a}");
    let secret_b = format!("Cookie: session={canary_b}");

    let item = distill_session(SessionInput {
        agent_family: "codex".to_string(),
        session_id: format!("ce03-canary-{secret_a}"),
        space_id: Some("infra-lab".to_string()),
        workspace: Some(format!("/srv/ws/{secret_b}")),
        title: format!("Auth Audit {secret_a}"),
        created_at_ms: Some(1_765_200_000_000),
        turns: vec![
            SessionTurn {
                role: "user".to_string(),
                text: format!("Inspect header {secret_a} and cookie {secret_b} on 10.9.8.7:19420."),
                tool_name: None,
            },
            SessionTurn {
                role: "assistant".to_string(),
                text: format!(
                    "Decision: rotated {secret_a}; endpoint 10.9.8.7:19420 verified with build v2.7.4."
                ),
                tool_name: None,
            },
        ],
        exclude_from_distillation: false,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    })
    .expect("distilled canary session");

    let serialized = norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(&item));
    assert!(!serialized.contains(&canary_a), "canary_a leaked");
    assert!(!serialized.contains(&canary_b), "canary_b leaked");

    let BulkIngestItem::DocumentWithAtoms { blob, atoms } = &item else {
        panic!("expected DocumentWithAtoms");
    };
    assert!(!blob.hint.contains(&canary_a) && !blob.hint.contains(&canary_b));
    let blob_text = String::from_utf8_lossy(&blob.data);
    assert!(!blob_text.contains(&canary_a) && !blob_text.contains(&canary_b));
    assert!(
        blob.hint.contains("10.9.8.7:19420") || blob.hint.contains("v2.7.4"),
        "benign high-entropy anchors must still survive in hint: {}",
        blob.hint
    );
    assert!(!atoms.is_empty());
}
