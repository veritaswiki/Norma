use super::*;

#[test]
fn fold_empty_document_returns_empty_index() {
    let idx = fold_long_document("doc:empty", "", 1024);
    assert_eq!(idx.doc_id, "doc:empty");
    assert_eq!(idx.total_bytes, 0);
    assert_eq!(idx.section_count, 0);
    assert!(idx.sections.is_empty());
    assert!(idx.global_entities.is_empty());
    assert!(
        estimate_tokens(&render_fold_map_summary(&idx, "blob_empty"))
            <= u32::from(MAX_ATOM_TOKENS) - WRAPPER_TOKEN_RESERVE
    );
}

#[test]
fn fold_large_utf8_cjk_document_is_contiguous_and_within_budget() {
    let mut doc = String::new();
    for ch in 1..=80 {
        doc.push_str(&format!(
            "# Chapter {ch} 架构演进 2026-01-{:02}\n",
            (ch % 28) + 1
        ));
        doc.push_str(
            "Session 1 entity:norma svc:storage CoreEngine migrated from LegacyStore -> NormaStore.\n",
        );
        doc.push_str("核心模块决定升级到确定性索引，避免语义漂移。\n\n");
        for _ in 0..18 {
            doc.push_str(
                "Step 2 Phase 3 TelemetryService replaced OldPipeline and resolved latency spikes across nodes. ",
            );
        }
        doc.push('\n');
    }
    assert!(doc.chars().count() >= 100_000);

    let idx = fold_long_document("doc:long-cjk", &doc, 2048);
    assert_eq!(idx.total_bytes, doc.len());
    assert_eq!(idx.section_count as usize, idx.sections.len());
    assert!(!idx.sections.is_empty());
    assert!(!idx.global_entities.is_empty());
    assert!(idx.global_entities.len() <= 24);

    let mut expected_start = 0usize;
    let budget_limit = u32::from(MAX_ATOM_TOKENS) - WRAPPER_TOKEN_RESERVE;
    for (i, sec) in idx.sections.iter().enumerate() {
        assert_eq!(sec.section_index as usize, i);
        assert_eq!(sec.byte_start, expected_start);
        assert!(sec.byte_end > sec.byte_start && sec.byte_end - sec.byte_start <= 2048);
        assert!(doc.is_char_boundary(sec.byte_start) && doc.is_char_boundary(sec.byte_end));
        assert!(sec.title.len() <= 64 && sec.entities.len() <= 8);
        assert!(sec.transitions.len() <= 4 && sec.sequence_markers.len() <= 4);

        let line = render_fold_skeleton_line(sec, "blob_1234567890abcdef");
        assert!(!line.contains('\n') && estimate_tokens(&line) <= budget_limit);
        assert!(line.contains("@blob:blob_1234567890abcdef"));
        expected_start = sec.byte_end;
    }
    assert_eq!(expected_start, doc.len());

    let summary = render_fold_map_summary(&idx, "blob_1234567890abcdef");
    assert!(!summary.contains('\n') && estimate_tokens(&summary) <= budget_limit);
    assert!(
        summary.contains("doc=doc:long-cjk") && summary.contains("@blob:blob_1234567890abcdef")
    );
}

#[test]
fn novel_synopsis_filters_stopwords_prefers_narrative_and_packs_rich_acts() {
    let mut novel = String::with_capacity(200_000);
    for ch in 1..=16usize {
        novel.push_str(&format!("\n# Chapter {ch}: The Storm Over Graymoor\n"));
        for p in 0..25usize {
            novel.push_str(
                "\"Oh, no!\" He cried. \"If it rains, I go.\" \"As we see, my friend, in time!\" ",
            );
            novel.push_str(
                "He stood up. It was dark. No one spoke. In silence they waited. If anything moved, oh how they jumped. As morning broke, my heart raced. ",
            );
            let beat = match (ch, p) {
                (1, 0) => {
                    "Mr. Bronwyn and Lady Eleanor arrived at St. Clair Manor to uncover the missing ledger left by Captain Halstead.".to_string()
                }
                (8, 12) => {
                    "Dr. Marlowe confronted Mr. Bronwyn in the conservatory and revealed that Lord Sterling betrayed St. Clair Manor.".to_string()
                }
                (16, 24) => {
                    "Mr. Bronwyn and Lady Eleanor defeated Lord Sterling and returned the ledger to St. Clair Manor before dawn.".to_string()
                }
                _ => format!(
                    "During episode {ch}.{p}, Mr. Bronwyn, Lady Eleanor, and Dr. Marlowe searched room {p} of St. Clair Manor while Captain Halstead warned them about Lord Sterling."
                ),
            };
            novel.push_str(&beat);
            novel.push('\n');
        }
    }
    assert!(novel.len() >= 100_000);

    let syn = build_hierarchical_synopsis("novel:graymoor", &novel, 680);
    assert!(
        syn.token_count <= 680 && estimate_tokens(&syn.rendered) <= 680,
        "token budget exceeded: {}",
        syn.token_count
    );
    assert!(
        (8..=10).contains(&syn.chapters.len()),
        "expected 8..=10 acts, got {}",
        syn.chapters.len()
    );
    let banned = [
        "He", "It", "No", "In", "If", "Oh", "As", "My", "She", "We", "Mr", "Dr", "St", "Sir",
        "Well",
    ];
    for ent in &syn.salient_entities {
        assert!(
            !banned.contains(&ent.name.as_str()),
            "stopword leaked into salient_entities: {:?}",
            syn.salient_entities
        );
        if !ent.name.contains(' ') {
            assert!(
                ent.name.chars().count() >= 3,
                "single-word entity shorter than 3 chars: {}",
                ent.name
            );
        }
    }
    assert!(
        syn.salient_entities
            .iter()
            .any(|e| e.name == "Mr Bronwyn" || e.name.contains("Bronwyn")),
        "expected Mr Bronwyn in salient_entities: {:?}",
        syn.salient_entities
    );
    assert!(
        syn.salient_entities
            .iter()
            .any(|e| e.name.contains("St Clair") || e.name.contains("Lady Eleanor")),
        "expected St Clair or Lady Eleanor in salient_entities: {:?}",
        syn.salient_entities
    );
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
    for line in &act_lines {
        let body = line.split_once("] ").map(|(_, b)| b).unwrap_or("");
        assert!(
            body.len() >= 180,
            "expected >= 180 bytes per act at budget=680, got {} in `{line}`",
            body.len()
        );
        assert!(
            !body.starts_with("\"Oh, no!\""),
            "dialogue stub should lose to rich narrative: `{line}`"
        );
        assert!(
            !body.contains("..."),
            "synopsis must not emit mid-sentence ellipsis triggers: `{line}`"
        );
    }
    assert!(syn.rendered.contains("SYNOPSIS_OUTLINE:"));
}

#[test]
fn synopsis_sanitization_trims_at_sentence_or_clause_without_ellipsis() {
    let long_sentence = "Inspector Halstead checked the northern gatehouse before midnight, verified the brass key log with the caretaker, and discovered a forged manifest hidden inside the dispatch drawer.";
    let mut doc = String::new();
    for i in 0..40 {
        doc.push_str(&format!(
            "Entry {i}: {long_sentence} Captain Vance later confirmed the harbor departure schedule.\n"
        ));
    }
    let syn = build_hierarchical_synopsis("doc:clean-trim", &doc, 360);
    assert!(syn.token_count <= 360);
    assert!(!syn.rendered.contains("..."));
    assert!(syn.rendered.contains("SYNOPSIS_OUTLINE:"));
    assert!(syn.rendered.contains("Inspector Halstead"));
}
