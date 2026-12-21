#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::mem::{align_of, size_of};
use std::time::Instant;

use norma_engine::graph_recall::{
    DiffusionSemiring, FIELD_BODY, FIELD_ENTITY, FIELD_TITLE, HUB_DEGREE_LIMIT, NativeGraphRecall,
    RecallConfig, RecallScratch,
};
use norma_engine::relation_state::{LatestRelationValue, RelationStateIndex};
use norma_engine::turn_chain::{RoundRobinScratch, TurnAdjacencyIndex};
use norma_engine::{EDGE_FLAG_LIVE, EngineResult, HyperEdgeRecord, SymId, SymTable};

#[test]
fn hyperedge_record_size_and_alignment_16() {
    assert_eq!(size_of::<HyperEdgeRecord>(), 16);
    assert_eq!(align_of::<HyperEdgeRecord>(), 16);
}

#[test]
fn relation_state_3hop_causal_overwrite_under_distractors_and_codec() -> EngineResult<()> {
    let mut sym = SymTable::new();
    let mut index = RelationStateIndex::new();

    let subj_a = sym.intern("ent:alice")?;
    let obj_b_old = sym.intern("ent:team_legacy")?;
    let obj_b_new = sym.intern("ent:team_core")?;
    let obj_c_old = sym.intern("ent:dc_old")?;
    let obj_c_new = sym.intern("ent:dc_zurich")?;
    let obj_d_old = sym.intern("ent:region_us_old")?;
    let obj_d_new = sym.intern("ent:region_eu_central")?;

    let rel_member = sym.intern("rel:member_of")?;
    let rel_hosted = sym.intern("rel:hosted_in")?;
    let rel_region = sym.intern("rel:located_in")?;

    for i in 0u32..1_200 {
        let s = sym.intern(&format!("dist:subj_{i}"))?;
        let r = sym.intern(&format!("dist:rel_{}", i % 19))?;
        let o = sym.intern(&format!("dist:obj_{}", (i * 7) % 500))?;
        index.upsert(
            s,
            r,
            LatestRelationValue {
                obj_sym: o,
                atom_idx: 10_000 + i,
                tx_seq: u64::from(i + 1),
                tier: 1,
                valid_ts_day: 20_000 + (i as i32 % 30),
            },
        );
    }

    assert!(index.upsert(
        subj_a,
        rel_member,
        LatestRelationValue {
            obj_sym: obj_b_old,
            atom_idx: 1,
            tx_seq: 5_000,
            tier: 1,
            valid_ts_day: 20_100,
        },
    ));
    assert!(index.upsert(
        obj_b_old,
        rel_hosted,
        LatestRelationValue {
            obj_sym: obj_c_old,
            atom_idx: 2,
            tx_seq: 5_001,
            tier: 1,
            valid_ts_day: 20_100,
        },
    ));
    assert!(index.upsert(
        obj_c_old,
        rel_region,
        LatestRelationValue {
            obj_sym: obj_d_old,
            atom_idx: 3,
            tx_seq: 5_002,
            tier: 1,
            valid_ts_day: 20_100,
        },
    ));

    assert!(index.upsert(
        subj_a,
        rel_member,
        LatestRelationValue {
            obj_sym: obj_b_new,
            atom_idx: 11,
            tx_seq: 6_000,
            tier: 2,
            valid_ts_day: 20_200,
        },
    ));
    assert!(index.upsert(
        obj_b_new,
        rel_hosted,
        LatestRelationValue {
            obj_sym: obj_c_new,
            atom_idx: 12,
            tx_seq: 6_001,
            tier: 2,
            valid_ts_day: 20_200,
        },
    ));
    assert!(index.upsert(
        obj_c_new,
        rel_region,
        LatestRelationValue {
            obj_sym: obj_d_new,
            atom_idx: 13,
            tx_seq: 6_002,
            tier: 2,
            valid_ts_day: 20_200,
        },
    ));

    assert!(!index.upsert(
        subj_a,
        rel_member,
        LatestRelationValue {
            obj_sym: obj_b_old,
            atom_idx: 99,
            tx_seq: 5_500,
            tier: 3,
            valid_ts_day: 20_150,
        },
    ));
    assert!(!index.upsert(
        subj_a,
        rel_member,
        LatestRelationValue {
            obj_sym: obj_b_old,
            atom_idx: 100,
            tx_seq: 7_000,
            tier: 1,
            valid_ts_day: 20_300,
        },
    ));

    let res = index
        .resolve_chain(subj_a, &[rel_member, rel_hosted, rel_region])
        .ok_or_else(|| norma_engine::EngineError::Codec("expected 3-hop chain".to_owned()))?;
    assert_eq!(res.start_subj, subj_a);
    assert_eq!(res.final_obj, obj_d_new);
    assert_eq!(res.hops.len(), 3);
    assert_eq!(
        res.hops.first().map(|h| (h.obj_sym, h.tx_seq)),
        Some((obj_b_new, 6_000))
    );
    assert_eq!(
        res.hops.get(1).map(|h| (h.obj_sym, h.tx_seq)),
        Some((obj_c_new, 6_001))
    );
    assert_eq!(
        res.hops.get(2).map(|h| (h.obj_sym, h.tx_seq)),
        Some((obj_d_new, 6_002))
    );

    assert!(
        !index
            .subjects_with_relation_value(rel_member, obj_b_old)
            .contains(&subj_a)
    );
    assert_eq!(
        index.subjects_with_relation_value(rel_member, obj_b_new),
        &[subj_a]
    );

    let active_a = index.active_relations_of(subj_a);
    assert_eq!(active_a.len(), 1);
    assert_eq!(
        active_a.first().map(|(r, v)| (*r, v.obj_sym)),
        Some((rel_member, obj_b_new))
    );
    assert_eq!(index.revisions_of(subj_a, rel_member).len(), 4);

    let encoded = index.encode()?;
    let decoded = RelationStateIndex::decode(&encoded)?;
    assert_eq!(decoded, index);
    assert_eq!(
        decoded.resolve_chain(subj_a, &[rel_member, rel_hosted, rel_region]),
        Some(res)
    );

    Ok(())
}

#[test]
fn turn_adjacency_expands_neighbors_and_round_robins_10_sessions() -> EngineResult<()> {
    let mut turns = TurnAdjacencyIndex::new();
    let mut scored = Vec::new();

    for sess in 0u32..10 {
        let sess_sym = SymId(100 + sess);
        for &order in &[2u32, 0, 5, 1, 4, 3] {
            let atom_idx = sess * 10 + order;
            turns.insert(sess_sym, order, atom_idx)?;
            let score = if sess == 0 {
                10_000 - order * 10
            } else {
                5_000 - sess * 100 - order * 10
            };
            scored.push((atom_idx, score));
        }
    }

    assert_eq!(turns.session_count(), 10);
    assert_eq!(turns.len(), 60);

    let spans_s0 = turns.session_spans(SymId(100));
    assert_eq!(spans_s0.len(), 6);
    assert_eq!(
        spans_s0
            .iter()
            .map(|s| (s.turn_order, s.atom_idx))
            .collect::<Vec<_>>(),
        vec![(0, 0), (1, 1), (2, 2), (3, 3), (4, 4), (5, 5)]
    );

    assert_eq!(turns.neighbors(0, 1), vec![1]);
    assert_eq!(turns.neighbors(2, 1), vec![1, 3]);
    assert_eq!(turns.neighbors(2, 2), vec![0, 1, 3, 4]);
    assert_eq!(turns.neighbors(5, 1), vec![4]);
    assert_eq!(turns.neighbors(33, 1), vec![32, 34]);

    let rr_one = turns.round_robin_session_select(&scored, 1, 10);
    assert_eq!(rr_one.len(), 10);
    let unique_sessions: BTreeSet<SymId> = rr_one
        .iter()
        .filter_map(|&(atom, _)| turns.session_of(atom))
        .collect();
    assert_eq!(unique_sessions.len(), 10);

    let rr_two = turns.round_robin_session_select(&scored, 2, 20);
    assert_eq!(rr_two.len(), 20);
    for sess in 0u32..10 {
        let sess_sym = SymId(100 + sess);
        let count = rr_two
            .iter()
            .filter(|&&(atom, _)| turns.session_of(atom) == Some(sess_sym))
            .count();
        assert_eq!(count, 2);
    }

    let mut scratch = RoundRobinScratch::with_capacity(scored.len(), turns.session_count());
    let mut out = Vec::with_capacity(20);
    turns.round_robin_session_select_into(&scored, 2, 20, &mut scratch, &mut out);
    let caps = scratch.capacities();
    let out_cap = out.capacity();
    for _ in 0..500 {
        turns.round_robin_session_select_into(&scored, 2, 20, &mut scratch, &mut out);
        assert_eq!(scratch.capacities(), caps);
        assert_eq!(out.capacity(), out_cap);
        assert_eq!(out, rr_two);
    }

    Ok(())
}

#[test]
fn native_graph_recall_bm25f_bidir_hub_isolation_turn_boost_and_zero_alloc() -> EngineResult<()> {
    let mut engine = NativeGraphRecall::new();
    let num_nodes = 200usize;

    engine.index_doc_fields(
        1,
        &[
            ("Quantum Lattice Compaction", FIELD_TITLE),
            (
                "deterministic graphblas semiring kernel for hypergraph recall",
                FIELD_BODY,
            ),
            ("norma_engine", FIELD_ENTITY),
        ],
    )?;
    engine.index_doc_fields(
        2,
        &[
            ("General Notes", FIELD_TITLE),
            (
                "ordinary conversation with repeated common common common words",
                FIELD_BODY,
            ),
        ],
    )?;
    engine.index_doc_fields(
        3,
        &[
            ("Deactivated Quantum Compaction", FIELD_TITLE),
            (
                "quantum lattice compaction stale deleted record",
                FIELD_BODY,
            ),
        ],
    )?;
    engine.finalize_postings()?;
    engine.set_doc_active(3, false);

    let mut edges = vec![
        HyperEdgeRecord::new(1, 0, 10, 60_000, EDGE_FLAG_LIVE),
        HyperEdgeRecord::new(10, 0, 11, 55_000, EDGE_FLAG_LIVE),
        HyperEdgeRecord::new(12, 0, 1, 58_000, EDGE_FLAG_LIVE),
    ];

    let hub_node = 50u32;
    for target in 60u32..(60 + HUB_DEGREE_LIMIT + 24) {
        edges.push(HyperEdgeRecord::new(
            hub_node,
            0,
            target,
            65_000,
            EDGE_FLAG_LIVE,
        ));
    }
    edges.push(HyperEdgeRecord::new(1, 0, hub_node, 65_000, EDGE_FLAG_LIVE));
    engine.ingest_hyperedges_batch(num_nodes, &edges)?;

    assert!(engine.is_hub_isolated(hub_node));
    assert!(!engine.is_hub_isolated(1));

    let s0 = engine.sym.intern("sess:0")?;
    engine.turn_chain.insert(s0, 0, 1)?;
    engine.turn_chain.insert(s0, 1, 20)?;

    let mut query_terms = Vec::new();
    engine.tokenize_query_into("quantum compact", &mut query_terms);
    assert!(!query_terms.is_empty());

    let mut scratch = RecallScratch::with_capacity(num_nodes, 64, 16);
    let mut out = Vec::with_capacity(num_nodes);

    engine.score_terms_into(&query_terms, 8, &mut scratch, &mut out);
    assert_eq!(out.first().map(|&(d, _)| d), Some(1));
    assert!(!out.iter().any(|&(d, _)| d == 3));

    let cfg = RecallConfig {
        hops: 2,
        top_k: 12,
        semiring: DiffusionSemiring::MaxTimes,
        rel_filter: None,
        reverse_weight_q16: 49_152,
        turn_window: 1,
        turn_boost_q16: 24_576,
        round_robin_max_per_session: None,
    };

    engine.recall_query_into(&query_terms, &cfg, &mut scratch, &mut out)?;
    let recalled_ids: BTreeSet<u32> = out.iter().map(|&(d, _)| d).collect();
    assert!(recalled_ids.contains(&1));
    assert!(recalled_ids.contains(&10));
    assert!(recalled_ids.contains(&11));
    assert!(recalled_ids.contains(&12));
    assert!(recalled_ids.contains(&20));
    assert!(!recalled_ids.contains(&3));
    assert!(!recalled_ids.contains(&60));
    assert!(!recalled_ids.contains(&hub_node));

    let plus_cfg = RecallConfig {
        semiring: DiffusionSemiring::PlusTimes,
        ..cfg
    };
    engine.recall_query_into(&query_terms, &plus_cfg, &mut scratch, &mut out)?;
    assert!(out.iter().any(|&(d, _)| d == 10));

    let caps_before = scratch.capacities();
    let graph_caps_before = scratch.graph.capacities();
    let out_cap_before = out.capacity();
    for _ in 0..1_000 {
        engine.recall_query_into(&query_terms, &cfg, &mut scratch, &mut out)?;
        assert_eq!(scratch.capacities(), caps_before);
        assert_eq!(scratch.graph.capacities(), graph_caps_before);
        assert_eq!(out.capacity(), out_cap_before);
    }

    Ok(())
}

#[test]
fn perf_batch_ingest_and_warm_graphblas_multihop_recall() -> EngineResult<()> {
    let ingest_nodes = 16_384usize;
    let ingest_edge_count = 100_000usize;
    let mut batch_edges = Vec::with_capacity(ingest_edge_count);
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for i in 0..ingest_edge_count {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let src = (i % ingest_nodes) as u32;
        let dst = ((state >> 32) as usize % ingest_nodes) as u32;
        let rel = ((state >> 16) as u32) & 7;
        batch_edges.push(HyperEdgeRecord::new(src, rel, dst, 49_152, EDGE_FLAG_LIVE));
    }

    let mut ingest_engine = NativeGraphRecall::new();
    let t_ingest = Instant::now();
    let count = ingest_engine.ingest_hyperedges_batch(ingest_nodes, &batch_edges)?;
    let ingest_secs = t_ingest.elapsed().as_secs_f64().max(1e-9);
    let edges_per_sec = (count as f64) / ingest_secs;
    println!(
        "[PERF] batch_ingest: {} edges in {:.3} ms ({:.0} edges/s)",
        count,
        ingest_secs * 1_000.0,
        edges_per_sec
    );

    let recall_nodes = 4_096usize;
    let mut recall_edges = Vec::with_capacity(16_384 + 120);
    for u in 0u32..(recall_nodes as u32) {
        for step in 1u32..=4 {
            let v = (u.wrapping_mul(17).wrapping_add(step * 31)) % (recall_nodes as u32);
            recall_edges.push(HyperEdgeRecord::new(u, step & 3, v, 52_428, EDGE_FLAG_LIVE));
        }
    }
    let hub = 4_095u32;
    for target in 0u32..120 {
        recall_edges.push(HyperEdgeRecord::new(hub, 0, target, 60_000, EDGE_FLAG_LIVE));
    }

    let mut recall_engine = NativeGraphRecall::new();
    recall_engine.ingest_hyperedges_batch(recall_nodes, &recall_edges)?;
    assert!(recall_engine.is_hub_isolated(hub));

    for sess in 0u32..10 {
        let sess_sym = SymId(1_000 + sess);
        for t in 0u32..8 {
            recall_engine.turn_chain.insert(sess_sym, t, sess * 8 + t)?;
        }
    }

    let cfg = RecallConfig {
        hops: 2,
        top_k: 16,
        semiring: DiffusionSemiring::MaxTimes,
        rel_filter: None,
        reverse_weight_q16: 49_152,
        turn_window: 1,
        turn_boost_q16: 16_384,
        round_robin_max_per_session: None,
    };

    let anchors = [(7u32, 65_535u32), (23u32, 50_000u32)];
    let mut scratch = RecallScratch::with_capacity(recall_nodes, 64, 16);
    let mut out = Vec::with_capacity(recall_nodes);

    for _ in 0..200 {
        recall_engine.diffuse_bidirectional_into(&anchors, &cfg, &mut scratch, &mut out)?;
    }

    let caps_before = scratch.capacities();
    let graph_caps_before = scratch.graph.capacities();
    let out_cap_before = out.capacity();

    let iters = 2_000usize;
    let mut latencies_ns = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        recall_engine.diffuse_bidirectional_into(&anchors, &cfg, &mut scratch, &mut out)?;
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        assert!(!out.is_empty());
    }

    assert_eq!(scratch.capacities(), caps_before);
    assert_eq!(scratch.graph.capacities(), graph_caps_before);
    assert_eq!(out.capacity(), out_cap_before);

    latencies_ns.sort_unstable();
    let p50_us = (latencies_ns.get(iters / 2).copied().unwrap_or(0) as f64) / 1_000.0;
    let p99_us = (latencies_ns.get((iters * 99) / 100).copied().unwrap_or(0) as f64) / 1_000.0;
    println!(
        "[PERF] warm_graphblas_2hop_recall: p50 = {:.3} us, p99 = {:.3} us (iters = {})",
        p50_us, p99_us, iters
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            edges_per_sec >= 450_000.0,
            "batch ingest throughput {:.0} edges/s < 450,000 edges/s",
            edges_per_sec
        );
        assert!(
            p50_us <= 25.0,
            "warm GraphBLAS recall p50 {:.3} us > 25.0 us",
            p50_us
        );
    }

    Ok(())
}
