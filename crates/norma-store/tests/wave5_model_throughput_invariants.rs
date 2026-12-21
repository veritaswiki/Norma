#![forbid(unsafe_code)]

use std::time::Instant;

use norma_core::{
    AtomKind, AtomValue, Cardinality, DEFAULT_SKELETON_SECTIONS, ExemplarKnnIndex,
    LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS, LabeledExemplar, ScopeKey, WitnessKind,
    bm25_search_tiles, compute_pairwise_day_diffs, extract_all_dates_with_anchor,
    extract_month_day_with_year, fold_long_document_dual_track, tile_document_lossless,
    verify_query_text_evidence_alignment,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    DurabilityMode, FoldedDocumentRequest, NormaStore, RecallRequest, StoreConfig,
    sidecar_field_path,
};

fn open_temp_store() -> Result<(norma_store::TempDirGuard, NormaStore), String> {
    let dir = norma_store::TempDirGuard::new("norma-eval-ws3-test")
        .map_err(|e| format!("create tempdir: {e}"))?;
    let store =
        NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal))
            .map_err(|e| format!("open store: {e}"))?;
    Ok((dir, store))
}

#[test]
fn assert_batch_incremental_delta_field_parity_without_refresh() -> Result<(), String> {
    let (_dir, store) = open_temp_store()?;
    let count = 600usize;
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let sp = format!("delta_sp_{}", i % 3);
        let input = BulkAtomInput::new(
            sp,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("svc:delta_{i:04}"),
                slot: "marker".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "synthetic delta parity probe_{i:04} active payload"
                )),
            },
            WitnessKind::ToolReceipt,
        );
        items.push(BulkIngestItem::Atom(Box::new(input)));
    }

    let report = store
        .assert_batch(items)
        .map_err(|e| format!("assert_batch: {e}"))?;
    assert_eq!(report.atoms_inserted, count as u64);

    for idx in [0usize, 111, 299, 444, 599] {
        let sp = format!("delta_sp_{}", idx % 3);
        let probe = format!("probe_{idx:04}");
        let mut req = RecallRequest::new(sp, &probe);
        req.limit = 5;
        let resp = store
            .recall(&req)
            .map_err(|e| format!("recall({idx}): {e}"))?;
        assert!(
            resp.hits.iter().any(|h| h.clause.contains(&probe)),
            "missing immediate delta-field hit for {probe}"
        );
    }
    Ok(())
}

#[test]
fn lazy_shard_cold_start_isolates_untouched_spaces() -> Result<(), String> {
    let dir = norma_store::TempDirGuard::new("norma-eval-ws3-lazy")
        .map_err(|e| format!("create tempdir: {e}"))?;
    let db_path;
    {
        let store =
            NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal))
                .map_err(|e| format!("open seed store: {e}"))?;
        db_path = store.db_path().to_path_buf();

        let mut items = Vec::with_capacity(12 * 100);
        for sp_idx in 0..12usize {
            let sp = format!("lazy_sp_{sp_idx:02}");
            for a_idx in 0..100usize {
                let text = if sp_idx == 4 && a_idx == 42 {
                    "amber_signal_0442 isolated cold-start target".to_string()
                } else {
                    format!("background_entry sp={sp_idx:02} idx={a_idx:03}")
                };
                items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
                    sp.clone(),
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: format!("node:l{sp_idx:02}_{a_idx:03}"),
                        slot: "state".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(text),
                    },
                    WitnessKind::ToolReceipt,
                ))));
            }
        }
        let _ = store
            .assert_batch(items)
            .map_err(|e| format!("seed batch: {e}"))?;
        store
            .refresh_snapshot()
            .map_err(|e| format!("refresh_snapshot: {e}"))?;
    }

    assert!(
        sidecar_field_path(&db_path).is_file(),
        "expected persisted .field sidecar image"
    );

    let cold_store =
        NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal))
            .map_err(|e| format!("cold open: {e}"))?;
    let mut req = RecallRequest::new("lazy_sp_04", "amber_signal_0442");
    req.limit = 5;
    let resp = cold_store
        .recall(&req)
        .map_err(|e| format!("cold recall: {e}"))?;
    assert!(
        resp.hits
            .iter()
            .any(|h| h.clause.contains("amber_signal_0442")),
        "expected cold-start target hit in lazy_sp_04"
    );

    let mat = cold_store
        .materialized_spaces_count()
        .map_err(|e| format!("materialized_spaces_count: {e}"))?;
    let stats = cold_store
        .snapshot_stats()
        .map_err(|e| format!("snapshot_stats: {e}"))?;
    assert_eq!(mat, 1, "expected exactly 1 materialized space, got {mat}");
    assert!(
        stats.spaces_count >= 12,
        "expected logical stats to report all 12 spaces, got {}",
        stats.spaces_count
    );
    Ok(())
}

#[test]
fn bidirectional_three_hop_bridging_survives_hop2_distractors() -> Result<(), String> {
    let (_dir, store) = open_temp_store()?;
    let mut items = Vec::with_capacity(123);
    let chain = [
        (
            "node_alpha",
            "links_to",
            "node_alpha links to node_beta across bridge_one",
        ),
        (
            "node_beta",
            "links_to",
            "node_beta relays to node_gamma across bridge_two",
        ),
        (
            "node_gamma",
            "links_to",
            "node_gamma reaches node_delta with terminal_beacon",
        ),
    ];
    for (subj, slot, val) in chain {
        items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "hop_sp",
            ScopeKey::global(),
            AtomKind::State {
                subject: subj.to_string(),
                slot: slot.to_string(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(val.to_string()),
            },
            WitnessKind::ToolReceipt,
        ))));
    }
    for d in 0..120usize {
        items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "hop_sp",
            ScopeKey::global(),
            AtomKind::State {
                subject: "node_beta".to_string(),
                slot: format!("aux_slot_{d:03}"),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("node_beta distractor branch aux_noise_{d:03}")),
            },
            WitnessKind::ToolReceipt,
        ))));
    }
    let _ = store
        .assert_batch(items)
        .map_err(|e| format!("assert_batch 3-hop: {e}"))?;

    let mut fwd = RecallRequest::new("hop_sp", "node_alpha");
    fwd.limit = 20;
    let fwd_resp = store
        .recall(&fwd)
        .map_err(|e| format!("forward recall: {e}"))?;
    assert!(
        fwd_resp
            .hits
            .iter()
            .any(|h| h.clause.contains("node_delta")),
        "forward 3-hop recall failed to reach node_delta"
    );

    let mut rev = RecallRequest::new("hop_sp", "node_delta");
    rev.limit = 20;
    let rev_resp = store
        .recall(&rev)
        .map_err(|e| format!("reverse recall: {e}"))?;
    assert!(
        rev_resp
            .hits
            .iter()
            .any(|h| h.clause.contains("node_alpha")),
        "reverse 3-hop recall failed to reach node_alpha"
    );
    Ok(())
}

#[test]
fn exemplar_knn_index_is_deterministic_accurate_and_fast() -> Result<(), String> {
    let classes: [(&str, [&str; 3]); 4] = [
        ("domain_hydro", ["turbine", "reservoir", "spillway"]),
        ("domain_solar", ["photovoltaic", "inverter", "irradiance"]),
        ("domain_wind", ["nacelle", "anemometer", "rotor"]),
        ("domain_grid", ["substation", "transformer", "feeder"]),
    ];
    let mut exemplars = Vec::with_capacity(800);
    for (c_idx, (label, terms)) in classes.iter().enumerate() {
        for j in 0..200usize {
            exemplars.push(LabeledExemplar {
                id: format!("k_{c_idx}_{j:03}"),
                text: format!(
                    "{} {} {} reading_{}",
                    terms[j % 3],
                    terms[(j + 1) % 3],
                    terms[(j + 2) % 3],
                    j % 37
                ),
                label: (*label).to_string(),
            });
        }
    }

    let idx_a = ExemplarKnnIndex::build(&exemplars);
    let idx_b = ExemplarKnnIndex::build(&exemplars);

    for (expected, terms) in classes {
        let query = format!("inspect {} {}", terms[0], terms[2]);
        let t0 = Instant::now();
        let pred_a = idx_a
            .predict(&query, 5)
            .ok_or_else(|| format!("missing prediction for {expected}"))?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        let pred_b = idx_b
            .predict(&query, 5)
            .ok_or_else(|| format!("missing second prediction for {expected}"))?;

        assert_eq!(pred_a.predicted_label, expected);
        assert_eq!(pred_a.predicted_label, pred_b.predicted_label);
        assert!(
            elapsed_ms < 50.0,
            "exemplar k-NN query exceeded debug budget: {elapsed_ms:.2}ms"
        );
    }
    Ok(())
}

#[test]
fn dual_track_folding_and_lossless_tile_retrieval_cover_all_bytes() -> Result<(), String> {
    let (_dir, store) = open_temp_store()?;
    let needle = "obsidian-compass-4419";
    let mut doc = String::with_capacity(64 * 1024);
    for ch in 0..16usize {
        doc.push_str(&format!("# Chapter {:02}\n\n", ch + 1));
        for p in 0..24usize {
            if ch == 11 && p == 10 {
                doc.push_str(&format!(
                    "Verified dispatch log: beacon calibration code is {needle} at northern ridge.\n"
                ));
            } else {
                doc.push_str(&format!(
                    "Routine telemetry entry ch={:02} p={p:02}: barometric reading stable on ridge loop.\n",
                    ch + 1
                ));
            }
        }
    }

    let direct_tiles =
        tile_document_lossless(&doc, LOSSLESS_TILE_CHARS, LOSSLESS_TILE_OVERLAP_CHARS);
    assert!(!direct_tiles.is_empty());
    assert_eq!(direct_tiles.first().map(|t| t.byte_start), Some(0));
    assert_eq!(direct_tiles.last().map(|t| t.byte_end), Some(doc.len()));
    assert!(
        direct_tiles
            .windows(2)
            .all(|w| w[1].byte_start <= w[0].byte_end && w[0].byte_end > w[0].byte_start)
    );

    let direct_hits = bm25_search_tiles(
        &direct_tiles,
        "beacon calibration code obsidian-compass-4419",
        3,
    );
    assert!(
        direct_hits
            .first()
            .and_then(|&(idx, _)| direct_tiles.get(idx as usize))
            .is_some_and(|t| doc[t.byte_start..t.byte_end].contains(needle)),
        "direct BM25 tile search missed needle at rank 1"
    );

    let (fold_index, dual_tiles) =
        fold_long_document_dual_track("synth_manual_01", &doc, DEFAULT_SKELETON_SECTIONS);
    assert_eq!(fold_index.total_bytes, doc.len());
    assert!(!fold_index.sections.is_empty());
    assert!(!dual_tiles.is_empty());

    let folded = store
        .assert_folded_document(FoldedDocumentRequest {
            space_id: "fold_test".to_string(),
            doc_id: "synth_manual_01".to_string(),
            scope: ScopeKey::global(),
            content: doc,
            max_section_bytes: 4_096,
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "test_harness".to_string(),
            actor_agent: "ws3".to_string(),
            session_id: "ws3-fold".to_string(),
            now_ms: None,
        })
        .map_err(|e| format!("assert_folded_document: {e}"))?;

    let hits = store
        .search_folded_document_tiles(
            "fold_test",
            &folded.blob_id,
            "beacon calibration code obsidian-compass-4419",
            5,
        )
        .map_err(|e| format!("search_folded_document_tiles: {e}"))?;
    assert!(
        hits.first().is_some_and(|h| h.text.contains(needle)),
        "store tile search missed needle at rank 1"
    );
    Ok(())
}

#[test]
fn month_day_pairwise_date_diffs_and_qualifier_mismatch_guard() -> Result<(), String> {
    let single = extract_month_day_with_year("Shipment departed March 15", 2026);
    assert_eq!(single.first().map(String::as_str), Some("2026-03-15"));

    let dates = extract_all_dates_with_anchor(
        "Inspection began on March 15 and finished on April 4.",
        Some("2026-01-01"),
    );
    assert!(dates.len() >= 2, "expected at least 2 extracted dates");

    let diffs = compute_pairwise_day_diffs(&dates);
    assert!(
        diffs.iter().any(|d| d.days_diff.abs() == 20),
        "expected pairwise diff of 20 days between March 15 and April 4"
    );

    let mismatch = verify_query_text_evidence_alignment(
        "What route did the sister choose?",
        &["The brother chose the coastal route.".to_string()],
    );
    assert!(
        mismatch.has_mismatch,
        "expected qualifier mismatch when query asks for sister and evidence mentions brother"
    );

    let aligned = verify_query_text_evidence_alignment(
        "What route did the sister choose?",
        &["The sister chose the coastal route.".to_string()],
    );
    assert!(
        !aligned.has_mismatch,
        "expected no mismatch when query and evidence both refer to sister"
    );
    Ok(())
}
