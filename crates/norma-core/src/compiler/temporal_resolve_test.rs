use super::*;

#[test]
fn question_date_and_timestamp_resolve_query_and_inline_tokens() {
    assert_eq!(
        parse_reference_date_iso(Some("2023/05/25 (Thu) 14:30"), None).as_deref(),
        Some("2023-05-25")
    );
    assert_eq!(
        parse_reference_date_iso(Some("May 25, 2023"), None).as_deref(),
        Some("2023-05-25")
    );
    assert_eq!(
        parse_reference_date_iso(None, Some(1_684_972_800_000)).as_deref(),
        Some("2023-05-25")
    );

    let anchors = resolve_query_temporal_anchors(
        "What did I buy two months ago and last night?",
        Some("2023-05-25"),
        None,
    );
    assert!(anchors.contains(&"2023-03-25".to_string()), "{anchors:?}");
    assert!(anchors.contains(&"2023-05-24".to_string()), "{anchors:?}");

    let expanded =
        expand_query_temporal_terms("Where did we meet last week?", Some("2023-05-25"), None);
    assert!(expanded.contains(&"2023-05-18".to_string()), "{expanded:?}");
    assert!(expanded.contains(&"May 2023".to_string()), "{expanded:?}");

    let idx_tokens = extract_inline_temporal_search_tokens(
        "[2023-05-03 | user] I went to the clinic yesterday and last night.",
        None,
    );
    assert!(
        idx_tokens.contains(&"2023-05-02".to_string()),
        "{idx_tokens:?}"
    );
    assert!(
        idx_tokens.contains(&"May 2023".to_string()),
        "{idx_tokens:?}"
    );

    let ann =
        annotate_text_with_inline_dates("[2023-05-03 | user] I called my doctor yesterday.", None);
    assert!(
        ann.contains("[RESOLVED_DATE: 2023-05-02 (Tuesday)]"),
        "{ann}"
    );
}
