use norma_core::{
    Anchor, AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind, estimate_tokens,
};

use crate::bulk::{BulkAtomInput, BulkBlobInput, BulkIngestItem};
use crate::{
    AssertRequest, CompileRequest, NormaStore, PutBlobRequest, RecallRequest, StoreConfig,
};

fn open_test_store(tag: &str) -> (NormaStore, crate::TempDirGuard) {
    let dir = crate::TempDirGuard::new(&format!("norma-w3b-{tag}")).expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    (store, dir)
}

#[test]
fn w3b_long_doc_summary_uses_full_blob_synopsis_and_bypasses_bm25_clutter() {
    let (store, _dir) = open_test_store("lru");
    let mut doc = String::new();
    for ch in 1..=12usize {
        doc.push_str(&format!(
            "# Chapter {ch}: Expedition Stage {ch}\n\
             Commander Elena Rostova guided Crew {ch} across Ridge {ch} carrying Telemetry Unit {ch}. \
             They discovered an ancient crystalline archive documenting orbital beacon calibration {ch}.\n\n"
        ));
    }
    let blob_item = BulkIngestItem::DocumentWithAtoms {
        blob: BulkBlobInput {
            space_id: "sp_lru".into(),
            kind: BlobKind::TextUtf8,
            hint: "chronicle.md".into(),
            data: doc.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "w3b".into(),
            session_id: "s0".into(),
            now_ms: Some(1_700_000_000_000),
            pre_redact_hits: 0,
        },
        atoms: vec![BulkAtomInput::new(
            "sp_lru",
            ScopeKey::global(),
            AtomKind::State {
                subject: "doc:chronicle".into(),
                slot: "ref".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("Expedition chronicle pointer".into()),
            },
            WitnessKind::ToolReceipt,
        )],
    };
    let noise = BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
        "sp_lru",
        ScopeKey::global(),
        AtomKind::State {
            subject: "meta:noise".into(),
            slot: "note".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "Write a summary of this book story noise distractor item.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    )));
    store
        .ingest_batch(vec![blob_item, noise])
        .expect("ingest lru");

    let mut req = CompileRequest::new("sp_lru");
    req.query = "Write a summary of this book story".into();
    req.budget_tokens = 1_024;
    let r1 = store.compile(req.clone()).expect("compile summary 1");
    assert!(
        r1.delta_block.starts_with("[SCOPED_DELTA]\n[SYNOPSIS"),
        "expected synopsis as primary delta content: {}",
        r1.delta_block
    );
    assert!(
        r1.delta_block.contains("Elena Rostova"),
        "expected blob content entity in synopsis: {}",
        r1.delta_block
    );
    assert!(
        !r1.delta_block.contains("meta:noise.note =") && r1.delta_exposed.is_empty(),
        "BM25 meta-word clutter must be bypassed: {}",
        r1.delta_block
    );
    assert!(r1.tokens_used <= 1_024);

    req.known_prefix_hash = Some(r1.prefix_hash.clone());
    let r2 = store.compile(req).expect("compile summary 2");
    assert!(r2.prefix_unchanged);
    assert_eq!(r1.delta_block, r2.delta_block);
}

#[test]
fn w3b_fallback_prefix_cap_snippet_packing_and_session_diversity() {
    let (store, _dir) = open_test_store("div");
    let filler = "We discussed weather forecasts, routine commuting logistics, grocery errands, and general weekly scheduling updates across multiple afternoon calls. ".repeat(3);
    let hobbies = [
        "archery",
        "pottery",
        "kayaking",
        "calligraphy",
        "gardening",
        "origami",
    ];
    let mut items = Vec::new();
    for (idx, hobby) in hobbies.iter().enumerate() {
        let sess = format!("session_{}", idx + 1);
        let mut user_inp = BulkAtomInput::new(
            "sp_div",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("turn:{sess}:0"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-06-0{} | {sess} | user] My favorite hobby this month is {hobby}. {filler}",
                    idx + 1
                )),
            },
            WitnessKind::ToolReceipt,
        );
        user_inp.session_id = sess.clone();
        items.push(BulkIngestItem::Atom(Box::new(user_inp)));

        for a_idx in 1..=2usize {
            let mut asst_inp = BulkAtomInput::new(
                "sp_div",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("turn:{sess}:{a_idx}"),
                    slot: "content".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!(
                        "[2023-06-0{} | {sess} | assistant] Practicing {hobby} at studio #{a_idx} in district {} is a rewarding hobby to explore. {filler}",
                        idx + 1,
                        idx * 10 + a_idx
                    )),
                },
                WitnessKind::ToolReceipt,
            );
            asst_inp.session_id = sess.clone();
            items.push(BulkIngestItem::Atom(Box::new(asst_inp)));
        }
    }
    store.ingest_batch(items).expect("ingest sessions");

    let mut req = CompileRequest::new("sp_div");
    req.query = "How many hobbies did I mention across all my sessions?".into();
    req.budget_tokens = 1_024;
    let r1 = store.compile(req.clone()).expect("compile multi-session");
    assert!(!r1.prefix_block.is_empty());
    assert!(
        estimate_tokens(&r1.prefix_block) <= 120,
        "fallback prefix must stay <= 120 tokens, got {}",
        estimate_tokens(&r1.prefix_block)
    );
    assert!(
        r1.delta_exposed.len() >= 8,
        "expected >= 8 compacted hits in delta, got {}",
        r1.delta_exposed.len()
    );
    let found_hobbies = hobbies
        .iter()
        .filter(|h| r1.delta_block.contains(**h))
        .count();
    assert!(
        found_hobbies >= 5,
        "expected cross-session diversity to surface >= 5 hobbies, found {found_hobbies} in:\n{}",
        r1.delta_block
    );

    req.known_prefix_hash = Some(r1.prefix_hash.clone());
    let r2 = store.compile(req).expect("compile second query");
    assert!(r2.prefix_unchanged);
}

#[test]
fn w3b_deep_300kb_blob_full_body_and_lossless_tile_compile() {
    let (store, _dir) = open_test_store("blob300k");
    let mut big = String::with_capacity(310_000);
    for i in 0..4_500usize {
        big.push_str(&format!(
            "Paragraph {i:04}: routine archival ledger record without target phrase.\n"
        ));
    }
    big.push_str(
        "Appendix Omega: The sealed vault passcode is quantum_falcon_7731_vault stored in Zurich.\n",
    );
    assert!(big.len() > 280_000);

    let blob = store
        .put_blob(PutBlobRequest {
            space_id: "sp_ar".into(),
            kind: BlobKind::TextUtf8,
            hint: "huge archive".into(),
            data: big.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "w3b".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_000),
        })
        .expect("put 300kb blob");

    let mut areq = AssertRequest::new(
        "sp_ar",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:archive".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Long archival reference".into()),
        },
        WitnessKind::ToolReceipt,
    );
    areq.deref_blobs = vec![blob.blob_id];
    store.assert_atom(areq).expect("assert pointer");

    let mut rreq = RecallRequest::new("sp_ar", "quantum_falcon_7731_vault");
    rreq.limit = 5;
    let rres = store.recall(&rreq).expect("recall deep blob");
    assert!(
        !rres.hits.is_empty(),
        "300KB deep blob token must be recalled"
    );

    let mut creq = CompileRequest::new("sp_ar");
    creq.query = "What is the sealed vault passcode quantum_falcon_7731_vault?".into();
    creq.budget_tokens = 1_024;
    let cres = store.compile(creq).expect("compile deep blob");
    assert!(
        cres.delta_block.contains("quantum_falcon_7731_vault"),
        "expected matched lossless blob tile excerpt in delta: {}",
        cres.delta_block
    );
}

#[test]
fn w3b_temporal_safety_and_causal_active_fact_injection() {
    let (store, _dir) = open_test_store("tier0");

    let mut t_req = AssertRequest::new(
        "sp_t0",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:s1:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "We went hiking near Emerald Lake last weekend and saw eagles.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    t_req.anchors = vec![Anchor::ProbeHash {
        probe_key: "conv_2023-05-10".into(),
        expected_blake3_hex: "0".repeat(64),
    }];
    store.assert_atom(t_req).expect("assert temporal turn");

    let mut t_compile = CompileRequest::new("sp_t0");
    t_compile.query = "When did we go hiking near Emerald Lake?".into();
    t_compile.budget_tokens = 1_024;
    let t_res = store.compile(t_compile).expect("compile temporal");
    assert!(
        t_res.tier0_direct_answer.is_none(),
        "fuzzy 'last weekend' must not short-circuit tier0: {:?}",
        t_res.tier0_direct_answer
    );
    assert!(
        t_res.delta_block.contains("[RESOLVED_DATE:"),
        "expected inline resolved date annotation: {}",
        t_res.delta_block
    );

    let cr_old = AssertRequest::new(
        "sp_cr",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:s1:1".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Alice lives in Oldtown.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    store.assert_atom(cr_old).expect("assert old fact");
    let cr_new = AssertRequest::new(
        "sp_cr",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:s2:1".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Alice now lives in Newhaven.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    store.assert_atom(cr_new).expect("assert new fact");

    let mut cr_compile = CompileRequest::new("sp_cr");
    cr_compile.query = "Where does Alice live now?".into();
    cr_compile.budget_tokens = 1_024;
    let cr_res = store.compile(cr_compile).expect("compile cr");
    assert!(
        cr_res.delta_block.contains("[ACTIVE_FACT]")
            && cr_res.delta_block.contains("Newhaven")
            && !cr_res
                .delta_block
                .contains("[ACTIVE_FACT] Alice :: location = Oldtown"),
        "expected latest-active triple without stale superseded fact: {}",
        cr_res.delta_block
    );
}
