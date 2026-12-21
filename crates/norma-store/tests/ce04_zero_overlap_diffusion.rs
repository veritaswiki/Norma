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

#[test]
fn zero_lexical_overlap_semantic_seed_diffuses_to_preference_and_assistant_turn() {
    let (_dir, store) = open_temp_store();
    let space = "ce04-pref";

    let _bridge_id = assert_state_with_subjects(
        &store,
        space,
        "session:alpha",
        "context",
        AtomValue::Literal("ergonomic workstation layout configuration".to_string()),
        &["entity:user_pref_profile"],
        WitnessKind::ToolReceipt,
    );
    let pref_id = assert_state_with_subjects(
        &store,
        space,
        "entity:user_pref_profile",
        "preference",
        AtomValue::Literal("dark solarized palette monospace font".to_string()),
        &["session:beta"],
        WitnessKind::PrincipalDirective,
    );
    let assistant_turn_id = assert_state_with_subjects(
        &store,
        space,
        "session:beta",
        "assistant_turn",
        AtomValue::Literal("recommended vim keybindings enabled".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    store.refresh_snapshot().expect("refresh snapshot");

    let mut req = RecallRequest::new(
        space,
        "ergonomically workstationize layoutwise configurator",
    );
    req.limit = 10;
    let resp = store.recall(&req).expect("recall zero-overlap semantic");
    let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    assert!(
        hit_ids.contains(&pref_id.as_str()),
        "expected preference atom {pref_id} via hop-1 diffusion from semantic seed, got {hit_ids:?}"
    );
    assert!(
        hit_ids.contains(&assistant_turn_id.as_str()),
        "expected assistant-turn atom {assistant_turn_id} via hop-2 diffusion, got {hit_ids:?}"
    );

    let pref_hit = resp
        .hits
        .iter()
        .find(|h| h.atom.atom_id == pref_id)
        .expect("pref hit");
    let turn_hit = resp
        .hits
        .iter()
        .find(|h| h.atom.atom_id == assistant_turn_id)
        .expect("turn hit");
    assert_eq!(pref_hit.lex_score_milli, 0);
    assert_eq!(turn_hit.lex_score_milli, 0);
    assert!(pref_hit.struct_score_milli > turn_hit.struct_score_milli);
    assert!(pref_hit.sem_score_milli >= turn_hit.sem_score_milli);
}

#[test]
fn zero_lexical_overlap_entity_cooccurrence_diffuses_even_when_hop0_exceeds_eight() {
    let (_dir, store) = open_temp_store();
    let space = "ce04-cooccur";

    for i in 0..10usize {
        assert_state_with_subjects(
            &store,
            space,
            &format!("sess:turn_{i:02}"),
            "note",
            AtomValue::Literal(format!("unrelated_log_entry_{i:02}")),
            &["anchor_hub", "bridge_entity"],
            WitnessKind::ToolReceipt,
        );
    }
    let target_id = assert_state_with_subjects(
        &store,
        space,
        "bridge_entity",
        "preference",
        AtomValue::Literal("strict_deterministic_build_mode".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );
    store.refresh_snapshot().expect("refresh snapshot");

    let mut req = RecallRequest::new(space, "anchor_hub");
    req.limit = 20;
    let resp = store.recall(&req).expect("recall entity cooccurrence");
    let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    assert!(
        hit_ids.contains(&target_id.as_str()),
        "expected target {target_id} via hop-1 entity-cooccurrence diffusion when hop0 > 8, got {hit_ids:?}"
    );
}

#[test]
fn three_hop_cap_and_cycle_termination_hold_on_adversarial_graphs() {
    let (_dir, store) = open_temp_store();
    let space = "ce04-hops";

    let h0 = assert_state_with_subjects(
        &store,
        space,
        "chain:n0",
        "desc",
        AtomValue::Literal("quantumtelemetry calibration sequence".to_string()),
        &["edge:e01"],
        WitnessKind::ToolReceipt,
    );
    let h1 = assert_state_with_subjects(
        &store,
        space,
        "edge:e01",
        "link",
        AtomValue::Literal("hop_one_marker".to_string()),
        &["edge:e12"],
        WitnessKind::ToolReceipt,
    );
    let h2 = assert_state_with_subjects(
        &store,
        space,
        "edge:e12",
        "link",
        AtomValue::Literal("hop_two_marker".to_string()),
        &["edge:e23"],
        WitnessKind::ToolReceipt,
    );
    let h3 = assert_state_with_subjects(
        &store,
        space,
        "edge:e23",
        "link",
        AtomValue::Literal("hop_three_marker".to_string()),
        &["edge:e34"],
        WitnessKind::ToolReceipt,
    );
    let h4 = assert_state_with_subjects(
        &store,
        space,
        "edge:e34",
        "link",
        AtomValue::Literal("hop_four_beyond_cap".to_string()),
        &["edge:e45"],
        WitnessKind::ToolReceipt,
    );
    let h5 = assert_state_with_subjects(
        &store,
        space,
        "edge:e45",
        "link",
        AtomValue::Literal("hop_five_beyond_cap".to_string()),
        &["edge:e56"],
        WitnessKind::ToolReceipt,
    );

    let c1 = assert_state_with_subjects(
        &store,
        space,
        "cyc:a",
        "loop",
        AtomValue::Literal("cyclicalgraph resonance pattern".to_string()),
        &["cyc:b", "cyc:a"],
        WitnessKind::ToolReceipt,
    );
    let c2 = assert_state_with_subjects(
        &store,
        space,
        "cyc:b",
        "loop",
        AtomValue::Literal("cycle_node_beta".to_string()),
        &["cyc:c", "cyc:a"],
        WitnessKind::ToolReceipt,
    );
    let c3 = assert_state_with_subjects(
        &store,
        space,
        "cyc:c",
        "loop",
        AtomValue::Literal("cycle_node_gamma".to_string()),
        &["cyc:a", "cyc:b"],
        WitnessKind::ToolReceipt,
    );
    store.refresh_snapshot().expect("refresh snapshot");

    let mut req = RecallRequest::new(space, "quantumtelemetric calibrator sequentialize");
    req.limit = 20;
    let resp = store.recall(&req).expect("recall chain");
    let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    assert!(hit_ids.contains(&h0.as_str()), "missing seed h0");
    assert!(hit_ids.contains(&h1.as_str()), "missing hop-1 h1");
    assert!(hit_ids.contains(&h2.as_str()), "missing hop-2 h2");
    assert!(hit_ids.contains(&h3.as_str()), "missing hop-3 h3");
    assert!(
        !hit_ids.contains(&h4.as_str()),
        "hop-4 atom {h4} must not be reached beyond 3-hop cap"
    );
    assert!(
        !hit_ids.contains(&h5.as_str()),
        "hop-5 atom {h5} must not be reached beyond 3-hop cap"
    );

    let mut cyc_req = RecallRequest::new(space, "cyclicalgraphy resonator patternwise");
    cyc_req.limit = 20;
    let cyc_resp = store.recall(&cyc_req).expect("recall cyclic graph");
    let cyc_ids: Vec<&str> = cyc_resp
        .hits
        .iter()
        .map(|h| h.atom.atom_id.as_str())
        .collect();
    assert!(cyc_ids.contains(&c1.as_str()));
    assert!(cyc_ids.contains(&c2.as_str()));
    assert!(cyc_ids.contains(&c3.as_str()));
    for hit in &cyc_resp.hits {
        assert!(hit.score_milli > 0);
    }
}

#[test]
fn zero_cross_space_quarantine_superseded_and_tombstone_leakage() {
    let (_dir, store) = open_temp_store();
    let main_space = "space-main";
    let other_space = "space-other";

    let _seed_id = assert_state_with_subjects(
        &store,
        main_space,
        "seed:alpha",
        "context",
        AtomValue::Literal("hyperbolic geometry manifold".to_string()),
        &["shared:bridge"],
        WitnessKind::ToolReceipt,
    );
    let live_neighbor = assert_state_with_subjects(
        &store,
        main_space,
        "shared:bridge",
        "live_fact",
        AtomValue::Literal("valid_live_target".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    let cross_space_atom = assert_state_with_subjects(
        &store,
        other_space,
        "shared:bridge",
        "secret_fact",
        AtomValue::Literal("other_space_isolated_payload".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    let tomb_id = assert_state_with_subjects(
        &store,
        main_space,
        "shared:bridge",
        "deleted_fact",
        AtomValue::Literal("tombstoned_payload".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    store
        .transition_atom(TransitionRequest {
            space_id: main_space.to_string(),
            atom_id: tomb_id.clone(),
            expected_rev: None,
            action: TransitionAction::Retract,
            witness_kind: WitnessKind::PrincipalDirective,
            evidence_ref: String::new(),
            reason: Some("obsolete".to_string()),
            actor_harness: "test".to_string(),
            actor_agent: "ce04".to_string(),
            session_id: "s1".to_string(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: None,
        })
        .expect("tombstone atom");

    let old_id = assert_state_with_subjects(
        &store,
        main_space,
        "shared:bridge",
        "versioned_fact",
        AtomValue::Literal("superseded_v1_payload".to_string()),
        &[],
        WitnessKind::ToolReceipt,
    );
    let mut rep_req = AssertRequest::new(
        main_space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "shared:bridge".to_string(),
            slot: "versioned_fact".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("active_v2_payload".to_string()),
        },
        WitnessKind::PrincipalDirective,
    );
    rep_req.supersedes_id = Some(old_id.clone());
    rep_req.expected_rev = Some(1);
    let _new_id = store.assert_atom(rep_req).expect("supersede atom");

    let e0_id = assert_state_with_subjects(
        &store,
        main_space,
        "shared:bridge",
        "unverified_fact",
        AtomValue::Literal("quarantined_e0_payload".to_string()),
        &[],
        WitnessKind::ModelAssertion,
    );
    store.refresh_snapshot().expect("refresh snapshot");

    let mut req = RecallRequest::new(main_space, "hyperbolically geometricize manifoldwise");
    req.limit = 20;
    let resp = store.recall(&req).expect("recall isolation check");
    let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    assert!(
        hit_ids.contains(&live_neighbor.as_str()),
        "missing live_neighbor {live_neighbor} in hits={:?}",
        resp.hits
            .iter()
            .map(|h| (
                &h.atom.atom_id,
                h.sem_score_milli,
                &h.matched_channels,
                &h.clause
            ))
            .collect::<Vec<_>>()
    );
    assert!(!hit_ids.contains(&cross_space_atom.as_str()));
    assert!(!hit_ids.contains(&tomb_id.as_str()));
    assert!(!hit_ids.contains(&old_id.as_str()));
    assert!(!hit_ids.contains(&e0_id.as_str()));
    for h in &resp.hits {
        assert_eq!(h.atom.space_id, main_space);
        assert_ne!(h.atom.tier, EpistemicTier::E0Hypothesis);
        assert!(matches!(
            h.atom.status,
            LifecycleState::Active | LifecycleState::Contested
        ));
    }
}

#[test]
fn high_idf_exact_match_queries_remain_top_ranked() {
    let (_dir, store) = open_temp_store();
    let space = "ce04-lex";

    for i in 0..24usize {
        assert_state_with_subjects(
            &store,
            space,
            &format!("svc:cluster_{i:02}"),
            "endpoint",
            AtomValue::Literal(format!(
                "10.90.0.{i}:19420 background telemetry node_{i:02}"
            )),
            &["shared:mesh"],
            WitnessKind::ToolReceipt,
        );
    }
    let exact_id = assert_state_with_subjects(
        &store,
        space,
        "svc:needle",
        "config",
        AtomValue::Literal(
            "/srv/fixture/Workspaces/norma/crates/norma-store/src/recall/channels_graph.rs 10.90.99.77:19420".to_string(),
        ),
        &[],
        WitnessKind::PrincipalDirective,
    );
    store.refresh_snapshot().expect("refresh snapshot");

    let mut req = RecallRequest::new(
        space,
        "/srv/fixture/Workspaces/norma/crates/norma-store/src/recall/channels_graph.rs 10.90.99.77:19420",
    );
    req.limit = 5;
    let resp = store.recall(&req).expect("recall exact match");
    assert!(!resp.hits.is_empty());
    assert_eq!(
        resp.hits[0].atom.atom_id, exact_id,
        "high-IDF exact match must remain Top-1"
    );
}
