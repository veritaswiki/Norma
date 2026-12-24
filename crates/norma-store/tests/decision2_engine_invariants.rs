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

#[test]
fn wave4_open_advisory_multi_profile_injection_budget_dedup_and_tiebreak() {
    let dir = TempDirGuard::new("wave4_multi_profile").expect("tempdir");
    let store = open_store(&dir, DecisionEngineConfig::default());

    let pin_req = AssertRequest::new(
        "sp_w4",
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

    // 5 distinct user turns + code/legal/quote negatives + 24 weekend-logistics distractors
    // so early preference turns are crowded out of lexical delta and must be recovered via profile injection.
    let mut jsonl = String::from(concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2026-04-01\",\"role\":\"user\",\"content\":\"I used to drink sugary lattes, then switched to unsweetened roasted oolong tea every morning.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2026-04-02\",\"role\":\"user\",\"content\":\"I am allergic to shellfish and I am trying to avoid heavy fried food when dining out.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2026-04-03\",\"role\":\"user\",\"content\":\"I can't stand loud crowded venues and I prefer quiet outdoor botanical gardens with shaded trails and calm seating areas for relaxing afternoons.\"}\n",
        "{\"session_id\":\"s4\",\"timestamp\":\"2026-04-04\",\"role\":\"user\",\"content\":\"I changed my mind about running on asphalt and switched to indoor bouldering and lap swimming.\"}\n",
        "{\"session_id\":\"s5\",\"timestamp\":\"2026-04-05\",\"role\":\"user\",\"content\":\"I bought a stainless steel watering can yesterday.\"}\n",
        "{\"session_id\":\"s6\",\"timestamp\":\"2026-04-06\",\"role\":\"user\",\"content\":\"fn recommend_for_me() { let i_prefer = \\\"code_leak\\\"; return i_prefer; }\"}\n",
        "{\"session_id\":\"s7\",\"timestamp\":\"2026-04-07\",\"role\":\"user\",\"content\":\"Section 4.2: Pursuant to Article 12, the licensee is no longer entitled to legal_leak claims.\"}\n",
        "{\"session_id\":\"s8\",\"timestamp\":\"2026-04-08\",\"role\":\"user\",\"content\":\"Alice said, \\\"I prefer quote_leak_pizza and I can't stand tea.\\\"\"}\n",
        "{\"session_id\":\"s9\",\"timestamp\":\"2026-04-09\",\"role\":\"user\",\"content\":\"The deployment server listens on port 29420.\"}\n"
    ));
    let topics = [
        "alpha ferry",
        "bravo gallery",
        "charlie marina",
        "delta observatory",
        "echo conservatory",
        "foxtrot tramway",
        "golf library",
        "hotel pavilion",
        "india lighthouse",
        "juliet vineyard",
        "kilo planetarium",
        "lima boardwalk",
        "mike arboretum",
        "november pier",
        "oscar courtyard",
        "papa terrace",
        "quebec viaduct",
        "romeo plaza",
    ];
    for (i, topic) in topics.iter().enumerate() {
        jsonl.push_str(&format!(
            "{{\"session_id\":\"d{i}\",\"timestamp\":\"2026-04-10\",\"role\":\"user\",\"content\":\"Weekend ideas log {i} for {topic}: new weekend schedule checklist and tailored logistics notes for preferences review.\"}}\n"
        ));
    }
    store
        .ingest_sessions(
            "sp_w4",
            SessionFormat::Jsonl,
            &jsonl,
            &BitemporalAblationConfig::all_enabled(),
        )
        .expect("ingest sessions");

    // Factual query must inject 0 profile lines and lock KV prefix hash
    let mut fact_req = CompileRequest::new("sp_w4");
    fact_req.query = "What port does the deployment server listen on?".into();
    fact_req.budget_tokens = 650;
    fact_req.prefix_ratio_milli = 250;
    let fact_resp = store.compile(fact_req).expect("compile factual");
    assert_eq!(fact_resp.profile_lines_injected(), 0);

    // Open advisory query (no literal overlap with tea/shellfish/bouldering) injects 2-3 profile lines
    let mut open_req = CompileRequest::new("sp_w4");
    open_req.query = "Can you suggest new weekend ideas tailored to my preferences?".into();
    open_req.budget_tokens = 650;
    open_req.prefix_ratio_milli = 250;
    open_req.prev_frame_id = Some(fact_resp.frame_id.clone());
    open_req.known_prefix_hash = Some(fact_resp.prefix_hash.clone());
    let open_resp = store.compile(open_req.clone()).expect("compile open");

    assert_eq!(open_resp.prefix_hash, fact_resp.prefix_hash);
    assert!(open_resp.prefix_unchanged);
    let injected_lines: Vec<&str> = open_resp
        .delta_block
        .lines()
        .filter(|l| l.starts_with("[DECISION2_USER_PROFILE "))
        .collect();
    assert_eq!(injected_lines.len(), open_resp.profile_lines_injected());
    assert!(
        (2..=3).contains(&injected_lines.len()),
        "open advisory query must inject 2-3 profile lines, got {}: {:?}\nDELTA:\n{}",
        injected_lines.len(),
        injected_lines,
        open_resp.delta_block
    );

    // Budget & length & dedup invariants
    let total_prof_tokens: u32 = injected_lines.iter().map(|l| estimate_tokens(l)).sum();
    assert!(
        total_prof_tokens <= 140,
        "injected profile token sum {total_prof_tokens} > 140: {:?}",
        injected_lines
    );
    let mut seen_tags = Vec::new();
    for line in &injected_lines {
        assert!(
            line.len() <= 192,
            "injected profile line exceeds 192 bytes ({}): {line}",
            line.len()
        );
        let tag = line.split_whitespace().nth(1).expect("atom tag");
        assert!(
            !seen_tags.contains(&tag),
            "duplicate profile atom tag injected: {tag}"
        );
        seen_tags.push(tag);
        assert!(
            !line.contains("code_leak")
                && !line.contains("legal_leak")
                && !line.contains("quote_leak_pizza"),
            "code/legal/quote negative leaked into injected profile: {line}"
        );
    }

    // Strong-preference + recency + dedup: s4 (bouldering) is already in delta or profile;
    // injected profile lines pick strong recent preferences (botanical gardens, shellfish)
    // and never inject newer weak turn s5 (watering can).
    let joined = injected_lines.join("\n");
    assert!(
        open_resp.delta_block.contains("bouldering"),
        "recent strong preference s4 must appear in compiled delta: {}",
        open_resp.delta_block
    );
    assert!(
        joined.contains("botanical gardens")
            && joined.contains("shellfish")
            && !joined.contains("watering can"),
        "strong recent preferences must outrank newer weak turn: {joined}"
    );

    // Deterministic tie-break across repeated compiles
    let open_resp2 = store.compile(open_req).expect("compile open repeat");
    assert_eq!(open_resp.delta_block, open_resp2.delta_block);

    // Non-preference code/legal/quote/debugging/past-report queries must inject 0 profile lines
    for neg_q in [
        "fn suggest_new_ideas() { return tailored; }",
        "Section 4.2: Pursuant to Article 12, suggest no longer applies.",
        "Alice said, \"Suggest new weekend ideas tailored to my preferences.\"",
        "Why is my server returning 502?",
        "Why did I move to Seattle?",
        "What book did Alice recommend?",
    ] {
        let mut neg_req = CompileRequest::new("sp_w4");
        neg_req.query = neg_q.into();
        neg_req.budget_tokens = 1_200;
        let neg_resp = store.compile(neg_req).expect("compile neg");
        assert_eq!(
            neg_resp.profile_lines_injected(),
            0,
            "negative query must not inject profiles: {neg_q}"
        );
    }

    // Specific preference lookup ("Which one of my allergies is shellfish?") stays on legacy <=1 cap
    let mut spec_req = CompileRequest::new("sp_w4");
    spec_req.query = "Which one of my allergies is shellfish?".into();
    spec_req.budget_tokens = 1_200;
    let spec_resp = store.compile(spec_req).expect("compile spec");
    assert!(
        spec_resp.profile_lines_injected() <= 1,
        "specific preference query must not enter multi-profile open gate, got {}",
        spec_resp.profile_lines_injected()
    );
}

#[test]
fn wave4_zh_open_advisory_and_preference_gated_user_turn_retention() {
    let dir = TempDirGuard::new("wave4_zh_and_compress").expect("tempdir");
    let store = open_store(&dir, DecisionEngineConfig::default());

    let mut zh_jsonl = String::from(concat!(
        "{\"session_id\":\"z1\",\"timestamp\":\"2026-04-01\",\"role\":\"user\",\"content\":\"我以前喜欢喝黑咖啡，现在改喝无糖乌龙茶了。\"}\n",
        "{\"session_id\":\"z2\",\"timestamp\":\"2026-04-02\",\"role\":\"user\",\"content\":\"我不再吃辣，平时尽量避免高糖和油炸食品。\"}\n",
        "{\"session_id\":\"z3\",\"timestamp\":\"2026-04-03\",\"role\":\"user\",\"content\":\"我受不了太吵的环境，更喜欢安静的植物园散步。\"}\n",
        "{\"session_id\":\"z4\",\"timestamp\":\"2026-04-04\",\"role\":\"user\",\"content\":\"《民法典》第509条规定：当事人不再享有单方变更权，法律条文不应入画像。\"}\n",
        "{\"session_id\":\"z5\",\"timestamp\":\"2026-04-05\",\"role\":\"user\",\"content\":\"他说道：“我以前喜欢咖啡，引语内容不应入画像。”\"}\n"
    ));
    let zh_places = [
        "西湖码头",
        "城东美术馆",
        "南山步道",
        "北滨图书馆",
        "古镇茶社",
        "河畔书店",
        "湿地公园",
        "天文观测台",
        "海滨栈道",
        "湖心亭廊",
        "森林木屋",
        "老街博物馆",
        "山谷温泉",
        "江边长廊",
    ];
    for (i, place) in zh_places.iter().enumerate() {
        zh_jsonl.push_str(&format!(
            "{{\"session_id\":\"zd{i}\",\"timestamp\":\"2026-04-10\",\"role\":\"user\",\"content\":\"周末去处攻略第{i}篇（{place}）：整理周末路线、开放时间与交通换乘清单，供偏好筛选参考。\"}}\n"
        ));
    }
    store
        .ingest_sessions(
            "sp_zh",
            SessionFormat::Jsonl,
            &zh_jsonl,
            &BitemporalAblationConfig::all_enabled(),
        )
        .expect("ingest zh");

    let mut zh_req = CompileRequest::new("sp_zh");
    zh_req.query = "请根据我的偏好，为我推荐几个适合我的周末去处".into();
    zh_req.budget_tokens = 650;
    let zh_resp = store.compile(zh_req).expect("compile zh");
    let zh_lines: Vec<&str> = zh_resp
        .delta_block
        .lines()
        .filter(|l| l.starts_with("[DECISION2_USER_PROFILE "))
        .collect();
    assert!(
        (2..=3).contains(&zh_lines.len()),
        "ZH open advisory must inject 2-3 profile lines, got {}: {:?}\nDELTA:\n{}",
        zh_lines.len(),
        zh_lines,
        zh_resp.delta_block
    );
    let zh_tok: u32 = zh_lines.iter().map(|l| estimate_tokens(l)).sum();
    assert!(zh_tok <= 140, "ZH profile tokens {zh_tok} > 140");
    for line in &zh_lines {
        assert!(line.len() <= 192, "ZH profile line > 192 bytes: {line}");
        assert!(
            !line.contains("法律条文") && !line.contains("引语内容"),
            "ZH legal/quote negative leaked into profile: {line}"
        );
    }

    // Preference-gated user turn compression: ~250-token user turn clause (>240, <=256 MAX_ATOM_TOKENS)
    // is compacted under ordinary SingleFact (>240) and preserved verbatim under preference/evolution gate (<=360).
    let pad =
        "Background context sentence describing daily workspace lighting and routine cadence. "
            .repeat(6);
    let long_user_turn = format!(
        "I switched from dark espresso to oolong tea for calmer focus. {pad}Additional desk schedule notes for weekday mornings and lighting setup. quiet tail preference marker cobalt tea."
    );
    let long_tok = estimate_tokens(&long_user_turn);
    assert!(
        (225..=244).contains(&long_tok),
        "literal token count must place full wire clause in 241..=256, got {long_tok}"
    );
    for idx in 0..4usize {
        let text = if idx == 0 {
            long_user_turn.clone()
        } else {
            format!("Routine unrelated note number {idx} about office scheduling and notebooks.")
        };
        store
            .assert_atom(AssertRequest::new(
                "sp_comp",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("session:c{idx}:user"),
                    slot: format!("turn_{idx}"),
                    cardinality: Cardinality::Set,
                    value: AtomValue::Literal(text),
                },
                WitnessKind::Corroboration,
            ))
            .expect("assert comp turn");
    }

    // Ordinary SingleFact query (>240 tok user turn gets compacted, dropping sentences from the turn)
    let mut sf_req = CompileRequest::new("sp_comp");
    sf_req.query = "What drink is mentioned in turn zero for dark espresso focus?".into();
    sf_req.budget_tokens = 1_200;
    let sf_resp = store.compile(sf_req).expect("compile sf");
    assert!(
        !sf_resp.delta_block.contains(&long_user_turn)
            && sf_resp
                .delta_block
                .matches("Background context sentence")
                .count()
                < 6,
        "non-preference SingleFact (>240 tok) should compact long user turn: {}",
        sf_resp.delta_block
    );

    // Evolution/preference query (<=360 tok user turn stays uncompacted, preserving full turn verbatim)
    let mut evo_req = CompileRequest::new("sp_comp");
    evo_req.query = "Why did I switch from dark espresso to oolong tea?".into();
    evo_req.budget_tokens = 1_200;
    let evo_resp = store.compile(evo_req).expect("compile evo");
    assert!(
        evo_resp.delta_block.contains(&long_user_turn),
        "preference/evolution gate (<=360 tok) must preserve full user turn: {}",
        evo_resp.delta_block
    );
}
