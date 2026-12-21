use super::*;

#[test]
fn extracts_pages_followers_and_biographical_eav() {
    let f1 = extract_eav_facts(
        "[2023-03-01 | s1 | user] I have read 183 pages of 'An Almanac of the Copper Shoals' so far.",
        "user",
        Some(19417),
    );
    assert!(f1.iter().any(|f| {
        f.slot == "pages_read"
            && f.canonical_subject == "an almanac of the copper shoals"
            && f.value == "183"
    }));

    let f2 = extract_eav_facts(
        "[2023-04-01 | s2 | user] I just hit 1,500 Instagram followers!",
        "user",
        Some(19448),
    );
    assert!(f2.iter().any(|f| {
        f.slot == "followers_count" && f.canonical_subject == "instagram" && f.value == "1500"
    }));

    let f3 = extract_eav_facts(
        "Marlo Quenby is famous for The Ivory Sundial.",
        "user",
        Some(19450),
    );
    assert!(f3.iter().any(|f| {
        f.slot == "famous_for"
            && f.canonical_subject == "marlo quenby"
            && f.value == "The Ivory Sundial"
    }));

    let f4 = extract_eav_facts(
        "Nella Quillby is associated with the sport of Muay Thai.",
        "user",
        Some(19450),
    );
    assert!(f4.iter().any(|f| {
        f.slot == "sport_associated"
            && f.canonical_subject == "nella quillby"
            && f.value == "Muay Thai"
    }));

    let f5 = extract_eav_facts("Alice is associated with Acme Corp.", "user", Some(19450));
    assert!(f5.iter().any(|f| {
        f.slot == "associated_with" && f.canonical_subject == "alice" && f.value == "Acme Corp"
    }));
    assert!(!f5.iter().any(|f| f.slot == "sport_associated"));

    let f6 = extract_eav_facts(
        "I am learning Spanish and my hard drive is almost full.",
        "user",
        Some(19450),
    );
    assert!(f6.iter().any(|f| f.slot == "language_learning"));
    assert!(
        f6.iter()
            .any(|f| f.slot == "resource_constraint" && f.value.contains("hard drive"))
    );

    let f7 = extract_eav_facts("张三 lives in 上海。", "user", Some(19450));
    assert!(f7.iter().any(|f| {
        f.slot == "residence" && f.canonical_subject == "张三" && f.value == "上海"
    }));

    let f8 = extract_eav_facts("张三搬到了北京。", "user", Some(19450));
    assert!(f8.iter().any(|f| {
        f.slot == "residence" && f.canonical_subject == "张三" && f.value == "北京"
    }));
}

#[test]
fn detects_query_eav_focus_and_exemplars() {
    let foci = detect_query_eav_focus("What is Marlo Quenby famous for?");
    assert!(
        foci.iter()
            .any(|(s, p)| s == "marlo quenby" && p == "famous_for")
    );

    let compound_foci = detect_query_eav_focus("Where do I live and who is my sister Maya?");
    assert!(
        compound_foci
            .iter()
            .any(|(s, p)| s == "user:self" && p == "residence")
    );

    let ex = extract_exemplar_pairs(
        "Input: Great movie!\nLabel: positive\nInput: Bad plot.\nLabel: negative",
    );
    assert_eq!(ex.len(), 2);
    assert_eq!(ex[0], ("Great movie!".to_owned(), "positive".to_owned()));
}
