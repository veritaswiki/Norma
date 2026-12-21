use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use norma_core::{JevSemanticFacet, JsonValue, parse_json_slice, to_json_string};

use super::*;
use crate::systemone_client::{
    DEFAULT_JEV_DECISION_MODEL, SystemOneClient, SystemOneClientConfig, SystemOneClientError,
};

struct KeepAliveMockServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept_count: Arc<AtomicUsize>,
    request_count: Arc<AtomicUsize>,
    handle: Option<JoinHandle<()>>,
}

impl KeepAliveMockServer {
    fn endpoint_url(&self) -> String {
        format!("http://{}/v1/systemone", self.addr)
    }

    fn spawn<F>(max_requests_per_conn: usize, handler: F) -> Self
    where
        F: Fn(usize, JsonValue) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind keepalive mock");
        let addr = listener.local_addr().expect("local addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let accept_count = Arc::new(AtomicUsize::new(0));
        let accept_bg = Arc::clone(&accept_count);
        let request_count = Arc::new(AtomicUsize::new(0));
        let req_bg = Arc::clone(&request_count);
        let handler = Arc::new(handler);

        let handle = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    break;
                };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                accept_bg.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));

                let mut handled_on_conn = 0usize;
                loop {
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let mut first_line = String::new();
                    match reader.read_line(&mut first_line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let mut content_len = 0usize;
                    let mut req_close = false;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.trim().eq_ignore_ascii_case("connection")
                                && v.to_ascii_lowercase().contains("close")
                            {
                                req_close = true;
                            }
                        }
                    }
                    let mut body_buf = vec![0u8; content_len];
                    if content_len > 0 && reader.read_exact(&mut body_buf).is_err() {
                        break;
                    }
                    let seq = req_bg.fetch_add(1, Ordering::SeqCst) + 1;
                    let req_json = parse_json_slice(&body_buf).unwrap_or(JsonValue::Null);
                    let (status, resp_body) = handler(seq, req_json);
                    handled_on_conn += 1;

                    let will_drop_after = handled_on_conn >= max_requests_per_conn;
                    let conn_hdr = if req_close { "close" } else { "keep-alive" };
                    let head = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {conn_hdr}\r\n\r\n",
                        resp_body.len()
                    );
                    if stream.write_all(head.as_bytes()).is_err()
                        || stream.write_all(resp_body.as_bytes()).is_err()
                        || stream.flush().is_err()
                    {
                        break;
                    }
                    if req_close || will_drop_after {
                        break;
                    }
                }
            }
        });

        Self {
            addr,
            stop,
            accept_count,
            request_count,
            handle: Some(handle),
        }
    }
}

impl Drop for KeepAliveMockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn mock_noul_json(prob: f64) -> String {
    format!(r#"{{"model":"jev-1.14.0","answers":{{"q1":{{"type":"noul","noul":{prob}}}}}}}"#)
}

#[test]
fn keepalive_pool_reuses_single_tcp_connection_across_multiple_rounds() {
    let srv = KeepAliveMockServer::spawn(16, |_seq, req| {
        assert_eq!(
            req.get("model").and_then(JsonValue::as_str),
            Some(DEFAULT_JEV_DECISION_MODEL)
        );
        (200, mock_noul_json(0.91))
    });

    let cfg = SystemOneClientConfig::new(srv.endpoint_url());
    let client = SystemOneClient::new(cfg);
    let q = vec![norma_core::SystemOneQuestionSpec::noul(
        "q1",
        "Check state",
        "yes",
        "no",
    )];

    for _ in 0..5 {
        let out = client
            .evaluate_batch("bike chain upgraded", &q)
            .expect("ok");
        assert_eq!(out.response.model, "jev-1.14.0");
        assert_eq!(
            out.response
                .answers
                .get("q1")
                .and_then(SystemOneAnswer::noul_milli),
            Some(910)
        );
        assert_eq!(out.attempts, 1);
    }
    assert_eq!(srv.request_count.load(Ordering::SeqCst), 5);
    assert_eq!(srv.accept_count.load(Ordering::SeqCst), 1);
}

#[test]
fn keepalive_pool_transparently_reconnects_after_server_drops_idle_stream() {
    let srv = KeepAliveMockServer::spawn(1, |seq, _req| {
        let p = if seq == 1 { 0.80 } else { 0.95 };
        (200, mock_noul_json(p))
    });

    let cfg = SystemOneClientConfig::new(srv.endpoint_url());
    let client = SystemOneClient::new(cfg);
    let q = vec![norma_core::SystemOneQuestionSpec::noul(
        "q1",
        "Check reconnect",
        "yes",
        "no",
    )];

    let first = client.evaluate_batch("round 1", &q).expect("round 1 ok");
    assert_eq!(
        first
            .response
            .answers
            .get("q1")
            .and_then(SystemOneAnswer::noul_milli),
        Some(800)
    );
    std::thread::sleep(Duration::from_millis(20));

    let second = client.evaluate_batch("round 2", &q).expect("round 2 ok");
    assert_eq!(
        second
            .response
            .answers
            .get("q1")
            .and_then(SystemOneAnswer::noul_milli),
        Some(950)
    );
    assert_eq!(second.attempts, 1);
    assert_eq!(srv.request_count.load(Ordering::SeqCst), 2);
    assert_eq!(srv.accept_count.load(Ordering::SeqCst), 2);
}

#[test]
fn wide_pool_top48_batch_rerank_choice_and_epoch_cache_invalidation() {
    let seen_question_counts = Arc::new(AtomicUsize::new(0));
    let seen_bg = Arc::clone(&seen_question_counts);

    let srv = KeepAliveMockServer::spawn(16, move |_seq, req| {
        let q_map = req
            .get("questions")
            .and_then(JsonValue::as_object)
            .expect("questions object");
        seen_bg.store(q_map.len(), Ordering::SeqCst);

        let mut answers = BTreeMap::new();
        let mut abst = BTreeMap::new();
        abst.insert("type".into(), JsonValue::from("noul"));
        abst.insert("noul".into(), JsonValue::from(0.94));
        answers.insert(JEV_Q_ANSWERABLE.into(), JsonValue::Object(abst));

        let mut cat = BTreeMap::new();
        cat.insert("type".into(), JsonValue::from("choice"));
        cat.insert("choice".into(), JsonValue::from("equipment"));
        cat.insert("confidence".into(), JsonValue::from(0.92));
        answers.insert(JEV_Q_CATEGORY.into(), JsonValue::Object(cat));

        for idx in 0..JEV_RERANK_MAX_CANDIDATES {
            let score = if idx == 41 {
                5.0
            } else if idx == 7 {
                4.2
            } else {
                1.4
            };
            let mut sc = BTreeMap::new();
            sc.insert("type".into(), JsonValue::from("score"));
            sc.insert("score".into(), JsonValue::from(score));
            sc.insert("confidence".into(), JsonValue::from(0.89));
            answers.insert(format!("c_{idx}"), JsonValue::Object(sc));
        }

        let mut root = BTreeMap::new();
        root.insert("model".into(), JsonValue::from("jev-1.14.0"));
        root.insert("answers".into(), JsonValue::Object(answers));
        (200, to_json_string(&JsonValue::Object(root)))
    });

    let client = Arc::new(SystemOneClient::new(SystemOneClientConfig::new(
        srv.endpoint_url(),
    )));
    let cache = Arc::new(EpochVerdictCache::new(64));
    let reranker = JevWidePoolReranker::new(client, Arc::clone(&cache));

    let candidates: Vec<JevRerankCandidate> = (0..55)
        .map(|i| JevRerankCandidate {
            id: format!("mem_{i:02}"),
            text: if i == 41 {
                "Upgraded road bicycle chain, 11-34 cassette, and GPS cycling computer.".into()
            } else {
                format!("Background note #{i} unrelated to drivetrain.")
            },
            timestamp_iso: Some("2026-04-12".into()),
            prior_score_milli: u16::try_from(950usize.saturating_sub(i * 10)).unwrap_or(100),
        })
        .collect();

    let mut req = JevRerankRequest {
        space_id: "default".into(),
        space_head_seq: 10,
        query: "What bicycle drivetrain upgrade did I install?".into(),
        question_date: Some("2026-05-01".into()),
        max_tokens: 1_200,
        candidates,
        category_options: vec!["equipment".into(), "travel".into(), "health".into()],
    };

    let res1 = reranker.rerank(&req);
    assert_eq!(res1.source, JevRerankSource::SystemOneLive);
    assert_eq!(res1.ranked.len(), JEV_RERANK_MAX_CANDIDATES);
    assert_eq!(seen_question_counts.load(Ordering::SeqCst), 50);
    assert_eq!(res1.ranked[0].id, "mem_41");
    assert_eq!(res1.ranked[0].jev_score_milli, Some(1_000));
    assert_eq!(res1.ranked[1].id, "mem_07");
    assert_eq!(res1.ranked[1].jev_score_milli, Some(800));
    assert_eq!(res1.abstention_verdict, AbstentionVerdict::ForceAnswer);
    assert_eq!(res1.answerable_probability_milli, Some(940));
    assert_eq!(res1.selected_category.as_deref(), Some("equipment"));
    assert_eq!(res1.category_confidence_milli, Some(920));
    assert!(
        res1.detected_facets
            .contains(JevSemanticFacet::EquipMaintenanceUpgrade)
    );
    assert!(
        res1.compile_hints
            .iter()
            .any(|h| h.starts_with("[!JEV_VERIFIED_ABSTENTION verdict=force_answer"))
    );
    assert!(
        res1.compile_hints
            .iter()
            .any(|h| h.starts_with("[!JEV_VERIFIED_TOP_EVIDENCE top=[mem_41:"))
    );

    let hit_started = Instant::now();
    let res2 = reranker.rerank(&req);
    let hit_elapsed = hit_started.elapsed();
    assert_eq!(res2.source, JevRerankSource::EpochCacheHit);
    assert_eq!(res2.ranked[0].id, "mem_41");
    assert_eq!(srv.request_count.load(Ordering::SeqCst), 1);
    assert!(
        hit_elapsed < Duration::from_millis(5),
        "epoch cache hit took unexpectedly long: {hit_elapsed:?}"
    );
    assert_eq!(cache.stats().hits, 1);

    req.space_head_seq = 11;
    let res3 = reranker.rerank(&req);
    assert_eq!(res3.source, JevRerankSource::SystemOneLive);
    assert_eq!(srv.request_count.load(Ordering::SeqCst), 2);
}

#[test]
fn abstention_guard_returns_force_abstain_when_evidence_insufficient() {
    let srv = KeepAliveMockServer::spawn(8, |_seq, _req| {
        (
            200,
            r#"{"model":"jev-1.14.0","answers":{"answerable_from_state":{"type":"noul","noul":0.08},"c_0":{"type":"score","score":1.0,"confidence":0.95}}}"#.to_string(),
        )
    });
    let client = Arc::new(SystemOneClient::new(SystemOneClientConfig::new(
        srv.endpoint_url(),
    )));
    let reranker = JevWidePoolReranker::new(client, Arc::new(EpochVerdictCache::default()));
    let req = JevRerankRequest {
        space_id: "default".into(),
        space_head_seq: 1,
        query: "What is my grandmother's secret cake temperature?".into(),
        question_date: None,
        max_tokens: 800,
        candidates: vec![JevRerankCandidate {
            id: "m1".into(),
            text: "Bought a new mechanical keyboard.".into(),
            timestamp_iso: None,
            prior_score_milli: 400,
        }],
        category_options: Vec::new(),
    };
    let res = reranker.rerank(&req);
    assert_eq!(res.abstention_verdict, AbstentionVerdict::ForceAbstain);
    assert_eq!(res.answerable_probability_milli, Some(80));
    assert!(
        res.compile_hints
            .iter()
            .any(|h| h.contains("verdict=force_abstain"))
    );
}

#[test]
fn offline_disabled_and_circuit_breaker_fallback_are_lossless_and_redact_credentials() {
    let disabled_client = Arc::new(SystemOneClient::new(SystemOneClientConfig::disabled()));
    let reranker =
        JevWidePoolReranker::new(disabled_client, Arc::new(EpochVerdictCache::default()));
    let req = JevRerankRequest {
        space_id: "infra-lab".into(),
        space_head_seq: 42,
        query: "Check NAS RAID array status".into(),
        question_date: None,
        max_tokens: 1_000,
        candidates: vec![
            JevRerankCandidate {
                id: "low_prior".into(),
                text: "Old note".into(),
                timestamp_iso: None,
                prior_score_milli: 300,
            },
            JevRerankCandidate {
                id: "high_prior".into(),
                text: "Synology ZFS RAID healthy".into(),
                timestamp_iso: None,
                prior_score_milli: 850,
            },
        ],
        category_options: Vec::new(),
    };

    let started = Instant::now();
    let offline = reranker.rerank(&req);
    assert_eq!(offline.source, JevRerankSource::DeterministicFallback);
    assert_eq!(offline.abstention_verdict, AbstentionVerdict::Neutral);
    assert_eq!(offline.latency_ms, 0);
    assert_eq!(offline.ranked[0].id, "high_prior");
    assert_eq!(offline.ranked[1].id, "low_prior");
    assert!(started.elapsed() < Duration::from_millis(5));

    let synthetic_token = format!("{}{}{}", "sk-", "test-canary-", "0123456789ABCDEFGH");
    let mut cfg = SystemOneClientConfig::new("http://127.0.0.1:1/v1/systemone");
    cfg.bearer = Some(synthetic_token.clone());
    cfg.timeout = Duration::from_millis(120);
    cfg.max_retries = 0;
    cfg.breaker_failure_threshold = 2;
    cfg.breaker_cooldown = Duration::from_secs(30);

    let debug_dump = format!("{cfg:?}");
    assert!(!debug_dump.contains(&synthetic_token));
    assert!(debug_dump.contains("[REDACTED]"));

    let failing_client = Arc::new(SystemOneClient::new(cfg));
    let q = vec![norma_core::SystemOneQuestionSpec::noul(
        "q1", "probe", "yes", "no",
    )];
    assert!(failing_client.evaluate_batch("state", &q).is_err());
    assert!(failing_client.evaluate_batch("state", &q).is_err());
    let third = failing_client.evaluate_batch("state", &q);
    assert!(matches!(
        third,
        Err(SystemOneClientError::CircuitOpen { .. })
    ));

    let breaker_reranker =
        JevWidePoolReranker::new(failing_client, Arc::new(EpochVerdictCache::default()));
    let fb = breaker_reranker.rerank(&req);
    assert_eq!(fb.source, JevRerankSource::DeterministicFallback);
    assert_eq!(fb.ranked[0].id, "high_prior");
}
