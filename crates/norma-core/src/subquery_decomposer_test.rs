use super::*;

#[test]
fn strips_current_date_prompt_wrapper_and_extracts_iso() {
    let raw = "Current Date: 2023/05/29 (Mon) 23:44,\n\n Now Answer the Question: What were the page counts of the two atlases I proofed in January and March?";
    let (clean, dt) = strip_prompt_metadata_wrapper(raw);
    assert_eq!(
        clean.as_ref(),
        "What were the page counts of the two atlases I proofed in January and March?"
    );
    assert_eq!(dt.as_deref(), Some("2023-05-29"));

    let plan = DeterministicSubqueryDecomposer.decompose(raw, None);
    assert_eq!(plan.mode, SubqueryMode::ConjunctiveSplit);
    assert_eq!(plan.legs.len(), 2);
    assert_eq!(plan.legs[0].time_filter_ym.as_deref(), Some("2023-01"));
    assert_eq!(plan.legs[1].time_filter_ym.as_deref(), Some("2023-03"));
}

#[test]
fn decomposes_conjunctive_purchase_and_price_difference() {
    let q1 =
        "What was the combined cost of the survey tripod and macro lens ordered for our field lab?";
    let p1 = decompose_subqueries(q1, None);
    assert_eq!(p1.mode, SubqueryMode::ConjunctiveSplit);
    assert_eq!(p1.legs.len(), 2);
    assert!(p1.legs[0].focus_terms.iter().any(|t| t == "tripod"));
    assert!(p1.legs[1].focus_terms.iter().any(|t| t == "lens"));

    let q2 = "Calculate the difference in price between a brass sextant at the fair and a steel one listed at auction?";
    let p2 = decompose_subqueries(q2, None);
    assert_eq!(p2.mode, SubqueryMode::ConjunctiveSplit);
    assert_eq!(p2.legs.len(), 2);
    assert!(p2.legs[0].focus_terms.iter().any(|t| t == "brass"));
    assert!(p2.legs[1].focus_terms.iter().any(|t| t == "steel"));
}

#[test]
fn decomposes_comparative_remainder_and_age_diff() {
    let q1 = "How many draft pages do I have left before I finish annotating 'Tideatlas'?";
    let p1 = decompose_subqueries(q1, None);
    assert_eq!(p1.mode, SubqueryMode::ComparativeDiff);
    assert_eq!(p1.legs.len(), 2);
    assert!(p1.legs[0].focus_terms.iter().any(|t| t == "tideatlas"));
    assert!(p1.legs[1].focus_terms.iter().any(|t| t == "total"));

    let q2 = "Exactly how many years older is my mentor than me?";
    let p2 = decompose_subqueries(q2, None);
    assert_eq!(p2.mode, SubqueryMode::ComparativeDiff);
    assert_eq!(p2.legs.len(), 2);
    assert!(p2.legs[0].focus_terms.iter().any(|t| t == "mentor"));
    assert!(p2.legs[1].focus_terms.iter().any(|t| t == "birthday"));
}

#[test]
fn detects_open_consultation_without_firing_on_abstention_or_adversarial() {
    let c1 = decompose_subqueries(
        "I am trying to decide where a weather station would work better: pier or roof. Any advice?",
        None,
    );
    assert_eq!(c1.mode, SubqueryMode::OpenConsultation);
    assert!(c1.is_open_consultation);

    let c2 = decompose_subqueries(
        "Could you recommend a movie for my overnight ferry crossing?",
        None,
    );
    assert!(c2.is_open_consultation);

    let adv = decompose_subqueries(
        "What type of glider did Ivo fly after his prototype broke apart?",
        None,
    );
    assert!(!adv.is_open_consultation);

    let abs = decompose_subqueries("How often do I calibrate the harbor clock?", None);
    assert!(!abs.is_open_consultation);

    let short = decompose_subqueries("rust_kv_cache", None);
    assert_eq!(short.mode, SubqueryMode::Standard);
    assert!(short.legs.is_empty());

    // Wave 4 guardrails: debugging, specific lookup, code/legal, and direct quotes must not trigger open consultation
    for neg in [
        "Why is my server returning 502?",
        "Which one of my allergies is shellfish?",
        "Alice said, \"Could you recommend a movie for my weekend?\"",
        "fn foo() { // can you suggest ideas for me? }",
        "Section 4.2: Pursuant to Article 12, can you suggest ideas for me?",
    ] {
        let p = decompose_subqueries(neg, None);
        assert!(
            !p.is_open_consultation,
            "must not trigger open consultation on: {neg}"
        );
    }
}

#[test]
fn extracts_negated_facets_for_all_match_queries() {
    let p = decompose_subqueries(
        "What are Orin's research goals for the expedition that are not related to cartography or navigation?",
        None,
    );
    assert_eq!(p.mode, SubqueryMode::MultiSessionAllMatch);
    assert!(p.negated_terms.iter().any(|t| t == "cartography"));
    assert_eq!(p.max_per_session, 2);

    let p_mar = decompose_subqueries(
        "What items entered the workshop inventory in March 2023?",
        None,
    );
    assert_eq!(p_mar.mode, SubqueryMode::MultiSessionAllMatch);
    assert_eq!(p_mar.legs.len(), 1);
    assert_eq!(p_mar.legs[0].time_filter_ym.as_deref(), Some("2023-03"));

    let p_emo = decompose_subqueries(
        "What emotions did Veda describe during the observatory opening ceremony?",
        None,
    );
    assert_eq!(p_emo.mode, SubqueryMode::MultiSessionAllMatch);
}
