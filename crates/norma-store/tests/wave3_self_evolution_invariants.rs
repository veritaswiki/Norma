#![forbid(unsafe_code)]

use std::path::Path;

use norma_core::{
    AtomKind, AtomValue, Cardinality, ChannelRoutingWeights, EVOLUTION_LEDGER_SPACE_PREFIX,
    EvolutionReceipt, FORBIDDEN_NEURAL_CRATES, QueryOutcomeKind, ScopeKey, ShadowBootstrapConfig,
    ShadowStatus, WitnessKind, audit_anti_cheat_source, audit_zero_embedding_manifest,
    replay_evolution_ledger, validate_shadow_weights,
};
use norma_store::{AssertRequest, NormaStore, RecallRequest, StoreError};

fn open_temp_store() -> Result<(norma_store::TempDirGuard, NormaStore), Box<dyn std::error::Error>>
{
    let dir = norma_store::TempDirGuard::new("norma-store-test")?;
    let store = NormaStore::open_dir(dir.path())?;
    Ok((dir, store))
}

fn assert_state(
    store: &NormaStore,
    space_id: &str,
    subject: &str,
    slot: &str,
    value: &str,
) -> Result<String, StoreError> {
    let req = AssertRequest::new(
        space_id.to_string(),
        ScopeKey::default(),
        AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.to_string()),
        },
        WitnessKind::ToolReceipt,
    );
    let resp = store.assert_atom(req)?;
    Ok(resp.atom.atom_id)
}

fn recall_query(space_id: &str, query: &str) -> RecallRequest {
    RecallRequest {
        space_id: space_id.to_string(),
        target_scope: ScopeKey::default(),
        query: query.to_string(),
        active_symbols: Vec::new(),
        limit: 20,
        include_quarantine: false,
        session_id: None,
        check_file_anchors: false,
        workspace_dir: None,
        now_ms: None,
        question_date: None,
        reference_timestamp_ms: None,
        external_semantic_seeds: Vec::new(),
        explain: false,
    }
}

#[test]
fn shadow_bootstrap_promotes_zero_overlap_alias_isolates_spaces_and_rolls_back()
-> Result<(), Box<dyn std::error::Error>> {
    let (_dir, store) = open_temp_store()?;

    let rename_atom = assert_state(
        &store,
        "alpha",
        "Codename Zephyr",
        "renamed_to",
        "Project Hyperion",
    )?;
    let target_atom = assert_state(
        &store,
        "alpha",
        "Project Hyperion",
        "deployment_region",
        "eu-west-2",
    )?;
    let beta_atom = assert_state(
        &store,
        "beta",
        "Codename Zephyr",
        "deployment_region",
        "ap-south-1",
    )?;

    let cfg = ShadowBootstrapConfig::default();
    let staged = store.bootstrap_shadow_aliases("alpha", &cfg)?;
    assert!(!staged.is_empty());
    assert!(staged.iter().all(|c| c.status == ShadowStatus::Staged));
    assert!(staged.iter().all(|c| c.space_id == "alpha"));
    assert!(staged.iter().all(|c| !c.provenance_atom_ids.is_empty()));
    assert!(store.space_shadow_candidates("beta").is_empty());

    let candidate_ids: Vec<String> = staged.iter().map(|c| c.candidate_id.clone()).collect();
    let cross_space_err = store.promote_shadow_aliases("beta", &candidate_ids);
    assert!(matches!(cross_space_err, Err(StoreError::InvalidInput(_))));

    let promoted_count = store.promote_shadow_aliases("alpha", &candidate_ids)?;
    assert_eq!(promoted_count, candidate_ids.len());

    let alpha_recall = store.recall(&recall_query("alpha", "Codename Zephyr"))?;
    assert!(
        alpha_recall
            .hits
            .iter()
            .any(|hit| hit.atom.atom_id == target_atom),
        "promoted alias must bridge zero-lexical-overlap query to Project Hyperion"
    );
    assert!(
        !alpha_recall
            .hits
            .iter()
            .any(|hit| hit.atom.atom_id == beta_atom),
        "alpha recall must never leak beta atoms"
    );

    let beta_recall = store.recall(&recall_query("beta", "Codename Zephyr"))?;
    assert!(
        beta_recall
            .hits
            .iter()
            .any(|hit| hit.atom.atom_id == beta_atom)
    );
    assert!(
        !beta_recall
            .hits
            .iter()
            .any(|hit| hit.atom.atom_id == target_atom)
    );

    let _ = store.rollback_evolution("alpha")?;
    let after_rollback = store.space_shadow_candidates("alpha");
    assert!(
        after_rollback
            .iter()
            .filter(|c| candidate_ids.contains(&c.candidate_id))
            .all(|c| c.status == ShadowStatus::RolledBack)
    );

    let verify_active = store.recall(&recall_query("alpha", "Project Hyperion"))?;
    assert!(
        verify_active
            .hits
            .iter()
            .any(|hit| hit.atom.atom_id == target_atom)
    );
    assert!(!rename_atom.is_empty());
    Ok(())
}

#[test]
fn poisoned_feedback_stays_within_bounds_and_rolls_back_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    let (_dir, store) = open_temp_store()?;
    let poisoned_space = "space_poison";
    let clean_space = "space_clean";

    let outcomes = [
        QueryOutcomeKind::Miss,
        QueryOutcomeKind::StaleConflict,
        QueryOutcomeKind::FalseAbstention,
    ];

    let mut before_last = ChannelRoutingWeights::default();
    for outcome in outcomes {
        for step in 0u32..1_000 {
            let active_channels = u8::try_from((step % 63) + 1).unwrap_or(1);
            before_last = store.space_routing_weights(poisoned_space);
            let updated =
                store.apply_space_outcome_telemetry(poisoned_space, outcome, active_channels)?;
            assert!(validate_shadow_weights(&updated));
        }
    }

    let restored = store.rollback_evolution(poisoned_space)?;
    assert_eq!(restored, before_last);
    assert!(validate_shadow_weights(&restored));
    assert_eq!(
        store.space_routing_weights(clean_space),
        ChannelRoutingWeights::default()
    );
    Ok(())
}

#[test]
fn isolated_evolution_dogfood_space_records_supersedes_exports_and_rejects_prod()
-> Result<(), Box<dyn std::error::Error>> {
    let (_dir, store) = open_temp_store()?;
    let evo_space = format!("{EVOLUTION_LEDGER_SPACE_PREFIX}campaign_wave3");

    let prod_receipt = EvolutionReceipt {
        receipt_id: "rcpt_prod_rejected".to_string(),
        evolution_space_id: "prod_main".to_string(),
        target_space_id: "prod_main".to_string(),
        failure_category: "miss".to_string(),
        root_cause: "alias_gap".to_string(),
        lesson_rule: "stage_alias".to_string(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::Miss,
        created_seq: 1,
        active: true,
    };
    assert!(matches!(
        store.record_evolution_receipt(prod_receipt),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        store.export_evolution_ledger("prod_main"),
        Err(StoreError::InvalidInput(_))
    ));

    let receipt_v1 = EvolutionReceipt {
        receipt_id: "rcpt_001".to_string(),
        evolution_space_id: evo_space.clone(),
        target_space_id: "prod_alpha".to_string(),
        failure_category: "miss".to_string(),
        root_cause: "initial_gap".to_string(),
        lesson_rule: "rule_v1".to_string(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::Miss,
        created_seq: 10,
        active: true,
    };
    let resp_v1 = store.record_evolution_receipt(receipt_v1)?;
    assert!(!resp_v1.atom.atom_id.is_empty());

    let receipt_v2 = EvolutionReceipt {
        receipt_id: "rcpt_002".to_string(),
        evolution_space_id: evo_space.clone(),
        target_space_id: "prod_alpha".to_string(),
        failure_category: "miss".to_string(),
        root_cause: "refined_gap".to_string(),
        lesson_rule: "rule_v2".to_string(),
        supersedes_receipt_id: Some("rcpt_001".to_string()),
        outcome_kind: QueryOutcomeKind::LateDerefRescue,
        created_seq: 20,
        active: true,
    };
    let resp_v2 = store.record_evolution_receipt(receipt_v2)?;
    assert_ne!(resp_v1.atom.atom_id, resp_v2.atom.atom_id);

    let jsonl = store.export_evolution_ledger(&evo_space)?;
    assert!(!jsonl.trim().is_empty());

    let replayed = replay_evolution_ledger(&jsonl)?;
    assert_eq!(replayed.len(), 2);
    assert!(
        replayed
            .iter()
            .any(|r| r.receipt_id == "rcpt_001" && !r.active)
    );
    assert!(replayed.iter().any(|r| {
        r.receipt_id == "rcpt_002"
            && r.active
            && r.supersedes_receipt_id.as_deref() == Some("rcpt_001")
    }));
    Ok(())
}

#[test]
fn static_zero_embedding_and_anti_cheat_sentinels_guard_workspace_and_catch_injections()
-> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let Some(workspace_root) = manifest_dir.parent().and_then(Path::parent) else {
        return Err("failed to resolve workspace root from CARGO_MANIFEST_DIR".into());
    };

    let root_cargo = std::fs::read_to_string(workspace_root.join("Cargo.toml"))?;
    let core_cargo = std::fs::read_to_string(workspace_root.join("crates/norma-core/Cargo.toml"))?;
    let store_cargo = std::fs::read_to_string(manifest_dir.join("Cargo.toml"))?;

    assert!(audit_zero_embedding_manifest(&root_cargo).is_empty());
    assert!(audit_zero_embedding_manifest(&core_cargo).is_empty());
    assert!(audit_zero_embedding_manifest(&store_cargo).is_empty());

    let canonical_alias_src =
        std::fs::read_to_string(workspace_root.join("crates/norma-core/src/canonical_alias.rs"))?;
    let embedder_src =
        std::fs::read_to_string(workspace_root.join("crates/norma-core/src/embedder.rs"))?;
    let evolution_src =
        std::fs::read_to_string(workspace_root.join("crates/norma-core/src/evolution.rs"))?;

    let leak_markers = [
        "longmemeval_oracle_entity",
        "locomo_answer_key",
        "mab_ground_truth",
        "benchmark_hardcoded_entity",
    ];
    assert!(audit_anti_cheat_source(&canonical_alias_src, &leak_markers).is_empty());
    assert!(audit_anti_cheat_source(&embedder_src, &leak_markers).is_empty());
    assert!(audit_anti_cheat_source(&evolution_src, &leak_markers).is_empty());

    assert!(FORBIDDEN_NEURAL_CRATES.contains(&"fastembed"));
    let poisoned_manifest = format!("{root_cargo}\n[dependencies]\nfastembed = \"4.0\"\n");
    let manifest_violations = audit_zero_embedding_manifest(&poisoned_manifest);
    assert!(
        !manifest_violations.is_empty(),
        "injecting fastembed must trigger zero-embedding sentinel violation"
    );

    let poisoned_source = "pub const BENCHMARK_LEAK: &str = \"longmemeval_oracle_entity\";\n";
    let anti_cheat_violations = audit_anti_cheat_source(poisoned_source, &leak_markers);
    assert!(
        !anti_cheat_violations.is_empty(),
        "injecting benchmark leak marker must trigger anti-cheat sentinel violation"
    );
    Ok(())
}
