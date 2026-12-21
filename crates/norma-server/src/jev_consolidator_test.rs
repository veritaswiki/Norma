use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use norma_core::{
    AtomKind, AtomValue, Cardinality, JevEntityEvent, JevLifecycleOp, JevSemanticFacet, ScopeKey,
    WitnessKind, parse_json_slice,
};
use norma_store::{AssertRequest, CompileRequest, NormaStore, StoreConfig};

use super::*;
use crate::auth_policy::CallerContext;
use crate::service::{CompileOptions, NormaService};
use crate::systemone_client::{SystemOneClient, SystemOneClientConfig};

fn temp_test_dir(prefix: &str) -> std::path::PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("norma-jev-test-{prefix}-{ts}"));
    std::fs::create_dir_all(&dir).expect("mkdir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    dir
}

#[test]
fn consolidator_stamps_facets_folds_ledger_and_l1_compile_hits_zero_overlap() {
    let dir = temp_test_dir("consolidate");
    let store = NormaStore::open(StoreConfig::new(&dir)).expect("open store");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let srv = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut first = String::new();
            if reader.read_line(&mut first).unwrap_or(0) == 0 {
                break;
            }
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = reader.read_exact(&mut body);
            let parsed = parse_json_slice(&body).expect("req json");
            let qs = parsed
                .get("questions")
                .and_then(|v| v.as_object())
                .expect("questions obj");

            let resp = if qs.contains_key("facet_media_comedy_standup") {
                assert!(
                    qs.get("facet_media_comedy_standup")
                        .and_then(|q| q.get("criteria"))
                        .and_then(|c| c.as_object())
                        .is_some()
                );
                r#"{"model":"jev-1.14.0","answers":{"facet_media_comedy_standup":{"type":"noul","noul":0.92}}}"#
            } else {
                assert!(
                    qs.get("e_0")
                        .and_then(|q| q.get("criteria"))
                        .and_then(|c| c.as_object())
                        .is_some(),
                    "choice wire payload must emit criteria object for real jev-1.14.0"
                );
                r#"{"model":"jev-1.14.0","answers":{"e_0":{"type":"choice","choice":"active_add","confidence":0.95},"e_1":{"type":"choice","choice":"active_add","confidence":0.94},"e_2":{"type":"choice","choice":"retract_cancel","confidence":0.96},"e_3":{"type":"choice","choice":"active_add","confidence":0.93}}}"#
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let cfg = SystemOneClientConfig::new(format!("http://{addr}/v1/systemone"));
    let client = Arc::new(SystemOneClient::new(cfg));
    let consolidator = JevSessionConsolidator::new(client);

    let summary = consolidator
        .consolidate_session_facets(
            &store,
            "sp_jev",
            "sess_netflix",
            "Watched improvised comedy specials from the Dockside Lantern festival on Netflix.",
            Some("2026-05-10"),
        )
        .expect("consolidate facets");
    assert!(summary.used_live_systemone);
    assert!(
        summary
            .detected_mask
            .contains(JevSemanticFacet::MediaComedyStandup)
    );
    assert!(summary.atom_id.is_some());

    let events = vec![
        JevEntityEvent {
            event_seq: 1,
            timestamp_iso: "2026-01-05".into(),
            entity_key: "forbes".into(),
            slot: "magazine_subscription".into(),
            value: "Subscribed to Forbes magazine".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 700,
        },
        JevEntityEvent {
            event_seq: 2,
            timestamp_iso: "2026-02-03".into(),
            entity_key: "new_yorker".into(),
            slot: "magazine_subscription".into(),
            value: "Subscribed to The New Yorker".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 700,
        },
        JevEntityEvent {
            event_seq: 3,
            timestamp_iso: "2026-02-15".into(),
            entity_key: "forbes".into(),
            slot: "magazine_subscription".into(),
            value: "Canceled Forbes subscription".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 700,
        },
        JevEntityEvent {
            event_seq: 4,
            timestamp_iso: "2026-03-01".into(),
            entity_key: "wired".into(),
            slot: "magazine_subscription".into(),
            value: "Subscribed to Wired magazine".into(),
            op: JevLifecycleOp::ActiveAdd,
            confidence_milli: 700,
        },
    ];
    let (ledger, _) = consolidator
        .consolidate_entity_lifecycle(&store, "sp_jev", "user_magazine_subscriptions", &events)
        .expect("consolidate ledger")
        .expect("some ledger");
    assert_eq!(ledger.active_count, 2);

    let distractor_kind = AtomKind::State {
        subject: "note:generic".into(),
        slot: "evening_routine".into(),
        cardinality: Cardinality::Set,
        value: AtomValue::Literal("I usually drink herbal tea at night.".into()),
    };
    store
        .assert_atom(AssertRequest::new(
            "sp_jev",
            ScopeKey::global(),
            distractor_kind,
            WitnessKind::ToolReceipt,
        ))
        .expect("assert distractor");

    let caller = CallerContext::local_admin();
    let svc = NormaService::new(&store, &caller, None);
    let mut creq = CompileRequest::new("sp_jev");
    creq.query = "I'm taking an overnight ferry. Which movie would you recommend I watch?".into();
    let (payload, _) = svc
        .compile(creq, CompileOptions::default())
        .expect("compile zero-overlap query");
    assert!(
        payload.resp.full_text.contains("Netflix")
            || payload.resp.full_text.contains("media_comedy_standup"),
        "pre-compiled Jev facet atom must surface in <85us L1 compile without runtime network: {}",
        payload.resp.full_text
    );

    let _ = srv.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn jev_compile_three_channel_pool_surfaces_zero_overlap_bike_upgrade_across_haystack() {
    let dir = temp_test_dir("widepool");
    let store = NormaStore::open(StoreConfig::new(&dir)).expect("open store");

    for i in 0..30 {
        let filler = AtomKind::State {
            subject: format!("session:s{i}:user"),
            slot: format!("turn_{i}"),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal(format!(
                "[2026-04-{:02} | s{i} | user] We talked about dawn ridge rides, crosswinds, and trail lighting tips #{i}.",
                (i % 28) + 1
            )),
        };
        store
            .assert_atom(AssertRequest::new(
                "sp_bike",
                ScopeKey::global(),
                filler,
                WitnessKind::ToolReceipt,
            ))
            .expect("assert filler");
    }

    let needle = AtomKind::State {
        subject: "session:s_hidden:user".into(),
        slot: "turn_hidden".into(),
        cardinality: Cardinality::Set,
        value: AtomValue::Literal(
            "[2026-04-02 | s_hidden | user] Serviced the cargo bicycle with a new rear hub and bearings plus a ceramic pulley."
                .into(),
        ),
    };
    let needle_resp = store
        .assert_atom(AssertRequest::new(
            "sp_bike",
            ScopeKey::global(),
            needle,
            WitnessKind::ToolReceipt,
        ))
        .expect("assert needle");

    for i in 30..60 {
        let filler = AtomKind::State {
            subject: format!("session:s{i}:user"),
            slot: format!("turn_{i}"),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal(format!(
                "[2026-05-{:02} | s{i} | user] Morning coffee notes and weekend grocery list item #{i}.",
                (i % 28) + 1
            )),
        };
        store
            .assert_atom(AssertRequest::new(
                "sp_bike",
                ScopeKey::global(),
                filler,
                WitnessKind::ToolReceipt,
            ))
            .expect("assert late filler");
    }

    let mut base_req = CompileRequest::new("sp_bike");
    base_req.query =
        "My dawn ridge rides feel smoother on this bike despite the crosswinds. What could explain the change?"
            .into();
    base_req.budget_tokens = 260;

    let implied = norma_core::detect_query_implied_facets(&base_req.query);
    assert!(implied.contains(JevSemanticFacet::EquipMaintenanceUpgrade));

    let mut resp = store.compile(base_req.clone()).expect("base compile");
    let mut ranked = Vec::new();
    let mut clauses = std::collections::BTreeMap::new();
    clauses.insert(
        needle_resp.atom.atom_id.clone(),
        (
            needle_resp.atom.revision,
            "Serviced the cargo bicycle with a new rear hub and bearings plus a ceramic pulley."
                .into(),
        ),
    );
    ranked.push(crate::jev_rerank::JevRankedCandidate {
        id: needle_resp.atom.atom_id.clone(),
        rank_score_milli: 910,
        jev_score_milli: Some(920),
        confidence_milli: 880,
        prior_score_milli: 400,
    });
    let verdict = crate::jev_rerank::JevRerankResult {
        ranked,
        abstention_verdict: crate::jev_rerank::AbstentionVerdict::ForceAnswer,
        answerable_probability_milli: Some(860),
        selected_category: None,
        category_confidence_milli: None,
        detected_facets: implied,
        compile_hints: Vec::new(),
        source: crate::jev_rerank::JevRerankSource::SystemOneLive,
        latency_ms: 12,
    };

    crate::service::jev_compile::apply_jev_verdict_for_test(
        base_req.budget_tokens,
        &mut resp,
        &verdict,
        &clauses,
    );
    assert!(
        resp.full_text.contains("hub and bearings"),
        "high-confidence Jev winner must evict low-value tail filler within tight budget: {}",
        resp.full_text
    );
    assert!(norma_core::estimate_tokens(&resp.full_text) <= base_req.budget_tokens);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn jev_verdict_preserves_query_overlapping_evidence_and_guards_open_consultation_abstain() {
    let mut resp = norma_store::CompileResponse::empty("sp_guard".into(), 95);
    resp.delta_block = String::from(
        "[SCOPED_DELTA]\n\
         [2023-05-10 | user] The brass sextant cost $735 at the maritime fair.\n\
         [2023-05-12 | user] At the auction a steel sextant sold for $84.\n\
         [!DECISION2_ANCHOR latest_verified=true]\n\
         [/SCOPED_DELTA]",
    );
    resp.full_text = resp.delta_block.clone();
    resp.delta_exposed = vec![("a1".into(), 1), ("a2".into(), 1)];

    let mut clauses = std::collections::BTreeMap::new();
    clauses.insert(
        "distractor_1".into(),
        (
            1,
            "session:s9:assistant.turn_1_2 += \"[2023-05-14 | s9 | assistant] Generic instrument care tips and lens cleaning routines for marine navigation.\""
                .into(),
        ),
    );
    let verdict = crate::jev_rerank::JevRerankResult {
        ranked: vec![crate::jev_rerank::JevRankedCandidate {
            id: "distractor_1".into(),
            rank_score_milli: 880,
            jev_score_milli: Some(890),
            confidence_milli: 850,
            prior_score_milli: 500,
        }],
        abstention_verdict: crate::jev_rerank::AbstentionVerdict::ForceAbstain,
        answerable_probability_milli: Some(110),
        selected_category: None,
        category_confidence_milli: None,
        detected_facets: norma_core::JevSemanticFacetMask::EMPTY,
        compile_hints: Vec::new(),
        source: crate::jev_rerank::JevRerankSource::SystemOneLive,
        latency_ms: 8,
    };

    crate::service::jev_compile::apply_jev_verdict_with_query_for_test(
        "Can you recommend a compass or tell me the difference in price between the brass sextant and the steel sextant?",
        62,
        &mut resp,
        &verdict,
        &clauses,
    );
    assert!(resp.full_text.contains("$735"));
    assert!(resp.full_text.contains("$84"));
    assert!(resp.full_text.contains("[!DECISION2_ANCHOR"));
    assert!(!resp.full_text.contains("verified_unanswerable=true"));

    let mut polar_resp = norma_store::CompileResponse::empty("sp_polar".into(), 120);
    polar_resp.delta_block = String::from(
        "[SCOPED_DELTA]\n[2022-04-10 | user] Orin rented a ceramic kiln.\n[/SCOPED_DELTA]",
    );
    polar_resp.full_text = polar_resp.delta_block.clone();
    polar_resp.delta_exposed = vec![("p1".into(), 1)];
    let polar_verdict = crate::jev_rerank::JevRerankResult {
        ranked: vec![crate::jev_rerank::JevRankedCandidate {
            id: "p1".into(),
            rank_score_milli: 300,
            jev_score_milli: Some(250),
            confidence_milli: 900,
            prior_score_milli: 400,
        }],
        abstention_verdict: crate::jev_rerank::AbstentionVerdict::ForceAbstain,
        answerable_probability_milli: Some(110),
        selected_category: None,
        category_confidence_milli: None,
        detected_facets: norma_core::JevSemanticFacetMask::EMPTY,
        compile_hints: Vec::new(),
        source: crate::jev_rerank::JevRerankSource::SystemOneLive,
        latency_ms: 8,
    };
    crate::service::jev_compile::apply_jev_verdict_with_query_for_test(
        "Did Orin rent a printing press during April 2022?",
        120,
        &mut polar_resp,
        &polar_verdict,
        &std::collections::BTreeMap::new(),
    );
    assert!(polar_resp.full_text.contains("verified_unanswerable=true"));
}
