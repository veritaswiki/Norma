use norma_core::{Anchor, AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};

use crate::bulk::{BulkAtomInput, BulkIngestItem};
use crate::{AssertRequest, CompileRequest, NormaStore, RecallRequest, StoreConfig};

fn open_m4_store(tag: &str) -> (NormaStore, crate::TempDirGuard) {
    let dir = crate::TempDirGuard::new(&format!("norma-m4-{tag}")).expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    (store, dir)
}

#[test]
fn g26_4_prefix_block_is_query_invariant_across_queries_and_budget_jitter() {
    let (store, _dir) = open_m4_store("prefix_inv");
    let mut items = Vec::new();
    for i in 0..3 {
        let mut guard = BulkAtomInput::new(
            "sp_pinv",
            ScopeKey::global(),
            AtomKind::Guard {
                target: format!("inv:rule_{i}"),
                polarity: norma_core::GuardPolarity::Forbid,
                rule: format!("never_break_invariant_number_{i}_during_execution"),
                redirect: Some(format!("use_safe_path_{i}")),
                hard_pin: false,
            },
            WitnessKind::ToolReceipt,
        );
        guard.session_id = "s0".into();
        items.push(BulkIngestItem::Atom(Box::new(guard)));
    }
    for i in 0..6 {
        let mut turn = BulkAtomInput::new(
            "sp_pinv",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("turn:s{i}:0"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2024-01-0{} | s{i} | user] Observation {i} about telemetry and robotics.",
                    i + 1
                )),
            },
            WitnessKind::ToolReceipt,
        );
        turn.session_id = format!("s{i}");
        items.push(BulkIngestItem::Atom(Box::new(turn)));
    }
    store.ingest_batch(items).expect("ingest prefix inv");

    let mut req1 = CompileRequest::new("sp_pinv");
    req1.query = "What robotics observation did I share?".into();
    req1.budget_tokens = 920;
    req1.prefix_ratio_milli = 350;
    let r1 = store.compile(req1).expect("compile r1");
    assert!(!r1.prefix_block.is_empty());

    let mut req2 = CompileRequest::new("sp_pinv");
    req2.query =
        "Write a much longer multi-clause natural language question about telemetry calibration in earlier sessions?"
            .into();
    req2.budget_tokens = 780;
    req2.prefix_ratio_milli = 350;
    req2.prev_frame_id = Some(r1.frame_id.clone());
    let r2 = store.compile(req2).expect("compile r2");
    assert_eq!(r1.prefix_block, r2.prefix_block);
    assert_eq!(r1.prefix_hash, r2.prefix_hash);

    let mut req3 = CompileRequest::new("sp_pinv");
    req3.query = "List all telemetry items".into();
    req3.budget_tokens = 840;
    req3.prefix_ratio_milli = 350;
    req3.prev_frame_id = Some(r2.frame_id.clone());
    req3.known_prefix_hash = Some(r2.prefix_hash.clone());
    let r3 = store.compile(req3).expect("compile r3");
    assert!(r3.prefix_unchanged);
    assert!(r3.prefix_block.is_empty());
    assert_eq!(r3.prefix_hash, r1.prefix_hash);
}

#[test]
fn decile_synopsis_covers_all_10_deciles_and_verbatim_anonymized_entities() {
    let (store, _dir) = open_m4_store("deciles");
    let mut items = Vec::new();
    let decile_entities = [
        "Zorath Vex",
        "Kaelen Mirth",
        "Vespera Thorne",
        "Dorian Quade",
        "Lyra Solis",
        "Caspian Vale",
        "Isolde Fen",
        "Bramwell Dusk",
        "Seraphina Orlov",
        "Theron Ashford",
    ];
    for (d, ent) in decile_entities.iter().enumerate() {
        let mut inp = BulkAtomInput::new(
            "sp_dec",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("doc:ch_{d:02}"),
                slot: "turn".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "In stage {d}, Zorath Vex and {ent} discovered the orbital archive shard_{d} and departed for Sector_{d}. {}",
                    "The expedition crew documented navigational bearings and mechanical repairs across the ridge. ".repeat(4)
                )),
            },
            WitnessKind::ToolReceipt,
        );
        inp.session_id = format!("s{d:02}");
        items.push(BulkIngestItem::Atom(Box::new(inp)));
    }
    store.ingest_batch(items).expect("ingest deciles");

    let mut req = CompileRequest::new("sp_dec");
    req.query =
        "Write an overview of the main characters and plot points in chronological order.".into();
    req.budget_tokens = 1_100;
    let res = store.compile(req).expect("compile decile synopsis");
    assert!(
        res.delta_block.contains("[KEY_ENTITIES]:"),
        "expected [KEY_ENTITIES]: in {}",
        res.delta_block
    );
    assert!(
        res.delta_block.contains("Zorath Vex"),
        "expected verbatim perturbed entity in {}",
        res.delta_block
    );
    assert!(
        res.delta_block.contains("[1/10] ") && res.delta_block.contains("[10/10] "),
        "expected full 10-decile coverage in:\n{}",
        res.delta_block
    );
}

#[test]
fn two_hop_bridge_expansion_connects_orthogonal_sessions() {
    let (store, _dir) = open_m4_store("bridge");
    let mut s1 = BulkAtomInput::new(
        "sp_br",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_1:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-02-01 | sess_1 | user] Nera moved from her home country six years ago for flight training."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    s1.session_id = "sess_1".into();

    let mut s2 = BulkAtomInput::new(
        "sp_br",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_2:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-03-14 | sess_2 | user] In my home country of Chile, gliders cross the Andes every spring."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    s2.session_id = "sess_2".into();

    let mut s3 = BulkAtomInput::new(
        "sp_br",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_3:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-04-02 | sess_3 | user] We talked about afternoon coffee and rainy weather."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    s3.session_id = "sess_3".into();

    store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(s1)),
            BulkIngestItem::Atom(Box::new(s2)),
            BulkIngestItem::Atom(Box::new(s3)),
        ])
        .expect("ingest bridge");

    let mut rreq = RecallRequest::new(
        "sp_br",
        "Where did Nera move from 6 years ago to train as a pilot?",
    );
    rreq.limit = 5;
    let rres = store.recall(&rreq).expect("recall bridge");
    assert!(
        rres.hits.iter().any(|h| h.clause.contains("Chile")),
        "expected 2-hop bridge via 'home country' to surface Chile: {:?}",
        rres.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );
}

#[test]
fn sibling_tile_context_propagation_surfaces_detail_tile_with_lead_header() {
    let (store, _dir) = open_m4_store("tiles");
    let mut t0 = BulkAtomInput::new(
        "sp_tile",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_t:1".into(),
            slot: "content_t000".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-06-15 | sess_t | assistant] Orbital Salvage Trial simulation brief: navigation bay and docking puzzle."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    t0.session_id = "sess_t".into();

    let mut t1 = BulkAtomInput::new(
        "sp_tile",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_t:1".into(),
            slot: "content_t001".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "Bay 2 holds a damaged solar array and three manual override switches.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    t1.session_id = "sess_t".into();

    let mut t2 = BulkAtomInput::new(
        "sp_tile",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_t:1".into(),
            slot: "content_t002".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "Reactor bay: the crew will encounter 7 drones guarding the magnetic coupler."
                    .into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    t2.session_id = "sess_t".into();

    store
        .ingest_batch(vec![
            BulkIngestItem::Atom(Box::new(t0)),
            BulkIngestItem::Atom(Box::new(t1)),
            BulkIngestItem::Atom(Box::new(t2)),
        ])
        .expect("ingest tiles");

    let mut creq = CompileRequest::new("sp_tile");
    creq.query =
        "In the Orbital Salvage Trial simulation, how many drones will the crew encounter?".into();
    creq.budget_tokens = 900;
    let cres = store.compile(creq).expect("compile sibling tile");
    assert!(
        cres.delta_block.contains("7 drones"),
        "expected detail sibling tile _t002 in delta:\n{}",
        cres.delta_block
    );
    assert!(
        cres.delta_block.contains("Orbital Salvage Trial"),
        "expected _t000 lead header prepended onto _t002:\n{}",
        cres.delta_block
    );
}

#[test]
fn inline_temporal_disambiguation_and_few_shot_wrapper_strip_in_compile() {
    let (store, _dir) = open_m4_store("temp_wrap");
    let mut t_req = AssertRequest::new(
        "sp_tw",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:s1:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "I met Dr. Lee at the clinic last week to check my knee.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    t_req.anchors = vec![Anchor::ProbeHash {
        probe_key: "conv_2023-01-23".into(),
        expected_blake3_hex: "0".repeat(64),
    }];
    store.assert_atom(t_req).expect("assert temporal");

    let mut creq = CompileRequest::new("sp_tw");
    creq.query =
        "For example:\nFakePerson visited Mars.\nQuestion: What did FakePerson do?\nOutput: A. Fly\n\nQuestion: When did I see the doctor at the clinic?"
            .into();
    creq.budget_tokens = 900;
    creq.question_date = Some("2023-01-23".into());
    let cres = store.compile(creq).expect("compile temp");
    assert!(
        cres.delta_block
            .contains("[date:2023-01-16 (mid-Jan 2023)]"),
        "expected inline month-part cue in delta:\n{}",
        cres.delta_block
    );
}

#[test]
fn nlx1_bm25f_four_dod_cases_in_compile() {
    if norma_lexicon::default_lexicon().is_none() {
        return;
    }
    let (store, _dir) = open_m4_store("nlx1_dod");
    let turns = [
        (
            "s1:0",
            "Kelpo festival stew: the kitchen serves Chicken with saffron, then adds shredded Chicken at the table.",
        ),
        ("s1:1", "Kelpo festival tents are on the south lawn."),
        ("s2:0", "Orin: Any fave workshops this year?"),
        (
            "s2:1",
            "Orin: Contemporary dance gets my vote for the closing gala.",
        ),
        (
            "s2:2",
            "Orin: Our dance troupe rehearses on the loading dock at noon.",
        ),
        (
            "s3:0",
            "Riva catalogued the telescope Polaris in the museum records.",
        ),
        (
            "s3:1",
            "Riva: I bought it from a retired astronomer in Lyon.",
        ),
        (
            "s4:0",
            "The archive exhibit lists cockroaches and carpet mites as triggers of wheezing in sealed rooms.",
        ),
    ];
    for (slot, text) in turns {
        let req = AssertRequest::new(
            "sp_nlx",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:{slot}"),
                slot: slot.into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(text.into()),
            },
            WitnessKind::ToolReceipt,
        );
        store.assert_atom(req).expect("assert turn");
    }

    for (q, needle) in [
        ("Which meat goes into the Kelpo festival stew?", "Chicken"),
        (
            "Describe Orin's favorite dance workshop at the festival?",
            "Contemporary",
        ),
        (
            "In what country did Riva buy the telescope Polaris for the museum?",
            "Lyon",
        ),
        (
            "What belongs in the archive exhibit about indoor allergies?",
            "cockroaches",
        ),
    ] {
        let mut creq = CompileRequest::new("sp_nlx");
        creq.query = q.into();
        creq.budget_tokens = 900;
        let cres = store.compile(creq).expect("compile nlx1 dod");
        assert!(
            cres.delta_block.contains(needle),
            "query={q:?} missing expected evidence {needle:?} in:\n{}",
            cres.delta_block
        );
    }
}
