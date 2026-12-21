use norma_core::{
    DEFAULT_SYNOPSIS_MAX_TOKENS, DatedEvidence, EvidenceCandidate, ExtendedConceptFacet,
    LabeledExemplar, MultiScaleSymbolicClassifier, QueryIntent, SymbolicEnsembleDecision,
    SynopsisPhase, annotate_inline_temporal_dates, audit_anti_cheat_source, build_frozen_prefix,
    build_hierarchical_synopsis, classify_query_intent, cluster_entity_profiles,
    collect_causal_chain_atom_ids, compute_temporal_duration_answer, detect_extended_facets,
    estimate_tokens, expand_query_with_concepts, extract_declarative_triples,
    extract_labeled_exemplars_from_texts, lemmatize_english_token, pack_planned_evidence,
    parse_compositional_query, plan_evidence_packing, render_causal_neighborhood_lines,
    resolve_relative_date_expr, resolve_weekday_relative_date, solve_causal_chain_query,
    solve_temporal_tier0_answer, tile_document_lossless_tokens, weekday_name,
};

#[test]
fn static_hierarchy_respects_ambiguity_and_the_cloud_hop_budget() {
    use norma_core::{HierarchyLevel::*, ascend_to_level};

    for (key, level, answer) in [
        ("Georgia", Continent, "Asia"),
        ("Atlanta", Country, "United States"),
        ("苏州", AdminRegion, "Jiangsu"),
        ("宿州", AdminRegion, "Anhui"),
        ("Suzhou", Country, "China"),
        ("ap-southeast-2", Continent, "Oceania"),
        ("Rust", Category, "Programming Language"),
    ] {
        assert_eq!(ascend_to_level(key, level, 4).expect("path").answer, answer);
    }
    assert!(ascend_to_level("Suzhou", AdminRegion, 4).is_none());
    assert!(ascend_to_level("ap-southeast-2", Continent, 3).is_none());
}

#[test]
fn ep3_a_multihop_updated_svo_chain_and_geo_closure_zero_stale_leakage() {
    let mut all_triples = Vec::new();
    let turns = [
        ("a1", 1u64, "Dr. Elena Vance is the founder of Helios Labs."),
        ("a2", 2u64, "Helios Labs is headquartered in Austin."),
        ("a3", 3u64, "Elena Vance was born in Lyon."),
        ("a4", 4u64, "Actually, Helios Labs relocated to Seattle."),
        ("a5", 5u64, "Dr. Elena Vance's mentor is Prof. Kenji Sato."),
        (
            "a6",
            6u64,
            "Prof. Kenji Sato was educated at Kyoto University.",
        ),
        ("a7", 7u64, "Kyoto University is located in Kyoto."),
    ];
    for (src, seq, text) in turns {
        let triples = extract_declarative_triples(text, src, seq, None);
        assert!(!triples.is_empty(), "expected triple from: {text}");
        all_triples.extend(triples);
    }

    let ans_updated =
        solve_causal_chain_query(&all_triples, "What is the location of Helios Labs?")
            .expect("must resolve updated location");
    assert_eq!(ans_updated.answer.to_lowercase(), "seattle");
    assert!(ans_updated.supporting_atom_ids.contains(&"a4".to_string()));
    assert!(!ans_updated.supporting_atom_ids.contains(&"a2".to_string()));

    let ans_2hop = solve_causal_chain_query(
        &all_triples,
        "What is the birthplace of the founder of Helios Labs?",
    )
    .expect("must resolve 2-hop birthplace");
    assert_eq!(ans_2hop.answer.to_lowercase(), "lyon");
    assert!(ans_2hop.supporting_atom_ids.len() >= 2);
    assert!(!ans_2hop.audit_trail.is_empty());

    let ans_geo = solve_causal_chain_query(
        &all_triples,
        "Which country is Elena Vance's birthplace in?",
    )
    .expect("must resolve geo closure to France");
    assert_eq!(ans_geo.answer.to_lowercase(), "france");

    let ans_3hop_geo = solve_causal_chain_query(
        &all_triples,
        "Which continent is Helios Labs's location in?",
    )
    .expect("must resolve updated geo closure to North America");
    assert_eq!(ans_3hop_geo.answer.to_lowercase(), "north america");
}

#[test]
fn ep3_b_relative_dates_leap_years_duration_and_intent_packing_invariance() {
    assert_eq!(weekday_name(2024, 2, 29), "Thursday");
    assert_eq!(
        resolve_relative_date_expr("yesterday", "2024-03-01").as_deref(),
        Some("2024-02-29")
    );
    assert_eq!(
        resolve_weekday_relative_date("last Saturday", "2023-05-08").as_deref(),
        Some("2023-05-06")
    );
    assert_eq!(
        resolve_relative_date_expr("two weeks ago", "2024-03-10").as_deref(),
        Some("2024-02-25")
    );
    assert_eq!(
        resolve_weekday_relative_date("next Friday", "2024-02-26").as_deref(),
        Some("2024-03-01")
    );

    let annotated = annotate_inline_temporal_dates(
        "We met yesterday and booked the studio for next Friday.",
        "2024-03-01",
    );
    assert!(annotated.contains("[RESOLVED_DATE: 2024-02-29 (Thursday)]"));

    let evidence = [
        DatedEvidence {
            id: "e1".to_string(),
            text: "Kickoff happened on 2024-02-28.".to_string(),
            anchor_iso: Some("2024-02-28".to_string()),
        },
        DatedEvidence {
            id: "e2".to_string(),
            text: "Launch happened on 2024-03-02.".to_string(),
            anchor_iso: Some("2024-03-02".to_string()),
        },
    ];

    let dur = compute_temporal_duration_answer(
        "How many days between the kickoff and the launch?",
        &evidence,
    )
    .expect("must compute exact leap-year span");
    assert_eq!(dur.days_diff, 3);
    assert_eq!(dur.from_iso, "2024-02-28");
    assert_eq!(dur.to_iso, "2024-03-02");

    let t0 = solve_temporal_tier0_answer(
        "How many days between the kickoff and the launch?",
        &evidence,
    )
    .expect("must emit Tier0DirectAnswer for duration");
    assert!(t0.answer.contains('3'));
    assert_eq!(t0.supporting_atom_ids.len(), 2);

    assert_eq!(
        classify_query_intent("List all the robotics kits I bought across sessions"),
        QueryIntent::MultiSessionEnumeration
    );
    assert_eq!(
        classify_query_intent("Summarize the main events of the entire novel"),
        QueryIntent::LongDocumentSummary
    );

    let plan = plan_evidence_packing("List all the hobbies I mentioned", 1_000);
    assert_eq!(plan.intent, QueryIntent::MultiSessionEnumeration);
    assert!(plan.delta_ratio_milli >= 650);

    let mut candidates = Vec::new();
    for i in 1..=14usize {
        candidates.push(EvidenceCandidate {
            id: format!("c{i}"),
            session_id: format!("sess_{i:02}"),
            timestamp_iso: Some(format!("2025-01-{i:02}")),
            text: format!(
                "Session {i} update: I picked up hobby_{i} woodworking and ceramics kit_{i} with detailed notes about supplies, schedule, tools, and weekend progress for project {i}."
            ),
            relevance_milli: 900 - (i as u64 * 10),
            pinned: false,
        });
    }
    let anchors = vec!["profile:user=alex".to_string()];
    let (prefix_a, hash_a) = build_frozen_prefix("g1", "HEADER\n", &anchors);
    let (prefix_b, hash_b) = build_frozen_prefix("g1", "HEADER\n", &anchors);
    assert_eq!(prefix_a, prefix_b);
    assert_eq!(hash_a, hash_b);

    let packed = pack_planned_evidence(
        "List all the hobbies I mentioned",
        &candidates,
        &anchors,
        1_000,
        "g1",
        None,
    );
    assert!(packed.selected.len() >= 8, "got {}", packed.selected.len());
    assert!(packed.telemetry.total_tokens <= 1_000);
}

#[test]
fn ep3_c_multiscale_symbolic_classifier_5class_and_20class_ge_95pct() {
    let raw_items = vec![
        (
            "d1".to_string(),
            "Input: Server returned 503 timeout\nLabel: ops_incident\nInput: Invoice duplicate charge refund\nLabel: billing_issue\nInput: Add dark mode toggle to settings\nLabel: feature_request\nInput: Redis cluster failover alert triggered\nLabel: ops_incident".to_string(),
        ),
        (
            "d2".to_string(),
            "Database deadlock on primary shard -> ops_incident\nUpdate credit card billing address -> billing_issue\nExport dashboard report to CSV -> feature_request\nPayment gateway settlement delay => billing_issue\nSupport keyboard shortcuts in editor => feature_request".to_string(),
        ),
    ];
    let extracted = extract_labeled_exemplars_from_texts(&raw_items);
    assert_eq!(extracted.len(), 9);

    let classes5 = [
        (
            "astronomy",
            [
                "telescope",
                "nebula",
                "orbit",
                "exoplanet",
                "supernova",
                "pulsar",
                "redshift",
                "galaxy",
            ],
        ),
        (
            "cooking",
            [
                "simmer",
                "saute",
                "rosemary",
                "sourdough",
                "braise",
                "ganache",
                "marinate",
                "risotto",
            ],
        ),
        (
            "finance",
            [
                "dividend",
                "amortization",
                "equity",
                "yield",
                "balance",
                "portfolio",
                "hedging",
                "bond",
            ],
        ),
        (
            "botany",
            [
                "chlorophyll",
                "rhizome",
                "photosynthesis",
                "stamen",
                "pollen",
                "xylem",
                "germinate",
                "fern",
            ],
        ),
        (
            "aviation",
            [
                "aileron",
                "altimeter",
                "runway",
                "fuselage",
                "cockpit",
                "turbulence",
                "flap",
                "propeller",
            ],
        ),
    ];
    let mut train5 = Vec::new();
    let mut test5 = Vec::new();
    for (ci, (label, vocab)) in classes5.iter().enumerate() {
        for sample in 0..8usize {
            let w0 = vocab[sample % vocab.len()];
            let w1 = vocab[(sample + 2) % vocab.len()];
            let w2 = vocab[(sample + 5) % vocab.len()];
            let text = format!("Detailed {label} note covering {w0}, {w1}, and {w2} observations.");
            let ex = LabeledExemplar {
                id: format!("c5_{ci}_{sample}"),
                text,
                label: (*label).to_string(),
            };
            if sample < 6 {
                train5.push(ex);
            } else {
                test5.push(ex);
            }
        }
    }
    let clf5 = MultiScaleSymbolicClassifier::build(&train5);
    let mut correct5 = 0usize;
    for item in &test5 {
        let res = clf5
            .classify(&item.text, 5, 120)
            .expect("must classify 5-class");
        if res.predicted_label == item.label {
            correct5 += 1;
        }
        assert!(matches!(
            res.decision,
            SymbolicEnsembleDecision::DirectAnswer(_) | SymbolicEnsembleDecision::TieBreak { .. }
        ));
    }
    assert!(
        correct5 * 100 >= test5.len() * 95,
        "5-class accuracy {correct5}/{} < 95%",
        test5.len()
    );

    let mut train20 = Vec::new();
    let mut test20 = Vec::new();
    for ci in 0..20usize {
        let label = format!("domain_{ci:02}");
        for sample in 0..6usize {
            let text = format!(
                "Synthetic record for topic{ci:02}alpha metric{ci:02}beta signal{ci:02}gamma variant_{sample}"
            );
            let ex = LabeledExemplar {
                id: format!("c20_{ci}_{sample}"),
                text,
                label: label.clone(),
            };
            if sample < 4 {
                train20.push(ex);
            } else {
                test20.push(ex);
            }
        }
    }
    let clf20 = MultiScaleSymbolicClassifier::build(&train20);
    let mut correct20 = 0usize;
    for item in &test20 {
        let res = clf20
            .classify(&item.text, 5, 120)
            .expect("must classify 20-class");
        if res.predicted_label == item.label {
            correct20 += 1;
        }
    }
    assert!(
        correct20 * 100 >= test20.len() * 95,
        "20-class accuracy {correct20}/{} < 95%",
        test20.len()
    );
}

#[test]
fn ep3_d_150k_novel_hierarchical_synopsis_and_lossless_token_tiling() {
    let mut novel = String::with_capacity(160_000);
    novel.push_str("# Chapter 1: Departure from Harborcrest\n");
    novel.push_str("Captain Mira Solis launched the airship Dawnbreaker from Harborcrest on a foggy morning while Navigator Theo Calder charted the northern currents.\n");
    for ch in 1..=30usize {
        novel.push_str(&format!("\n# Chapter {ch}: Passage {ch}\n"));
        if ch == 15 {
            novel.push_str("Suddenly, Admiral Vane intercepted Dawnbreaker above Ironspire and however Captain Mira Solis reversed the engines to escape the blockade.\n");
        }
        for p in 0..38usize {
            novel.push_str(&format!(
                "In segment {ch}.{p}, Mira Solis and Theo Calder inspected the brass compass, adjusted the ballast valves, and recorded atmospheric readings across the archipelago. "
            ));
        }
        novel.push('\n');
    }
    novel.push_str("\n# Chapter 31: Return to Solitude Bay\n");
    novel.push_str("Finally, Captain Mira Solis docked Dawnbreaker at Solitude Bay and concluded the expedition with the recovered star chart.\n");
    assert!(novel.chars().count() >= 150_000);

    let synopsis =
        build_hierarchical_synopsis("novel:dawnbreaker", &novel, DEFAULT_SYNOPSIS_MAX_TOKENS);
    assert!(synopsis.token_count <= DEFAULT_SYNOPSIS_MAX_TOKENS);
    assert!(estimate_tokens(&synopsis.rendered) <= DEFAULT_SYNOPSIS_MAX_TOKENS);
    assert!(
        synopsis
            .chapters
            .iter()
            .any(|c| c.phase == SynopsisPhase::Beginning)
    );
    assert!(
        synopsis
            .chapters
            .iter()
            .any(|c| c.phase == SynopsisPhase::MiddleTurningPoint)
    );
    assert!(
        synopsis
            .chapters
            .iter()
            .any(|c| c.phase == SynopsisPhase::Ending)
    );
    assert!(
        synopsis
            .salient_entities
            .iter()
            .any(|e| e.name.contains("Mira") || e.name.contains("Dawnbreaker"))
    );

    let sample_doc = novel.get(..12_000).unwrap_or(&novel);
    let tiles = tile_document_lossless_tokens(sample_doc, 240, 32);
    assert!(tiles.len() >= 4);
    assert_eq!(tiles.first().map(|t| t.byte_start), Some(0));
    assert_eq!(tiles.last().map(|t| t.byte_end), Some(sample_doc.len()));
    for pair in tiles.windows(2) {
        assert!(pair[1].byte_start < pair[0].byte_end, "tiles must overlap");
        assert!(pair[1].byte_end > pair[0].byte_end, "tiles must advance");
    }
}

#[test]
fn ep3_e_morphology_concept_facets_clustering_and_anti_cheat_zero_violations() {
    assert_eq!(lemmatize_english_token("running"), "run");
    assert_eq!(lemmatize_english_token("children"), "child");
    assert_eq!(lemmatize_english_token("studied"), "study");
    assert_eq!(lemmatize_english_token("married"), "marry");

    let facets =
        detect_extended_facets("She is married with two dogs and loves hiking on weekends.");
    assert!(facets.contains(&ExtendedConceptFacet::MaritalRelationship));
    assert!(facets.contains(&ExtendedConceptFacet::FamilyPets));
    assert!(facets.contains(&ExtendedConceptFacet::HobbiesActivities));

    let expanded =
        expand_query_with_concepts("Where did she graduate and what are her hobbies?", 16);
    assert!(!expanded.is_empty());

    let clusters = cluster_entity_profiles(&[
        (
            "m1".to_string(),
            "Alice Chen works as a surgeon in Boston.".to_string(),
        ),
        (
            "m2".to_string(),
            "Dr. Alice Chen enjoys marathon running and baking.".to_string(),
        ),
        (
            "m3".to_string(),
            "Marcus Bell adopted a golden retriever.".to_string(),
        ),
    ]);
    let alice = clusters
        .iter()
        .find(|c| c.canonical_entity == "alice chen")
        .expect("must cluster Alice Chen");
    assert_eq!(alice.item_ids.len(), 2);

    let files_to_audit: &[(&str, &str)] = &[
        (
            "causal_extract.rs",
            include_str!("../src/causal_extract.rs"),
        ),
        (
            "causal_extract_rules.rs",
            include_str!("../src/causal_extract_rules.rs"),
        ),
        ("causal_chain.rs", include_str!("../src/causal_chain.rs")),
        (
            "causal_chain_query.rs",
            include_str!("../src/causal_chain_query.rs"),
        ),
        (
            "causal_chain_rel.rs",
            include_str!("../src/causal_chain_rel.rs"),
        ),
        (
            "temporal_resolve.rs",
            include_str!("../src/compiler/temporal_resolve.rs"),
        ),
        (
            "temporal_inline.rs",
            include_str!("../src/compiler/temporal_inline.rs"),
        ),
        ("query_planner.rs", include_str!("../src/query_planner.rs")),
        (
            "exemplar_ensemble.rs",
            include_str!("../src/exemplar_ensemble.rs"),
        ),
        (
            "exemplar_parse.rs",
            include_str!("../src/exemplar_parse.rs"),
        ),
        (
            "folding_synopsis.rs",
            include_str!("../src/folding_synopsis.rs"),
        ),
        (
            "folding_synopsis_lex.rs",
            include_str!("../src/folding_synopsis_lex.rs"),
        ),
        ("folding_tiles.rs", include_str!("../src/folding_tiles.rs")),
        (
            "canonical_expand.rs",
            include_str!("../src/canonical_expand.rs"),
        ),
        (
            "canonical_expand_dict.rs",
            include_str!("../src/canonical_expand_dict.rs"),
        ),
        (
            "canonical_alias.rs",
            include_str!("../src/canonical_alias.rs"),
        ),
    ];
    for (name, src) in files_to_audit {
        let issues = audit_anti_cheat_source(src, &[]);
        assert!(
            issues.is_empty(),
            "anti-cheat violation in {name}: {issues:?}"
        );
    }
}

#[test]
fn exemplar_parse_rejects_dialogue_headers_and_wiki_prose() {
    let wiki_and_dialogue: Vec<(String, String)> = vec![
        (
            "w1".to_string(),
            "[ctx | user] Albert Einstein (1879-1955) was a theoretical physicist | Nobel Prize laureate in Physics.".to_string(),
        ),
        (
            "w2".to_string(),
            "[2024-05-01 | s1 | user] [a] The river flows east through the valley | a major trade route for centuries.".to_string(),
        ),
        (
            "w3".to_string(),
            "[s1 | assistant] [k] Historical archives record three treaties signed in Geneva | Vienna | Bern.".to_string(),
        ),
        (
            "w4".to_string(),
            "[s2 | user] Population | 120000 | Elevation | 450m\n[a] Notes on alpine ecology | regional flora".to_string(),
        ),
        (
            "w5".to_string(),
            "[s3 | user] Step one -> open the control panel and check the network status page.\n[s3 | assistant] Step two => restart the local service if the port is busy.".to_string(),
        ),
        (
            "w6".to_string(),
            "[ctx | user] [b] Another encyclopedia paragraph with pipe | separated clauses and references [c]".to_string(),
        ),
    ];
    assert!(extract_labeled_exemplars_from_texts(&wiki_and_dialogue).is_empty());

    let mut noisy_arrow_items: Vec<(String, String)> = (0..60)
        .map(|i| {
            (
                format!("p{i}"),
                format!(
                    "[s{i} | user] Ordinary narrative sentence number {i} describing daily events."
                ),
            )
        })
        .collect();
    for i in 0..8 {
        let lbl = if i % 2 == 0 { "class_a" } else { "class_b" };
        noisy_arrow_items.push((
            format!("e{i}"),
            format!("Signal sample {i} with pattern -> {lbl}"),
        ));
    }
    assert!(extract_labeled_exemplars_from_texts(&noisy_arrow_items).is_empty());

    let mut explicit_kv_items: Vec<(String, String)> = (0..60)
        .map(|i| {
            (
                format!("n{i}"),
                format!("[s{i} | user] Background prose line {i} without labels."),
            )
        })
        .collect();
    for i in 0..12 {
        let lbl = if i % 2 == 0 { "positive" } else { "negative" };
        explicit_kv_items.push((
            format!("kv{i}"),
            format!(
                "[2025-02-01 | s{i} | user] Sentence: Product batch {i} performed reliably.\n[2025-02-01 | s{i} | assistant] Label: {lbl}"
            ),
        ));
    }
    let parsed_kv = extract_labeled_exemplars_from_texts(&explicit_kv_items);
    assert_eq!(parsed_kv.len(), 12);
}

#[test]
fn multihop_numbered_list_metadata_chains_and_atom_collection() {
    let turns = [
        (
            "m1",
            1u64,
            "[s1 | user] 0. The chairperson of Aurora Council is Henrik Lind.",
        ),
        (
            "m2",
            2u64,
            "[s1 | user] 1. The country of citizenship of Henrik Lind is Norway.",
        ),
        ("m3", 3u64, "[s1 | user] 2. The capital of Norway is Oslo."),
        (
            "m4",
            4u64,
            "[2025-03-10 | s2 | user] 3. Actually, the chairperson of Aurora Council is now Nadine Vermeer.",
        ),
        (
            "m5",
            5u64,
            "[2025-03-10 | s2 | user] 4. Nadine Vermeer is a citizen of Belgium.",
        ),
        (
            "m6",
            6u64,
            "[2025-03-10 | s2 | user] - The capital of Belgium is Brussels.",
        ),
        (
            "m7",
            7u64,
            "[s3 | user] * The author of Silver Lantern is Clara Moreau.",
        ),
        (
            "m8",
            8u64,
            "[s3 | user] 12. Julian Brandt is married to Clara Moreau.",
        ),
        (
            "m9",
            9u64,
            "[s3 | user] 13. Julian Brandt passed away in the town of Bruges.",
        ),
        (
            "m10",
            10u64,
            "[s3 | user] 14. Julian Brandt plays the position of left back.",
        ),
        (
            "m11",
            11u64,
            "[s3 | user] 15. Julian Brandt plays the sport of bandy.",
        ),
        (
            "m12",
            12u64,
            "[s3 | user] 16. The country of origin of bandy is Sweden.",
        ),
        (
            "m13",
            13u64,
            "[s3 | user] 17. The capital of Sweden is Stockholm.",
        ),
        (
            "m14",
            14u64,
            "[s4 | user] 18. Team Borealis is associated with the sport of curling.",
        ),
        (
            "m15",
            15u64,
            "[s4 | user] 19. The country of origin of curling is Scotland.",
        ),
        (
            "m16",
            16u64,
            "[s4 | user] 20. Clara Moreau was born in the city of Lyon.",
        ),
    ];

    let mut triples = Vec::new();
    for (src, seq, text) in turns {
        let extracted = extract_declarative_triples(text, src, seq, None);
        assert!(!extracted.is_empty(), "expected triple from: {text}");
        triples.extend(extracted);
    }

    let q_cap = "Which city serves as the capital of the country of citizenship of the chairperson of Aurora Council?";
    let ans_cap = solve_causal_chain_query(&triples, q_cap).expect("3-hop updated capital");
    assert_eq!(ans_cap.answer, "Brussels");
    assert!(ans_cap.supporting_atom_ids.contains(&"m4".to_string()));
    assert!(ans_cap.supporting_atom_ids.contains(&"m5".to_string()));
    assert!(ans_cap.supporting_atom_ids.contains(&"m6".to_string()));
    assert!(!ans_cap.supporting_atom_ids.contains(&"m1".to_string()));

    let q_death = "In which location did the spouse of Clara Moreau pass away?";
    let ans_death = solve_causal_chain_query(&triples, q_death).expect("symmetric spouse death");
    assert_eq!(ans_death.answer, "Bruges");

    let q_sport = "Which country is the birthplace of the sport associated with Team Borealis?";
    let ans_sport = solve_causal_chain_query(&triples, q_sport).expect("sport origin country");
    assert_eq!(ans_sport.answer, "Scotland");

    let q_pos = "What is the position of Clara Moreau's spouse?";
    let ans_pos = solve_causal_chain_query(&triples, q_pos).expect("mixed of+possessive position");
    assert_eq!(ans_pos.answer.to_lowercase(), "left back");

    let q_4hop =
        "What is the capital of the country of origin of the sport of the spouse of Clara Moreau?";
    let parsed_4hop = parse_compositional_query(q_4hop).expect("4-hop query must parse");
    assert_eq!(parsed_4hop.relations.len(), 4);
    let ans_4hop = solve_causal_chain_query(&triples, q_4hop).expect("4-hop chain");
    assert_eq!(ans_4hop.answer, "Stockholm");

    let q_author_birth = "What is the birthplace of the author of Silver Lantern?";
    let ans_ab = solve_causal_chain_query(&triples, q_author_birth).expect("author birthplace");
    assert_eq!(ans_ab.answer, "Lyon");

    let q_partial =
        "What is the anthem of the country of citizenship of the chairperson of Aurora Council?";
    assert!(solve_causal_chain_query(&triples, q_partial).is_none());
    let boosted = collect_causal_chain_atom_ids(&triples, q_partial);
    assert_eq!(boosted, vec!["m4".to_string(), "m5".to_string()]);
}

#[test]
fn universal_declarative_clauses_compositional_queries_and_neighborhood_bfs() {
    let turns = [
        (
            "u1",
            1u64,
            "[s1 | user] The headquarters of Meridian Systems is located in the city of Munich.",
        ),
        (
            "u2",
            2u64,
            "[s1 | user] Actually, the headquarters of Meridian Systems is located in the city of Zurich.",
        ),
        (
            "u3",
            3u64,
            "[s1 | user] Meridian Systems was founded by Martin Weber.",
        ),
        (
            "u4",
            4u64,
            "[s1 | user] The conservatory where Martin Weber was educated is ETH Zurich.",
        ),
        (
            "u5",
            5u64,
            "[s1 | user] Martin Weber was born in the town of Salzburg.",
        ),
        (
            "u6",
            6u64,
            "[s1 | user] The chairperson of Meridian Systems is Sofia Lindqvist.",
        ),
        (
            "u7",
            7u64,
            "[s1 | user] Sofia Lindqvist holds citizenship of Finland.",
        ),
        (
            "u8",
            8u64,
            "[s1 | user] Sofia Lindqvist belongs to the religion of Lutheranism.",
        ),
        (
            "u9",
            9u64,
            "[s1 | user] The country of origin of Lutheranism is Germany.",
        ),
        (
            "u10",
            10u64,
            "[s1 | user] The capital of Germany is the city of Berlin.",
        ),
        (
            "u11",
            11u64,
            "[s1 | user] Lukas Novotny plays the sport of ice hockey.",
        ),
        (
            "u12",
            12u64,
            "[s1 | user] Starlight Horizon was directed by Elena Conti.",
        ),
        (
            "u13",
            13u64,
            "[s1 | user] The location of work of Elena Conti is Rome.",
        ),
    ];

    let mut triples = Vec::new();
    for (src, seq, text) in turns {
        let extracted = extract_declarative_triples(text, src, seq, None);
        assert!(!extracted.is_empty(), "expected triple from: {text}");
        triples.extend(extracted);
    }

    let q_cont = "On which continent was the headquarters of Meridian Systems located?";
    let ans_cont = solve_causal_chain_query(&triples, q_cont).expect("continent of HQ");
    assert_eq!(ans_cont.answer, "Europe");
    assert!(ans_cont.supporting_atom_ids.contains(&"u2".to_string()));
    assert!(!ans_cont.supporting_atom_ids.contains(&"u1".to_string()));

    let q_pertain =
        "To which continent does the country of citizenship of Sofia Lindqvist pertain?";
    let ans_pertain = solve_causal_chain_query(&triples, q_pertain).expect("pertain continent");
    assert_eq!(ans_pertain.answer, "Europe");

    let q_cit =
        "Which country does the current chairperson of Meridian Systems hold citizenship of?";
    let ans_cit = solve_causal_chain_query(&triples, q_cit).expect("chairperson citizenship");
    assert_eq!(ans_cit.answer, "Finland");

    let q_edu = "What is the name of the educational institution where the founder of Meridian Systems was educated?";
    let ans_edu = solve_causal_chain_query(&triples, q_edu).expect("founder education");
    assert_eq!(ans_edu.answer, "ETH Zurich");

    let q_belong = "What is the capital of the country of origin of the religion to which Sofia Lindqvist belongs?";
    let ans_belong = solve_causal_chain_query(&triples, q_belong).expect("3-hop belongs chain");
    assert_eq!(ans_belong.answer, "Berlin");

    let q_who = "What is the birthplace of the person who founded Meridian Systems?";
    let ans_who = solve_causal_chain_query(&triples, q_who).expect("person who founded");
    assert_eq!(ans_who.answer, "Salzburg");

    let q_sport = "What is the sport that Lukas Novotny plays in which players skate on ice?";
    let ans_sport = solve_causal_chain_query(&triples, q_sport).expect("sport relative clause");
    assert_eq!(ans_sport.answer.to_lowercase(), "ice hockey");

    let q_dir = "What is the location of work of the director of Starlight Horizon?";
    let ans_dir = solve_causal_chain_query(&triples, q_dir).expect("director work location");
    assert_eq!(ans_dir.answer, "Rome");

    let neighborhood = render_causal_neighborhood_lines(
        &triples,
        "Tell me about Meridian Systems and Sofia Lindqvist",
        3,
        12,
    );
    assert!(!neighborhood.is_empty());
    assert!(
        neighborhood
            .iter()
            .any(|l| l == "[ACTIVE_FACT] Meridian Systems :: headquarters = Zurich")
    );
    assert!(
        !neighborhood.iter().any(|l| l.contains("Munich")),
        "superseded fact leaked into neighborhood: {neighborhood:?}"
    );
    assert!(
        neighborhood
            .iter()
            .any(|l| l == "[ACTIVE_FACT] Germany :: capital = Berlin"),
        "3-hop active chain must be reachable: {neighborhood:?}"
    );
}

#[test]
fn full_span_chronological_synopsis_strips_headers_and_preserves_all_acts() {
    let mut book = String::with_capacity(420_000);
    for ch in 1..=20usize {
        book.push_str(&format!("[sess_{ch:02} | user] # Chapter {ch}: Act {ch}\n"));
        for turn in 0..40usize {
            let extra = if ch == 1 && turn == 0 {
                "Arthur Pendelton departed from Silverport with Clara Vance to find the lost astrolabe."
            } else if ch == 10 && turn == 10 {
                "Suddenly, Lord Gideon betrayed Arthur Pendelton at Stormwatch and stole the brass astrolabe."
            } else if ch == 20 && turn == 39 {
                "Finally, Arthur Pendelton and Clara Vance defeated Lord Gideon and returned safely to Silverport."
            } else {
                "Arthur Pendelton, Clara Vance, and Elena Marsh navigated through Mistvale while discussing Lord Gideon and Doctor Thorne near Silverport."
            };
            book.push_str(&format!(
                "[sess_{ch:02} | turn_{turn:03} | user] {extra} UniqueNoise{ch}_{turn} appeared briefly while Inspector Hale and Captain Rowan observed the horizon.\n"
            ));
        }
    }
    assert!(book.len() >= 140_000);

    let syn = build_hierarchical_synopsis("book:astrolabe", &book, 850);
    assert!(syn.token_count <= 850, "tokens={}", syn.token_count);
    assert!(estimate_tokens(&syn.rendered) <= 850);
    assert!(
        (8..=10).contains(&syn.chapters.len()),
        "expected 8..=10 acts, got {}",
        syn.chapters.len()
    );
    assert!(!syn.rendered.contains("[sess_"));
    let total_acts = syn.chapters.len();
    assert!(syn.rendered.contains(&format!("[1/{total_acts}] ")));
    assert!(
        syn.rendered
            .contains(&format!("[{total_acts}/{total_acts}] "))
    );
    let act_lines: Vec<&str> = syn
        .rendered
        .lines()
        .filter(|l| l.starts_with('[') && !l.starts_with("[SYNOPSIS "))
        .collect();
    assert_eq!(act_lines.len(), total_acts);
    let min_act_bytes = act_lines.iter().map(|l| l.len()).min().unwrap_or(0);
    assert!(
        min_act_bytes >= 180,
        "expected >= 180 bytes per act, got {min_act_bytes}: {act_lines:?}"
    );
    assert!(syn.salient_entities.len() >= 5 && syn.salient_entities.len() <= 15);
    assert!(
        syn.salient_entities
            .iter()
            .any(|e| e.name.contains("Arthur Pendelton"))
    );
    assert!(
        !syn.salient_entities
            .iter()
            .any(|e| e.name.contains("UniqueNoise"))
    );
}

#[test]
fn temporal_tier0_rejects_fuzzy_and_conflicting_formats_years_and_annotates_inline() {
    let ann_weekend = annotate_inline_temporal_dates(
        "[2023-07-17 | s4 | user] I went hiking last weekend and met Bob yesterday.",
        "2023-01-01",
    );
    assert!(
        ann_weekend.contains("[RESOLVED_DATE: 2023-07-15 (Saturday)]"),
        "got: {ann_weekend}"
    );
    assert!(
        ann_weekend.contains("[RESOLVED_DATE: 2023-07-16 (Sunday)]"),
        "got: {ann_weekend}"
    );
    assert!(
        ann_weekend.contains("[RESOLVED_DATE: 2023-07-16 (Sunday)]")
            && ann_weekend.contains("2023-07-15"),
        "got: {ann_weekend}"
    );

    let ann_multi = annotate_inline_temporal_dates(
        "[2024-05-17 | s1 | user] I moved here 10 years ago, visited last month, and called last Saturday.",
        "2020-01-01",
    );
    assert!(
        ann_multi.contains("[RESOLVED_DATE: 2014-05-17 (Saturday)]"),
        "got: {ann_multi}"
    );
    assert!(
        ann_multi.contains("[RESOLVED_DATE: 2024-04-17 (Wednesday)]"),
        "got: {ann_multi}"
    );
    assert!(
        ann_multi.contains("[RESOLVED_DATE: 2024-05-11 (Saturday)]"),
        "got: {ann_multi}"
    );

    let fuzzy_evidence = [DatedEvidence {
        id: "f1".to_string(),
        text: "[2023-07-17 | user] I went hiking at Cedar Ridge last weekend.".to_string(),
        anchor_iso: Some("2023-07-17".to_string()),
    }];
    assert!(
        solve_temporal_tier0_answer(
            "When did the user go hiking at Cedar Ridge?",
            &fuzzy_evidence
        )
        .is_none()
    );

    let conflicting_evidence = [DatedEvidence {
        id: "c1".to_string(),
        text: "[2023-05-25 | user] I booked the concert on May 10 and attended on May 20."
            .to_string(),
        anchor_iso: Some("2023-05-25".to_string()),
    }];
    assert!(
        solve_temporal_tier0_answer("When did the concert happen?", &conflicting_evidence)
            .is_none()
    );

    let long_span = [
        DatedEvidence {
            id: "d1".to_string(),
            text: "Founding ceremony happened on 2014-03-01.".to_string(),
            anchor_iso: Some("2014-03-01".to_string()),
        },
        DatedEvidence {
            id: "d2".to_string(),
            text: "Anniversary gala happened on 2024-05-17.".to_string(),
            anchor_iso: Some("2024-05-17".to_string()),
        },
    ];
    let t0_long = solve_temporal_tier0_answer(
        "How long between the founding ceremony and the anniversary gala?",
        &long_span,
    )
    .expect("exact multi-year duration should emit Tier0");
    assert!(t0_long.confidence_milli >= 950);
    assert_eq!(t0_long.answer, "10 years (3730 days)");
}

#[test]
fn query_intent_classifies_summary_and_enumeration_variants() {
    assert_eq!(
        classify_query_intent(
            "Write a summary of the novel's plot and characters in chronological order."
        ),
        QueryIntent::LongDocumentSummary
    );
    assert_eq!(
        classify_query_intent("How much total did I spend on camping gear?"),
        QueryIntent::MultiSessionEnumeration
    );
    assert_eq!(
        classify_query_intent("What activities does Elena partake in during weekends?"),
        QueryIntent::MultiSessionEnumeration
    );
    assert_eq!(
        classify_query_intent("Which items and kits did I buy across all sessions?"),
        QueryIntent::MultiSessionEnumeration
    );
    assert_eq!(
        classify_query_intent("List the projects I worked on."),
        QueryIntent::MultiSessionEnumeration
    );
    assert_eq!(
        classify_query_intent("How many days between kickoff and launch?"),
        QueryIntent::TemporalReasoning
    );
}
