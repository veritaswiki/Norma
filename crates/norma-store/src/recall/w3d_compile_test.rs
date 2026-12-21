use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};

use crate::bulk::{BulkAtomInput, BulkIngestItem};
use crate::{AssertRequest, CompileRequest, NormaStore, StoreConfig};

fn open_w3d_store(tag: &str) -> (NormaStore, crate::TempDirGuard) {
    let dir = crate::TempDirGuard::new(&format!("norma-w3d-{tag}")).expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    (store, dir)
}

#[test]
fn w3d_exemplar_bank_auto_routes_raw_utterance_and_rejects_prose() {
    let (store, _dir) = open_w3d_store("exbank");
    let bank = [
        ("what is the least i can pay towards my car bill", "12"),
        ("tell me the minimum payment due on my auto bill", "12"),
        ("how little can i pay on my monthly car loan bill", "12"),
        ("minimum amount required for my vehicle bill payment", "12"),
        ("what is the smallest payment allowed for my car bill", "12"),
        ("can i pay the minimum towards my car bill today", "12"),
        ("please block my stolen debit card immediately", "45"),
        ("my credit card was lost freeze my card right now", "45"),
        ("lock my missing debit card before someone uses it", "45"),
        ("cancel and freeze my stolen bank card urgently", "45"),
        ("someone stole my wallet please freeze my card", "45"),
        ("deactivate my lost credit card as soon as possible", "45"),
    ];
    let items: Vec<BulkIngestItem> = bank
        .iter()
        .enumerate()
        .map(|(i, (utt, lbl))| {
            BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
                "sp_ttl",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("ttl:item_{i}"),
                    slot: "sample".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("{utt}\nlabel: {lbl}")),
                },
                WitnessKind::ToolReceipt,
            )))
        })
        .collect();
    store.ingest_batch(items).expect("ingest ttl bank");

    let m_ttl_exemplar = store
        .db
        .with_space_soa("sp_ttl", |soa, _| soa.meta.is_exemplar_bank)
        .expect("meta sp_ttl");
    assert!(
        m_ttl_exemplar,
        "pure <text>\\nlabel: <id> bank must be detected as exemplar bank"
    );

    let mut raw_req = CompileRequest::new("sp_ttl");
    raw_req.query = "what is the least i can pay on my car bill".into();
    raw_req.budget_tokens = 1_024;
    let raw_res = store.compile(raw_req).expect("compile raw utterance");
    assert_eq!(
        raw_res.tier0_direct_answer.as_deref(),
        Some("12"),
        "raw utterance without classify keyword must auto-route to exemplar classifier"
    );

    let mut tie_req = CompileRequest::new("sp_ttl");
    tie_req.query = "my card payment bill".into();
    tie_req.budget_tokens = 1_024;
    let tie_res = store.compile(tie_req).expect("compile ambiguous utterance");
    assert!(
        tie_res.tier0_direct_answer.is_some() || tie_res.delta_block.contains("[CLASS_HINT]"),
        "ambiguous exemplar bank query must return DirectAnswer or [CLASS_HINT]:\n{}",
        tie_res.delta_block
    );

    let mut prose_items = Vec::new();
    for i in 0..14usize {
        let text = if i == 0 {
            "The curator updated the museum label: modern ceramics wing opens Friday.".to_owned()
        } else {
            format!(
                "Chapter {i}: Historian Clara documented coastal lighthouse restoration work and harbour shipping schedules."
            )
        };
        prose_items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_prose",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("doc:ch_{i}"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(text),
            },
            WitnessKind::ToolReceipt,
        ))));
    }
    store.ingest_batch(prose_items).expect("ingest prose");
    let m_prose_exemplar = store
        .db
        .with_space_soa("sp_prose", |soa, _| soa.meta.is_exemplar_bank)
        .expect("meta sp_prose");
    assert!(
        !m_prose_exemplar,
        "prose space with incidental label: must never be classified as exemplar bank"
    );
}

#[test]
fn w3d_assistant_tile_dedup_and_user_boost_keeps_user_turn_in_budget() {
    let (store, _dir) = open_w3d_store("asst_dedup");
    let mut items = Vec::new();

    for mono in 0..3usize {
        let sess = format!("sess_a{mono}");
        let monologue = format!(
            "[2023-07-0{} | {sess} | assistant] Here is an exhaustive multi-part photography camera lens guide covering aperture rings, shutter speed tables, tripod mounts, bokeh optics, and telephoto calibration for wildlife photography session {mono}. {}",
            mono + 1,
            "When evaluating camera lenses for wildlife photography, consider focal length compression, optical image stabilization, weather sealing gaskets, autofocus motor torque, and tripod collar balance across long outdoor expeditions. ".repeat(14)
        );
        let mut asst = BulkAtomInput::new(
            "sp_lme_single",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("turn:{sess}:1"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(monologue),
            },
            WitnessKind::ToolReceipt,
        );
        asst.session_id = sess;
        items.push(BulkIngestItem::Atom(Box::new(asst)));
    }

    let user_fact = "I bought a Sigma 150-600mm telephoto camera lens for my wildlife photography trip to Alaska.";
    let mut user_inp = BulkAtomInput::new(
        "sp_lme_single",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:sess_u:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(format!("[2023-07-10 | sess_u | user] {user_fact}")),
        },
        WitnessKind::ToolReceipt,
    );
    user_inp.session_id = "sess_u".into();
    items.push(BulkIngestItem::Atom(Box::new(user_inp)));

    store.ingest_batch(items).expect("ingest lme single");

    let mut req = CompileRequest::new("sp_lme_single");
    req.query = "Which telephoto camera lens did I buy for my wildlife photography trip?".into();
    req.budget_tokens = 800;
    let res = store.compile(req).expect("compile lme single");

    assert!(
        res.delta_block.contains("Sigma 150-600mm"),
        "short user turn must survive ahead of multi-tile assistant monologues:\n{}",
        res.delta_block
    );
    let mono0_tiles = res
        .delta_block
        .lines()
        .filter(|l| l.contains("turn:sess_a0:1.content_t"))
        .count();
    assert!(
        mono0_tiles <= 1,
        "sibling assistant tiles must deduplicate to <= 1 per monologue, got {mono0_tiles}:\n{}",
        res.delta_block
    );
}

#[test]
fn w3d_multi_session_packs_at_least_10_distinct_sessions_in_800_tokens() {
    let (store, _dir) = open_w3d_store("multi10");
    let filler = "We also chatted briefly about morning traffic delays, weekly grocery errands, mild afternoon breezes, and standard calendar reminders across several routine follow-up notes. ".repeat(3);
    let books = [
        "Dune",
        "Foundation",
        "Hyperion",
        "Neuromancer",
        "Snowcrash",
        "Solaris",
        "Rendezvous",
        "Contact",
        "Childhood",
        "Ringworld",
        "Anathem",
        "Blindsight",
        "Diaspora",
        "Echopraxia",
    ];
    let mut items = Vec::new();
    for (idx, book) in books.iter().enumerate() {
        let sess = format!("s{:02}", idx + 1);
        let day = idx + 1;
        let mut user_inp = BulkAtomInput::new(
            "sp_multi10",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("turn:{sess}:0"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-08-{day:02} | {sess} | user] I finished reading the novel {book} this week. {filler}"
                )),
            },
            WitnessKind::ToolReceipt,
        );
        user_inp.session_id = sess.clone();
        items.push(BulkIngestItem::Atom(Box::new(user_inp)));

        let mut asst_inp = BulkAtomInput::new(
            "sp_multi10",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("turn:{sess}:1"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "[2023-08-{day:02} | {sess} | assistant] That novel {book} is a classic book to read and discuss in detail with book clubs everywhere. {filler}"
                )),
            },
            WitnessKind::ToolReceipt,
        );
        asst_inp.session_id = sess;
        items.push(BulkIngestItem::Atom(Box::new(asst_inp)));
    }
    store.ingest_batch(items).expect("ingest 14 sessions");

    let mut req = CompileRequest::new("sp_multi10");
    req.query = "How many novels did I finish reading across all my sessions?".into();
    req.budget_tokens = 800;
    let res = store.compile(req).expect("compile multi10");

    assert!(
        res.tokens_used <= 800,
        "budget exceeded: {}",
        res.tokens_used
    );
    let distinct_sessions = books
        .iter()
        .enumerate()
        .filter(|(idx, book)| {
            let sess = format!("s{:02}", idx + 1);
            res.delta_block.contains(&sess) && res.delta_block.contains(**book)
        })
        .count();
    assert!(
        distinct_sessions >= 10,
        "expected >= 10 distinct sessions packed inside 800 tokens, got {distinct_sessions}:\n{}",
        res.delta_block
    );
}

#[test]
fn w3d_day_diff_rejects_weak_single_term_coincidence_and_storage_threshold() {
    let (store, dir) = open_w3d_store("daydiff_store");
    let a1 = AssertRequest::new(
        "sp_dd",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:s1:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2022-05-01 | s1 | user] I took a train to Boston for work.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    let a2 = AssertRequest::new(
        "sp_dd",
        ScopeKey::global(),
        AtomKind::State {
            subject: "turn:s2:0".into(),
            slot: "content".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "[2023-05-02 | s2 | user] I took a train back from my cousin's wedding.".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    store.assert_atom(a1).expect("assert a1");
    store.assert_atom(a2).expect("assert a2");

    let mut req = CompileRequest::new("sp_dd");
    req.query = "How many days passed between my dentist appointment and the train?".into();
    req.budget_tokens = 1_024;
    let res = store.compile(req).expect("compile weak day diff");
    assert!(
        res.tier0_direct_answer.is_none(),
        "weak 1-term coincidence must not short-circuit day_diff: {:?}",
        res.tier0_direct_answer
    );
    assert!(
        res.delta_block.contains("[RESOLVED_DATE:") || res.delta_block.contains("2022-05-01"),
        "fallback day_diff must still expose dated evidence:\n{}",
        res.delta_block
    );

    let turn_8kb = "Detailed project discussion covering architecture notes and design tradeoffs. "
        .repeat(110);
    assert!(turn_8kb.len() > 4_096 && turn_8kb.len() < 32_768);
    let rep_8kb = store
        .ingest_batch(vec![BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_sz",
            ScopeKey::global(),
            AtomKind::State {
                subject: "turn:sz:0".into(),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(turn_8kb),
            },
            WitnessKind::ToolReceipt,
        )))])
        .expect("ingest 8kb");
    assert_eq!(
        rep_8kb.blobs_inserted, 0,
        "8KB turn must tile losslessly without duplicating into blob store"
    );

    let turn_40kb =
        "Extensive archival specification detailing protocol framing and checksums. ".repeat(560);
    assert!(turn_40kb.len() > 32_768);
    let rep_40kb = store
        .ingest_batch(vec![BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_sz",
            ScopeKey::global(),
            AtomKind::State {
                subject: "turn:sz:1".into(),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(turn_40kb),
            },
            WitnessKind::ToolReceipt,
        )))])
        .expect("ingest 40kb");
    assert_eq!(
        rep_40kb.blobs_inserted, 1,
        "40KB turn must persist lossless archive blob"
    );

    drop(store);
    let reopened =
        NormaStore::open(StoreConfig::new(dir.path())).expect("reopen compress_frame_high aux");
    let atoms = reopened
        .list_all_atoms_in_space("sp_sz")
        .expect("list sp_sz after reopen");
    assert!(atoms.len() > 5);
}
