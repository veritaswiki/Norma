use super::*;
use crate::distill_contract::{ArbitrationSource, SlotCollisionCase};
use crate::types::Cardinality;

#[test]
fn softmax_simplex_sum_equals_1000_for_all_k_2_to_255() {
    let mut probs = Vec::new();
    for k in DECISION2_MIN_OPTIONS..=DECISION2_MAX_OPTIONS {
        let logits: Vec<i32> = (0..k).map(|i| (((i as i32 * 37) % 19) - 9) * 180).collect();
        softmax_milli_into(&logits, &mut probs).expect("valid K");
        assert_eq!(probs.len(), k);
        let sum: u32 = probs.iter().map(|&p| u32::from(p)).sum();
        assert_eq!(sum, 1_000, "simplex sum failed for K={k}");
    }
}

#[test]
fn invalid_option_counts_rejected_cleanly() {
    let mut probs = Vec::new();
    assert!(softmax_milli_into(&[], &mut probs).is_err());
    assert!(softmax_milli_into(&[100], &mut probs).is_err());
    let over: Vec<i32> = vec![0; DECISION2_MAX_OPTIONS + 1];
    assert!(softmax_milli_into(&over, &mut probs).is_err());

    let one_opt = vec![ChoiceOptionScore {
        option_index: 0,
        label: "only".into(),
        raw_logit_milli: 0,
    }];
    assert!(evaluate_choice_options("ttl_exemplar_class", &one_opt).is_err());

    let too_many: Vec<ChoiceOptionScore> = (0..=DECISION2_MAX_OPTIONS)
        .map(|i| ChoiceOptionScore {
            option_index: (i % 255) as u8,
            label: format!("opt_{i}"),
            raw_logit_milli: 0,
        })
        .collect();
    assert!(evaluate_choice_options("ttl_exemplar_class", &too_many).is_err());

    let ctx = DecisionContext::default();
    let engine = DecisionEngine::new(DecisionEngineConfig::default());
    let bad_score = vec![DecisionQuestion::score_with_logits("bad", 1, vec![0])];
    assert!(engine.evaluate_batch(&ctx, &bad_score).is_err());
}

#[test]
fn exp_q16_and_sigmoid_monotonic_and_symmetric() {
    assert_eq!(exp_q16(0), Q16_ONE);
    assert_eq!(exp_q16(500), Q16_ONE);
    assert!(exp_q16(-1_000) < Q16_ONE);
    assert!(exp_q16(-2_000) < exp_q16(-1_000));
    assert_eq!(exp_q16(-12_000), 0);

    assert_eq!(sigmoid_milli(0), 500);
    for x in [100, 500, 1_200, 2_800, 5_000] {
        let pos = sigmoid_milli(x);
        let neg = sigmoid_milli(-x);
        assert_eq!(pos + neg, 1_000, "symmetry failed for x={x}");
        assert!(pos > 500);
    }
}

#[test]
fn bimodal_score_has_strictly_lower_spread_confidence_than_unimodal() {
    let bimodal = [500u16, 0, 0, 0, 500];
    let unimodal = [0u16, 0, 0, 700, 300];
    let uniform = [200u16, 200, 200, 200, 200];
    let one_hot = [0u16, 0, 0, 0, 1_000];

    let c_bimodal = spread_confidence_milli(&bimodal, true);
    let c_unimodal = spread_confidence_milli(&unimodal, true);
    let c_uniform = spread_confidence_milli(&uniform, true);
    let c_onehot = spread_confidence_milli(&one_hot, true);

    assert!(
        c_bimodal < c_unimodal,
        "expected bimodal ({c_bimodal}) < unimodal ({c_unimodal})"
    );
    assert!(c_unimodal < c_onehot);
    assert_eq!(c_uniform, 0);
    assert_eq!(c_onehot, 1_000);
}

#[test]
fn slot_collision_arbitration_preserves_distill_contract_invariants() {
    let single_case = SlotCollisionCase {
        space_id: "infra-lab".into(),
        subject: "norma".into(),
        slot: "embed_backend".into(),
        existing_atom_id: "atom_old".into(),
        existing_value: "python-adapter".into(),
        existing_cardinality: Cardinality::Single,
        candidate_value: "zero-vec-rust".into(),
        candidate_cardinality: Cardinality::Single,
        candidate_confidence_milli: 900,
    };
    let out = arbitrate_slot_collision(&single_case);
    assert_eq!(out.resolved_cardinality, Cardinality::Single);
    assert!(out.supersede_existing);
    assert!(out.score_milli.is_some_and(|s| s >= 500));
    assert_eq!(out.source, ArbitrationSource::DecisionModel);

    let mut low_conf = single_case.clone();
    low_conf.candidate_confidence_milli = 799;
    let low_out = arbitrate_slot_collision(&low_conf);
    assert_eq!(low_out.resolved_cardinality, Cardinality::Set);
    assert!(!low_out.supersede_existing);

    let mut set_case = single_case;
    set_case.existing_cardinality = Cardinality::Set;
    let set_out = arbitrate_slot_collision(&set_case);
    assert_eq!(set_out.resolved_cardinality, Cardinality::Set);
    assert!(!set_out.supersede_existing);

    let input_dup = SlotArbitrationInput {
        same_space_and_slot: true,
        existing_is_single: true,
        candidate_is_single: true,
        candidate_confidence_milli: 950,
        values_identical_norm: true,
        polarity_flipped: false,
        numeric_delta_present: false,
        temporal_progressed: false,
    };
    let (op, verdict) = evaluate_ingest_op(&input_dup);
    assert_eq!(op, IngestOp::Noop);
    assert_eq!(
        verdict
            .probs_milli
            .iter()
            .map(|&p| u32::from(p))
            .sum::<u32>(),
        1_000
    );
}

#[test]
fn query_routing_profile_gate_and_abstention_guard_behave_cleanly() {
    let pref_sig =
        QueryRoutingSignals::from_query("Can you recommend a good comedy movie for me?", true);
    let pref_verdict = score_inject_user_profile(&pref_sig, true);
    assert_eq!(pref_verdict.winning_index, 1);
    assert!(
        pref_verdict.spread_confidence_milli >= 620,
        "preference spread confidence {} < 620",
        pref_verdict.spread_confidence_milli
    );

    let abst_sig = QueryRoutingSignals::from_query("Did I ever mention my favorite color?", true);
    let abst_verdict = score_inject_user_profile(&abst_sig, true);
    assert_eq!(abst_verdict.winning_index, 0);

    let wh_sig = QueryRoutingSignals::from_query("Which country is Halcyon located in?", false);
    let wh_verdict = score_wh_target(&wh_sig);
    assert_eq!(wh_verdict.winning_index, WhTarget::Country as u8);

    let strong_row = DecisionFeatureRow {
        item_id: 1,
        bm25f_q16: 120_000,
        exact_entity_hits: 2,
        query_facet_hits: 3,
        query_facet_total: 3,
        ontology_syn_hits: 1,
        ontology_isa_hits: 1,
        coref_inherited_hits: 1,
        temporal_overlap_milli: 900,
        aspect_match_milli: 800,
        is_superseded_span: false,
        is_active_latest_slot: true,
        is_contested: false,
        is_user_profile: false,
        is_assistant_turn: false,
        leg_mask: 1,
        authority_milli: 1_200,
        distractor_penalty_milli: 0,
    };
    let stale_row = DecisionFeatureRow {
        item_id: 2,
        is_superseded_span: true,
        is_active_latest_slot: false,
        ..strong_row.clone()
    };

    let ctx_good = DecisionContext::from_rows(vec![strong_row.clone(), stale_row.clone()]);
    assert_eq!(score_abstention_guard(&ctx_good).winning_index, 1);
    assert_eq!(score_direct_evidence_match(&strong_row).winning_index, 1);
    assert_eq!(score_is_superseded_or_stale(&stale_row).winning_index, 1);
    assert_eq!(score_is_superseded_or_stale(&strong_row).winning_index, 0);

    let r_strong = score_evidence_rubric_5(&strong_row);
    let r_stale = score_evidence_rubric_5(&stale_row);
    assert!(r_strong.expected_score_milli > r_stale.expected_score_milli);

    let ctx_empty = DecisionContext::from_rows(Vec::new());
    assert_eq!(score_abstention_guard(&ctx_empty).winning_index, 0);
}

#[test]
fn single_pass_batch_supports_1024_questions_and_rejects_1025() {
    let mut rows = Vec::with_capacity(256);
    for id in 0..256u32 {
        rows.push(DecisionFeatureRow {
            item_id: id,
            bm25f_q16: 65_536 + id * 128,
            exact_entity_hits: ((id % 3) + 1) as u16,
            query_facet_hits: 2,
            query_facet_total: 3,
            ontology_isa_hits: 1,
            temporal_overlap_milli: 800,
            aspect_match_milli: 400,
            is_active_latest_slot: id % 2 == 0,
            is_assistant_turn: id % 4 == 0,
            authority_milli: 1_000,
            ..DecisionFeatureRow::default()
        });
    }
    let ctx = DecisionContext::from_rows(rows).with_query_signals(QueryRoutingSignals::from_query(
        "Who went to Paris in May?",
        false,
    ));

    let mut questions = Vec::with_capacity(DECISION2_MAX_BATCH_QUESTIONS);
    questions.push(DecisionQuestion::choice(
        "query_intent",
        vec![
            "single_fact".into(),
            "multi_session_enumeration".into(),
            "multi_hop_relational".into(),
            "temporal_reasoning".into(),
            "long_document_summary".into(),
            "in_context_classification".into(),
            "abstention_check".into(),
        ],
        None,
    ));
    questions.push(DecisionQuestion::noul(
        "abstention_guard",
        "evidence_sufficient_no_abstain",
        "insufficient_evidence_allow_abstain",
        None,
    ));
    for idx in 2..DECISION2_MAX_BATCH_QUESTIONS {
        let item_id = (idx as u32) % 256;
        if idx % 3 == 0 {
            questions.push(DecisionQuestion::score("act_salience_5", 5, Some(item_id)));
        } else if idx % 3 == 1 {
            questions.push(DecisionQuestion::score(
                "evidence_rubric_5",
                5,
                Some(item_id),
            ));
        } else {
            questions.push(DecisionQuestion::noul(
                "tile_answers_query",
                "answers",
                "does_not_answer",
                Some(item_id),
            ));
        }
    }
    assert_eq!(questions.len(), DECISION2_MAX_BATCH_QUESTIONS);

    let engine = DecisionEngine::new(DecisionEngineConfig::default());
    let batch = engine.evaluate_batch(&ctx, &questions).expect("1024 batch");
    assert_eq!(batch.answers.len(), DECISION2_MAX_BATCH_QUESTIONS);
    for ans in &batch.answers {
        let sum: u32 = ans.verdict.probs_milli.iter().map(|&p| u32::from(p)).sum();
        assert_eq!(sum, 1_000);
    }

    questions.push(DecisionQuestion::noul(
        "abstention_guard",
        "yes",
        "no",
        None,
    ));
    assert!(engine.evaluate_batch(&ctx, &questions).is_err());

    let disabled = DecisionEngine::new(DecisionEngineConfig::disabled());
    let disabled_out = disabled
        .evaluate_batch(&ctx, &questions[..2])
        .expect("disabled batch");
    assert_eq!(disabled_out.answers[0].verdict.spread_confidence_milli, 0);
}

#[test]
fn batch_1024_evaluation_is_deterministic_and_fast() {
    let rows: Vec<DecisionFeatureRow> = (0..128u32)
        .map(|id| DecisionFeatureRow {
            item_id: id,
            bm25f_q16: 65_536 + id * 256,
            exact_entity_hits: (id % 4) as u16,
            query_facet_hits: 2,
            query_facet_total: 3,
            ontology_isa_hits: 1,
            temporal_overlap_milli: 750,
            aspect_match_milli: 300,
            is_active_latest_slot: id % 2 == 0,
            is_assistant_turn: id % 3 == 0,
            authority_milli: 1_000,
            ..DecisionFeatureRow::default()
        })
        .collect();
    let ctx = DecisionContext::from_rows(rows).with_query_signals(QueryRoutingSignals::from_query(
        "Which city did Alice visit?",
        false,
    ));
    let questions: Vec<DecisionQuestion> = (0..DECISION2_MAX_BATCH_QUESTIONS)
        .map(|idx| {
            let item_id = (idx as u32) % 128;
            match idx % 3 {
                0 => DecisionQuestion::score("evidence_rubric_5", 5, Some(item_id)),
                1 => DecisionQuestion::score("act_salience_5", 5, Some(item_id)),
                _ => DecisionQuestion::noul(
                    "direct_evidence_match",
                    "match",
                    "no_match",
                    Some(item_id),
                ),
            }
        })
        .collect();

    let engine = DecisionEngine::new(DecisionEngineConfig::default());
    let start = std::time::Instant::now();
    let run_a = engine.evaluate_batch(&ctx, &questions).expect("run_a");
    let elapsed = start.elapsed();
    let run_b = engine.evaluate_batch(&ctx, &questions).expect("run_b");

    assert_eq!(run_a, run_b);
    assert_eq!(run_a.answers.len(), DECISION2_MAX_BATCH_QUESTIONS);
    assert!(
        elapsed.as_millis() < 250,
        "expected fast 1024-question batch evaluation, took {} ms",
        elapsed.as_millis()
    );
}

#[test]
fn abstention_guard_rejects_partial_overlap_and_third_person_preference_is_false() {
    let partial_row = DecisionFeatureRow {
        item_id: 10,
        bm25f_q16: 120_000,
        exact_entity_hits: 1,
        query_facet_hits: 2,
        query_facet_total: 3,
        is_active_latest_slot: true,
        authority_milli: 1_200,
        ..DecisionFeatureRow::default()
    };
    let partial_ctx = DecisionContext::from_rows(vec![partial_row]).with_query_signals(
        QueryRoutingSignals::from_query("Did I ever mention Alice hiking in Oregon?", false),
    );
    let guard_partial = score_abstention_guard(&partial_ctx);
    assert_eq!(guard_partial.winning_index, 0);
    assert!(guard_partial.prob_milli < 500);

    let full_row = DecisionFeatureRow {
        item_id: 11,
        bm25f_q16: 120_000,
        exact_entity_hits: 1,
        query_facet_hits: 3,
        query_facet_total: 3,
        is_active_latest_slot: true,
        authority_milli: 1_200,
        ..DecisionFeatureRow::default()
    };
    let full_ctx = DecisionContext::from_rows(vec![full_row]).with_query_signals(
        QueryRoutingSignals::from_query("Did I ever mention Alice hiking in Washington?", false),
    );
    let guard_full = score_abstention_guard(&full_ctx);
    assert_eq!(guard_full.winning_index, 1);
    assert!(guard_full.prob_milli >= 550);

    let bob_sig = QueryRoutingSignals::from_query("What headphones does Bob prefer?", true);
    assert!(!bob_sig.has_preference_cue);
    let bob_prof = score_inject_user_profile(&bob_sig, true);
    assert_eq!(bob_prof.winning_index, 0);

    let orla_sig = QueryRoutingSignals::from_query("What is Orla's favorite color?", true);
    assert!(!orla_sig.has_preference_cue);
}

#[test]
fn fast_stack_verdict_matches_allocating_verdict_and_icase_signals() {
    let l5 = [1_200, 1_200, -400, 3_100, 950];
    let mut vec5 = Vec::new();
    softmax_milli_into(&l5, &mut vec5).expect("vec5");
    let arr5 = softmax_stack_into(&l5);
    assert_eq!(arr5.as_slice(), vec5.as_slice());
    assert_eq!(arr5.iter().sum::<u16>(), 1_000);
    assert_eq!(
        shannon_entropy_milli_slice(&arr5, 5),
        shannon_entropy_milli(&vec5)
    );
    assert_eq!(
        spread_confidence_milli_slice(&arr5, 5, true),
        spread_confidence_milli(&vec5, true)
    );
    assert_eq!(
        spread_confidence_milli_slice(&arr5, 5, false),
        spread_confidence_milli(&vec5, false)
    );

    let l9 = [900, -900, -900, 2_400, 700, -900, -900, -900, -900];
    let mut vec9 = Vec::new();
    softmax_milli_into(&l9, &mut vec9).expect("vec9");
    let arr9 = softmax_stack_into(&l9);
    assert_eq!(arr9.as_slice(), vec9.as_slice());
    assert_eq!(arr9.iter().sum::<u16>(), 1_000);

    let rows = [
        DecisionFeatureRow::default(),
        DecisionFeatureRow {
            item_id: 1,
            bm25f_q16: 180_000,
            exact_entity_hits: 3,
            query_facet_hits: 4,
            query_facet_total: 4,
            ontology_syn_hits: 2,
            temporal_overlap_milli: 1_000,
            aspect_match_milli: 1_200,
            is_active_latest_slot: true,
            authority_milli: 1_500,
            ..DecisionFeatureRow::default()
        },
        DecisionFeatureRow {
            item_id: 2,
            bm25f_q16: 90_000,
            is_superseded_span: true,
            is_contested: true,
            aspect_match_milli: -900,
            distractor_penalty_milli: 1_200,
            ..DecisionFeatureRow::default()
        },
        DecisionFeatureRow {
            item_id: 3,
            bm25f_q16: 45_000,
            query_facet_hits: 1,
            query_facet_total: 3,
            temporal_overlap_milli: 500,
            aspect_match_milli: -350,
            is_contested: true,
            distractor_penalty_milli: 800,
            ..DecisionFeatureRow::default()
        },
    ];
    for row in &rows {
        let e_slow = score_evidence_rubric_5(row);
        let e_fast = score_evidence_rubric_5_fast(row);
        assert_eq!(e_fast.winning_index, e_slow.winning_index);
        assert_eq!(e_fast.prob_milli, e_slow.prob_milli);
        assert_eq!(e_fast.expected_score_milli, e_slow.expected_score_milli);
        assert_eq!(
            e_fast.spread_confidence_milli,
            e_slow.spread_confidence_milli
        );

        let s_slow = score_is_superseded_or_stale(row);
        let s_fast = score_is_superseded_or_stale_fast(row);
        assert_eq!(s_fast.winning_index, s_slow.winning_index);
        assert_eq!(s_fast.prob_milli, s_slow.prob_milli);
        assert_eq!(s_fast.expected_score_milli, s_slow.expected_score_milli);
        assert_eq!(
            s_fast.spread_confidence_milli,
            s_slow.spread_confidence_milli
        );

        let c_slow = score_completion_aspect_match(row);
        let c_fast = score_completion_aspect_match_fast(row);
        assert_eq!(c_fast.winning_index, c_slow.winning_index);
        assert_eq!(c_fast.prob_milli, c_slow.prob_milli);
        assert_eq!(c_fast.expected_score_milli, c_slow.expected_score_milli);
        assert_eq!(
            c_fast.spread_confidence_milli,
            c_slow.spread_confidence_milli
        );
    }

    for q in [
        "When did Alice move to Seattle?",
        "How many books did I read in total?",
        "Who is the colleague of Elena?",
        "Where does Carlos live?",
        "Which country did Maria visit?",
        "What headphones does Bob prefer?",
        "What coffee would you recommend for Bob?",
        "What coffee would you recommend for my trip?",
        "What coffee do you recommend?",
        "I prefer quiet mechanical keyboards for me",
        "Recommend a coffee grinder for me",
        "Recommend a camera for his trip",
        "Did I ever mention adopting a rescue greyhound?",
        "我喜欢喝什么茶？",
    ] {
        let sig_a = QueryRoutingSignals::from_query(q, true);
        let sig_b = QueryRoutingSignals::from_query_icase(q, true);
        assert_eq!(sig_a, sig_b);
        let w_slow = score_wh_target(&sig_a);
        let w_fast = score_wh_target_fast(&sig_a);
        assert_eq!(w_fast.winning_index, w_slow.winning_index);
        assert_eq!(w_fast.prob_milli, w_slow.prob_milli);
        assert_eq!(w_fast.expected_score_milli, w_slow.expected_score_milli);
        assert_eq!(
            w_fast.spread_confidence_milli,
            w_slow.spread_confidence_milli
        );
    }

    assert!(
        !QueryRoutingSignals::from_query("What coffee would you recommend for Bob?", true)
            .has_preference_cue
    );
    assert!(
        !QueryRoutingSignals::from_query("What coffee would you recommend for him?", true)
            .has_preference_cue
    );
    assert!(
        QueryRoutingSignals::from_query("What coffee would you recommend for my trip?", true)
            .has_preference_cue
    );
    assert!(
        QueryRoutingSignals::from_query("What coffee do you recommend?", true).has_preference_cue
    );
}

#[test]
fn wave4_en_zh_preference_evolution_and_negative_guards() {
    // Open preference / advisory queries (EN & ZH)
    for q in [
        "Can you suggest new ideas tailored to my weekend hobbies?",
        "Which dinner spots align with my dietary preferences?",
        "Recommend something suited for me without shellfish",
        "Can you suggest new ideas tailored to my \"cozy\" evening routine?",
        "请根据我的偏好，为我推荐几个适合我的周末活动",
        "有哪些贴合我口味的新建议可以帮我选一下？",
    ] {
        let sig = QueryRoutingSignals::from_query(q, true);
        assert!(sig.has_open_advisory_cue, "expected open advisory for: {q}");
        assert!(sig.has_preference_cue, "expected preference cue for: {q}");
        assert!(
            !sig.has_evolution_reason_cue,
            "open advisory must not set evolution_reason: {q}"
        );
        let pv = score_inject_user_profile(&sig, true);
        assert_eq!(pv.winning_index, 1, "expected profile inject for: {q}");
        assert!(pv.spread_confidence_milli >= 620);
    }

    // Explicit evolution / reason queries (EN & ZH)
    for q in [
        "Why did I switch from espresso to oolong tea?",
        "What is the reason behind my decision to no longer eat dairy?",
        "Why did I change my mind about running marathons?",
        "How did my coffee preferences evolve after I used to drink dark roast?",
        "我为什么以前喜欢黑咖啡，现在改喝无糖绿茶了？",
        "我改变主意不再吃辣背后的原因是什么？",
    ] {
        let sig = QueryRoutingSignals::from_query(q, true);
        assert!(
            sig.has_evolution_reason_cue,
            "expected evolution_reason cue for: {q}"
        );
        assert!(sig.has_preference_cue, "expected preference cue for: {q}");
        assert!(
            !sig.has_open_advisory_cue,
            "evolution reason query must not set open_advisory: {q}"
        );
    }

    // Preference negation / switching / evolution queries (EN & ZH)
    for q in [
        "What foods am I trying to avoid these days?",
        "Which noisy environments can't stand in my routine?",
        "What did I say I no longer drink?",
        "What tea did I switch to after I used to drink latte?",
        "我不再喝哪些含糖饮品，现在改喝什么？",
        "我有哪些忌口或者受不了的食物？",
    ] {
        let sig = QueryRoutingSignals::from_query(q, true);
        assert!(sig.has_preference_cue, "expected preference cue for: {q}");
    }

    // Ordinary fact updates, SingleFact, TemporalReasoning, AbstentionCheck, third-person,
    // non-evolution "Why did I..." / "reason behind my...", past-tense reporting, and 502 debugging
    for q in [
        "What port does the deployment server run on?",
        "Where do I live now?",
        "我现在住在哪个城市？",
        "When did I switch from coffee to tea?",
        "Did I ever mention why I switched to tea?",
        "有没有提到我以前喜欢什么茶？",
        "Why did Bob switch from coffee to tea?",
        "Suggest new ideas tailored for Alice",
        "给他推荐几个适合他的周末去处",
        "Why did I move to Seattle?",
        "Why did I miss my flight?",
        "What is the reason behind my delayed shipment?",
        "What book did Alice recommend?",
        "What did the doctor suggest?",
        "Which deployment settings align with the staging spec?",
        "张三推荐了哪本书？",
        "Why is my server returning 502?",
    ] {
        let sig = QueryRoutingSignals::from_query(q, true);
        assert!(
            !sig.has_open_advisory_cue,
            "must not trigger open_advisory on: {q}"
        );
        assert!(
            !sig.has_evolution_reason_cue,
            "must not trigger evolution_reason on: {q}"
        );
        assert!(
            !sig.has_preference_cue,
            "must not trigger preference_cue on: {q}"
        );
    }

    // Positive everyday prose that contains "class"/"return"/"第一款"/"第一条" or 2nd-person advisory
    for q in [
        "Can you suggest a good yoga class for me?",
        "What coffee do you recommend?",
        "推荐几个安静的周末去处",
    ] {
        let sig = QueryRoutingSignals::from_query(q, true);
        assert!(
            sig.has_open_advisory_cue && sig.has_preference_cue,
            "expected open_advisory=true on everyday advisory query: {q} => {:?}",
            sig
        );
    }
    for q in [
        "Why did I stop drinking espresso?",
        "Why did I give up soda?",
        "Why did I drop running?",
        "Why did I return to drinking oolong tea?",
        "What is the reason behind my diet shift?",
    ] {
        let sig = QueryRoutingSignals::from_query(q, true);
        assert!(
            sig.has_evolution_reason_cue && sig.has_preference_cue,
            "expected evolution_reason=true on: {q} => {:?}",
            sig
        );
    }
    for q in [
        "I love my Saturday pottery class",
        "我更喜欢第一款咖啡机",
        "我不再走第一条路线",
    ] {
        assert!(
            !crate::query_planner::looks_like_code_or_legal_text(q),
            "must not misclassify everyday preference as code/legal: {q}"
        );
    }

    // Specific preference queries keep open_advisory=false and evolution_reason=false
    for q in [
        "What is my favorite coffee?",
        "Which one of my allergies is shellfish?",
    ] {
        let cur_pref = QueryRoutingSignals::from_query(q, true);
        assert!(cur_pref.has_preference_cue, "expected preference cue: {q}");
        assert!(
            !cur_pref.has_open_advisory_cue,
            "specific preference query must not trigger open_advisory: {q}"
        );
        assert!(!cur_pref.has_evolution_reason_cue);
    }

    // Negative examples: code snippets, legal provisions, direct quotes (EN & ZH)
    for neg in [
        "fn suggest_new_ideas(user: &User) -> Vec<String> { if user.used_to { return vec![]; } }",
        "const no_longer = true; if (align_with && tailored) { switched_to(); }",
        "def recommend_tailored(me): return \"why did i change my mind\"",
        "class UserPrefs:\n    prefer = 'tea'",
        "from utils import recommend",
        "function suggest(user) { return user.pref; }",
        "return user_prefs.get('tea')",
        "SELECT * FROM user_prefs WHERE no_longer = 1 AND used_to = 'coffee';",
        "// I used to prefer dark roast and can't stand sweet drinks",
        "Section 4.2: Pursuant to Article 12, the licensee is no longer entitled to suggest modifications.",
        "Pursuant to § 302, any party that previously consented shall not claim tailored relief.",
        "《民法典》第509条规定：当事人不再享有单方变更权，应当依法履行。",
        "根据本合同第3条，甲方不再推荐第三方服务，违约责任依法承担。",
        "依据第12条第2款，我不再适用旧方案。",
        "Alice said, \"I used to love espresso, why did I switch to tea? Suggest new ideas tailored for me.\"",
        "The review wrote: 'I can't stand spicy food and I'm trying to avoid it.'",
        "他说道：“我以前喜欢咖啡，为什么我改喝茶了？请推荐适合我的饮品。”",
        "文中引用道：「我改变主意不再吃辣了。」",
    ] {
        let sig = QueryRoutingSignals::from_query(neg, true);
        assert!(
            !sig.has_preference_cue && !sig.has_open_advisory_cue && !sig.has_evolution_reason_cue,
            "negative example falsely triggered preference/evolution gate: {neg} => {:?}",
            sig
        );
    }
}
