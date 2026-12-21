use std::sync::Arc;

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, GuardPolarity, MultiHopSubEngineConfig,
    QueryIntent, ScopeKey, SubqueryPlan, WitnessKind,
};
use norma_engine::SpaceRecallView;

use crate::ops::{AssertRequest, PutBlobRequest};
use crate::recall::{CompileRequest, MultiHopPrepared, MultiHopRecallSubEngine};
use crate::{NormaStore, StoreConfig, TempDirGuard};

fn assert_turn(store: &NormaStore, space: &str, sess: &str, role: &str, slot: &str, text: &str) {
    let mut req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: format!("session:{sess}:{role}"),
            slot: slot.to_owned(),
            value: AtomValue::Literal(text.to_owned()),
            cardinality: Cardinality::Set,
        },
        WitnessKind::ToolReceipt,
    );
    req.session_id = sess.to_owned();
    req.evidence_ref = format!("{sess}#{slot}");
    store.assert_atom(req).expect("assert turn");
}

fn compile_q(
    store: &NormaStore,
    space: &str,
    session: &str,
    query: &str,
    budget_tokens: u32,
    known_prefix_hash: Option<String>,
) -> crate::CompileResponse {
    let mut req = CompileRequest::new(space);
    req.session_id = session.to_owned();
    req.query = query.to_owned();
    req.budget_tokens = budget_tokens;
    req.known_prefix_hash = known_prefix_hash;
    store.compile(req).expect("compile")
}

#[test]
fn multihop_subengine_ablation_switch_and_custom_trait_injection() {
    struct CountingNoopSubEngine;
    impl MultiHopRecallSubEngine for CountingNoopSubEngine {
        fn config(&self) -> MultiHopSubEngineConfig {
            MultiHopSubEngineConfig::all_disabled()
        }
        fn plan_query(&self, raw_query: &str, question_date: Option<&str>) -> SubqueryPlan {
            norma_core::decompose_subqueries(raw_query, question_date)
        }
        fn execute_recall(
            &self,
            _view: &SpaceRecallView<'_>,
            _plan: &SubqueryPlan,
            _intent: QueryIntent,
            _is_rel_hop: bool,
            _is_mcq: bool,
            _r1_bmp: &[(u32, u32)],
        ) -> Option<MultiHopPrepared> {
            None
        }
    }

    let dir = TempDirGuard::new("norma_v3_03_ablation").expect("tmp");
    let store_on = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open on");
    assert!(store_on.multihop_config().enabled);

    let store_off = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_disabled()),
    )
    .expect("open off");
    assert!(!store_off.multihop_config().enabled);

    let store_custom = store_on.with_multihop_subengine(Arc::new(CountingNoopSubEngine));
    assert!(!store_custom.multihop_config().enabled);
}

#[test]
fn conjunctive_subquery_and_comparative_legs_both_survive_tight_budget() {
    let dir = TempDirGuard::new("norma_v3_03_legs").expect("tmp");
    let store = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open");

    assert_turn(
        &store,
        "sp",
        "s_self",
        "user",
        "t_me_1",
        "[2023/03/05 | s_self | user] At the observatory I turned 29 years old on my birthday under the new dome.",
    );
    for i in 0..10 {
        assert_turn(
            &store,
            "sp",
            "s_mentor",
            "user",
            &format!("t_g_{i}"),
            &format!(
                "[2023/02/10 | s_mentor | user] My mentor turned 58 years old during the instrument workshop, mentor birthday note {i}."
            ),
        );
    }

    let mut req = CompileRequest::new("sp");
    req.session_id = "q1".into();
    req.query = "Exactly how many years older is my mentor than me?".into();
    req.budget_tokens = 320;
    req.prefix_ratio_milli = 0;
    let resp = store.compile(req).expect("compile");
    assert!(
        resp.delta_exposed.len() <= 4,
        "budget must stay tight so leg quota is genuinely exercised: {:?}",
        resp.delta_exposed
    );
    assert!(
        resp.delta_block.contains("58 years old"),
        "missing leg 0 (mentor age): {}",
        resp.delta_block
    );
    assert!(
        resp.delta_block.contains("29 years old"),
        "missing leg 1 (user age): {}",
        resp.delta_block
    );
}

#[test]
fn multi_session_all_match_collects_all_distinct_sessions() {
    let dir = TempDirGuard::new("norma_v3_03_allmatch").expect("tmp");
    let store = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open");

    for i in 0..6 {
        assert_turn(
            &store,
            "sp",
            "s_c1",
            "assistant",
            &format!("a1_{i}"),
            &format!(
                "[2023/05/01 | s_c1 | assistant] The kiln repair invoice for $365 has been logged in workshop repair file {i}!"
            ),
        );
    }
    assert_turn(
        &store,
        "sp",
        "s_c1",
        "user",
        "u1",
        "[2023/05/01 | s_c1 | user] I paid $365 for workshop repairs to a ceramic kiln.",
    );
    assert_turn(
        &store,
        "sp",
        "s_c2",
        "user",
        "u2",
        "[2023/05/01 | s_c2 | user] After a cracked spindle I spent $4,720 on another workshop repair, the lathe rebuild.",
    );
    assert_turn(
        &store,
        "sp",
        "s_c3",
        "user",
        "u3",
        "[2023/05/01 | s_c3 | user] The last workshop repair cost me $910 to replace the broken press motor.",
    );

    let resp = compile_q(
        &store,
        "sp",
        "q_ch",
        "How much money did I spend in total across all the workshop repair invoices?",
        520,
        None,
    );
    assert!(
        resp.delta_block.contains("$365"),
        "missing $365: {}",
        resp.delta_block
    );
    assert!(
        resp.delta_block.contains("$4,720"),
        "missing $4,720: {}",
        resp.delta_block
    );
    assert!(
        resp.delta_block.contains("$910"),
        "missing $910: {}",
        resp.delta_block
    );
}

#[test]
fn entity_state_table_is_intent_gated_with_zero_prefix_drift() {
    let dir = TempDirGuard::new("norma_v3_03_est").expect("tmp");
    let store = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open");

    let mut guard_req = AssertRequest::new(
        "sp",
        ScopeKey::global(),
        AtomKind::Guard {
            target: "inv:system_rule".into(),
            polarity: GuardPolarity::Forbid,
            rule: "Never emit unverified citations when answering.".into(),
            redirect: Some("Always verify citations before answering.".into()),
            hard_pin: true,
        },
        WitnessKind::ToolReceipt,
    );
    guard_req.evidence_ref = "guard#1".into();
    store.assert_atom(guard_req).expect("assert guard");

    let c0 = compile_q(&store, "sp", "q0", "What is the system rule?", 480, None);

    assert_turn(
        &store,
        "sp",
        "s_pref",
        "user",
        "u_pref",
        "[2023/05/29 | s_pref | user] I love documentary films and independent movie series with strong cinematography.",
    );

    let c1 = compile_q(
        &store,
        "sp",
        "q1",
        "Can you recommend a movie for me to watch?",
        520,
        Some(c0.prefix_hash.clone()),
    );

    assert_eq!(c0.prefix_hash, c1.prefix_hash, "Stratum 0 prefix drifted");
    assert!(c1.prefix_unchanged, "KV prefix cache must remain locked");
    assert!(
        !c1.prefix_block.contains("cinematography"),
        "Dynamic user preference leaked into FROZEN_PREFIX"
    );
    assert!(
        c1.delta_block.contains("cinematography")
            && c1.delta_block.contains("VERIFIED_USER_BACKGROUND"),
        "Expected intent-gated profile in SCOPED_DELTA: {}",
        c1.delta_block
    );

    let c_abs = compile_q(
        &store,
        "sp",
        "q_abs",
        "How often do I calibrate the harbor clock?",
        520,
        Some(c0.prefix_hash.clone()),
    );
    assert!(
        !c_abs.delta_block.contains("VERIFIED_USER_BACKGROUND"),
        "Abstention query must not trigger user profile injection"
    );
}

#[test]
fn multi_blob_atom_retains_evidence_and_preserves_date_stamps() {
    let dir = TempDirGuard::new("norma_v3_03_mblob").expect("tmp");
    let store = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open");

    let mut blob_ids = Vec::new();
    for b_idx in 0..8 {
        let mut chunk = String::new();
        for t in 0..24 {
            chunk.push_str(&format!(
                "[2023/04/{:02} 10:00] General filler discussion topic {} block {} about weather forecasts, daily errands, and neighborhood updates.\n",
                (t % 28) + 1,
                t,
                b_idx
            ));
        }
        if b_idx == 2 {
            chunk.push_str(
                "[2023-01-15 09:00] I proofed a 217-page coastal atlas in January for a sailing club.\n",
            );
        }
        if b_idx == 5 {
            chunk.push_str(
                "[2023/03/22 14:30] I proofed the mountain atlas in March, which ran to 381 pages.\n",
            );
        }
        let put = store
            .put_blob(PutBlobRequest {
                space_id: "sp_blob".into(),
                kind: BlobKind::TextUtf8,
                hint: format!("log#{b_idx}"),
                data: chunk.into_bytes(),
                actor_harness: "test".into(),
                actor_agent: "v3_03".into(),
                session_id: "mab_ctx".into(),
                now_ms: Some(1_700_000_000_000),
            })
            .expect("put blob");
        blob_ids.push(put.blob_id);
    }

    let mut areq = AssertRequest::new(
        "sp_blob",
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:mab_ctx:user".into(),
            slot: "turn_1_1".into(),
            value: AtomValue::Literal("[mab_ctx | user] Opening chat filler preview...".into()),
            cardinality: Cardinality::Set,
        },
        WitnessKind::ToolReceipt,
    );
    areq.session_id = "mab_ctx".into();
    areq.deref_blobs = blob_ids;
    areq.evidence_ref = "mab_ctx#1".into();
    store.assert_atom(areq).expect("assert multi-blob atom");

    let resp = compile_q(
        &store,
        "sp_blob",
        "q_mab",
        "Current Date: 2023/05/29 (Mon) 23:44,

 Now Answer the Question: What were the page counts of the two atlases I proofed in January and March?",
        720,
        None,
    );

    assert!(
        resp.delta_block.contains("217-page") && resp.delta_block.contains("381 pages"),
        "Both January and March atlas excerpts must survive in SCOPED_DELTA: {}",
        resp.delta_block
    );
    assert!(
        resp.delta_block.contains("2023-01-15")
            || resp.delta_block.contains("2023-03-22")
            || resp.delta_block.contains("2023/03/22"),
        "Nearest date stamp must be preserved: {}",
        resp.delta_block
    );
}

#[test]
fn entity_state_table_nlx1_two_hop_graph_matches_without_hardcoded_domains() {
    use crate::recall::entity_state_table::{
        build_entity_state_table_with_lexicon, query_entity_state_table_with_lexicon,
    };
    use norma_lexicon::{LexemeSynRef, Nlx1Builder, Nlx1Lexicon, RelKind, SynsetEdge};

    let mut b = Nlx1Builder::new();
    let l_espresso = b.intern_lexeme("espresso");
    let l_matcha = b.intern_lexeme("matcha");
    let l_beverage = b.intern_lexeme("beverage");
    let l_hammer = b.intern_lexeme("hammer");
    let s_espresso = b.alloc_synset(vec![l_espresso]);
    let s_matcha = b.alloc_synset(vec![l_matcha]);
    let s_beverage = b.alloc_synset(vec![l_beverage]);
    let s_hammer = b.alloc_synset(vec![l_hammer]);
    b.add_lex_syn(
        l_espresso,
        LexemeSynRef {
            syn_id: s_espresso,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 220,
        },
    );
    b.add_lex_syn(
        l_matcha,
        LexemeSynRef {
            syn_id: s_matcha,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 220,
        },
    );
    b.add_lex_syn(
        l_hammer,
        LexemeSynRef {
            syn_id: s_hammer,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 220,
        },
    );
    b.add_syn_edge(
        s_espresso,
        SynsetEdge {
            target_syn: s_beverage,
            rel_kind: RelKind::Hypernym as u8,
            weight_q8: 210,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        s_matcha,
        SynsetEdge {
            target_syn: s_beverage,
            rel_kind: RelKind::Hypernym as u8,
            weight_q8: 210,
            depth_hint: 1,
        },
    );
    let lex = Nlx1Lexicon::from_bytes(b.build_bytes().expect("nlx1")).expect("open nlx1");

    let dir = TempDirGuard::new("norma_v3_03_nlx1_2hop").expect("tmp");
    let store = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open");
    assert_turn(
        &store,
        "sp_2hop",
        "s_tea",
        "user",
        "u_tea",
        "[2023/05/01 | s_tea | user] I prefer unsweetened ceremonial matcha every morning.",
    );
    assert_turn(
        &store,
        "sp_2hop",
        "s_tool",
        "user",
        "u_tool",
        "[2023/05/02 | s_tool | user] I bought a heavy claw hammer for workshop repairs.",
    );

    let hits = store
        .db
        .with_space_soa("sp_2hop", |soa, ep| {
            let tbl =
                build_entity_state_table_with_lexicon(soa, ep, soa.header.head_seq, Some(&lex));
            let res = query_entity_state_table_with_lexicon(
                &tbl,
                "Can you recommend an espresso blend for me?",
                4,
                Some(&lex),
            );
            res.into_iter()
                .map(|(doc_id, sc)| (soa.clause_str(doc_id).to_owned(), sc))
                .collect::<Vec<_>>()
        })
        .expect("soa query");

    assert!(
        hits.iter().any(|(c, _)| c.contains("matcha")),
        "2-hop NLX1 semantic graph must bridge espresso <-> matcha via beverage: {:?}",
        hits
    );
    assert!(
        !hits.iter().any(|(c, _)| c.contains("hammer")),
        "Unrelated hammer profile must not match espresso: {:?}",
        hits
    );
}

#[test]
fn rm3_feedback_and_ablation_toggle_recover_bridge_session() {
    let dir = TempDirGuard::new("norma_v3_03_rm3_ablation").expect("tmp");
    let store_on = NormaStore::open(
        StoreConfig::new(dir.path()).with_multihop(MultiHopSubEngineConfig::all_enabled()),
    )
    .expect("open on");

    assert_turn(
        &store_on,
        "sp",
        "s_bridge",
        "user",
        "u_seed",
        "[2023/03/10 | s_bridge | user] I am writing a historical screenplay titled Dawnlight about resilience and grief.",
    );
    assert_turn(
        &store_on,
        "sp",
        "s_hop2",
        "user",
        "u_target",
        "[2023/03/18 | s_hop2 | user] Working on Dawnlight made me feel profound melancholy and hopeful catharsis during rehearsals.",
    );
    for i in 0..8 {
        assert_turn(
            &store_on,
            "sp",
            &format!("s_noise_{i}"),
            "user",
            "u_noise",
            &format!(
                "[2023/03/12 | s_noise_{i} | user] General screenplay formatting tip {i} about margin spacing and font size."
            ),
        );
    }

    let mut req_on = CompileRequest::new("sp");
    req_on.query = "What emotions did working on the screenplay evoke?".into();
    req_on.budget_tokens = 380;
    req_on.prefix_ratio_milli = 0;
    let resp_on = store_on.compile(req_on).expect("compile on");
    assert!(
        resp_on.delta_block.contains("melancholy") && resp_on.delta_block.contains("catharsis"),
        "RM3/PPR bridge must recover Dawnlight second-hop turn: {}",
        resp_on.delta_block
    );
}
