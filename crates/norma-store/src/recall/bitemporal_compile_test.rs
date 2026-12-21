use norma_core::{
    AtomKind, AtomValue, BitemporalAblationConfig, Cardinality, MultiHopSubEngineConfig,
    SUPERSEDED_CLAUSE_PLACEHOLDER, ScopeKey, WitnessKind,
};
use norma_engine::TempDirGuard;

use crate::bulk::{BulkAtomInput, BulkIngestItem};
use crate::recall::CompileRequest;
use crate::{CompactRequest, NormaStore, SessionFormat, StoreConfig};

fn open_temp_store_with_cfg(cfg: BitemporalAblationConfig) -> (TempDirGuard, NormaStore) {
    let dir = TempDirGuard::new("norma-v3-02-bitemp").expect("tempdir");
    let store = NormaStore::open(
        StoreConfig::new(dir.path())
            .with_bitemporal(cfg)
            .with_multihop(MultiHopSubEngineConfig::all_disabled()),
    )
    .expect("open store");
    (dir, store)
}

fn make_req(space_id: &str, session_id: &str, query: &str, qdate: &str) -> CompileRequest {
    let mut req = CompileRequest::new(space_id);
    req.session_id = session_id.into();
    req.query = query.into();
    req.budget_tokens = 1_200;
    req.prefix_ratio_milli = 350;
    req.question_date = Some(qdate.into());
    req
}

#[test]
fn s1_ingest_is_lossless_and_enforces_counterfactual_and_prefix_guardrails() {
    let cfg = BitemporalAblationConfig::all_enabled();
    let (_dir, store) = open_temp_store_with_cfg(cfg);
    let jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-01\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for Bronze Lighthouse.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2023-03-10\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for The Ivory Sundial.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2023-03-12\",\"role\":\"user\",\"content\":\"I live in Austin. My sister is Maya.\"}\n",
        "{\"session_id\":\"s4\",\"timestamp\":\"2023-03-20\",\"role\":\"user\",\"content\":\"I moved to Seattle.\"}\n",
        "{\"session_id\":\"s5\",\"timestamp\":\"2023-03-22\",\"role\":\"user\",\"content\":\"I am learning Spanish and my hard drive is almost full.\"}\n"
    );

    let rep = store
        .ingest_sessions("sp_v302", SessionFormat::Jsonl, jsonl, &cfg)
        .expect("ingest");
    assert_eq!(rep.turns_ingested, 5);
    assert!(rep.eav_atoms_derived >= 2);

    let resp_cr = store
        .compile(make_req(
            "sp_v302",
            "q1",
            "What is Marlo Quenby famous for?",
            "2023-04-01",
        ))
        .expect("compile cr");
    assert!(
        resp_cr
            .delta_block
            .contains("[!AUTHORITATIVE_UPDATE slot=famous_for(marlo quenby)"),
        "expected authoritative update tail in delta: {}",
        resp_cr.delta_block
    );
    assert!(
        resp_cr.delta_block.contains("The Ivory Sundial"),
        "expected updated value in delta"
    );
    assert!(
        !resp_cr.delta_block.contains("Bronze Lighthouse"),
        "expected pure superseded counterfactual turn to be stripped: {}",
        resp_cr.delta_block
    );
    assert!(
        !resp_cr.prefix_block.contains("learning Spanish"),
        "dynamic EntityStateTable must never enter Stratum 0 FROZEN_PREFIX"
    );

    let mut req_compound = make_req(
        "sp_v302",
        "q2",
        "Where do I live and who is my sister Maya?",
        "2023-04-01",
    );
    req_compound.prev_frame_id = Some(resp_cr.frame_id.clone());
    req_compound.known_prefix_hash = Some(resp_cr.prefix_hash.clone());
    let resp_compound = store.compile(req_compound).expect("compile compound");
    assert_eq!(
        resp_compound.prefix_hash, resp_cr.prefix_hash,
        "prefix_hash must have 0 drift"
    );
    assert!(
        resp_compound
            .delta_block
            .contains(SUPERSEDED_CLAUSE_PLACEHOLDER),
        "compound turn must mask superseded clause with placeholder: {}",
        resp_compound.delta_block
    );
    assert!(
        !resp_compound.delta_block.contains("Austin"),
        "superseded city Austin must be omitted from masked compound turn: {}",
        resp_compound.delta_block
    );
    assert!(
        resp_compound.delta_block.contains("Maya"),
        "co-occurring valid fact Maya must be preserved: {}",
        resp_compound.delta_block
    );
    assert!(
        resp_compound.delta_block.contains("Seattle"),
        "updated residence Seattle must appear in delta: {}",
        resp_compound.delta_block
    );
    assert!(
        resp_compound
            .delta_block
            .contains("[!AUTHORITATIVE_UPDATE slot=residence(user:self)"),
        "authoritative update tail must appear for residence: {}",
        resp_compound.delta_block
    );

    let mut req_rec = make_req(
        "sp_v302",
        "q3",
        "Can you recommend Spanish cultural events or hard drive tips?",
        "2023-04-01",
    );
    req_rec.prev_frame_id = Some(resp_cr.frame_id.clone());
    req_rec.known_prefix_hash = Some(resp_cr.prefix_hash.clone());
    let resp_rec = store.compile(req_rec).expect("compile rec");
    assert!(
        resp_rec.delta_block.contains("[USER_PROFILE_STATE]"),
        "open recommendation should inject topic-matched user background in SCOPED_DELTA: {}",
        resp_rec.delta_block
    );
    assert!(
        resp_rec.delta_block.contains("Spanish") && resp_rec.delta_block.contains("hard drive"),
        "multi-slot user background must retain both Spanish and hard drive: {}",
        resp_rec.delta_block
    );
    assert_eq!(
        resp_rec.prefix_hash, resp_cr.prefix_hash,
        "recommendation query must not cause prefix_epoch drift"
    );
}

#[test]
fn three_revision_compound_turn_and_quoted_text_mask_precisely() {
    let cfg = BitemporalAblationConfig::all_enabled();
    let (_dir, store) = open_temp_store_with_cfg(cfg);
    let jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-01\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for Bronze Lighthouse.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2023-03-10\",\"role\":\"user\",\"content\":\"My cat is \\\"Luna\\\". Marlo Quenby is famous for Dragon Ball.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2023-03-20\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for The Ivory Sundial.\"}\n"
    );
    store
        .ingest_sessions("sp_3rev", SessionFormat::Jsonl, jsonl, &cfg)
        .expect("ingest 3rev");

    let resp = store
        .compile(make_req(
            "sp_3rev",
            "q_3rev",
            "Tell me about my cat Luna and what Marlo Quenby is famous for?",
            "2023-04-01",
        ))
        .expect("compile 3rev");
    assert!(
        resp.delta_block.contains("Luna"),
        "3-rev intermediate compound turn must preserve Luna: {}",
        resp.delta_block
    );
    assert!(
        resp.delta_block.contains(SUPERSEDED_CLAUSE_PLACEHOLDER),
        "3-rev intermediate compound turn must mask superseded clause: {}",
        resp.delta_block
    );
    assert!(
        !resp.delta_block.contains("Dragon Ball"),
        "superseded Dragon Ball must be masked out: {}",
        resp.delta_block
    );
    assert!(
        resp.delta_block.contains("The Ivory Sundial"),
        "rev 3 value must be present: {}",
        resp.delta_block
    );
}

#[test]
fn bitemporal_enforces_strict_target_scope_isolation() {
    let cfg = BitemporalAblationConfig::all_enabled();
    let (_dir, store) = open_temp_store_with_cfg(cfg);
    let secret_scope = ScopeKey {
        repo: Some("secret-repo".into()),
        ..ScopeKey::default()
    };
    let public_scope = ScopeKey {
        repo: Some("public-repo".into()),
        ..ScopeKey::default()
    };
    let mk = |scope: &ScopeKey, slot: &str, text: &str| {
        BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_scope",
            scope.clone(),
            AtomKind::State {
                subject: "session:s1:user".into(),
                slot: slot.into(),
                value: AtomValue::Literal(text.into()),
                cardinality: Cardinality::Set,
            },
            WitnessKind::ToolReceipt,
        )))
    };
    store
        .assert_batch(vec![
            mk(
                &public_scope,
                "turn_1",
                "[2023-03-01 | s1 | user] Marlo Quenby is famous for Bronze Lighthouse.",
            ),
            mk(
                &secret_scope,
                "turn_2",
                "[2023-03-10 | s2 | user] Marlo Quenby is famous for OldSecret.",
            ),
            mk(
                &secret_scope,
                "turn_3",
                "[2023-03-15 | s3 | user] Marlo Quenby is famous for SecretProjectX.",
            ),
            mk(
                &secret_scope,
                "turn_4",
                "[2023-03-20 | s4 | user] I am learning Klingon.",
            ),
        ])
        .expect("assert scoped");

    let mut req_pub = make_req(
        "sp_scope",
        "qs1",
        "What is Marlo Quenby famous for?",
        "2023-04-01",
    );
    req_pub.target_scope = public_scope.clone();
    let resp_pub = store.compile(req_pub).expect("compile public");
    assert!(
        !resp_pub.delta_block.contains("SecretProjectX"),
        "secret-repo authoritative update leaked into public-repo: {}",
        resp_pub.delta_block
    );
    assert!(
        resp_pub.delta_block.contains("Bronze Lighthouse"),
        "secret-repo update must not suppress public-repo fact: {}",
        resp_pub.delta_block
    );

    let mut req_prof = make_req(
        "sp_scope",
        "qs2",
        "Can you recommend Klingon learning resources?",
        "2023-04-01",
    );
    req_prof.target_scope = public_scope;
    let resp_prof = store.compile(req_prof).expect("compile public prof");
    assert!(
        !resp_prof.delta_block.contains("[USER_PROFILE_STATE]"),
        "secret-repo user profile leaked into public-repo: {}",
        resp_prof.delta_block
    );
    assert!(!resp_prof.delta_block.contains("Klingon"));
}

#[test]
fn bitemporal_survives_compact_and_store_reopen() {
    let cfg = BitemporalAblationConfig::all_enabled();
    let dir = TempDirGuard::new("norma-v3-02-persist").expect("tempdir");
    let jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-01\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for Bronze Lighthouse.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2023-03-10\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for The Ivory Sundial.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2023-03-12\",\"role\":\"user\",\"content\":\"I live in Austin. My sister is Maya.\"}\n",
        "{\"session_id\":\"s4\",\"timestamp\":\"2023-03-20\",\"role\":\"user\",\"content\":\"I moved to Seattle.\"}\n",
        "{\"session_id\":\"s5\",\"timestamp\":\"2023-03-22\",\"role\":\"user\",\"content\":\"I am learning Spanish.\"}\n"
    );

    {
        let store = NormaStore::open(
            StoreConfig::new(dir.path())
                .with_bitemporal(cfg)
                .with_multihop(MultiHopSubEngineConfig::all_disabled()),
        )
        .expect("open before compact");
        store
            .ingest_sessions("sp_persist", SessionFormat::Jsonl, jsonl, &cfg)
            .expect("ingest");
        let before = store
            .compile(make_req(
                "sp_persist",
                "q1",
                "What is Marlo Quenby famous for?",
                "2023-04-01",
            ))
            .expect("compile before");
        assert!(before.delta_block.contains("[!AUTHORITATIVE_UPDATE"));
        assert!(!before.delta_block.contains("Bronze Lighthouse"));
        store
            .compact(CompactRequest::default())
            .expect("compact v6");
    }

    let reopened = NormaStore::open(
        StoreConfig::new(dir.path())
            .with_bitemporal(cfg)
            .with_multihop(MultiHopSubEngineConfig::all_disabled()),
    )
    .expect("reopen store");
    let after = reopened
        .compile(make_req(
            "sp_persist",
            "q2",
            "What is Marlo Quenby famous for?",
            "2023-04-01",
        ))
        .expect("compile after reopen");
    assert!(
        after
            .delta_block
            .contains("[!AUTHORITATIVE_UPDATE slot=famous_for(marlo quenby)"),
        "authoritative update must survive compact+reopen: {}",
        after.delta_block
    );
    assert!(
        !after.delta_block.contains("Bronze Lighthouse"),
        "superseded fact must not resurrect after compact+reopen: {}",
        after.delta_block
    );

    let after_compound = reopened
        .compile(make_req(
            "sp_persist",
            "q3",
            "Where do I live and who is my sister Maya?",
            "2023-04-01",
        ))
        .expect("compile compound after reopen");
    assert!(
        after_compound
            .delta_block
            .contains(SUPERSEDED_CLAUSE_PLACEHOLDER),
        "compound masking must survive compact+reopen: {}",
        after_compound.delta_block
    );
    assert!(!after_compound.delta_block.contains("Austin"));
    assert!(after_compound.delta_block.contains("Maya"));

    let after_prof = reopened
        .compile(make_req(
            "sp_persist",
            "q4",
            "Can you recommend Spanish podcasts?",
            "2023-04-01",
        ))
        .expect("compile profile after reopen");
    assert!(
        after_prof.delta_block.contains("[USER_PROFILE_STATE]"),
        "user profile state must survive compact+reopen: {}",
        after_prof.delta_block
    );
}

#[test]
fn bitemporal_interval_ordinal_as_of_cjk_and_ablation_off_work() {
    let cfg = BitemporalAblationConfig::all_enabled();
    let (_dir, store) = open_temp_store_with_cfg(cfg);
    let jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2023-01-31\",\"role\":\"user\",\"content\":\"I tested the Copper Beacon prototype today.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2023-03-04\",\"role\":\"user\",\"content\":\"I inspected the frame of the weather balloon for launch.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2023-04-20\",\"role\":\"user\",\"content\":\"Orin gave his first performance in Torino on the cello.\"}\n",
        "{\"session_id\":\"s4\",\"timestamp\":\"2023-08-14\",\"role\":\"user\",\"content\":\"Orin returned to Torino for a second performance.\"}\n",
        "{\"session_id\":\"s5\",\"timestamp\":\"2023-05-01\",\"role\":\"user\",\"content\":\"张三住在上海。\"}\n",
        "{\"session_id\":\"s6\",\"timestamp\":\"2023-06-01\",\"role\":\"user\",\"content\":\"张三搬到了北京。\"}\n"
    );
    let _ = store
        .ingest_sessions("sp_temp", SessionFormat::Jsonl, jsonl, &cfg)
        .expect("ingest");

    let resp = store
        .compile(make_req(
            "sp_temp",
            "qt1",
            "Which prototype did I test a week ago?",
            "2023-02-07",
        ))
        .expect("compile temporal");
    assert!(
        resp.delta_block.contains("Copper Beacon"),
        "expected fuzzy week-ago prototype in delta: {}",
        resp.delta_block
    );

    let resp_first = store
        .compile(make_req(
            "sp_temp",
            "qt2",
            "When did Orin first perform in Torino?",
            "2023-09-01",
        ))
        .expect("compile first");
    assert!(
        resp_first.delta_block.contains("2023-04-20"),
        "expected earliest Torino date in delta: {}",
        resp_first.delta_block
    );

    let resp_cjk = store
        .compile(make_req(
            "sp_temp",
            "qt3",
            "张三现在住在哪里？",
            "2023-09-01",
        ))
        .expect("compile cjk");
    assert!(
        resp_cjk.delta_block.contains("北京")
            && resp_cjk.delta_block.contains("[!AUTHORITATIVE_UPDATE"),
        "expected CJK residence supersession: {}",
        resp_cjk.delta_block
    );

    let off_cfg = BitemporalAblationConfig::all_disabled();
    let (_dir_off, store_off) = open_temp_store_with_cfg(off_cfg);
    let off_jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-01\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for Bronze Lighthouse.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2023-03-10\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for The Ivory Sundial.\"}\n"
    );
    store_off
        .ingest_sessions("sp_off", SessionFormat::Jsonl, off_jsonl, &off_cfg)
        .expect("ingest off");
    let resp_off = store_off
        .compile(make_req(
            "sp_off",
            "qoff",
            "What is Marlo Quenby famous for?",
            "2023-04-01",
        ))
        .expect("compile off");
    assert!(!resp_off.delta_block.contains("[!AUTHORITATIVE_UPDATE"));
    assert!(!resp_off.delta_block.contains("[USER_PROFILE_STATE]"));
}

#[test]
fn v302_and_v303_coexist_without_duplicate_profile_injection_or_prefix_drift() {
    let cfg = BitemporalAblationConfig::all_enabled();
    let dir = TempDirGuard::new("norma-v3-02-03-coexist").expect("tempdir");
    let store = NormaStore::open(
        StoreConfig::new(dir.path())
            .with_bitemporal(cfg)
            .with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open combined store");
    let jsonl = concat!(
        "{\"session_id\":\"s1\",\"timestamp\":\"2023-03-01\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for Bronze Lighthouse.\"}\n",
        "{\"session_id\":\"s2\",\"timestamp\":\"2023-03-10\",\"role\":\"user\",\"content\":\"Marlo Quenby is famous for The Ivory Sundial.\"}\n",
        "{\"session_id\":\"s3\",\"timestamp\":\"2023-03-12\",\"role\":\"user\",\"content\":\"I live in Austin. My sister is Maya.\"}\n",
        "{\"session_id\":\"s4\",\"timestamp\":\"2023-03-20\",\"role\":\"user\",\"content\":\"I moved to Seattle.\"}\n",
        "{\"session_id\":\"s5\",\"timestamp\":\"2023-03-22\",\"role\":\"user\",\"content\":\"I am learning Spanish and I enjoy practicing every weekend.\"}\n"
    );
    store
        .ingest_sessions("sp_coexist", SessionFormat::Jsonl, jsonl, &cfg)
        .expect("ingest coexist");

    let r1 = store
        .compile(make_req(
            "sp_coexist",
            "qc1",
            "Where do I live and who is my sister Maya?",
            "2023-04-01",
        ))
        .expect("compile compound combined");
    assert!(r1.delta_block.contains(SUPERSEDED_CLAUSE_PLACEHOLDER));
    assert!(!r1.delta_block.contains("Austin"));
    assert!(r1.delta_block.contains("Maya"));
    assert!(r1.delta_block.contains("Seattle"));

    let mut req_rec = make_req(
        "sp_coexist",
        "qc2",
        "Can you recommend Spanish podcasts or cultural events for this weekend?",
        "2023-04-01",
    );
    req_rec.prev_frame_id = Some(r1.frame_id.clone());
    req_rec.known_prefix_hash = Some(r1.prefix_hash.clone());
    let r2 = store.compile(req_rec).expect("compile rec combined");
    assert_eq!(r2.prefix_hash, r1.prefix_hash, "zero prefix drift");
    assert!(r2.delta_block.contains("Spanish"));
    assert!(
        r2.delta_block.contains("[VERIFIED_USER_BACKGROUND]")
            || r2.delta_block.contains("[USER_PROFILE_STATE]"),
        "expected user background surfaced: {}",
        r2.delta_block
    );
    assert!(
        !(r2.delta_block.contains("[VERIFIED_USER_BACKGROUND]")
            && r2.delta_block.contains("[USER_PROFILE_STATE]")),
        "V3-02 and V3-03 must not duplicate overlapping user profile tags: {}",
        r2.delta_block
    );
}
