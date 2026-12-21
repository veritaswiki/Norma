use super::*;
use crate::types::{
    Anchor, Atom, AtomKind, AtomValue, Cardinality, CreditStats, EpistemicTier, GuardPolarity,
    LifecycleState, ScopeKey,
};

fn make_state_atom(
    id: &str,
    space_id: &str,
    subject: &str,
    slot: &str,
    cardinality: Cardinality,
    value: AtomValue,
    status: LifecycleState,
) -> Atom {
    Atom {
        atom_id: id.to_string(),
        space_id: space_id.to_string(),
        revision: 1,
        scope: ScopeKey::default(),
        kind: AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality,
            value,
        },
        slot_key: None,
        subjects: vec![subject.to_string()],
        body_hash: "0".repeat(64),
        tier: EpistemicTier::E1Corroborated,
        status,
        origin_seq: 1,
        verified_seq: None,
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::default(),
        token_len: 8,
        deref_blobs: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn partition_classification_and_write_audit_cover_all_variants() {
    let fact = make_state_atom(
        "a1",
        "sp",
        "apollo",
        "owner",
        Cardinality::Single,
        AtomValue::Literal("alice".into()),
        LifecycleState::Active,
    );
    let audit = audit_symbolic_write(&fact);
    assert_eq!(audit.partition, SymbolicPartition::FactSingle);
    assert_eq!(audit.recommended_cardinality, Cardinality::Single);
    assert!(audit.cardinality_aligned);

    let mut episode = make_state_atom(
        "a2",
        "sp",
        "apollo",
        "note",
        Cardinality::Single,
        AtomValue::Literal("meeting".into()),
        LifecycleState::Active,
    );
    episode
        .anchors
        .push(Anchor::LeaseUntilMs { unix_ms: 9_999 });
    let ep_audit = audit_symbolic_write(&episode);
    assert_eq!(ep_audit.partition, SymbolicPartition::EpisodeSet);
    assert_eq!(ep_audit.recommended_cardinality, Cardinality::Set);
    assert!(!ep_audit.cardinality_aligned);

    let guard = Atom {
        kind: AtomKind::Guard {
            target: "prod".into(),
            polarity: GuardPolarity::Forbid,
            rule: "no force push".into(),
            redirect: None,
            hard_pin: true,
        },
        ..fact
    };
    let g_audit = audit_symbolic_write(&guard);
    assert_eq!(g_audit.partition, SymbolicPartition::RuleSchema);
    assert!(g_audit.cardinality_aligned);
}

#[test]
fn compute_pmi_milli_handles_zeros_equality_and_clamping() {
    assert_eq!(compute_pmi_milli(0, 10, 10, 100), 0);
    assert_eq!(compute_pmi_milli(5, 0, 10, 100), 0);
    assert_eq!(compute_pmi_milli(5, 10, 0, 100), 0);
    assert_eq!(compute_pmi_milli(5, 10, 10, 0), 0);
    assert_eq!(compute_pmi_milli(1, 10, 10, 100), 0);
    assert_eq!(compute_pmi_milli(1, 1, 1, 1_000_000), 5_000);
    assert_eq!(compute_pmi_milli(1, 1_000_000, 1_000_000, 1), -5_000);
    assert_eq!(compute_pmi_milli(4, 4, 4, 8), 1_000);
    assert_eq!(compute_pmi_milli(2, 4, 4, 4), -1_000);
    assert_eq!(compute_pmi_milli(u32::MAX, 1, 1, u32::MAX), 5_000);
}

#[test]
fn discover_shadow_candidates_extracts_renames_filters_inactive_and_enforces_caps() {
    let atoms = vec![
        make_state_atom(
            "a1",
            "sp",
            "Zeus",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Jupiter".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "a2",
            "sp",
            "Orion",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("(Orion) formerly (Hunter); extra".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "a3",
            "sp",
            "Ghost",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Phantom".into()),
            LifecycleState::Superseded,
        ),
        make_state_atom(
            "a4",
            "other_sp",
            "Mars",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Ares".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "a5",
            "sp",
            "x",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("y".into()),
            LifecycleState::Active,
        ),
    ];

    let zero_cfg = ShadowBootstrapConfig {
        max_candidates_per_space: 0,
        ..Default::default()
    };
    assert!(discover_shadow_candidates("sp", &atoms, &zero_cfg, 10).is_empty());

    let cfg = ShadowBootstrapConfig {
        min_support_count: 1,
        min_pmi_milli: 0,
        max_candidates_per_space: 32,
        max_expansion_terms_per_trigger: 1,
    };
    let cands = discover_shadow_candidates("sp", &atoms, &cfg, 42);
    assert!(
        cands
            .iter()
            .all(|c| c.space_id == "sp" && c.created_seq == 42)
    );
    assert!(
        cands
            .iter()
            .any(|c| c.trigger == "zeus" && c.target == "jupiter")
    );
    assert!(
        cands
            .iter()
            .any(|c| c.trigger == "jupiter" && c.target == "zeus")
    );
    assert!(
        cands
            .iter()
            .any(|c| c.trigger == "orion" && c.target == "hunter")
    );
    assert!(
        !cands
            .iter()
            .any(|c| c.trigger == "ghost" || c.trigger == "mars")
    );
    assert!(!cands.iter().any(|c| c.trigger == "x" || c.target == "y"));

    let cands_repeat = discover_shadow_candidates("sp", &atoms, &cfg, 42);
    assert_eq!(cands, cands_repeat);
}

#[test]
fn discover_shadow_candidates_discovers_slot_synonyms_and_shared_subjects() {
    let atoms = vec![
        make_state_atom(
            "s1",
            "sp",
            "alpha",
            "owner",
            Cardinality::Single,
            AtomValue::Literal("coreteam".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "s2",
            "sp",
            "alpha",
            "maintainer",
            Cardinality::Single,
            AtomValue::Literal("coreteam".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "s3",
            "sp",
            "beta",
            "region",
            Cardinality::Single,
            AtomValue::Literal("uswest".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "s4",
            "sp",
            "gamma",
            "region",
            Cardinality::Single,
            AtomValue::Literal("euwest".into()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "s5",
            "sp",
            "delta",
            "region",
            Cardinality::Single,
            AtomValue::Literal("apeast".into()),
            LifecycleState::Active,
        ),
    ];
    let cfg = ShadowBootstrapConfig {
        min_support_count: 2,
        min_pmi_milli: 100,
        max_candidates_per_space: 32,
        max_expansion_terms_per_trigger: 4,
    };
    let cands = discover_shadow_candidates("sp", &atoms, &cfg, 7);
    assert!(cands.iter().any(|c| {
        c.evidence_kind == BootstrapEvidenceKind::SharedSubjectCooccurrence
            && c.trigger == "alpha"
            && c.target == "coreteam"
    }));
    assert!(cands.iter().any(|c| {
        c.evidence_kind == BootstrapEvidenceKind::SlotSynonym
            && c.trigger == "maintainer"
            && c.target == "owner"
    }));
}

#[test]
fn compute_pmi_milli_symmetry_fractional_ratios_and_u32_max_bounds() {
    let symmetry_cases = [
        (1_u32, 2_u32, 5_u32, 20_u32),
        (3, 4, 9, 36),
        (7, 11, 13, 100),
        (5, 10, 25, 250),
        (u32::MAX, 1, u32::MAX, u32::MAX),
        (1, 2, u32::MAX, u32::MAX),
    ];
    for (co, a, b, n) in symmetry_cases {
        let ab = compute_pmi_milli(co, a, b, n);
        let ba = compute_pmi_milli(co, b, a, n);
        assert_eq!(ab, ba);
        assert!((-5_000..=5_000).contains(&ab));
    }

    let pmi_three_halves = compute_pmi_milli(3, 4, 4, 8);
    let pmi_two_thirds = compute_pmi_milli(2, 6, 6, 12);
    let pmi_three = compute_pmi_milli(3, 4, 4, 16);
    let pmi_one_third = compute_pmi_milli(1, 6, 6, 12);
    assert!(pmi_three_halves > 0);
    assert!(pmi_two_thirds < 0);
    assert!(pmi_three > pmi_three_halves);
    assert!(pmi_one_third < pmi_two_thirds);
    assert!((pmi_three_halves + pmi_two_thirds).abs() <= 2);
    assert!((pmi_three + pmi_one_third).abs() <= 2);

    for (co, a, b, n) in [
        (u32::MAX, u32::MAX, u32::MAX, u32::MAX),
        (u32::MAX, 1, 1, u32::MAX),
        (1, u32::MAX, u32::MAX, 1),
        (u32::MAX, u32::MAX, 1, 1),
        (1, u32::MAX, 1, u32::MAX),
    ] {
        let val = compute_pmi_milli(co, a, b, n);
        assert!((-5_000..=5_000).contains(&val));
    }
    assert_eq!(compute_pmi_milli(u32::MAX, u32::MAX, u32::MAX, u32::MAX), 0);
    assert_eq!(compute_pmi_milli(u32::MAX, 1, 1, u32::MAX), 5_000);
    assert_eq!(compute_pmi_milli(1, u32::MAX, u32::MAX, 1), -5_000);
}

#[test]
fn discover_shadow_candidates_empty_zero_cap_and_non_active_states() {
    let valid_atoms = vec![make_state_atom(
        "a1",
        "sp",
        "Alpha",
        "alias",
        Cardinality::Single,
        AtomValue::Literal("Alpha aka Beta".to_string()),
        LifecycleState::Active,
    )];

    let zero_exp_cfg = ShadowBootstrapConfig {
        max_expansion_terms_per_trigger: 0,
        ..ShadowBootstrapConfig::default()
    };
    assert!(discover_shadow_candidates("sp", &valid_atoms, &zero_exp_cfg, 1).is_empty());

    let default_cfg = ShadowBootstrapConfig::default();
    assert!(discover_shadow_candidates("sp", &[], &default_cfg, 1).is_empty());
    assert!(discover_shadow_candidates("other_space", &valid_atoms, &default_cfg, 1).is_empty());

    let inactive_atoms = vec![
        make_state_atom(
            "i1",
            "sp",
            "Alpha",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka ContestedTerm".to_string()),
            LifecycleState::Contested,
        ),
        make_state_atom(
            "i2",
            "sp",
            "Alpha",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka QuarantinedTerm".to_string()),
            LifecycleState::Quarantine,
        ),
        make_state_atom(
            "i3",
            "sp",
            "Alpha",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka SupersededTerm".to_string()),
            LifecycleState::Superseded,
        ),
        make_state_atom(
            "i4",
            "sp",
            "Alpha",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka RetractedTerm".to_string()),
            LifecycleState::Tombstone,
        ),
    ];
    assert!(discover_shadow_candidates("sp", &inactive_atoms, &default_cfg, 1).is_empty());
}

#[test]
fn discover_shadow_candidates_rename_edge_cases_and_guard_operator_kinds() {
    let mut guard_atom = make_state_atom(
        "g1",
        "sp",
        "Mercury",
        "rule",
        Cardinality::Single,
        AtomValue::Literal(String::new()),
        LifecycleState::Active,
    );
    guard_atom.kind = AtomKind::Guard {
        target: "Mercury".to_string(),
        polarity: GuardPolarity::Forbid,
        rule: "Mercury aka Hermes".to_string(),
        redirect: None,
        hard_pin: false,
    };

    let mut operator_atom = make_state_atom(
        "o1",
        "sp",
        "Cobalt",
        "op",
        Cardinality::Single,
        AtomValue::Literal(String::new()),
        LifecycleState::Active,
    );
    operator_atom.kind = AtomKind::Operator {
        domain: "Cobalt".to_string(),
        match_terms: vec!["deploy".to_string()],
        steps: Vec::new(),
        postcondition: "Cobalt aka Cerulean".to_string(),
    };

    let atoms = vec![
        make_state_atom(
            "r1",
            "sp",
            "Firebird",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("aka Phoenix".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "r2",
            "sp",
            "Atlas",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("Atlas aka Atlas".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "r3",
            "sp",
            "Noise",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("!!! aka ???".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "r4",
            "sp",
            "SingleChar",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("a aka b".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "r5",
            "sp",
            "MixedShort",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("Vanguard aka x".to_string()),
            LifecycleState::Active,
        ),
        guard_atom,
        operator_atom,
    ];

    let candidates = discover_shadow_candidates("sp", &atoms, &ShadowBootstrapConfig::default(), 9);
    assert!(
        candidates
            .iter()
            .any(|c| c.trigger == "firebird" && c.target == "phoenix")
    );
    assert!(
        candidates
            .iter()
            .any(|c| c.trigger == "mercury" && c.target == "hermes")
    );
    assert!(
        candidates
            .iter()
            .any(|c| c.trigger == "cobalt" && c.target == "cerulean")
    );
    assert!(!candidates.iter().any(|c| c.trigger == c.target));
    assert!(
        !candidates
            .iter()
            .any(|c| c.trigger.len() < 2 || c.target.len() < 2)
    );
    assert!(
        !candidates
            .iter()
            .any(|c| c.trigger == "vanguard" || c.target == "vanguard")
    );
}

#[test]
fn discover_shadow_candidates_merges_evidence_and_resolves_weight_precedence() {
    let mut high_pmi_atoms = vec![
        make_state_atom(
            "ren_hi",
            "sp_hi",
            "Zephyr",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Boreas".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "co_hi_1",
            "sp_hi",
            "Zephyr",
            "tag",
            Cardinality::Set,
            AtomValue::Literal("Boreas".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "co_hi_2",
            "sp_hi",
            "Zephyr",
            "label",
            Cardinality::Set,
            AtomValue::Literal("Boreas".to_string()),
            LifecycleState::Active,
        ),
    ];
    for idx in 0..32_u32 {
        high_pmi_atoms.push(make_state_atom(
            &format!("bg_{idx}"),
            "sp_hi",
            &format!("bg_sub_{idx}"),
            "tag",
            Cardinality::Set,
            AtomValue::Literal(format!("filler_{idx}")),
            LifecycleState::Active,
        ));
    }

    let hi_cands = discover_shadow_candidates(
        "sp_hi",
        &high_pmi_atoms,
        &ShadowBootstrapConfig::default(),
        5,
    );
    let Some(hi_merged) = hi_cands
        .iter()
        .find(|c| c.trigger == "zephyr" && c.target == "boreas")
    else {
        panic!("expected merged zephyr->boreas candidate");
    };
    assert_eq!(
        hi_merged.evidence_kind,
        BootstrapEvidenceKind::SharedSubjectCooccurrence
    );
    assert!(hi_merged.pmi_milli > 3_000);
    assert!(hi_merged.weight_milli > 900);
    assert_eq!(hi_merged.support_count, 3);
    assert_eq!(
        hi_merged.provenance_atom_ids,
        vec!["co_hi_1", "co_hi_2", "ren_hi"]
    );

    let low_pmi_atoms = vec![
        make_state_atom(
            "ren_lo",
            "sp_lo",
            "Orion",
            "alias",
            Cardinality::Single,
            AtomValue::Literal("Lyra".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "co_lo_1",
            "sp_lo",
            "Orion",
            "tag",
            Cardinality::Set,
            AtomValue::Literal("Lyra".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "co_lo_2",
            "sp_lo",
            "Draco",
            "tag",
            Cardinality::Set,
            AtomValue::Literal("Cygnus".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "co_lo_3",
            "sp_lo",
            "Vega",
            "tag",
            Cardinality::Set,
            AtomValue::Literal("Altair".to_string()),
            LifecycleState::Active,
        ),
    ];

    let lo_cands = discover_shadow_candidates(
        "sp_lo",
        &low_pmi_atoms,
        &ShadowBootstrapConfig::default(),
        5,
    );
    let Some(lo_merged) = lo_cands
        .iter()
        .find(|c| c.trigger == "orion" && c.target == "lyra")
    else {
        panic!("expected merged orion->lyra candidate");
    };
    assert_eq!(
        lo_merged.evidence_kind,
        BootstrapEvidenceKind::ExplicitRename
    );
    assert_eq!(lo_merged.weight_milli, 900);
    assert!(lo_merged.pmi_milli < 3_000);
    assert_eq!(lo_merged.support_count, 2);
    assert_eq!(lo_merged.provenance_atom_ids, vec!["co_lo_1", "ren_lo"]);
}

#[test]
fn discover_shadow_candidates_caps_permutations_and_non_literal_values() {
    let base_atoms = vec![
        make_state_atom(
            "p1",
            "sp",
            "Alpha",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka Delta".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "p2",
            "sp",
            "Alpha",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka Beta".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "p3",
            "sp",
            "Alpha",
            "summary",
            Cardinality::Single,
            AtomValue::Literal("Alpha aka Gamma".to_string()),
            LifecycleState::Active,
        ),
        make_state_atom(
            "p4",
            "sp",
            "SensorA",
            "reading",
            Cardinality::Single,
            AtomValue::Int(42),
            LifecycleState::Active,
        ),
    ];

    let cfg = ShadowBootstrapConfig {
        max_candidates_per_space: 3,
        max_expansion_terms_per_trigger: 2,
        ..ShadowBootstrapConfig::default()
    };

    let forward = discover_shadow_candidates("sp", &base_atoms, &cfg, 11);
    assert_eq!(forward.len(), 3);
    assert!(
        !forward
            .iter()
            .any(|c| c.trigger == "42" || c.target == "42")
    );

    let mut per_trigger = std::collections::BTreeMap::<&str, usize>::new();
    for cand in &forward {
        *per_trigger.entry(cand.trigger.as_str()).or_insert(0) += 1;
    }
    assert!(per_trigger.values().all(|&count| count <= 2));

    let mut reversed = base_atoms;
    reversed.reverse();
    assert_eq!(
        forward,
        discover_shadow_candidates("sp", &reversed, &cfg, 11)
    );
}
