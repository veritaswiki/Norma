use super::*;

fn sample_exemplars() -> Vec<LabeledExemplar> {
    vec![
        LabeledExemplar {
            id: "ex_01".to_string(),
            text: "reset postgres database connection pool timeout".to_string(),
            label: "infra_db".to_string(),
        },
        LabeledExemplar {
            id: "ex_02".to_string(),
            text: "postgres replication lag alert on primary replica".to_string(),
            label: "infra_db".to_string(),
        },
        LabeledExemplar {
            id: "ex_03".to_string(),
            text: "invoice refund billing charge credit card".to_string(),
            label: "billing".to_string(),
        },
        LabeledExemplar {
            id: "ex_04".to_string(),
            text: "monthly subscription invoice payment failed".to_string(),
            label: "billing".to_string(),
        },
        LabeledExemplar {
            id: "ex_05".to_string(),
            text: "oauth token expired login authentication error".to_string(),
            label: "auth".to_string(),
        },
    ]
}

#[test]
fn empty_index_returns_none() {
    let index = ExemplarKnnIndex::build(&[]);
    assert!(index.is_empty());
    assert_eq!(index.len(), 0);
    assert!(index.predict("postgres timeout", 3).is_none());
}

#[test]
fn predicts_majority_weighted_label_deterministically() {
    let index = ExemplarKnnIndex::build(&sample_exemplars());
    assert_eq!(index.len(), 5);
    let result = index
        .predict("postgres primary connection timeout", 3)
        .expect("expected knn prediction");
    assert_eq!(result.predicted_label, "infra_db");
    assert!(result.confidence_milli >= 500);
    assert!(result.margin_milli > 0);
    assert_eq!(result.top_neighbors[0].label, "infra_db");
}

#[test]
fn tie_breaks_by_doc_id_ascending() {
    let exemplars = vec![
        LabeledExemplar {
            id: "b_doc".to_string(),
            text: "alpha beta gamma".to_string(),
            label: "lbl_b".to_string(),
        },
        LabeledExemplar {
            id: "a_doc".to_string(),
            text: "alpha beta gamma".to_string(),
            label: "lbl_a".to_string(),
        },
    ];
    let index = ExemplarKnnIndex::build(&exemplars);
    let result = index
        .predict("alpha beta gamma", 2)
        .expect("expected knn prediction");
    assert_eq!(result.top_neighbors[0].id, "a_doc");
    assert_eq!(result.top_neighbors[1].id, "b_doc");
    assert_eq!(result.predicted_label, "lbl_a");
    assert_eq!(result.margin_milli, 0);
}

#[test]
fn boundary_k_and_empty_queries() {
    let index = ExemplarKnnIndex::build(&sample_exemplars());
    assert!(index.predict("postgres timeout", 0).is_none());
    assert!(index.predict("", 3).is_none());
    assert!(index.predict("   \t\n  ", 3).is_none());
    assert!(index.predict("!!! ??? ---", 3).is_none());
    assert!(index.predict("qqqxxxvvvjjj", 3).is_none());

    let clamped = index
        .predict("postgres invoice oauth", 100)
        .expect("expected clamped k result");
    assert!(clamped.top_neighbors.len() <= index.len());
    assert!(clamped.confidence_milli <= 1_000);
    assert!(clamped.margin_milli <= clamped.confidence_milli);
}

#[test]
fn empty_text_exemplars_do_not_divide_by_zero() {
    let exemplars = vec![
        LabeledExemplar {
            id: "empty_1".to_string(),
            text: String::new(),
            label: "none".to_string(),
        },
        LabeledExemplar {
            id: "empty_2".to_string(),
            text: "   ".to_string(),
            label: "none".to_string(),
        },
    ];
    let index = ExemplarKnnIndex::build(&exemplars);
    assert_eq!(index.len(), 2);
    assert!(index.predict("anything", 2).is_none());
}

#[test]
fn trigram_only_typo_and_cjk_match_scores_positively() {
    let exemplars = vec![
        LabeledExemplar {
            id: "ex_typo".to_string(),
            text: "kubernetes deployment rollout".to_string(),
            label: "k8s".to_string(),
        },
        LabeledExemplar {
            id: "ex_cjk".to_string(),
            text: "数据库连接超时告警".to_string(),
            label: "db_zh".to_string(),
        },
    ];
    let index = ExemplarKnnIndex::build(&exemplars);
    let typo_hit = index.predict("kubernetesss", 1).expect("trigram hit");
    assert_eq!(typo_hit.predicted_label, "k8s");
    assert!(typo_hit.top_neighbors[0].score_milli >= 1);

    let cjk_hit = index.predict("数据库连接", 1).expect("cjk hit");
    assert_eq!(cjk_hit.predicted_label, "db_zh");
    assert!(cjk_hit.top_neighbors[0].score_milli >= 1);
}

#[test]
fn query_caps_and_idf_when_df_equals_doc_count_are_deterministic() {
    let single = vec![LabeledExemplar {
        id: "only_one".to_string(),
        text: (0..90)
            .map(|i| format!("term{i:03}"))
            .collect::<Vec<_>>()
            .join(" "),
        label: "bulk".to_string(),
    }];
    let idx_a = ExemplarKnnIndex::build(&single);
    let idx_b = ExemplarKnnIndex::build(&single);
    let long_query = (0..100)
        .map(|i| format!("term{i:03}"))
        .collect::<Vec<_>>()
        .join(" ");
    let r_a = idx_a.predict(&long_query, 1).expect("pred a");
    let r_b = idx_b.predict(&long_query, 1).expect("pred b");
    assert_eq!(r_a, r_b);
    assert_eq!(r_a.confidence_milli, 1_000);
    assert_eq!(r_a.margin_milli, 1_000);
}

#[test]
fn tiebreak_hint_frames_classification_label_selection_unambiguously() {
    let exemplars = vec![
        LabeledExemplar {
            id: "ex_1".to_string(),
            text: "reset postgres connection pool timeout".to_string(),
            label: "28".to_string(),
        },
        LabeledExemplar {
            id: "ex_2".to_string(),
            text: "postgres primary replica failover lag".to_string(),
            label: "28".to_string(),
        },
        LabeledExemplar {
            id: "ex_3".to_string(),
            text: "reset user oauth password token".to_string(),
            label: "67".to_string(),
        },
        LabeledExemplar {
            id: "ex_4".to_string(),
            text: "oauth login token expired error".to_string(),
            label: "67".to_string(),
        },
    ];
    let clf = MultiScaleSymbolicClassifier::build(&exemplars);
    let res = clf
        .classify("reset postgres oauth token timeout", 4, 900)
        .expect("expected tiebreak classification");
    match res.decision {
        SymbolicEnsembleDecision::TieBreak {
            boundary_exemplars,
            formatted_hint,
        } => {
            assert!(!boundary_exemplars.is_empty());
            assert!(
                formatted_hint.contains("Classification task: output ONLY the single best label")
            );
            assert!(formatted_hint.contains("Top voted label:"));
            assert!(formatted_hint.contains("Votes:"));
            assert!(formatted_hint.contains("- label="));
            assert!(!formatted_hint.contains("- ["));
        }
        SymbolicEnsembleDecision::DirectAnswer(_) => {
            panic!("expected TieBreak at high margin threshold")
        }
    }
}
