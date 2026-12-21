use std::sync::atomic::{AtomicU64, Ordering};

use norma_core::{
    AtomKind, AtomValue, Cardinality, ChannelRoutingWeights, EVOLUTION_LEDGER_SPACE_PREFIX,
    EvolutionReceipt, QueryOutcomeKind, ScopeKey, ShadowBootstrapConfig, ShadowStatus, WitnessKind,
    hash_term_u64, replay_evolution_ledger,
};

use crate::ops::AssertRequest;
use crate::{NormaStore, StoreError};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn open_temp_store() -> (std::path::PathBuf, NormaStore) {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("norma_evo_test_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    let store = NormaStore::open_dir(&dir).expect("open_dir");
    (dir, store)
}

fn assert_literal(store: &NormaStore, space: &str, subject: &str, slot: &str, lit: &str) {
    let req = AssertRequest::new(
        space.to_string(),
        ScopeKey::default(),
        AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(lit.to_string()),
        },
        WitnessKind::ToolReceipt,
    );
    store.assert_atom(req).expect("assert_atom");
}

#[test]
fn bootstrap_promote_and_rollback_preserve_invariants() {
    let (dir, store) = open_temp_store();
    assert_literal(&store, "sp_evo", "Apollo", "alias", "Phoebus");

    let cfg = ShadowBootstrapConfig {
        min_support_count: 1,
        min_pmi_milli: 0,
        max_candidates_per_space: 16,
        max_expansion_terms_per_trigger: 4,
    };
    let staged = store
        .bootstrap_shadow_aliases("sp_evo", &cfg)
        .expect("bootstrap");
    assert!(!staged.is_empty());
    assert!(staged.iter().all(|c| c.status == ShadowStatus::Staged));

    let first_id = staged[0].candidate_id.clone();
    assert_eq!(
        store
            .promote_shadow_aliases("sp_evo", &[])
            .expect("empty promote"),
        0
    );
    assert!(
        store
            .promote_shadow_aliases("sp_evo", &["missing_id".to_string()])
            .is_err()
    );

    let promoted = store
        .promote_shadow_aliases("sp_evo", std::slice::from_ref(&first_id))
        .expect("promote");
    assert_eq!(promoted, 1);

    assert!(
        store
            .promote_shadow_aliases("sp_evo", std::slice::from_ref(&first_id))
            .is_err()
    );

    let state = store.evolution.get("sp_evo").expect("state");
    let h = hash_term_u64("apollo");
    assert!(state.promoted_aliases_for_hash(h).next().is_some());

    let _ = store
        .apply_space_outcome_telemetry("sp_evo", QueryOutcomeKind::Hit, 0xFF)
        .expect("telemetry");
    let rolled = store.rollback_evolution("sp_evo").expect("rollback");
    assert_eq!(rolled, ChannelRoutingWeights::default());

    let after_cands = store.space_shadow_candidates("sp_evo");
    let target_cand = after_cands
        .iter()
        .find(|c| c.candidate_id == first_id)
        .expect("candidate present");
    assert_eq!(target_cand.status, ShadowStatus::RolledBack);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn receipt_inline_and_blob_offload_roundtrip_via_ledger_export() {
    let (dir, store) = open_temp_store();
    let evo_space = format!("{EVOLUTION_LEDGER_SPACE_PREFIX}main");

    let bad_space = EvolutionReceipt {
        receipt_id: "r0".into(),
        evolution_space_id: "not_isolated".into(),
        target_space_id: "sp1".into(),
        failure_category: "cat".into(),
        root_cause: "rc".into(),
        lesson_rule: "rule".into(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::Hit,
        created_seq: 1,
        active: true,
    };
    assert!(matches!(
        store.record_evolution_receipt(bad_space),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(store.export_evolution_ledger("not_isolated").is_err());
    assert!(store.export_evolution_ledger("   ").is_err());

    let r1 = EvolutionReceipt {
        receipt_id: "r1".into(),
        evolution_space_id: evo_space.clone(),
        target_space_id: "sp1".into(),
        failure_category: "long_doc".into(),
        root_cause: "x".repeat(256),
        lesson_rule: "keep".into(),
        supersedes_receipt_id: None,
        outcome_kind: QueryOutcomeKind::Miss,
        created_seq: 2,
        active: true,
    };
    let resp1 = store.record_evolution_receipt(r1).expect("r1");
    assert!(!resp1.atom.atom_id.is_empty());

    let r2 = EvolutionReceipt {
        receipt_id: "r2".into(),
        evolution_space_id: evo_space.clone(),
        target_space_id: "sp1".into(),
        failure_category: "cat".into(),
        root_cause: "ok".into(),
        lesson_rule: "r".into(),
        supersedes_receipt_id: Some("r1".into()),
        outcome_kind: QueryOutcomeKind::Hit,
        created_seq: 3,
        active: true,
    };
    let _ = store.record_evolution_receipt(r2).expect("r2");

    let ledger = store.export_evolution_ledger(&evo_space).expect("export");
    let replayed = replay_evolution_ledger(&ledger).expect("replay");
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed[0].receipt_id, "r1");
    assert!(!replayed[0].active);
    assert_eq!(replayed[1].receipt_id, "r2");
    assert!(replayed[1].active);
    assert_eq!(replayed[1].supersedes_receipt_id.as_deref(), Some("r1"));
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_space_id_rejected_and_registry_rcu_rollback_on_error() {
    let (dir, store) = open_temp_store();
    assert!(
        store
            .bootstrap_shadow_aliases("  ", &ShadowBootstrapConfig::default())
            .is_err()
    );
    assert!(
        store
            .apply_space_outcome_telemetry("", QueryOutcomeKind::Miss, 1)
            .is_err()
    );
    assert!(store.rollback_evolution(" ").is_err());
    assert_eq!(
        store.space_routing_weights("nonexistent"),
        ChannelRoutingWeights::default()
    );
    assert!(store.space_shadow_candidates("nonexistent").is_empty());

    let res: Result<(), StoreError> = store
        .evolution
        .try_update_space("sp_err", |_| Err(StoreError::InvalidInput("boom".into())));
    assert!(res.is_err());
    assert!(store.evolution.get("sp_err").is_none());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
