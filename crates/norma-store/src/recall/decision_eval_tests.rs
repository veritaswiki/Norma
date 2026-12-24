use super::*;
use crate::recall::compile_evidence::compact_policy_for_entry;
use crate::{AssertRequest, StoreConfig};
use norma_core::{AtomKind, AtomValue, Cardinality, LifecycleState, WitnessKind, estimate_tokens};
use norma_engine::TempDirGuard;

#[test]
fn preference_statement_handles_en_zh_evolution_and_blocks_code_legal_quotes() {
    // EN & ZH positive statements (preference, negation, switching, evolution)
    for pos in [
        "I prefer quiet study spaces and roasted oolong tea.",
        "I used to drink triple espresso, then switched to unsweetened matcha.",
        "I switched from Vim to Helix last month.",
        "I no longer eat dairy products and I'm trying to avoid refined sugar.",
        "I changed my mind about buying a loud mechanical keyboard.",
        "I can't stand crowded bars on weekends.",
        "I love my Saturday pottery class and prefer small studios.",
        "[a1b2c3d4 E2] session:s1:user.turn_0 = \"[2026-04-01 | s1 | user] I prefer \\\"dark mode\\\" and I'm trying to avoid bright themes.\"",
        "我以前喜欢喝黑咖啡，现在改喝无糖乌龙茶了。",
        "我不再吃辣，平时尽量避免高糖饮料。",
        "我改变主意了，决定从跑步换成游泳。",
        "我受不了太吵的餐厅，对海鲜过敏。",
        "我更喜欢第一款咖啡机。",
        "我不再走第一条路线。",
        "[b2c3d4e5 E2] session:s2:user.turn_1 = \"[2026-04-02 | s2 | user] 我不再喝“高糖奶茶”，改喝无糖绿茶。\"",
    ] {
        assert!(
            has_preference_statement(pos),
            "expected has_preference_statement=true for: {pos}"
        );
    }

    // Negative statements: code snippets, legal provisions, direct quotes, third-person prose
    for neg in [
        "fn handle_pref() { let i_prefer = true; if no_longer { switched_to(); } }",
        "const msg = () => { return \"I prefer dark mode\"; };",
        "def parse_user(u): return u.used_to_like and not u.no_longer",
        "SELECT * FROM prefs WHERE i_prefer = 'tea';",
        "// I used to drink coffee and switched to matcha",
        "Section 4.2: Pursuant to Article 12, the tenant is no longer entitled to terminate.",
        "Pursuant to § 302, the licensee shall not claim any preference.",
        "《民法典》第509条规定：当事人不再享有单方变更权，应当依法履行。",
        "根据本协议第3条，甲方不再承担违约责任。",
        "Alice said, \"I used to love espresso and I can't stand decaf.\"",
        "[c3d4e5f6 E2] session:s3:user.turn_2 = \"Alice said, \\\"I prefer vegan ramen and switched to oat milk.\\\"\"",
        "Bob wrote: 'I no longer eat gluten and I'm trying to avoid dairy.'",
        "他说道：“我以前喜欢咖啡，现在改喝绿茶了。”",
        "文中引用道：「我改变主意不再吃辣了。」",
        "Bob used to live in Seattle and switched to a new desk.",
        "The company no longer supports legacy TLS versions.",
    ] {
        assert!(
            !has_preference_statement(neg),
            "negative example falsely matched has_preference_statement: {neg}"
        );
    }
}

#[test]
fn evolution_reason_reduces_superseded_penalty_only_with_active_baseline() {
    let dir = TempDirGuard::new("wave4_evo_penalty").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let old_res = store
        .assert_atom(AssertRequest::new(
            "sp_evo",
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:self".into(),
                slot: "morning_drink".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(
                    "I used to drink dark espresso every morning before it caused jitters.".into(),
                ),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert old drink");
    let mut new_req = AssertRequest::new(
        "sp_evo",
        ScopeKey::global(),
        AtomKind::State {
            subject: "user:self".into(),
            slot: "morning_drink".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "I switched from espresso to unsweetened oolong tea to avoid jitters.".into(),
            ),
        },
        WitnessKind::Corroboration,
    );
    new_req.supersedes_id = Some(old_res.atom.atom_id.clone());
    new_req.expected_rev = Some(old_res.atom.revision);
    let new_res = store.assert_atom(new_req).expect("assert new drink");
    let unrelated_res = store
        .assert_atom(AssertRequest::new(
            "sp_evo",
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:self".into(),
                slot: "desk_lamp".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("Warm amber desk lamp on wooden shelf.".into()),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert unrelated doc");

    store
        .db
        .with_space_soa("sp_evo", |soa, ep| {
            assert_eq!(
                ep.get_atom(&old_res.atom.atom_id)
                    .expect("old atom")
                    .status,
                LifecycleState::Superseded
            );
            assert_eq!(
                ep.get_atom(&new_res.atom.atom_id)
                    .expect("new atom")
                    .status,
                LifecycleState::Active
            );
            let old_doc = soa.doc_id_of(&old_res.atom.atom_id).expect("old doc");
            let new_doc = soa.doc_id_of(&new_res.atom.atom_id).expect("new doc");
            let unrelated_doc = soa
                .doc_id_of(&unrelated_res.atom.atom_id)
                .expect("unrelated doc");
            let sc = CandScore {
                struct_milli: 0,
                trig_milli: 200,
                lex_milli: 900,
                sem_milli: 0,
                channels: 0,
            };
            let hints = MultiHopAppliedHints::default();

            // 1) Ordinary SingleFact update query keeps full -12,000 penalty
            let mut buf_fact = vec![(20_000u64, 2u64, new_doc, sc), (20_000u64, 1u64, old_doc, sc)];
            apply_decision2_candidate_rerank(
                DecisionEngineConfig::default(),
                soa,
                ep,
                "What is my current morning drink?",
                QueryIntent::SingleFact,
                &[],
                &hints,
                &mut buf_fact,
            );
            let fact_old_score = buf_fact.iter().find(|r| r.2 == old_doc).expect("old").0;
            let fact_new_score = buf_fact.iter().find(|r| r.2 == new_doc).expect("new").0;
            assert!(
                fact_new_score >= fact_old_score + 12_000,
                "SingleFact update must keep full -12,000 penalty on superseded doc: new={fact_new_score} old={fact_old_score}"
            );

            // 2) Evolution/reason query WITH active baseline reduces superseded penalty to -1,500
            let mut buf_evo = vec![(20_000u64, 2u64, new_doc, sc), (20_000u64, 1u64, old_doc, sc)];
            apply_decision2_candidate_rerank(
                DecisionEngineConfig::default(),
                soa,
                ep,
                "Why did I switch from espresso to oolong tea?",
                QueryIntent::SingleFact,
                &[],
                &hints,
                &mut buf_evo,
            );
            let evo_old_score = buf_evo.iter().find(|r| r.2 == old_doc).expect("old").0;
            let evo_new_score = buf_evo.iter().find(|r| r.2 == new_doc).expect("new").0;
            assert!(
                evo_new_score > evo_old_score,
                "active baseline must still outrank superseded doc: new={evo_new_score} old={evo_old_score}"
            );

            // 3) Same evolution/reason query WITHOUT active baseline keeps full -12,000 penalty
            // Exact delta between with-baseline (-1,500) and without-baseline (-12,000) must be 10,500.
            let mut buf_no_base =
                vec![(20_000u64, 1u64, old_doc, sc), (19_500u64, 1u64, old_doc, sc)];
            apply_decision2_candidate_rerank(
                DecisionEngineConfig::default(),
                soa,
                ep,
                "Why did I switch from espresso to oolong tea?",
                QueryIntent::SingleFact,
                &[],
                &hints,
                &mut buf_no_base,
            );
            assert_eq!(
                evo_old_score.saturating_sub(buf_no_base[0].0),
                DEFAULT_SUPERSEDED_PENALTY - EVOLUTION_SUPERSEDED_PENALTY,
                "gated evolution penalty delta must equal exactly 10,500 (12,000 - 1,500): evo_old={evo_old_score} no_base={}",
                buf_no_base[0].0
            );

            // 4) TemporalReasoning keeps full -12,000 penalty even when active baseline exists
            let mut buf_temp = vec![(20_000u64, 2u64, new_doc, sc), (20_000u64, 1u64, old_doc, sc)];
            apply_decision2_candidate_rerank(
                DecisionEngineConfig::default(),
                soa,
                ep,
                "When did I switch from espresso to oolong tea?",
                QueryIntent::TemporalReasoning,
                &[],
                &hints,
                &mut buf_temp,
            );
            let temp_old_score = buf_temp.iter().find(|r| r.2 == old_doc).expect("old").0;
            let temp_new_score = buf_temp.iter().find(|r| r.2 == new_doc).expect("new").0;
            assert!(
                temp_new_score >= temp_old_score + 12_000,
                "TemporalReasoning must keep -12,000 penalty: new={temp_new_score} old={temp_old_score}"
            );

            // 5) Unrelated active doc (different slot & zero facet match) must NOT qualify as baseline
            let mut buf_unrelated = vec![
                (20_000u64, 3u64, unrelated_doc, sc),
                (20_000u64, 1u64, old_doc, sc),
            ];
            apply_decision2_candidate_rerank(
                DecisionEngineConfig::default(),
                soa,
                ep,
                "Why did I switch from espresso to oolong tea?",
                QueryIntent::SingleFact,
                &[],
                &hints,
                &mut buf_unrelated,
            );
            let unrel_old_score = buf_unrelated
                .iter()
                .find(|r| r.2 == old_doc)
                .expect("old")
                .0;
            assert_eq!(
                evo_old_score.saturating_sub(unrel_old_score),
                DEFAULT_SUPERSEDED_PENALTY - EVOLUTION_SUPERSEDED_PENALTY,
                "unrelated active doc must not reduce superseded penalty: evo_old={evo_old_score} unrel_old={unrel_old_score}"
            );

            // 6) Non-evolution "Why did I move to Seattle?" keeps full -12,000 penalty even with active baseline
            let mut buf_non_evo =
                vec![(20_000u64, 2u64, new_doc, sc), (20_000u64, 1u64, old_doc, sc)];
            apply_decision2_candidate_rerank(
                DecisionEngineConfig::default(),
                soa,
                ep,
                "Why did I move to Seattle?",
                QueryIntent::SingleFact,
                &[],
                &hints,
                &mut buf_non_evo,
            );
            let non_evo_old = buf_non_evo.iter().find(|r| r.2 == old_doc).expect("old").0;
            let non_evo_new = buf_non_evo.iter().find(|r| r.2 == new_doc).expect("new").0;
            assert!(
                non_evo_new >= non_evo_old + 12_000,
                "non-evolution Why-did-I query must keep -12,000 penalty: new={non_evo_new} old={non_evo_old}"
            );
        })
        .expect("soa");
}

#[test]
fn nl_cue_fast_path_covers_expanded_preference_and_evolution_terms() {
    for q in [
        "personalized itinerary",
        "recommendations list",
        "suggestions box",
        "evolved taste",
        "evolution notes",
        "shifted focus",
        "suits quiet mornings",
        "tips checklist",
    ] {
        assert!(
            has_any_decision2_nl_cue(q),
            "has_any_decision2_nl_cue must cover: {q}"
        );
    }
}

#[test]
fn compact_policy_relaxes_user_turn_only_under_preference_evolution_gate() {
    // SingleFact default (non-preference): 240 user / 115 assistant unchanged
    assert_eq!(
        compact_policy_for_entry(QueryIntent::SingleFact, false, 1_000, false),
        Some((240, 200, 120))
    );
    assert_eq!(
        compact_policy_for_entry(QueryIntent::SingleFact, true, 1_000, false),
        Some((115, 100, 55))
    );

    // Preference/evolution gate active on SingleFact: user relaxed to 360 tok, assistant stays 115
    assert_eq!(
        compact_policy_for_entry(QueryIntent::SingleFact, false, 1_000, true),
        Some((360, 250, 180))
    );
    assert_eq!(
        compact_policy_for_entry(QueryIntent::SingleFact, true, 1_000, true),
        Some((115, 100, 55))
    );

    // TemporalReasoning & AbstentionCheck remain strictly 240/115 even if gate flag is true
    assert_eq!(
        compact_policy_for_entry(QueryIntent::TemporalReasoning, false, 1_000, true),
        Some((240, 200, 120))
    );
    assert_eq!(
        compact_policy_for_entry(QueryIntent::AbstentionCheck, false, 1_000, true),
        Some((240, 200, 120))
    );
}

#[test]
fn evaluate_compile_anchors_exposes_profile_lines_injected_and_legacy_cap() {
    let dir = TempDirGuard::new("wave4_anchors_obs").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    for (i, text) in [
        "I prefer quiet gardens for afternoons.",
        "I am allergic to shellfish and fried food.",
        "I switched from asphalt running to bouldering.",
        "I switched from lattes to oolong tea.",
    ]
    .iter()
    .enumerate()
    {
        store
            .assert_atom(AssertRequest::new(
                "sp_obs",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("user:p{i}"),
                    slot: format!("pref_{i}"),
                    cardinality: Cardinality::Set,
                    value: AtomValue::Literal((*text).into()),
                },
                WitnessKind::Corroboration,
            ))
            .expect("assert pref");
    }

    store
        .db
        .with_space_soa("sp_obs", |soa, ep| {
            let tbl = crate::recall::entity_state_table::build_entity_state_table(
                soa,
                ep,
                soa.header.head_seq,
            );
            // Open advisory query: injects exactly 3 concise profile lines (capped at 3 of 4),
            // total <= 140 tokens, each <= 192 bytes
            let open_anchors = evaluate_compile_decision2_anchors(
                DecisionEngineConfig::default(),
                soa,
                ep,
                &ScopeKey::global(),
                "Can you suggest new ideas tailored to my preferences?",
                QueryIntent::SingleFact,
                &[],
                &[],
                None,
                &MultiHopAppliedHints::default(),
                Some(&tbl),
                "",
                "[SCOPED_DELTA]\n[/SCOPED_DELTA]",
                &[],
                false,
            );
            assert_eq!(
                open_anchors.profile_lines_injected,
                open_anchors.header_lines.len()
            );
            assert_eq!(open_anchors.profile_lines_injected, 3);
            // Deterministic recency tie-break: newest 3 preferences (oolong -> bouldering -> shellfish)
            assert!(
                open_anchors.header_lines[0].contains("oolong")
                    && open_anchors.header_lines[1].contains("bouldering")
                    && open_anchors.header_lines[2].contains("shellfish"),
                "expected recency-ordered top 3 preferences, got {:?}",
                open_anchors.header_lines
            );
            let tok_sum: u32 = open_anchors
                .header_lines
                .iter()
                .map(|l| estimate_tokens(l))
                .sum();
            assert!(tok_sum <= OPEN_PREF_PROFILE_MAX_TOTAL_TOKENS);
            assert!(
                open_anchors
                    .header_lines
                    .iter()
                    .all(|l| l.len() <= OPEN_PREF_PROFILE_MAX_LINE_BYTES)
            );

            // Non-open specific preference query: keeps legacy 1-line cap + has_new_facet
            let legacy_anchors = evaluate_compile_decision2_anchors(
                DecisionEngineConfig::default(),
                soa,
                ep,
                &ScopeKey::global(),
                "What is my shellfish allergy?",
                QueryIntent::SingleFact,
                &[],
                &[],
                None,
                &MultiHopAppliedHints::default(),
                Some(&tbl),
                "",
                "[SCOPED_DELTA]\n[/SCOPED_DELTA]",
                &[],
                false,
            );
            assert_eq!(legacy_anchors.profile_lines_injected, 1);
            assert_eq!(legacy_anchors.header_lines.len(), 1);
            assert!(legacy_anchors.header_lines[0].contains("shellfish"));
        })
        .expect("soa");

    // Longer profile entries (~50 tok each) must stop at 2-3 lines so total tokens stay <= 140
    for (i, text) in [
        "I prefer quiet botanical gardens with shaded trails and calm seating areas for relaxing weekend afternoons.",
        "I am allergic to shellfish and I am trying to avoid heavy fried food and overly sweet sauces when dining out.",
        "I changed my mind about running on crowded city asphalt and switched to indoor bouldering and lap swimming.",
    ]
    .iter()
    .enumerate()
    {
        store
            .assert_atom(AssertRequest::new(
                "sp_obs_long",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("session:p{i}:user"),
                    slot: format!("turn_{i}"),
                    cardinality: Cardinality::Set,
                    value: AtomValue::Literal((*text).into()),
                },
                WitnessKind::Corroboration,
            ))
            .expect("assert long pref");
    }
    store
        .db
        .with_space_soa("sp_obs_long", |soa, ep| {
            let tbl = crate::recall::entity_state_table::build_entity_state_table(
                soa,
                ep,
                soa.header.head_seq,
            );
            let long_anchors = evaluate_compile_decision2_anchors(
                DecisionEngineConfig::default(),
                soa,
                ep,
                &ScopeKey::global(),
                "Can you suggest new ideas tailored to my preferences?",
                QueryIntent::SingleFact,
                &[],
                &[],
                None,
                &MultiHopAppliedHints::default(),
                Some(&tbl),
                "",
                "[SCOPED_DELTA]\n[/SCOPED_DELTA]",
                &[],
                false,
            );
            assert_eq!(
                long_anchors.profile_lines_injected,
                long_anchors.header_lines.len()
            );
            assert!(
                (2..=3).contains(&long_anchors.profile_lines_injected),
                "expected 2-3 lines within 140 tok budget, got {}",
                long_anchors.profile_lines_injected
            );
            let tok_sum: u32 = long_anchors
                .header_lines
                .iter()
                .map(|l| estimate_tokens(l))
                .sum();
            assert!(tok_sum <= OPEN_PREF_PROFILE_MAX_TOTAL_TOKENS);
            assert!(
                long_anchors
                    .header_lines
                    .iter()
                    .all(|l| l.len() <= OPEN_PREF_PROFILE_MAX_LINE_BYTES)
            );
        })
        .expect("soa long");
}
