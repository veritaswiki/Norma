use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, NormaStore, StoreConfig};

use crate::harness::{DeterministicRng, TempWorkDir};

use super::db_stream::stream_corpus_samples_readonly;
use super::probe_sampler::{ProbeRegexes, RowSampleContext, sample_row_into_reservoirs};
use super::reservoir::{BoundedCohortReservoir, CohortReservoirs, RowPrios};

#[test]
fn bounded_cohort_reservoir_boundaries_and_max_recompute() {
    let mut zero: BoundedCohortReservoir<&str, usize> = BoundedCohortReservoir::new(0);
    assert!(!zero.accepts_prio(0));
    zero.insert(0, "a", 1);
    assert!(zero.into_sorted_values().is_empty());

    let mut single: BoundedCohortReservoir<&str, &str> = BoundedCohortReservoir::new(1);
    single.insert(50, "k1", "v1");
    assert!(!single.accepts_prio(50));
    assert!(single.accepts_prio(10));
    single.insert(10, "k1", "v1_better");
    single.insert(20, "k2", "v2_rejected");
    assert_eq!(single.into_sorted_values(), vec!["v1_better"]);

    let mut two: BoundedCohortReservoir<&str, &str> = BoundedCohortReservoir::new(2);
    two.insert(100, "a", "a_hi");
    two.insert(50, "b", "b_mid");
    two.insert(10, "a", "a_lo");
    assert!(two.accepts_prio(40));
    assert!(!two.accepts_prio(50));
    two.insert(40, "c", "c_in");
    assert_eq!(two.into_sorted_values(), vec!["a_lo", "c_in"]);
}

#[test]
fn probe_sampler_filters_short_paths_and_strips_punctuation() {
    let re = ProbeRegexes::compile().expect("compile probe regexes");
    let mut reservoirs = CohortReservoirs::new();
    let mut rng = DeterministicRng::new(0x1234_5678);
    let prios = RowPrios::draw(&mut rng, &reservoirs);
    let scope = ScopeKey::global();
    let kind = AtomKind::State {
        subject: "edge".to_string(),
        slot: "cfg".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal("check".to_string()),
    };

    let ctx_short = RowSampleContext {
        atom_id: "a1",
        space_id: "sp1",
        scope: &scope,
        kind: &kind,
        text: "path /tmp/a12. and host ops-gateway-1 on 10.0.0.1:8080",
    };
    sample_row_into_reservoirs(&mut reservoirs, &re, &prios, &ctx_short);
    assert!(reservoirs.path.into_sorted_values().is_empty());

    let mut reservoirs2 = CohortReservoirs::new();
    let prios2 = RowPrios::draw(&mut rng, &reservoirs2);
    let ctx_long = RowSampleContext {
        atom_id: "a2",
        space_id: "sp1",
        scope: &scope,
        kind: &kind,
        text: "saved at /var/log/norma_service.log; with norma-core",
    };
    sample_row_into_reservoirs(&mut reservoirs2, &re, &prios2, &ctx_long);
    let paths = reservoirs2.path.into_sorted_values();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].expected_literal, "/var/log/norma_service.log");
}

#[test]
fn stream_corpus_samples_handles_missing_db_and_filters_inactive_atoms() {
    let dir = TempWorkDir::new("stream-test").expect("tempdir");
    let missing = dir.path().join("does_not_exist.seg");
    let mut rng = DeterministicRng::new(42);
    assert!(stream_corpus_samples_readonly(&missing, &mut rng).is_err());

    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    let valid_req = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc".to_string(),
            slot: "addr".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("10.1.2.3:9000".to_string()),
        },
        WitnessKind::ToolReceipt,
    );
    let good = store.assert_atom(valid_req).expect("assert valid");
    let q_req = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc".to_string(),
            slot: "quarantine".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("10.8.8.8:9999".to_string()),
        },
        WitnessKind::ModelAssertion,
    );
    let _ = store.assert_atom(q_req).expect("assert quarantine");
    let db_path = store.db_path().to_path_buf();
    drop(store);

    let mut rng2 = DeterministicRng::new(99);
    let samples = stream_corpus_samples_readonly(&db_path, &mut rng2).expect("stream samples");
    assert_eq!(samples.initial_active_atoms, 1);
    assert_eq!(samples.initial_spaces, vec!["infra-lab".to_string()]);
    assert_eq!(samples.g11_ip.len(), 1);
    assert_eq!(samples.g11_ip[0].source_atom_id, good.atom.atom_id);
}
