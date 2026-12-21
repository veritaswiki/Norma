use norma_core::decision_engine::DecisionEngineConfig;
use norma_core::{
    AtomKind, AtomValue, BitemporalAblationConfig, BlobKind, Cardinality, GuardPolarity,
    MAX_COMPILE_BYTES, ScopeKey, WitnessKind, estimate_tokens,
};
use norma_engine::TempDirGuard;
use norma_store::recall::{
    CompileRequest, RecallRequest, TileRubricCandidate, score_blob_tile_candidates_decision2,
};
use norma_store::{AssertRequest, NormaStore, PutBlobRequest, SessionFormat, StoreConfig};

fn open_store(dir: &TempDirGuard, d2: DecisionEngineConfig) -> NormaStore {
    NormaStore::open(StoreConfig::new(dir.path()).with_decision_engine(d2)).expect("open store")
}

#[test]
fn decision2_profile_injection_preserves_kv_prefix_and_stratum0_isolation() {
    let dir = TempDirGuard::new("d2_profile_kv").expect("tempdir");
    let store = open_store(&dir, DecisionEngineConfig::default());

    let pin_req = AssertRequest::new(
        "sp_prof",
        ScopeKey::global(),
        AtomKind::Guard {
            target: "runtime".into(),
            polarity: GuardPolarity::Require,
            rule: "zero_llm_runtime".into(),
            redirect: None,
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
    );
    store.assert_atom(pin_req).expect("pin guard");

    let jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2026-04-01\",\"role\":\"user\",\"content\":\"I prefer vegan ramen and I am allergic to shellfish.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2026-04-02\",\"role\":\"user\",\"content\":\"My favorite weekend hike is Mount Rainier.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2026-04-03\",\"role\":\"user\",\"content\":\"The deployment server runs on port 19420.\"}\n"
    );
    store
        .ingest_sessions(
            "sp_prof",
            SessionFormat::Jsonl,
            jsonl,
            &BitemporalAblationConfig::all_enabled(),
        )
        .expect("ingest sessions");

    let mut factual_req = CompileRequest::new("sp_prof");
    factual_req.query = "What port does the deployment server run on?".into();
    factual_req.budget_tokens = 1_200;
    factual_req.prefix_ratio_milli = 350;
    let factual_resp = store.compile(factual_req).expect("compile factual");
    assert!(
        !factual_resp.prefix_block.contains("vegan ramen"),
        "preference must never leak into Stratum 0 FROZEN_PREFIX"
    );
    assert!(
        !factual_resp.delta_block.contains("[DECISION2_USER_PROFILE"),
        "factual query must not trigger user profile injection: {}",
        factual_resp.delta_block
    );

    let mut pref_req = CompileRequest::new("sp_prof");
    pref_req.query = "Can you recommend a dinner restaurant for me matching my preference?".into();
    pref_req.budget_tokens = 1_200;
    pref_req.prefix_ratio_milli = 350;
    pref_req.prev_frame_id = Some(factual_resp.frame_id.clone());
    pref_req.known_prefix_hash = Some(factual_resp.prefix_hash.clone());
    let pref_resp = store.compile(pref_req).expect("compile preference");

    assert_eq!(
        pref_resp.prefix_hash, factual_resp.prefix_hash,
        "KV prefix hash must remain byte-identical across factual and preference queries"
    );
    assert!(
        pref_resp.prefix_unchanged,
        "KV prefix short-circuit must hold when Decision-2 injects into SCOPED_DELTA"
    );
    assert!(
        pref_resp.delta_block.contains("vegan ramen")
            || pref_resp.delta_block.contains("[DECISION2_USER_PROFILE"),
        "preference query must surface user profile in SCOPED_DELTA: {}",
        pref_resp.delta_block
    );
}

#[test]
fn decision2_ablation_toggle_and_abstention_guard_behave_cleanly() {
    let dir_on = TempDirGuard::new("d2_ablate_on").expect("tempdir");
    let dir_off = TempDirGuard::new("d2_ablate_off").expect("tempdir");
    let store_on = open_store(&dir_on, DecisionEngineConfig::default());
    let store_off = open_store(&dir_off, DecisionEngineConfig::disabled());

    for st in [&store_on, &store_off] {
        st.assert_atom(AssertRequest::new(
            "sp_abs",
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:self".into(),
                slot: "pet_adoption".into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal("I adopted a rescue greyhound named Comet.".into()),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert pet");
    }

    let mut hit_req = CompileRequest::new("sp_abs");
    hit_req.query = "Did I ever mention adopting a rescue greyhound?".into();
    hit_req.budget_tokens = 900;
    let on_hit = store_on.compile(hit_req.clone()).expect("compile on hit");
    let off_hit = store_off.compile(hit_req).expect("compile off hit");

    assert!(
        on_hit.delta_block.contains("[!DECISION2_EVIDENCE_PRESENT]"),
        "Decision-2 abstention guard must emit verification anchor when evidence is present: {}",
        on_hit.delta_block
    );
    assert!(
        !off_hit
            .delta_block
            .contains("[!DECISION2_EVIDENCE_PRESENT]"),
        "NORMA_DECISION_ENGINE=0 ablation must disable Decision-2 anchors"
    );

    let mut miss_req = CompileRequest::new("sp_abs");
    miss_req.query = "Did I ever mention owning a nuclear submarine?".into();
    miss_req.budget_tokens = 900;
    let on_miss = store_on.compile(miss_req).expect("compile on miss");
    assert!(
        !on_miss
            .delta_block
            .contains("[!DECISION2_EVIDENCE_PRESENT]"),
        "abstention guard must stay silent when query facets have zero evidence match: {}",
        on_miss.delta_block
    );
}

#[test]
fn decision2_respects_g01_hard_token_budget_and_aspect_ranking() {
    let dir = TempDirGuard::new("d2_budget_aspect").expect("tempdir");
    let store = open_store(&dir, DecisionEngineConfig::default());

    let filler = "Background archival note without completion details. ".repeat(6);
    store
        .assert_atom(AssertRequest::new(
            "sp_asp",
            ScopeKey::global(),
            AtomKind::State {
                subject: "turn:1".into(),
                slot: "reading_log_1".into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(format!(
                    "I am currently reading Dune and halfway through Chapter 3. {filler}"
                )),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert in-progress");
    store
        .assert_atom(AssertRequest::new(
            "sp_asp",
            ScopeKey::global(),
            AtomKind::State {
                subject: "turn:2".into(),
                slot: "reading_log_2".into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(format!(
                    "I finished reading Dune last Tuesday and loved the ending. {filler}"
                )),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert finished");

    for budget in [96u32, 160, 600] {
        let mut req = CompileRequest::new("sp_asp");
        req.query = "Which book have I finished reading?".into();
        req.budget_tokens = budget;
        req.prefix_ratio_milli = 250;
        let resp = store.compile(req).expect("compile aspect");
        assert!(
            resp.tokens_used <= budget,
            "G01 hard token budget violated: used={} > budget={budget}",
            resp.tokens_used
        );
        assert!(
            estimate_tokens(&resp.full_text) <= budget,
            "G01 estimated full_text tokens violated"
        );
        assert!(resp.full_text.len() <= MAX_COMPILE_BYTES);
    }

    let recall_resp = store
        .recall(&RecallRequest::new(
            "sp_asp",
            "Which book have I finished reading?",
        ))
        .expect("recall aspect");
    assert!(
        recall_resp.hits.len() >= 2,
        "expected both reading logs in recall hits"
    );
    let fin_idx = recall_resp
        .hits
        .iter()
        .position(|h| h.clause.contains("finished reading Dune"))
        .expect("finished reading hit");
    let cur_idx = recall_resp
        .hits
        .iter()
        .position(|h| h.clause.contains("currently reading Dune"))
        .expect("currently reading hit");
    assert!(
        fin_idx < cur_idx,
        "completion_aspect_match must rank 'finished reading' ahead of 'currently reading': {:?}",
        recall_resp
            .hits
            .iter()
            .map(|h| (h.score_milli, &h.clause))
            .collect::<Vec<_>>()
    );
}

#[test]
fn decision2_ttl_choice_calibration_and_tile_rubric_scoring() {
    let dir = TempDirGuard::new("d2_ttl_lru").expect("tempdir");
    let store = open_store(&dir, DecisionEngineConfig::default());

    let samples = [
        ("ex_b1", "billing invoice refund charge card payment"),
        ("ex_b2", "receipt payment refund invoice billing"),
        ("ex_s1", "shipping parcel delivery tracking courier"),
        ("ex_s2", "package courier shipment tracking delivery"),
        ("ex_a1", "password login token auth two factor"),
        ("ex_a2", "mfa login password security key auth"),
        ("ex_g1", "feature request roadmap dark mode ui"),
        ("ex_g2", "ui dark mode roadmap suggestion"),
    ];
    for (i, (slot, text)) in samples.iter().enumerate() {
        let label = if slot.starts_with("ex_b") {
            "billing"
        } else if slot.starts_with("ex_s") {
            "shipping"
        } else if slot.starts_with("ex_a") {
            "security"
        } else {
            "general"
        };
        store
            .assert_atom(AssertRequest::new(
                "sp_ttl",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("exemplar:{i}"),
                    slot: (*slot).into(),
                    cardinality: Cardinality::Set,
                    value: AtomValue::Literal(format!("{text} -> label: {label}")),
                },
                WitnessKind::Corroboration,
            ))
            .expect("assert exemplar");
    }

    let mut ttl_req = CompileRequest::new("sp_ttl");
    ttl_req.query = "Classify query: invoice payment tracking refund?".into();
    ttl_req.budget_tokens = 1_000;
    let ttl_resp = store.compile(ttl_req).expect("compile ttl");
    assert!(
        ttl_resp.tier0_direct_answer.is_some()
            || ttl_resp.delta_block.contains("[DECISION2_TTL_CHOICE")
            || ttl_resp.delta_block.contains("billing"),
        "TTL Choice calibration must surface either direct answer or calibrated choice hint: {}",
        ttl_resp.delta_block
    );

    let pad = "Routine telemetry log line without relevant payload. ".repeat(450);
    let big_doc = format!(
        "{pad}\nAssistant: Run `cargo test --release -p norma-eval` to verify CobaltRelay-901.\n{pad}"
    );
    let blob = store
        .put_blob(PutBlobRequest {
            space_id: "sp_lru".into(),
            kind: BlobKind::TextUtf8,
            hint: "large-log".into(),
            data: big_doc.into_bytes(),
            actor_harness: "cli".into(),
            actor_agent: "agent".into(),
            session_id: "s-lru".into(),
            now_ms: Some(1_796_980_000_000),
        })
        .expect("put large blob");
    let mut b_req = AssertRequest::new(
        "sp_lru",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:large".into(),
            slot: "log".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::BlobRef(blob.blob_id.clone()),
        },
        WitnessKind::Corroboration,
    );
    b_req.deref_blobs = vec![blob.blob_id];
    store.assert_atom(b_req).expect("assert blob ref");

    let tile_hits = store.search_blob_tiles_4mib("sp_lru", "CobaltRelay-901 command", 3);
    assert!(
        !tile_hits.is_empty(),
        "4 MiB tile search must locate CobaltRelay-901"
    );
    let rubric = score_blob_tile_candidates_decision2(
        DecisionEngineConfig::default(),
        "What command verifies CobaltRelay-901?",
        &[
            TileRubricCandidate {
                item_id: 0,
                bm25_score_milli: 400,
                matched_terms: 0,
                text: "Routine telemetry log line without relevant payload.",
                is_assistant_turn: false,
            },
            TileRubricCandidate {
                item_id: 1,
                bm25_score_milli: 950,
                matched_terms: 2,
                text: "Assistant: Run `cargo test --release -p norma-eval` to verify CobaltRelay-901.",
                is_assistant_turn: true,
            },
        ],
    );
    assert_eq!(rubric.len(), 2);
    assert!(
        rubric[1].rubric_bonus_milli > rubric[0].rubric_bonus_milli && rubric[1].answers_query,
        "Decision-2 tile rubric must prefer answering assistant tile: {:?}",
        rubric
    );
}
