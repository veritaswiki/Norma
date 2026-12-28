use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, ScopeKey, WitnessKind,
};
use norma_store::{
    AssertRequest, ExclusionReason, FeedbackNoteRequest, NormaStore, RecallRequest, StoreConfig,
    TransitionAction, TransitionRequest,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("norma-dim9-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_state(
    store: &NormaStore,
    space: &str,
    scope: ScopeKey,
    subject: &str,
    slot: &str,
    value: &str,
    witness: WitnessKind,
    session: &str,
    read_cut_seq: u64,
) -> norma_store::AssertResponse {
    let mut req = AssertRequest::new(
        space,
        scope,
        AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(value.to_string()),
        },
        witness,
    );
    req.session_id = session.to_string();
    req.read_cut_seq = read_cut_seq;
    store.assert_atom(req).expect("assert_atom")
}

#[test]
fn markdown_wiki_export_is_byte_reproducible_redacted_and_lint_clean() {
    let db_dir = TempDir::new("wiki-db");
    let out1 = TempDir::new("wiki-out1");
    let out2 = TempDir::new("wiki-out2");
    let store = NormaStore::open(StoreConfig::new(&db_dir.path)).expect("open store");
    let space = "wiki-space";

    let canary = ["ghp", "_", &"a9B8c7D6e5F4".repeat(3)].concat();
    assert_state(
        &store,
        space,
        ScopeKey::global(),
        "svc:auth",
        "token_policy",
        &format!("rotate tokens weekly leak={canary}"),
        WitnessKind::ToolReceipt,
        "s1",
        0,
    );

    let first = assert_state(
        &store,
        space,
        ScopeKey::global(),
        "svc:gateway",
        "port",
        "8443",
        WitnessKind::ToolReceipt,
        "s1",
        0,
    );
    let second = assert_state(
        &store,
        space,
        ScopeKey::global(),
        "svc:gateway",
        "port",
        "9443",
        WitnessKind::ToolReceipt,
        "s2",
        0,
    );
    assert!(first.event_seq > 0);
    assert_eq!(second.atom.status, LifecycleState::Contested);

    let rep1 = store
        .export_markdown_wiki(&out1.path, Some(space), true)
        .expect("export wiki 1");
    let rep2 = store
        .export_markdown_wiki(&out2.path, Some(space), true)
        .expect("export wiki 2");

    assert_eq!(rep1.bundle_blake3_hex, rep2.bundle_blake3_hex);
    assert_eq!(rep1.files, rep2.files);
    assert!(rep1.files.contains(&"index.md".to_string()));
    assert!(rep1.files.contains(&"log.md".to_string()));
    assert!(rep1.contested_count >= 2);

    let mut found_conflict_callout = false;
    let mut found_provenance = false;
    for rel in &rep1.files {
        let b1 = fs::read(out1.path.join(rel)).expect("read out1");
        let b2 = fs::read(out2.path.join(rel)).expect("read out2");
        assert_eq!(b1, b2, "wiki file {rel} must be byte-for-byte reproducible");
        let text = String::from_utf8(b1).expect("utf8");
        assert!(
            !text.contains(&canary),
            "raw secret canary leaked into wiki file {rel}"
        );
        if text.contains("ContestedFork") {
            found_conflict_callout = true;
        }
        if text.contains("_Provenance: space=") && text.contains("blake3=") {
            found_provenance = true;
        }
    }
    assert!(found_conflict_callout);
    assert!(found_provenance);

    let lint = store
        .lint_workspace(&out1.path, Some(space), None)
        .expect("lint exported wiki");
    assert!(
        lint.broken_wikilinks.is_empty(),
        "exported wiki must have 0 broken wikilinks: {:?}",
        lint.broken_wikilinks
    );
    assert!(
        lint.frontmatter_collisions.is_empty(),
        "exported wiki must have 0 frontmatter collisions: {:?}",
        lint.frontmatter_collisions
    );
    assert!(
        lint.secret_pattern_hits.is_empty(),
        "exported wiki must have 0 secret hits: {:?}",
        lint.secret_pattern_hits
    );
    assert_eq!(lint.unresolved_conflict_groups.len(), 1);
}

#[test]
fn explain_reports_selected_breakdown_and_all_exclusion_reasons() {
    let db_dir = TempDir::new("explain-db");
    let store = NormaStore::open(StoreConfig::new(&db_dir.path)).expect("open store");
    let space = "explain-space";

    let target_scope = ScopeKey {
        workspace: Some("ws-main".to_string()),
        ..ScopeKey::global()
    };
    let other_scope = ScopeKey {
        workspace: Some("ws-other".to_string()),
        ..ScopeKey::global()
    };

    let v1 = assert_state(
        &store,
        space,
        target_scope.clone(),
        "svc:router",
        "mode",
        "alpha_router_mode_v1",
        WitnessKind::ToolReceipt,
        "s1",
        0,
    );
    let _v2 = assert_state(
        &store,
        space,
        target_scope.clone(),
        "svc:router",
        "mode",
        "alpha_router_mode_v2",
        WitnessKind::ToolReceipt,
        "s1",
        v1.event_seq,
    );

    assert_state(
        &store,
        space,
        target_scope.clone(),
        "svc:router",
        "backup",
        "alpha_router_backup_node",
        WitnessKind::ToolReceipt,
        "s1",
        0,
    );

    assert_state(
        &store,
        space,
        other_scope,
        "svc:router",
        "other_ws_mode",
        "alpha_router_other_workspace",
        WitnessKind::ToolReceipt,
        "s1",
        0,
    );

    let mut expired_req = AssertRequest::new(
        space,
        target_scope.clone(),
        AtomKind::State {
            subject: "svc:router".to_string(),
            slot: "lease_mode".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("alpha_router_expired_lease".to_string()),
        },
        WitnessKind::ToolReceipt,
    );
    expired_req.anchors = vec![Anchor::LeaseUntilMs { unix_ms: 1_000 }];
    expired_req.now_ms = Some(500);
    store.assert_atom(expired_req).expect("assert expired");

    let mut e0_req = FeedbackNoteRequest::new(
        space,
        "svc:router",
        "hypothesis",
        "alpha_router_quarantined_hypothesis",
    );
    e0_req.target_scope = target_scope.clone();
    e0_req.session_id = "s-hyp".to_string();
    store.record_feedback_note(e0_req).expect("record e0");

    let mut req = RecallRequest::new(space, "alpha_router");
    req.target_scope = target_scope;
    req.limit = 1;
    req.now_ms = Some(10_000);
    req.explain = true;

    let resp = store.recall(&req).expect("recall with explain");
    let exp = resp.explanation.expect("explanation must be populated");

    assert_eq!(exp.selected.len(), 1);
    assert!(!exp.selected[0].matched_channels.is_empty());
    assert!(exp.selected[0].score_milli > 0);

    let reasons: Vec<ExclusionReason> = exp.excluded.iter().map(|e| e.reason).collect();
    assert!(
        reasons.contains(&ExclusionReason::Superseded),
        "expected SUPERSEDED in {reasons:?}"
    );
    assert!(
        reasons.contains(&ExclusionReason::Drifted),
        "expected Drifted in {reasons:?}"
    );
    assert!(
        reasons.contains(&ExclusionReason::Quarantine),
        "expected Quarantine in {reasons:?}"
    );
    assert!(
        reasons.contains(&ExclusionReason::ScopeMismatch),
        "expected ScopeMismatch in {reasons:?}"
    );
    assert!(
        reasons.contains(&ExclusionReason::BudgetTrimmed),
        "expected BudgetTrimmed in {reasons:?}"
    );
}

#[test]
fn workspace_lint_catches_drift_broken_links_frontmatter_and_secrets_with_zero_false_positives() {
    let db_dir = TempDir::new("lint-db");
    let ws_dir = TempDir::new("lint-ws");
    let store = NormaStore::open(StoreConfig::new(&db_dir.path)).expect("open store");
    let space = "lint-space";

    let tracked_file = ws_dir.path.join("config.toml");
    fs::write(&tracked_file, "port = 8080\n").expect("write config");
    let initial_hash = blake3::hash(b"port = 8080\n").to_hex().to_string();

    let mut anchor_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:cfg".to_string(),
            slot: "hash".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("tracked".to_string()),
        },
        WitnessKind::FileHash,
    );
    anchor_req.anchors = vec![
        Anchor::FileDigest {
            path: "config.toml".to_string(),
            blake3_hex: initial_hash,
        },
        Anchor::LeaseUntilMs { unix_ms: 1_000 },
    ];
    anchor_req.now_ms = Some(500);
    store.assert_atom(anchor_req).expect("assert anchored");

    fs::write(
        ws_dir.path.join("index.md"),
        "---\ntitle: \"Clean Index\"\n---\n\nSee [[notes]] and `#local`.\n\n```md\n[[not-a-real-link-in-fence]]\n```\n\nInline `[[not-a-real-link-inline]]` is ignored.\n",
    )
    .expect("write index.md");
    fs::write(
        ws_dir.path.join("notes.md"),
        "---\ntitle: \"Notes\"\n---\n\nBack to [[index]].\n",
    )
    .expect("write notes.md");

    let clean_report = store
        .lint_workspace(&ws_dir.path, Some(space), Some(500))
        .expect("clean lint");
    assert!(
        clean_report.clean,
        "expected clean workspace before mutations, got: {clean_report:?}"
    );

    fs::write(&tracked_file, "port = 9090\n").expect("mutate config");
    let canary = ["ghp", "_", &"z1Y2x3W4v5U6".repeat(3)].concat();
    fs::write(
        ws_dir.path.join("broken.md"),
        format!(
            "---\ntitle: \"First\"\ntitle: \"Duplicate\"\n---\n\nBroken link: [[missing-target]].\nSecret: {canary}\n"
        ),
    )
    .expect("write broken.md");

    let dirty_report = store
        .lint_workspace(&ws_dir.path, Some(space), Some(5_000))
        .expect("dirty lint");
    assert!(!dirty_report.clean);
    assert_eq!(dirty_report.file_anchor_drifts.len(), 1);
    assert_eq!(dirty_report.expired_leases.len(), 1);
    assert_eq!(dirty_report.frontmatter_collisions.len(), 1);
    assert_eq!(dirty_report.frontmatter_collisions[0].key, "title");
    assert_eq!(dirty_report.broken_wikilinks.len(), 1);
    assert_eq!(dirty_report.broken_wikilinks[0].target, "missing-target");
    assert_eq!(dirty_report.secret_pattern_hits.len(), 1);
    let debug = format!("{dirty_report:#?}");
    assert!(debug.contains("total_issues"));
    assert!(!debug.contains("missing-target"));
    assert!(!debug.contains("broken.md"));
    assert!(!debug.contains(ws_dir.path.to_string_lossy().as_ref()));
    let report_json =
        norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(&dirty_report));
    assert!(!report_json.contains(&canary));
}

#[test]
fn feedback_note_records_e0_quarantine_and_requires_cross_session_corroboration() {
    let db_dir = TempDir::new("feedback-note-db");
    let store = NormaStore::open(StoreConfig::new(&db_dir.path)).expect("open store");
    let space = "feedback-space";

    let mut n1 = FeedbackNoteRequest::new(space, "svc:cache", "eviction", "use-lfu");
    n1.session_id = "session-alpha".to_string();
    let r1 = store.record_feedback_note(n1).expect("note 1");
    assert_eq!(r1.atom.tier, EpistemicTier::E0Hypothesis);
    assert_eq!(r1.atom.status, LifecycleState::Quarantine);

    let self_corrob = store.transition_atom(TransitionRequest {
        space_id: space.to_string(),
        atom_id: r1.atom.atom_id.clone(),
        expected_rev: Some(r1.atom.revision),
        action: TransitionAction::Corroborate {
            source_event_seqs: vec![r1.event_seq, r1.event_seq],
        },
        witness_kind: WitnessKind::Corroboration,
        evidence_ref: "self-check".to_string(),
        reason: Some("self corroboration must fail".to_string()),
        actor_harness: "test".to_string(),
        actor_agent: "agent".to_string(),
        session_id: "session-alpha".to_string(),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: None,
    });
    assert!(
        self_corrob.is_err(),
        "same-session corroboration must be rejected"
    );

    let mut n2 = FeedbackNoteRequest::new(space, "svc:cache", "eviction", "use-lfu-confirmed");
    n2.session_id = "session-beta".to_string();
    let r2 = store.record_feedback_note(n2).expect("note 2");
    assert_eq!(r2.atom.tier, EpistemicTier::E0Hypothesis);
    assert_eq!(r2.atom.status, LifecycleState::Quarantine);

    let promoted = store
        .transition_atom(TransitionRequest {
            space_id: space.to_string(),
            atom_id: r1.atom.atom_id.clone(),
            expected_rev: Some(r1.atom.revision),
            action: TransitionAction::Corroborate {
                source_event_seqs: vec![r1.event_seq, r2.event_seq],
            },
            witness_kind: WitnessKind::Corroboration,
            evidence_ref: "independent-session".to_string(),
            reason: Some("corroborated across two independent sessions".to_string()),
            actor_harness: "test".to_string(),
            actor_agent: "agent".to_string(),
            session_id: "session-beta".to_string(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: None,
        })
        .expect("cross-session corroboration must succeed");
    let promoted_atom = promoted.atom.expect("promoted atom");
    assert_eq!(promoted_atom.tier, EpistemicTier::E1Corroborated);
    assert_eq!(promoted_atom.status, LifecycleState::Active);
}

#[test]
fn workspace_lint_empty_or_uninitialized_space_returns_clean_empty_report() {
    let db_dir = TempDir::new("lint-empty-space-db");
    let ws_dir = TempDir::new("lint-empty-space-ws");
    let store = NormaStore::open(StoreConfig::new(&db_dir.path)).expect("open store");

    fs::write(
        ws_dir.path.join("readme.md"),
        "---\ntitle: \"Clean\"\n---\n\nAll links valid.\n",
    )
    .expect("write clean markdown");

    let empty_report = store
        .lint_workspace(&ws_dir.path, Some("empty-space"), None)
        .expect("lint on uninitialized space must return clean empty report");
    assert!(empty_report.clean);
    assert_eq!(empty_report.total_issues, 0);
    assert_eq!(empty_report.space_filter.as_deref(), Some("empty-space"));
    assert_eq!(empty_report.markdown_files_scanned, 1);
    assert!(empty_report.file_anchor_drifts.is_empty());

    // Even after another space is populated, linting an empty space remains clean.
    store
        .assert_atom(AssertRequest::new(
            "other-space",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:other".to_string(),
                slot: "state".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("ready".to_string()),
            },
            WitnessKind::ToolReceipt,
        ))
        .expect("assert other space");

    let still_empty = store
        .lint_workspace(&ws_dir.path, Some("empty-space"), None)
        .expect("lint empty space alongside populated space");
    assert!(still_empty.clean);
    assert_eq!(still_empty.total_issues, 0);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let real_sub = ws_dir.path.join("lint_real_sub");
        fs::create_dir_all(&real_sub).expect("create lint_real_sub");
        let target_file = real_sub.join("cfg.toml");
        fs::write(&target_file, b"lint-abs-sym-v1").expect("write cfg.toml");
        let sym_sub = ws_dir.path.join("lint_sym_sub");
        symlink(&real_sub, &sym_sub).expect("symlink lint_sym_sub");
        let abs_via_sym = sym_sub.join("cfg.toml");
        let digest = blake3::hash(b"lint-abs-sym-v1").to_hex().to_string();

        let mut req = AssertRequest::new(
            "lint-abs-sym",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:abs_sym".to_string(),
                slot: "cfg".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("ok".to_string()),
            },
            WitnessKind::FileHash,
        );
        req.anchors.push(Anchor::FileDigest {
            path: abs_via_sym.to_string_lossy().into_owned(),
            blake3_hex: digest,
        });
        store.assert_atom(req).expect("assert abs sym anchor");

        let rep = store
            .lint_workspace(&ws_dir.path, Some("lint-abs-sym"), None)
            .expect("lint abs sym");
        assert!(!rep.clean);
        assert_eq!(rep.file_anchor_drifts.len(), 1);
        assert!(
            rep.file_anchor_drifts[0].reason.contains("symlink"),
            "expected symlink drift reason, got: {:?}",
            rep.file_anchor_drifts[0]
        );
    }
}
