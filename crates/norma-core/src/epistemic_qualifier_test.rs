use super::extract::{
    contains_qualifier_bounded, extract_query_entities, extract_query_qualifiers, is_version_suffix,
};
use super::{verify_query_evidence_alignment, verify_query_text_evidence_alignment};

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn detects_role_conflict_both_directions_and_allows_matching_evidence() {
    let ev_brother = texts(&["Jordan's brother lives in Portland."]);
    let mismatch =
        verify_query_text_evidence_alignment("Where does Jordan's sister live?", &ev_brother);
    assert!(mismatch.has_mismatch);
    assert_eq!(mismatch.role_conflicts, vec!["sister!= brother"]);

    let ev_sister = texts(&["Jordan's sister deployed v2.1 in 2025."]);
    let rev = verify_query_text_evidence_alignment("Where does Jordan's brother live?", &ev_sister);
    assert!(rev.has_mismatch);
    assert_eq!(rev.role_conflicts, vec!["brother!= sister"]);

    let clean = verify_query_text_evidence_alignment(
        "When did Jordan's sister deploy v2.1 in 2025?",
        &ev_sister,
    );
    assert!(!clean.has_mismatch);
}

#[test]
fn role_conflicts_suppressed_when_both_in_query_or_query_role_present() {
    let both = verify_query_text_evidence_alignment(
        "compare staging and production",
        &texts(&["production is healthy"]),
    );
    assert!(!both.has_mismatch);
    assert!(both.role_conflicts.is_empty());

    let present = verify_query_text_evidence_alignment(
        "is staging healthy?",
        &texts(&["staging and production are healthy"]),
    );
    assert!(!present.has_mismatch);
    assert!(present.role_conflicts.is_empty());

    let possessive = verify_query_text_evidence_alignment(
        "check sister's schedule",
        &texts(&["brothers met yesterday"]),
    );
    assert_eq!(possessive.role_conflicts, vec!["sister!= brother"]);
}

#[test]
fn qualifiers_extraction_boundaries_and_malformed_rejection() {
    let q = "release 1899 1900 2025 2100 2101 #123 #abc # v2 V2.1.3 v. v1..2 v 2025";
    assert_eq!(
        extract_query_qualifiers(q),
        vec!["1900", "2025", "2100", "#123", "v2", "v2.1.3"]
    );
    assert!(!is_version_suffix(""));
    assert!(!is_version_suffix("."));
    assert!(!is_version_suffix("1."));
    assert!(!is_version_suffix("1..2"));
    assert!(is_version_suffix("2.1.3"));
}

#[test]
fn qualifiers_bounded_matching_blocks_substring_false_positives() {
    let r_year = verify_query_text_evidence_alignment(
        "budget for 2025?",
        &texts(&["ticket 20250 and ref 12025"]),
    );
    assert!(r_year.has_mismatch);
    assert_eq!(r_year.unmatched_qualifiers, vec!["2025"]);

    let r_ver =
        verify_query_text_evidence_alignment("upgrade to v2?", &texts(&["deployed v20 and av2"]));
    assert!(r_ver.has_mismatch);
    assert_eq!(r_ver.unmatched_qualifiers, vec!["v2"]);

    let r_ticket = verify_query_text_evidence_alignment("status of #12?", &texts(&["closed #123"]));
    assert!(r_ticket.has_mismatch);
    assert_eq!(r_ticket.unmatched_qualifiers, vec!["#12"]);

    let r_ok = verify_query_text_evidence_alignment(
        "status of #12 for v2.1.3 in 2025?",
        &texts(&["shipped (v2.1.3) in 2025, fixes #12."]),
    );
    assert!(!r_ok.has_mismatch);
}

#[test]
fn entities_prefixed_titlecase_stopword_and_suffix_matching() {
    let q = "Who owns svc:auth, proj:foo-bar, http:example, https:x, ftp:y, mailto:z, a:b, Monday, Jordan's, and CEO?";
    assert_eq!(
        extract_query_entities(q),
        vec!["svc:auth", "proj:foo-bar", "jordan"]
    );

    let via_suffix = verify_query_text_evidence_alignment(
        "status of svc:auth",
        &texts(&["auth service is healthy"]),
    );
    assert!(!via_suffix.has_mismatch);
    assert!(!via_suffix.entity_mismatch);

    let missing = verify_query_text_evidence_alignment(
        "status of svc:billing for Alice?",
        &texts(&["svc:auth is healthy"]),
    );
    assert!(missing.has_mismatch);
    assert!(missing.entity_mismatch);
}

#[test]
fn adversarial_utf8_empty_and_duplicate_punct_no_panic() {
    assert!(!contains_qualifier_bounded("日本語20250 2025", ""));
    assert!(contains_qualifier_bounded("日本語20250 2025", "2025"));
    assert!(contains_qualifier_bounded("🔥v20 🔥v2", "v2"));
    assert!(!contains_qualifier_bounded("short", "longer_than_haystack"));

    let empty = verify_query_text_evidence_alignment("", &[]);
    assert!(!empty.has_mismatch);

    let punct_only = verify_query_text_evidence_alignment("... ((!!)) ???", &texts(&["..."]));
    assert!(!punct_only.has_mismatch);

    let cjk = verify_query_text_evidence_alignment(
        "检查 ((v2.1)), in 2025 for svc:核心?",
        &texts(&["部署 v2.1 在 2025"]),
    );
    assert!(!cjk.has_mismatch);

    let no_atoms = verify_query_evidence_alignment("check v2.1", &[]);
    assert!(no_atoms.has_mismatch);
    assert_eq!(no_atoms.unmatched_qualifiers, vec!["v2.1"]);
}
