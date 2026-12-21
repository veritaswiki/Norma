#![forbid(unsafe_code)]

use norma_core::epistemic::EpistemicPosture;
use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, GuardPolarity, ScopeKey, WitnessKind,
};
use norma_store::projection::{
    project_chronological_timeline, project_deduplicated_set_enumeration,
};
use norma_store::recall::derive_epistemic_signal_for_query;
use norma_store::{
    AssertRequest, CompileRequest, DurabilityMode, NormaStore, PutBlobRequest, RecallRequest,
    StoreConfig,
};

fn open_temp_store(name: &str) -> (norma_store::TempDirGuard, NormaStore) {
    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(
        StoreConfig::new(dir.path().join(format!("{name}.db")))
            .with_durability(DurabilityMode::Normal),
    )
    .expect("open store");
    (dir, store)
}

#[test]
fn prefix_transport_preserves_order_budget_and_required_groups() {
    let (_dir, store) = open_temp_store("prefix_transport");
    let space = "policy";
    for i in 0..8 {
        store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::Guard {
                    target: format!("pipeline:{i}"),
                    polarity: GuardPolarity::Require,
                    rule: format!("require_review_before_promoting_revision_{i}"),
                    redirect: None,
                    hard_pin: true,
                },
                WitnessKind::PrincipalDirective,
            ))
            .expect("pin");
    }
    for (slot, value) in [("mode", "manual"), ("mode", "auto"), ("region", "east")] {
        for i in 0..4 {
            store
                .assert_atom(AssertRequest::new(
                    space,
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: format!("svc:{i}"),
                        slot: slot.into(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!("{value}_{i}")),
                    },
                    WitnessKind::ToolReceipt,
                ))
                .expect("state");
        }
        if value == "auto" {
            let mut req = CompileRequest::new(space);
            req.query = "svc:0 svc:1 svc:2 svc:3".into();
            req.budget_tokens = 1000;
            let disputed = store.compile(req).expect("no active state hits");
            assert_eq!(disputed.delta_block.matches("[!CONFLICT slot=").count(), 4);
        }
    }
    for budget in [64, 256, 999, 1000, 1001, 1599, 1600, 1601] {
        for query in [
            "svc:0 svc:1 svc:2 svc:3 region",
            "What mode for svc:0 svc:1 svc:2 svc:3?",
        ] {
            let mut req = CompileRequest::new(space);
            req.query = query.into();
            req.budget_tokens = budget;
            req.prefix_ratio_milli = 400;
            let full = store.compile(req.clone()).expect("full");
            assert!(full.tokens_used <= budget);
            assert_eq!(
                full.tokens_used,
                norma_core::estimate_tokens(&full.full_text)
            );
            assert_eq!(full.delta_block.contains("[!INCOMPLETE]"), budget < 999);
            if budget >= 999 {
                assert_eq!(full.delta_block.matches("[!CONFLICT slot=").count(), 4);
                for i in 0..8 {
                    assert!(
                        full.full_text
                            .contains(&format!("require_review_before_promoting_revision_{i}"))
                    );
                }
                for i in 0..4 {
                    assert!(full.delta_block.contains(&format!("manual_{i}")));
                    assert!(full.delta_block.contains(&format!("auto_{i}")));
                }
            }
            for hash in [
                Some("b3:stale".into()),
                Some(full.prefix_hash.clone()),
                None,
            ] {
                let hit = hash.as_ref() == Some(&full.prefix_hash);
                req.known_prefix_hash = hash;
                let mut out = store.compile(req.clone()).expect("replay");
                assert_eq!(out.prefix_unchanged, hit);
                if hit {
                    assert!(out.prefix_block.is_empty());
                    assert!(!out.full_text.contains("[FROZEN_PREFIX]"));
                    out.prefix_unchanged = false;
                    out.prefix_block.clone_from(&full.prefix_block);
                    if !out.prefix_block.is_empty() {
                        let pos = out.full_text.find('\n').expect("header");
                        out.full_text
                            .insert_str(pos, &format!("\n{}", out.prefix_block));
                    }
                }
                out.frame_id.clone_from(&full.frame_id);
                assert_eq!(out, full, "{query} @ {budget}");
            }
            let public = store.compile_for_service(req).expect("service");
            assert!(!public.full_text.contains("manual_"));
            if budget >= 999 {
                assert_eq!(
                    public.delta_block.matches("ARBITRATION_REQUIRED").count(),
                    4
                );
            }
        }
    }
}

#[test]
fn wave1_typed_partitions_recall_zero_overlap_pref_and_ttl_rules_with_stable_prefix() {
    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let db_path = dir.path().join("wave1_partitions.db");
    let space = "wave1-part";

    let (pref_id, rule_id) = {
        let store =
            NormaStore::open(StoreConfig::new(&db_path).with_durability(DurabilityMode::Normal))
                .expect("open store");

        let pref = store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: "user:maya".to_string(),
                    slot: "diet_preference".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(
                        "strictly pescatarian and allergic to peanuts".to_string(),
                    ),
                },
                WitnessKind::PrincipalDirective,
            ))
            .expect("assert pref");

        let rule = store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::Guard {
                    target: "ttl:classifier".to_string(),
                    polarity: GuardPolarity::Require,
                    rule: "classification schema: map code ZQ7 to category ALPHA_PRIORITY"
                        .to_string(),
                    redirect: None,
                    hard_pin: true,
                },
                WitnessKind::PrincipalDirective,
            ))
            .expect("assert rule");

        for i in 0..40usize {
            store
                .assert_atom(AssertRequest::new(
                    space,
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: format!("log:item_{i:02}"),
                        slot: "note".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!(
                            "unrelated server maintenance record number {i:02}"
                        )),
                    },
                    WitnessKind::Corroboration,
                ))
                .expect("assert distractor");
        }
        store.refresh_snapshot().expect("refresh");

        let mut pref_req = RecallRequest::new(space, "suggest a dinner restaurant for tonight");
        pref_req.limit = 8;
        let pref_hits = store.recall(&pref_req).expect("recall pref delta");
        assert!(
            pref_hits
                .hits
                .iter()
                .any(|h| h.atom.atom_id == pref.atom.atom_id),
            "live delta preference partition must recall zero-overlap dinner query"
        );

        let mut rule_req =
            RecallRequest::new(space, "apply the classification rule schema to this input");
        rule_req.limit = 8;
        let rule_hits = store.recall(&rule_req).expect("recall rule delta");
        assert!(
            rule_hits
                .hits
                .iter()
                .any(|h| h.atom.atom_id == rule.atom.atom_id),
            "live delta rule partition must recall TTL schema query"
        );

        let mut c1 = CompileRequest::new(space);
        c1.query = "suggest a dinner restaurant for tonight".to_string();
        c1.budget_tokens = 1024;
        let r1 = store.compile(c1).expect("compile 1");

        let mut c2 = CompileRequest::new(space);
        c2.query = "apply the classification rule schema to this input".to_string();
        c2.budget_tokens = 1024;
        let r2 = store.compile(c2).expect("compile 2");
        assert_eq!(
            r1.prefix_hash, r2.prefix_hash,
            "frozen prefix hash must stay invariant across queries"
        );
        (pref.atom.atom_id, rule.atom.atom_id)
    };

    let reopened =
        NormaStore::open(StoreConfig::new(&db_path).with_durability(DurabilityMode::Normal))
            .expect("reopen store");

    let mut pref_req = RecallRequest::new(space, "suggest a dinner restaurant for tonight");
    pref_req.limit = 8;
    let pref_hits = reopened.recall(&pref_req).expect("recall pref reopen");
    assert!(
        pref_hits.hits.iter().any(|h| h.atom.atom_id == pref_id),
        "cold reopen preference partition must recall zero-overlap dinner query"
    );

    let mut rule_req =
        RecallRequest::new(space, "apply the classification rule schema to this input");
    rule_req.limit = 8;
    let rule_hits = reopened.recall(&rule_req).expect("recall rule reopen");
    assert!(
        rule_hits.hits.iter().any(|h| h.atom.atom_id == rule_id),
        "cold reopen rule partition must recall TTL schema query"
    );
}

#[test]
fn wave1_alias_normalization_and_full_body_blob_inverted_index() {
    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let db_path = dir.path().join("wave1_blob_alias.db");
    let space = "wave1-blob";

    let (alias_atom_id, blob_atom_id) = {
        let store =
            NormaStore::open(StoreConfig::new(&db_path).with_durability(DurabilityMode::Normal))
                .expect("open store");

        let alias_atom = store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: "Elena Vance".to_string(),
                    slot: "office_city".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal("Zurich research laboratory".to_string()),
                },
                WitnessKind::PrincipalDirective,
            ))
            .expect("assert alias atom");

        let mut deep_body = String::new();
        for i in 0..180usize {
            deep_body.push_str(&format!(
                "section_{i:03} routine telemetry log entry without target keyword; "
            ));
        }
        deep_body.push_str("deep_needle_quantum_hyperion_99417 confirmed in appendix.");

        let blob = store
            .put_blob(PutBlobRequest {
                space_id: space.to_string(),
                kind: BlobKind::TextUtf8,
                hint: "long appendix log".to_string(),
                data: deep_body.into_bytes(),
                actor_harness: "test".to_string(),
                actor_agent: "wave1".to_string(),
                session_id: "sess-blob".to_string(),
                now_ms: None,
            })
            .expect("put blob");

        let mut blob_req = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "doc:appendix".to_string(),
                slot: "summary".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(
                    "compact inline summary referencing offloaded log".to_string(),
                ),
            },
            WitnessKind::ToolReceipt,
        );
        blob_req.deref_blobs = vec![blob.blob_id];
        let blob_atom = store.assert_atom(blob_req).expect("assert blob atom");
        store.refresh_snapshot().expect("refresh");

        let mut alias_q = RecallRequest::new(space, "Dr. Elena Vance, PhD");
        alias_q.limit = 5;
        let alias_hits = store.recall(&alias_q).expect("alias recall");
        assert!(
            alias_hits
                .hits
                .iter()
                .any(|h| h.atom.atom_id == alias_atom.atom.atom_id),
            "canonical alias normalization must resolve titled entity query"
        );

        let mut blob_q = RecallRequest::new(space, "deep_needle_quantum_hyperion_99417");
        blob_q.limit = 5;
        let blob_hits = store.recall(&blob_q).expect("blob recall delta");
        assert!(
            blob_hits
                .hits
                .iter()
                .any(|h| h.atom.atom_id == blob_atom.atom.atom_id),
            "live delta full-body @blob inverted index must recall deep token"
        );

        (alias_atom.atom.atom_id, blob_atom.atom.atom_id)
    };

    let reopened =
        NormaStore::open(StoreConfig::new(&db_path).with_durability(DurabilityMode::Normal))
            .expect("reopen store");
    let mut blob_q = RecallRequest::new(space, "deep_needle_quantum_hyperion_99417");
    blob_q.limit = 5;
    let blob_hits = reopened.recall(&blob_q).expect("blob recall cold reopen");
    assert!(
        blob_hits
            .hits
            .iter()
            .any(|h| h.atom.atom_id == blob_atom_id),
        "cold reopen full-body @blob inverted index must recall deep token"
    );
    let mut alias_q = RecallRequest::new(space, "Dr. Elena Vance, PhD");
    alias_q.limit = 5;
    let alias_hits = reopened.recall(&alias_q).expect("alias recall cold reopen");
    assert!(
        alias_hits
            .hits
            .iter()
            .any(|h| h.atom.atom_id == alias_atom_id)
    );
}

#[test]
fn wave1_strict_single_vs_set_cardinality_cpu_offloading_and_epistemic_signals() {
    let (_dir, store) = open_temp_store("wave1_card_offload");
    let space = "wave1-card";

    let old_city = store
        .assert_atom(AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:sam".to_string(),
                slot: "residence".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("Seattle".to_string()),
            },
            WitnessKind::ToolReceipt,
        ))
        .expect("old city");
    let new_city = store
        .assert_atom(AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:sam".to_string(),
                slot: "residence".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("Boston".to_string()),
            },
            WitnessKind::PrincipalDirective,
        ))
        .expect("new city");
    assert_ne!(old_city.atom.atom_id, new_city.atom.atom_id);

    let items = [
        ("2026-03-15", "bought telescope optics tripod"),
        ("2026-01-05", "bought espresso grinder burr"),
        ("2026-02-10", "bought mechanical keyboard switches"),
        ("2026-04-20", "bought acoustic guitar capo"),
        ("2026-05-01", "bought ceramic pour-over kettle"),
    ];
    let mut set_atoms = Vec::new();
    for (date, desc) in items {
        let req = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:sam".to_string(),
                slot: "purchases".to_string(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(format!("{desc} on {date}")),
            },
            WitnessKind::PrincipalDirective,
        );
        let res = store.assert_atom(req).expect("assert set item");
        set_atoms.push(res.atom);
    }
    store.refresh_snapshot().expect("refresh");

    let mut cr_req = RecallRequest::new(space, "user:sam residence");
    cr_req.limit = 5;
    let cr_hits = store.recall(&cr_req).expect("recall single");
    assert!(
        cr_hits
            .hits
            .iter()
            .any(|h| h.atom.atom_id == new_city.atom.atom_id)
    );
    assert!(
        !cr_hits
            .hits
            .iter()
            .any(|h| h.atom.atom_id == old_city.atom.atom_id)
    );

    let mut set_req = CompileRequest::new(space);
    set_req.query = "how many purchases did user:sam buy".to_string();
    set_req.budget_tokens = 1500;
    let set_compiled = store.compile(set_req).expect("compile set");
    let retained_set_count = set_atoms
        .iter()
        .filter(|a| set_compiled.full_text.contains(a.short_id()))
        .count();
    assert!(
        retained_set_count >= 4,
        "additive Set cardinality must retain multi-session items without 2-item cap; got {retained_set_count}"
    );

    let timeline = project_chronological_timeline(&set_atoms, Some("2026-03-01"));
    assert_eq!(timeline.entries.len(), 5);
    assert_eq!(timeline.entries[0].iso_date, "2026-01-05");
    assert_eq!(timeline.entries[0].offset_days_from_anchor, Some(-55));
    assert_eq!(timeline.entries[4].iso_date, "2026-05-01");
    assert_eq!(timeline.entries[4].offset_days_from_anchor, Some(61));
    assert!(timeline.rendered.contains("[TIMELINE]"));
    assert!(
        timeline
            .rendered
            .contains("[1] 2026-01-05 (+0d from start, +0d from prev)")
    );

    let mut dup_atoms = set_atoms.clone();
    dup_atoms.push(set_atoms[0].clone());
    let enum_res = project_deduplicated_set_enumeration(&dup_atoms);
    assert_eq!(enum_res.total_matched, 5);
    assert!(
        enum_res
            .rendered
            .contains("SET_ENUMERATION total_matched=5")
    );
    assert!(enum_res.rendered.contains("[1]"));
    assert!(enum_res.rendered.contains("[5]"));

    let refs: Vec<&norma_core::Atom> = set_atoms.iter().collect();
    let sig_active = derive_epistemic_signal_for_query("where does sam live", &refs);
    assert_eq!(sig_active.posture, EpistemicPosture::StrictActive);
    assert!(!sig_active.abstention_recommended);

    let sig_empty = derive_epistemic_signal_for_query("where does sam live", &[]);
    assert!(sig_empty.abstention_recommended);
}

#[test]
fn nmg1_session_subject_turn_neighbors_and_no_spurious_enum_hint() {
    let (_dir, store) = open_temp_store("nmg1_session_neighbors");
    let space = "sp_nmg1_sess";

    let mut items = Vec::new();
    let mut u_req = norma_store::bulk::BulkAtomInput::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:d15:user".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-05-14 | d15 | user] Will there be some kind of interview required for the fellowship?".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    u_req.session_id = "d15".into();
    items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(u_req)));

    let mut a_req = norma_store::bulk::BulkAtomInput::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:d15:assistant".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-05-14 | d15 | assistant] No, this is not necessary.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    a_req.session_id = "d15".into();
    items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(a_req)));

    for i in 0..16usize {
        let sess = format!("s_extra_{i:02}");
        let mut d_req = norma_store::bulk::BulkAtomInput::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:{sess}:user"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-06-{:02} | {sess} | user] I enjoyed hobby_{i:02} and learned a new skill.",
                    (i % 28) + 1
                )),
            },
            WitnessKind::ToolReceipt,
        );
        d_req.session_id = sess;
        items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(d_req)));
    }
    store.ingest_batch(items).expect("ingest session turns");

    let mut r_req = RecallRequest::new(space, "Did the fellowship require an interview?");
    r_req.limit = 6;
    let r_res = store.recall(&r_req).expect("recall interview");
    assert!(
        r_res
            .hits
            .iter()
            .any(|h| format!("{:?}", h.atom.kind).contains("No, this is not necessary.")),
        "SingleFact must expand session: turn neighbors to retrieve assistant answer"
    );

    let mut enum_req = CompileRequest::new(space);
    enum_req.query = "How many hobbies did I mention across all my sessions?".into();
    enum_req.budget_tokens = 1_200;
    let enum_res = store.compile(enum_req).expect("compile enum");
    assert!(
        !enum_res.delta_block.contains("[ENUM_DEDUP_HINT]"),
        "conversational count query must not inject spurious [ENUM_DEDUP_HINT]:\n{}",
        enum_res.delta_block
    );
}

#[test]
fn nmg1_question_date_temporal_anchoring_and_recall_limit_floor() {
    let (dir, store) = open_temp_store("nmg1_qdate");
    let space = "sp_nmg1_date";

    let mut items = Vec::new();
    let mut old_item = norma_store::bulk::BulkAtomInput::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:s1:user".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-03-25 | s1 | user] I bought a vintage Leica rangefinder camera at the market."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    old_item.session_id = "s1".into();
    items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(old_item)));

    let mut rel_item = norma_store::bulk::BulkAtomInput::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:s2:user".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-05-20 | s2 | user] I bought a carbon fiber tripod yesterday afternoon."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    rel_item.session_id = "s2".into();
    items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(rel_item)));

    for i in 0..24usize {
        let sess = format!("pad_{i:02}");
        let mut p_item = norma_store::bulk::BulkAtomInput::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:{sess}:user"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-01-{:02} | {sess} | user] Note {i:02}: I bought standard studio notebook item_{i:02}.",
                    (i % 28) + 1
                )),
            },
            WitnessKind::ToolReceipt,
        );
        p_item.session_id = sess;
        items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(p_item)));
    }
    store.ingest_batch(items).expect("ingest dated turns");
    drop(store);

    let reopened =
        NormaStore::open(StoreConfig::new(dir.path().join("nmg1_qdate.db"))).expect("reopen");

    let mut qd_req = RecallRequest::new(space, "What did I buy two months ago?");
    qd_req.question_date = Some("2023-05-25".into());
    qd_req.limit = 3;
    let qd_res = reopened.recall(&qd_req).expect("recall two months ago");
    assert!(
        qd_res
            .hits
            .first()
            .is_some_and(|h| h.clause.contains("vintage Leica")),
        "question_date resolution must rank 2023-03-25 hit first: {:?}",
        qd_res.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );

    let mut idx_req = RecallRequest::new(space, "What did I buy on 2023-05-19?");
    idx_req.limit = 3;
    let idx_res = reopened.recall(&idx_req).expect("recall inline date");
    assert!(
        idx_res
            .hits
            .first()
            .is_some_and(|h| h.clause.contains("carbon fiber tripod")),
        "index-time inline temporal anchoring must resolve 'yesterday' from 2023-05-20 to 2023-05-19"
    );

    let mut c1 = CompileRequest::new(space);
    c1.query = "List all items I bought".into();
    c1.budget_tokens = 1_200;
    let r1 = reopened.compile(c1).expect("compile 1");

    let mut c2 = CompileRequest::new(space);
    c2.query = "What studio notebook items did I buy?".into();
    c2.budget_tokens = 1_200;
    c2.known_prefix_hash = Some(r1.prefix_hash);
    c2.question_date = Some("2023-05-25".into());
    let r2 = reopened.compile(c2).expect("compile 2");
    assert!(
        r2.delta_exposed.len() > 12,
        "post-short-circuit recall_limit floor must allow >12 candidates, got {}",
        r2.delta_exposed.len()
    );
}

#[test]
fn nmg1_idf_concept_expansion_rare_entity_boost_and_multihop_csr_bridge() {
    let (dir, store) = open_temp_store("nmg1_ir");
    let space = "sp_nmg1_ir";

    let turns = [
        (
            "s1",
            "Brittany occupies a peninsula in northwestern France.",
        ),
        (
            "s2",
            "A country located along this strait has a large container terminal.",
        ),
        (
            "s3",
            "This country is located on an inland plateau near the main railway.",
        ),
        (
            "s4",
            "Mira's crew went camping below the glaciers, hiking each morning to measure the snowpack.",
        ),
        (
            "s5",
            "The crew booked an indoor climbing gym for their training trip.",
        ),
        (
            "s6",
            "During the trip the crew visited a railway museum and a glass factory.",
        ),
        (
            "s7",
            "A ferry delay disrupted the crew trip to the dry dock.",
        ),
        (
            "s8",
            "Six years ago Nera moved away from her home country to train as a pilot.",
        ),
        (
            "s9",
            "Nera keeps a map of Chile, her home country, in the cockpit.",
        ),
    ];
    let items: Vec<norma_store::bulk::BulkIngestItem> = turns
        .iter()
        .map(|(sess, text)| {
            let mut b = norma_store::bulk::BulkAtomInput::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("session:{sess}:user"),
                    slot: "content".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal((*text).into()),
                },
                WitnessKind::ToolReceipt,
            );
            b.session_id = (*sess).into();
            norma_store::bulk::BulkIngestItem::Atom(Box::new(b))
        })
        .collect();
    store.ingest_batch(items).expect("ingest ir");
    drop(store);

    let reopened =
        NormaStore::open(StoreConfig::new(dir.path().join("nmg1_ir.db"))).expect("reopen ir");

    let mut ar_req = RecallRequest::new(space, "In what country is Brittany located?");
    ar_req.limit = 3;
    let ar_res = reopened.recall(&ar_req).expect("recall ar");
    assert!(
        ar_res
            .hits
            .first()
            .is_some_and(|h| h.clause.contains("Brittany")),
        "rare proper-noun anchor must outrank generic 'country'/'located' distractors: {:?}",
        ar_res.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );

    let mut od_req = RecallRequest::new(
        space,
        "What outdoor trip did Mira's crew take for field research?",
    );
    od_req.limit = 4;
    let od_res = reopened.recall(&od_req).expect("recall open-domain");
    assert!(
        od_res
            .hits
            .iter()
            .take(2)
            .any(|h| h.clause.contains("glaciers") || h.clause.contains("camping")),
        "IDF specificity concept expansion must surface camping/hiking/glaciers despite 'trip'+'crew' overlap: {:?}",
        od_res.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );

    let mut mh_req = RecallRequest::new(
        space,
        "Where did Nera move from 6 years ago to train as a pilot?",
    );
    mh_req.limit = 5;
    let mh_res = reopened.recall(&mh_req).expect("recall multi-hop");
    assert!(
        mh_res.hits.iter().any(|h| h.clause.contains("Chile")),
        "2-hop CSR bridge over low-DF noun phrase 'home country' must pull Chile turn: {:?}",
        mh_res.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );
}

#[test]
fn nmg1_temporal_anchor_boost_does_not_flood_unrelated_same_month_chats() {
    let (_dir, store) = open_temp_store("nmg1_march_noise");
    let space = "sp_nmg1_march";

    let mut items = Vec::new();
    for i in 0..16usize {
        let sess = format!("march_noise_{i:02}");
        let mut b = norma_store::bulk::BulkAtomInput::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:{sess}:user"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-03-{:02} | {sess} | user] Let's discuss gender pay gap policy and non-conforming workplace trends #{i:02}.",
                    (i % 25) + 1
                )),
            },
            WitnessKind::ToolReceipt,
        );
        b.session_id = sess;
        items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(b)));
    }

    let targets = [
        (
            "m_doc_1",
            "2023-03-04",
            "I attended an optics inspection to check the primary lens.",
        ),
        (
            "m_doc_2",
            "2023-03-19",
            "The second optics inspection covered the alignment of the mirror array.",
        ),
        (
            "f_doc_1",
            "2023-02-11",
            "I went to an optics inspection in February to measure focal length.",
        ),
    ];
    for (sess, date, text) in targets {
        let mut b = norma_store::bulk::BulkAtomInput::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:{sess}:user"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("[{date} | {sess} | user] {text}")),
            },
            WitnessKind::ToolReceipt,
        );
        b.session_id = sess.into();
        items.push(norma_store::bulk::BulkIngestItem::Atom(Box::new(b)));
    }
    store.ingest_batch(items).expect("ingest march corpus");

    let mut req = RecallRequest::new(space, "How many optics inspections did I attend in March?");
    req.question_date = Some("2023-03-27".into());
    req.limit = 4;
    let res = store.recall(&req).expect("recall march inspections");
    let top2_clauses: Vec<&str> = res.hits.iter().take(2).map(|h| h.clause.as_str()).collect();
    assert!(
        top2_clauses
            .iter()
            .all(|c| c.contains("2023-03-") && c.contains("optics")),
        "top 2 hits must be March optics inspections, not unrelated March chats or February: {top2_clauses:?}"
    );
}
