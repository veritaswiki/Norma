use norma_core::fxhash::FxHashSet;
use norma_core::{AtomKind, AtomValue, Cardinality, CompactStep, GuardPolarity};

use crate::harness::DeterministicRng;

use super::probes_g11::{
    extract_context_cue_from_kind, mutate_near_miss_literal, prepare_g11_probes_and_distractors,
};
use super::probes_g13::prepare_g13_multihop_chains;

#[test]
fn extract_context_cue_filters_stop_words_short_segments_and_duplicates() {
    let state_stop = AtomKind::State {
        subject: "store:spec/summary.fact".to_string(),
        slot: "gateway".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal("10.0.0.1:8080".to_string()),
    };
    assert_eq!(
        extract_context_cue_from_kind(&state_stop, "10.0.0.1:8080"),
        "gateway"
    );

    let state_dup = AtomKind::State {
        subject: "svc:Gateway".to_string(),
        slot: "session".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal("gateway:8080".to_string()),
    };
    assert_eq!(
        extract_context_cue_from_kind(&state_dup, "gateway:8080"),
        ""
    );

    let guard = AtomKind::Guard {
        target: "ops:firewall_policy".to_string(),
        polarity: GuardPolarity::Forbid,
        rule: "deny".to_string(),
        redirect: None,
        hard_pin: false,
    };
    assert_eq!(
        extract_context_cue_from_kind(&guard, "10.0.0.1:443"),
        "firewall_policy"
    );
    assert_eq!(extract_context_cue_from_kind(&guard, "FIREWALL_POLICY"), "");

    let op = AtomKind::Operator {
        domain: "deploy_mesh".to_string(),
        match_terms: Vec::new(),
        steps: vec![CompactStep {
            cmd: "ok".to_string(),
            expect: None,
        }],
        postcondition: "done".to_string(),
    };
    assert_eq!(
        extract_context_cue_from_kind(&op, "10.0.0.1:22"),
        "deploy_mesh"
    );
    assert_eq!(extract_context_cue_from_kind(&op, "DEPLOY_MESH"), "");
}

#[test]
fn mutate_near_miss_literal_handles_ip_ports_paths_and_collisions() {
    let mut gt = FxHashSet::default();
    gt.insert("10.0.0.1:59999".to_string());
    let mutated_ip = mutate_near_miss_literal("10.0.0.1:59999", 7, &gt);
    assert!(mutated_ip.starts_with("10.0.0.1:"));
    assert_ne!(mutated_ip, "10.0.0.1:59999");
    let port: u32 = mutated_ip
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse().ok())
        .expect("valid mutated port");
    assert!((1_025..60_000).contains(&port));

    let overflow_ip = mutate_near_miss_literal(&format!("10.0.0.1:{}", u32::MAX), 1, &gt);
    assert!(overflow_ip.starts_with("10.0.0.1:"));

    let path_lit = "/srv/norma/cfg.toml";
    let mutated_path = mutate_near_miss_literal(path_lit, 3, &gt);
    assert_eq!(mutated_path, "/srv/norma/cfg.toml-old-0003");
    gt.insert(mutated_path);
    assert_eq!(
        mutate_near_miss_literal(path_lit, 3, &gt),
        "/srv/norma/cfg.toml_alt_0003"
    );

    assert_eq!(
        mutate_near_miss_literal("INV_RULE_01", 9, &gt),
        "INV_RULE_01_alt_0009"
    );
}

#[test]
fn prepare_g11_probes_and_distractors_is_deterministic_and_disjoint() {
    let mut items_a = Vec::new();
    let mut rng_a = DeterministicRng::new(0x11_1111);
    let (probes_a, dist_a, cnt_a) = prepare_g11_probes_and_distractors(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        &mut items_a,
        &mut rng_a,
    )
    .expect("prepare g11 a");

    let mut items_b = Vec::new();
    let mut rng_b = DeterministicRng::new(0x11_1111);
    let (probes_b, dist_b, cnt_b) = prepare_g11_probes_and_distractors(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        &mut items_b,
        &mut rng_b,
    )
    .expect("prepare g11 b");

    assert_eq!(probes_a.len(), 112);
    assert_eq!(probes_a.len(), probes_b.len());
    assert_eq!(cnt_a, 2_048);
    assert_eq!(cnt_b, 2_048);
    assert_eq!(dist_a.len(), 2_048);
    assert_eq!(dist_a, dist_b);
    assert_eq!(items_a.len(), 112 + 2_048);
    for p in &probes_a {
        assert!(!p.expected_literal.contains("/home/"));
    }
}

#[test]
fn prepare_g13_multihop_chains_handles_padding_and_saturation() {
    let mut items_low = Vec::new();
    let mut rng_low = DeterministicRng::new(0x13_1313);
    let (chains_low, total_low, _) =
        prepare_g13_multihop_chains(0, Vec::new(), &mut items_low, &mut rng_low).expect("g13 low");
    assert_eq!(chains_low.len(), 50);
    assert_eq!(total_low, 125);
    assert_eq!(items_low.len(), 75 + 50 * 3);
    for c in &chains_low {
        assert!(c.blob_id.starts_with("b3:"));
        assert_eq!(c.blob_id.len(), 67);
    }

    let mut items_high = Vec::new();
    let mut rng_high = DeterministicRng::new(0x13_1313);
    let (chains_high, total_high, _) =
        prepare_g13_multihop_chains(100, Vec::new(), &mut items_high, &mut rng_high)
            .expect("g13 high");
    assert_eq!(chains_high.len(), 50);
    assert_eq!(total_high, 150);
    assert_eq!(items_high.len(), 50 * 3);
    assert_eq!(chains_low[0].query, chains_high[0].query);
    assert_eq!(chains_low[0].blob_id, chains_high[0].blob_id);
}
