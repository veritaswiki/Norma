use crate::fxhash::FxHashSet;

use super::*;

#[test]
fn corpus_is_deterministic_and_bilingual() {
    let a = build_messy_bilingual_corpus(42);
    let b = build_messy_bilingual_corpus(42);
    assert_eq!(a, b);
    assert!(a.documents.len() >= 40);
    assert!(a.queries.len() >= 8);
    assert!(a.documents.iter().any(|d| has_cjk(&d.body)));
}

#[test]
fn scores_expected_messy_evidence_into_top_results() {
    let suite = build_messy_bilingual_corpus(0x626);
    let mut hits = 0_usize;
    let mut total = 0_usize;
    for q in &suite.queries {
        let ranked = score_messy_candidates(&q.query, &suite.documents);
        let top8: FxHashSet<&str> = ranked.iter().take(8).map(|c| c.id.as_str()).collect();
        for exp in &q.expected_evidence_ids {
            total += 1;
            if top8.contains(exp.as_str()) {
                hits += 1;
            }
        }
    }
    assert!(hits * 100 >= total * 95);
}
