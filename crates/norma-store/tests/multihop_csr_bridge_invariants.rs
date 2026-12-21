#![forbid(unsafe_code)]

use norma_core::{
    AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, ScopeKey, WitnessKind,
};
use norma_store::{
    AssertRequest, DurabilityMode, NormaStore, RecallRequest, StoreConfig, TransitionAction,
    TransitionRequest,
};

fn open_temp_store() -> (norma_store::TempDirGuard, NormaStore) {
    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store =
        NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal))
            .expect("open store");
    (dir, store)
}

fn assert_state_with_subjects(
    store: &NormaStore,
    space: &str,
    subject: &str,
    slot: &str,
    value: AtomValue,
    extra_subjects: &[&str],
    witness: WitnessKind,
) -> String {
    let final_value = if extra_subjects.is_empty() {
        value
    } else {
        let mut items = Vec::with_capacity(1 + extra_subjects.len());
        items.push(value);
        for s in extra_subjects {
            items.push(AtomValue::Sym((*s).to_string()));
        }
        AtomValue::Tuple(items)
    };
    let req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality: Cardinality::Single,
            value: final_value,
        },
        witness,
    );
    store.assert_atom(req).expect("assert atom").atom.atom_id
}

fn transition_atom(
    store: &NormaStore,
    space: &str,
    atom_id: &str,
    action: TransitionAction,
    reason: &str,
) {
    store
        .transition_atom(TransitionRequest {
            space_id: space.to_string(),
            atom_id: atom_id.to_string(),
            expected_rev: None,
            action,
            witness_kind: WitnessKind::PrincipalDirective,
            evidence_ref: String::new(),
            reason: Some(reason.to_string()),
            actor_harness: "test".to_string(),
            actor_agent: "multihop_csr".to_string(),
            session_id: "s1".to_string(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: None,
        })
        .expect("transition atom");
}

#[test]
fn mab_cr_three_hop_bridge_survives_2000_distractors_and_cycles() {
    let (_dir, store) = open_temp_store();
    let main_space = "mab-cr-main";
    let other_space = "other-space";

    let hop0_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:charles_darwin",
        "dossier",
        AtomValue::Literal("charles darwin expedition archive report".to_string()),
        &["entity:amala_paul"],
        WitnessKind::PrincipalDirective,
    );
    let hop1_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:amala_paul",
        "bridge",
        AtomValue::Literal("curator_handover_record_alpha".to_string()),
        &["entity:belgium_archive"],
        WitnessKind::ToolReceipt,
    );
    let hop2_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:belgium_archive",
        "bridge",
        AtomValue::Literal("sealed_transfer_manifest_beta".to_string()),
        &["entity:brussels_vault"],
        WitnessKind::ToolReceipt,
    );
    let hop3_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:brussels_vault",
        "vault_fact",
        AtomValue::Literal("final_specimen_deposit_gamma".to_string()),
        &["entity:charles_darwin"],
        WitnessKind::PrincipalDirective,
    );

    let e0_poison_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:amala_paul",
        "unverified_rumor",
        AtomValue::Literal("e0_poison_bridge_payload".to_string()),
        &["entity:e0_only_target"],
        WitnessKind::ModelAssertion,
    );
    let quarantine_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:belgium_archive",
        "quarantined_entry",
        AtomValue::Literal("quarantined_bridge_payload".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    transition_atom(
        &store,
        main_space,
        &quarantine_id,
        TransitionAction::Quarantine,
        "quarantined for audit",
    );

    let tombstone_id = assert_state_with_subjects(
        &store,
        main_space,
        "entity:belgium_archive",
        "retracted_entry",
        AtomValue::Literal("tombstoned_bridge_payload".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    transition_atom(
        &store,
        main_space,
        &tombstone_id,
        TransitionAction::Retract,
        "retracted obsolete entry",
    );

    let cross_space_id = assert_state_with_subjects(
        &store,
        other_space,
        "entity:brussels_vault",
        "vault_fact",
        AtomValue::Literal("cross_space_secret_payload".to_string()),
        &["entity:charles_darwin", "entity:amala_paul"],
        WitnessKind::PrincipalDirective,
    );

    for i in 0..2_100usize {
        assert_state_with_subjects(
            &store,
            main_space,
            &format!("distractor:doc_{i:04}"),
            "note",
            AtomValue::Literal(format!("expedition archive report filler_{i:04}")),
            &["distractor:shared_hub"],
            WitnessKind::ToolReceipt,
        );
    }

    let check_phase = |phase: &str| {
        let mut req = RecallRequest::new(main_space, "charles darwin expedition archive report");
        req.limit = 20;
        let resp = store.recall(&req).expect("recall multihop bridge");
        let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();

        assert!(
            hit_ids.contains(&hop0_id.as_str()),
            "[{phase}] missing hop0 seed {hop0_id}, got {hit_ids:?}"
        );
        assert!(
            hit_ids.contains(&hop1_id.as_str()),
            "[{phase}] missing hop1 bridge {hop1_id}, got {hit_ids:?}"
        );
        assert!(
            hit_ids.contains(&hop2_id.as_str()),
            "[{phase}] missing hop2 bridge {hop2_id}, got {hit_ids:?}"
        );
        assert!(
            hit_ids.contains(&hop3_id.as_str()),
            "[{phase}] missing hop3 target {hop3_id} in top-20 under 2100 distractors, got {hit_ids:?}"
        );
        assert!(
            !hit_ids.contains(&e0_poison_id.as_str()),
            "[{phase}] E0 poison atom leaked"
        );
        assert!(
            !hit_ids.contains(&quarantine_id.as_str()),
            "[{phase}] quarantined atom leaked"
        );
        assert!(
            !hit_ids.contains(&tombstone_id.as_str()),
            "[{phase}] tombstoned atom leaked"
        );
        assert!(
            !hit_ids.contains(&cross_space_id.as_str()),
            "[{phase}] cross-space atom leaked"
        );
        for h in &resp.hits {
            assert_eq!(h.atom.space_id, main_space, "[{phase}] cross-space leak");
            assert_ne!(
                h.atom.tier,
                EpistemicTier::E0Hypothesis,
                "[{phase}] E0 tier leak"
            );
            assert!(
                matches!(
                    h.atom.status,
                    LifecycleState::Active | LifecycleState::Contested
                ),
                "[{phase}] non-live status leak: {:?}",
                h.atom.status
            );
        }
    };

    check_phase("delta");
    store.refresh_snapshot().expect("refresh snapshot");
    check_phase("base");
}

#[test]
fn four_hop_strict_termination_and_alias_three_hop_closure() {
    let (_dir, store) = open_temp_store();
    let space = "mab-cr-term-alias";

    let h0 = assert_state_with_subjects(
        &store,
        space,
        "chain:t0",
        "seed",
        AtomValue::Literal("meridianprobe telemetryanchor baseline".to_string()),
        &["chain:t1"],
        WitnessKind::PrincipalDirective,
    );
    let h1 = assert_state_with_subjects(
        &store,
        space,
        "chain:t1",
        "step",
        AtomValue::Literal("relay_node_one".to_string()),
        &["chain:t2"],
        WitnessKind::ToolReceipt,
    );
    let h2 = assert_state_with_subjects(
        &store,
        space,
        "chain:t2",
        "step",
        AtomValue::Literal("relay_node_two".to_string()),
        &["chain:t3"],
        WitnessKind::ToolReceipt,
    );
    let h3 = assert_state_with_subjects(
        &store,
        space,
        "chain:t3",
        "step",
        AtomValue::Literal("relay_node_three".to_string()),
        &["chain:t4"],
        WitnessKind::ToolReceipt,
    );
    let h4 = assert_state_with_subjects(
        &store,
        space,
        "chain:t4",
        "step",
        AtomValue::Literal("relay_node_four_forbidden".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );

    assert_state_with_subjects(
        &store,
        space,
        "alphacodename",
        "alias",
        AtomValue::Literal("bravocodename".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );
    assert_state_with_subjects(
        &store,
        space,
        "bravocodename",
        "alias",
        AtomValue::Literal("charliecodename".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );
    assert_state_with_subjects(
        &store,
        space,
        "charliecodename",
        "alias",
        AtomValue::Literal("deltavaultkey".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );
    let alias_target_id = assert_state_with_subjects(
        &store,
        space,
        "fact:vault_target",
        "location",
        AtomValue::Literal("deltavaultkey encrypted_blueprint_store".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );

    store.refresh_snapshot().expect("refresh snapshot");

    let mut hop_req = RecallRequest::new(space, "meridianprobe telemetryanchor baseline");
    hop_req.limit = 20;
    let hop_resp = store.recall(&hop_req).expect("recall 4-hop chain");
    let hop_ids: Vec<&str> = hop_resp
        .hits
        .iter()
        .map(|h| h.atom.atom_id.as_str())
        .collect();
    assert!(hop_ids.contains(&h0.as_str()), "missing hop-0 {h0}");
    assert!(hop_ids.contains(&h1.as_str()), "missing hop-1 {h1}");
    assert!(hop_ids.contains(&h2.as_str()), "missing hop-2 {h2}");
    assert!(hop_ids.contains(&h3.as_str()), "missing hop-3 {h3}");
    assert!(
        !hop_ids.contains(&h4.as_str()),
        "hop-4 atom {h4} must not be reached beyond DIFFUSION_MAX_HOPS=3, got {hop_ids:?}"
    );

    let mut alias_req = RecallRequest::new(space, "alphacodename");
    alias_req.limit = 20;
    let alias_resp = store.recall(&alias_req).expect("recall 3-hop alias");
    let alias_ids: Vec<&str> = alias_resp
        .hits
        .iter()
        .map(|h| h.atom.atom_id.as_str())
        .collect();
    assert!(
        alias_ids.contains(&alias_target_id.as_str()),
        "expected 3-hop explicit alias closure A->B->C->D to retrieve {alias_target_id}, got {alias_ids:?}"
    );
}
