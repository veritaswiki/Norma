use super::cues::truncate_to_token_budget;
use super::*;

#[test]
fn relational_hop_and_mcq_cues_augment_without_breaking_intent() {
    assert_eq!(
        classify_query_intent("Where did the person who moved 4 years ago graduate?"),
        QueryIntent::SingleFact
    );
    assert!(has_relational_hop_cues(
        "Where did the person who moved from Austin 4 years ago graduate?"
    ));
    assert!(has_relational_hop_cues(
        "Where did Nera move from 6 years ago to train as a pilot?"
    ));
    assert!(has_relational_hop_cues("Where did she grow up?"));
    assert!(has_relational_hop_cues(
        "Where did she relocate to and graduate from?"
    ));
    assert!(has_relational_hop_cues(
        "In what country is Normandy located?"
    ));
    assert!(has_relational_hop_cues("Who is Elena's mentor?"));
    assert!(has_relational_hop_cues(
        "What is the capital of the founder of Acme?"
    ));
    assert!(!has_relational_hop_cues("What is my favorite color?"));
    assert!(!has_relational_hop_cues("svc:norma.bind_addr"));

    assert!(has_narrative_mcq_cues(
        "Who was the culprit according to the story? (A) Alice (B) Bob (C) Carol"
    ));
    assert!(has_narrative_mcq_cues(
        "Which of the following happened in the passage?"
    ));
    assert!(has_narrative_mcq_cues("Options: A. Red B. Blue C. Green"));
    assert!(!has_narrative_mcq_cues("When did Alice visit Paris?"));
    assert!(!has_narrative_mcq_cues("svc:norma"));

    let long_text = "Alpha arrived at the harbor early in the morning, inspected every crate carefully, and recorded the manifest numbers.";
    let trimmed = truncate_to_token_budget(long_text, 12);
    assert!(!trimmed.is_empty());
    assert!(!trimmed.contains("..."));
}
