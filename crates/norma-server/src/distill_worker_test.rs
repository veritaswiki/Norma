use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, DECISION_QUESTION_KEY_SUPERSEDE,
    DISTILL_ACTOR_HARNESS, DISTILL_SYSTEM_PROMPT_V1, JsonValue, LifecycleState, ScopeKey, ToJson,
    WitnessKind, json_obj, parse_json, parse_json_slice, to_json_string,
};
use norma_store::{AssertRequest, NormaStore, PutBlobRequest, RecallRequest, TempDirGuard};

use super::*;

fn open_temp_store() -> (TempDirGuard, Arc<NormaStore>) {
    let dir = TempDirGuard::new("norma_distill_test").expect("temp dir");
    let store = Arc::new(NormaStore::open_dir(dir.path()).expect("open store"));
    (dir, store)
}

struct MockHttpGuard {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockHttpGuard {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn spawn<F>(handler: F) -> Self
    where
        F: Fn(JsonValue) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let addr = listener.local_addr().expect("local addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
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
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body_buf = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body_buf);
                }
                let req_json = parse_json_slice(&body_buf).unwrap_or(JsonValue::Null);
                let (status, resp_body) = handler(req_json);
                let reason = if status == 200 {
                    "OK"
                } else {
                    "Service Unavailable"
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(resp_body.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockHttpGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn noise_filter_blocks_diagnostic_log_blobs_with_zero_llm_calls() {
    let (_dir, store) = open_temp_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = Arc::clone(&calls);

    let srv = MockHttpGuard::spawn(move |_| {
        calls_srv.fetch_add(1, Ordering::SeqCst);
        (
            200,
            to_json_string(&json_obj!({
                "choices": [{ "message": { "content": "{\"atoms\":[]}" } }]
            })),
        )
    });

    let mut diag_req = PutBlobRequest {
        space_id: "infra-lab".into(),
        kind: BlobKind::DiagnosticLog,
        hint: "daemon stderr".into(),
        data: b"Remember this: raw diagnostic log should always be skipped".to_vec(),
        actor_harness: "dsh".into(),
        actor_agent: "agent".into(),
        session_id: "sess-noise".into(),
        now_ms: Some(1_796_980_000_000),
    };
    store.put_blob(diag_req.clone()).expect("put diag blob");

    diag_req.kind = BlobKind::TextUtf8;
    diag_req.hint = "chatter".into();
    diag_req.data = b"ok thanks!".to_vec();
    store.put_blob(diag_req).expect("put chatter blob");

    let cfg = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", srv.base_url()),
        "deepseek-v4.1-flash",
    );
    let worker = DistillWorker::new(Arc::clone(&store), cfg);
    let report = worker.run_once();

    assert_eq!(report.scanned_events, 2);
    assert_eq!(report.skipped_noise, 2);
    assert_eq!(report.distill_calls, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(worker.cursor_seq(), report.end_seq);
    assert!(report.end_seq >= 2);
}

#[test]
fn frozen_static_prefix_invariant_and_relative_date_normalization_across_batches() {
    let (_dir, store) = open_temp_store();
    let seen_system_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_system_prompts);

    let srv = MockHttpGuard::spawn(move |body| {
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        let sys = msgs
            .first()
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default()
            .to_string();
        seen_srv.lock().expect("lock").push(sys);

        let user_text = msgs
            .get(1)
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default();
        let user_json = parse_json(user_text).unwrap_or(JsonValue::Null);
        let first = user_json["items"]
            .as_array()
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(JsonValue::Null);
        let seq = first["source_event_seq"].as_u64().unwrap_or(0);
        let bid = first["source_blob_id"].as_str().unwrap_or_default();
        let txt = first["text"].as_str().unwrap_or_default();

        let content = if txt.contains("migrated") {
            json_obj!({
                "atoms": [{
                    "subject": "norma",
                    "slot": "migration_event",
                    "cardinality": "set",
                    "value": "migrated yesterday to pure-Rust kernel",
                    "confidence": 0.93f64,
                    "source_event_seq": seq,
                    "source_blob_id": bid
                }]
            })
        } else {
            json_obj!({
                "atoms": [{
                    "subject": "norma",
                    "slot": "release_plan",
                    "cardinality": "set",
                    "value": "launch tomorrow morning",
                    "confidence": 0.90f64,
                    "source_event_seq": seq,
                    "source_blob_id": bid
                }]
            })
        };
        (
            200,
            to_json_string(&json_obj!({
                "choices": [{
                    "message": { "content": (to_json_string(&content)) }
                }]
            })),
        )
    });

    let blob_a = store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "batch-a".into(),
            data: b"Decision: Norma migrated yesterday to zero-python microkernel.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-a".into(),
            now_ms: Some(1_796_980_000_000),
        })
        .expect("put blob a");

    let cfg = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", srv.base_url()),
        "deepseek-v4.1-flash",
    );
    let worker = DistillWorker::new(Arc::clone(&store), cfg);

    let r1 = worker.run_once();
    assert_eq!(r1.distill_calls, 1);
    assert_eq!(r1.written_atoms, 1);
    assert_eq!(r1.errors, 0);

    let r_echo = worker.run_once();
    assert_eq!(r_echo.distill_calls, 0);
    assert_eq!(r_echo.written_atoms, 0);

    let blob_b = store
        .put_blob(PutBlobRequest {
            space_id: "team-doc".into(),
            kind: BlobKind::TextUtf8,
            hint: "batch-b".into(),
            data: b"Remember this: launch tomorrow morning for milestone B.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-b".into(),
            now_ms: Some(1_799_107_200_000),
        })
        .expect("put blob b");

    let r2 = worker.run_once();
    assert_eq!(r2.distill_calls, 1);
    assert_eq!(r2.written_atoms, 1);
    assert_eq!(r2.errors, 0);
    assert_eq!(r1.prefix_blake3, r2.prefix_blake3);

    let prompts = seen_system_prompts.lock().expect("lock");
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0].as_bytes(), prompts[1].as_bytes());
    assert_eq!(prompts[0].as_bytes(), DISTILL_SYSTEM_PROMPT_V1.as_bytes());

    let recall_a = store
        .recall(&RecallRequest::new("infra-lab", "norma migration_event"))
        .expect("recall a");
    let derived_a = recall_a
        .hits
        .iter()
        .find(|h| {
            matches!(
                &h.atom.kind,
                AtomKind::State { value: AtomValue::Literal(v), .. } if v.contains("2026-12-10")
            )
        })
        .expect("derived atom with normalized 2026-12-10");
    assert!(derived_a.atom.deref_blobs.contains(&blob_a.blob_id));

    let slice_a = store
        .get_blob_slice(&blob_a.blob_id, 0, 4096)
        .expect("original blob a lossless");
    assert_eq!(
        slice_a.text_utf8.as_deref(),
        Some("Decision: Norma migrated yesterday to zero-python microkernel.")
    );

    let recall_b = store
        .recall(&RecallRequest::new("team-doc", "norma release_plan"))
        .expect("recall b");
    let derived_b = recall_b
        .hits
        .iter()
        .find(|h| {
            matches!(
                &h.atom.kind,
                AtomKind::State { value: AtomValue::Literal(v), .. } if v.contains("2027-01-06")
            )
        })
        .expect("derived atom with normalized 2027-01-06");
    assert!(derived_b.atom.deref_blobs.contains(&blob_b.blob_id));
}

#[test]
fn lossless_blob_anchor_never_overwritten_on_additive_distill() {
    let (_dir, store) = open_temp_store();
    let blob = store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "raw evidence".into(),
            data: b"Remember this: primary database uses SQLite WAL mode.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-anchor".into(),
            now_ms: Some(1_796_980_000_000),
        })
        .expect("put blob");

    let mut anchor_req = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "norma".into(),
            slot: "storage_engine".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::BlobRef(blob.blob_id.clone()),
        },
        WitnessKind::ToolReceipt,
    );
    anchor_req.deref_blobs = vec![blob.blob_id.clone()];
    anchor_req.now_ms = Some(1_796_980_001_000);
    let anchor_resp = store.assert_atom(anchor_req).expect("assert raw anchor");

    let bid_srv = blob.blob_id.clone();
    let srv = MockHttpGuard::spawn(move |body| {
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        let user_text = msgs
            .get(1)
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default();
        let user_json = parse_json(user_text).unwrap_or(JsonValue::Null);
        let seq = user_json["items"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|i| i["source_event_seq"].as_u64())
            .unwrap_or(1);
        let content = json_obj!({
            "atoms": [{
                "subject": "norma",
                "slot": "storage_engine",
                "cardinality": "set",
                "value": "SQLite WAL mode",
                "confidence": 0.95f64,
                "source_event_seq": seq,
                "source_blob_id": (bid_srv.as_str())
            }]
        });
        (
            200,
            to_json_string(&json_obj!({
                "choices": [{ "message": { "content": (to_json_string(&content)) } }]
            })),
        )
    });

    let cfg = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", srv.base_url()),
        "deepseek-v4.1-flash",
    );
    let worker = DistillWorker::new(Arc::clone(&store), cfg);
    let report = worker.run_once();
    assert_eq!(report.written_atoms, 1);
    assert_eq!(report.superseded_atoms, 0);

    let anchor_after = store
        .get_atom(&anchor_resp.atom.atom_id)
        .expect("load anchor")
        .expect("anchor exists");
    assert_eq!(anchor_after.status, LifecycleState::Active);
    assert_eq!(
        anchor_after.kind,
        AtomKind::State {
            subject: "norma".into(),
            slot: "storage_engine".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::BlobRef(blob.blob_id.clone()),
        }
    );

    let evs = store
        .inspect_events(Some("infra-lab"), None, 50)
        .expect("inspect events");
    let derived_ev = evs
        .iter()
        .find(|e| e.actor_harness == DISTILL_ACTOR_HARNESS)
        .expect("derived event");
    assert!(
        derived_ev.witness_ref.contains(&blob.blob_id),
        "unexpected witness_ref: {}",
        derived_ev.witness_ref
    );
}

#[test]
fn decision_model_arbitrates_single_supersession_vs_set_coexistence() {
    let (_dir, store) = open_temp_store();

    let mut old_single = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "norma".into(),
            slot: "embed_backend".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("python-adapter".into()),
        },
        WitnessKind::Corroboration,
    );
    old_single.now_ms = Some(1_796_900_000_000);
    let old_single_resp = store.assert_atom(old_single).expect("seed old single");

    let mut old_hobby = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "alex".into(),
            slot: "hobby".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("photography".into()),
        },
        WitnessKind::Corroboration,
    );
    old_hobby.now_ms = Some(1_796_900_001_000);
    let old_hobby_resp = store.assert_atom(old_hobby).expect("seed old hobby");
    let seed_cursor = old_hobby_resp.event_seq;

    let llm_srv = MockHttpGuard::spawn(|body| {
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        let user_text = msgs
            .get(1)
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default();
        let user_json = parse_json(user_text).unwrap_or(JsonValue::Null);
        let first = user_json["items"]
            .as_array()
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(JsonValue::Null);
        let seq = first["source_event_seq"].as_u64().unwrap_or(0);
        let bid = first["source_blob_id"].as_str().unwrap_or_default();
        let txt = first["text"].as_str().unwrap_or_default();
        let content = if txt.contains("llama-cpp") {
            json_obj!({
                "atoms": [{
                    "subject": "norma",
                    "slot": "embed_backend",
                    "cardinality": "single",
                    "value": "llama-cpp-sidecar",
                    "confidence": 0.92f64,
                    "source_event_seq": seq,
                    "source_blob_id": bid
                }]
            })
        } else {
            json_obj!({
                "atoms": [{
                    "subject": "alex",
                    "slot": "hobby",
                    "cardinality": "single",
                    "value": "cycling",
                    "confidence": 0.90f64,
                    "source_event_seq": seq,
                    "source_blob_id": bid
                }]
            })
        };
        (
            200,
            to_json_string(&json_obj!({
                "choices": [{ "message": { "content": (to_json_string(&content)) } }]
            })),
        )
    });

    let dec_reqs_sup: Arc<Mutex<Vec<JsonValue>>> = Arc::new(Mutex::new(Vec::new()));
    let dec_reqs_sup_srv = Arc::clone(&dec_reqs_sup);
    let dec_srv_sup = MockHttpGuard::spawn(move |body| {
        dec_reqs_sup_srv.lock().expect("lock").push(body);
        (
            200,
            to_json_string(&json_obj!({
                "model": DEFAULT_DECISION_MODEL,
                "answers": {
                    (DECISION_QUESTION_KEY_SUPERSEDE): {
                        "type": "noul",
                        "noul": 0.94f64,
                        "confidence": 0.95f64
                    }
                }
            })),
        )
    });

    let blob1 = store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "backend switch".into(),
            data: b"We switched to llama-cpp-sidecar for Norma embeddings.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-arb-1".into(),
            now_ms: Some(1_796_980_010_000),
        })
        .expect("put blob 1");

    let mut cfg1 = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", llm_srv.base_url()),
        "deepseek-v4.1-flash",
    );
    cfg1.decision_url = Some(format!("{}/v1/systemone", dec_srv_sup.base_url()));
    let worker1 = DistillWorker::new(Arc::clone(&store), cfg1);
    worker1.set_cursor_seq(seed_cursor);

    let r1 = worker1.run_once();
    assert_eq!(r1.arbitration_calls, 1);
    assert_eq!(r1.arbitration_fallbacks, 0);
    assert_eq!(r1.written_atoms, 1);
    assert_eq!(r1.superseded_atoms, 1);

    let old_after = store
        .get_atom(&old_single_resp.atom.atom_id)
        .expect("get old single")
        .expect("old exists");
    assert_eq!(old_after.status, LifecycleState::Superseded);
    let new_id = old_after.superseded_by.expect("superseded_by");
    let new_atom = store
        .get_atom(&new_id)
        .expect("get new atom")
        .expect("new exists");
    assert_eq!(new_atom.status, LifecycleState::Active);
    assert!(new_atom.deref_blobs.contains(&blob1.blob_id));

    let captured_sup = dec_reqs_sup.lock().expect("lock");
    assert_eq!(captured_sup.len(), 1);
    assert!(captured_sup[0]["questions"][DECISION_QUESTION_KEY_SUPERSEDE].is_object());

    let dec_srv_set = MockHttpGuard::spawn(|_| {
        (
            200,
            to_json_string(&json_obj!({
                "model": DEFAULT_DECISION_MODEL,
                "answers": {
                    (DECISION_QUESTION_KEY_SUPERSEDE): {
                        "type": "noul",
                        "noul": 0.12f64,
                        "confidence": 0.91f64
                    }
                }
            })),
        )
    });

    let _blob2 = store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "hobby note".into(),
            data: b"I prefer weekend cycling in addition to photography.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-arb-2".into(),
            now_ms: Some(1_796_980_020_000),
        })
        .expect("put blob 2");

    let mut cfg2 = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", llm_srv.base_url()),
        "deepseek-v4.1-flash",
    );
    cfg2.decision_url = Some(format!("{}/v1/systemone", dec_srv_set.base_url()));
    let worker2 = DistillWorker::new(Arc::clone(&store), cfg2);
    worker2.set_cursor_seq(r1.end_seq);

    let r2 = worker2.run_once();
    assert_eq!(r2.arbitration_calls, 1);
    assert_eq!(r2.arbitration_fallbacks, 0);
    assert_eq!(r2.written_atoms, 1);
    assert_eq!(r2.superseded_atoms, 0);

    let hobby_old_after = store
        .get_atom(&old_hobby_resp.atom.atom_id)
        .expect("get old hobby")
        .expect("old hobby exists");
    assert_eq!(hobby_old_after.status, LifecycleState::Active);

    let recall_hobby = store
        .recall(&RecallRequest::new("infra-lab", "alex hobby cycling"))
        .expect("recall hobby");
    assert!(recall_hobby.hits.iter().any(|h| {
        matches!(
            &h.atom.kind,
            AtomKind::State {
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(v),
                ..
            } if v == "cycling"
        )
    }));
}

#[test]
fn decision_model_503_and_unreachable_use_bounded_retries_and_fallback() {
    let (_dir, store) = open_temp_store();

    let mut seed_a = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "norma".into(),
            slot: "mode".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("legacy".into()),
        },
        WitnessKind::Corroboration,
    );
    seed_a.now_ms = Some(1_796_900_000_000);
    let seed_a_resp = store.assert_atom(seed_a).expect("seed a");

    let mut seed_b = AssertRequest::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "norma".into(),
            slot: "tags".into(),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal("rust".into()),
        },
        WitnessKind::Corroboration,
    );
    seed_b.now_ms = Some(1_796_900_001_000);
    let seed_b_resp = store.assert_atom(seed_b).expect("seed b");

    let llm_srv = MockHttpGuard::spawn(|body| {
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        let user_text = msgs
            .get(1)
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default();
        let user_json = parse_json(user_text).unwrap_or(JsonValue::Null);
        let first = user_json["items"]
            .as_array()
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(JsonValue::Null);
        let seq = first["source_event_seq"].as_u64().unwrap_or(0);
        let bid = first["source_blob_id"].as_str().unwrap_or_default();
        let txt = first["text"].as_str().unwrap_or_default();
        let content = if txt.contains("pure-rust") {
            json_obj!({
                "atoms": [{
                    "subject": "norma",
                    "slot": "mode",
                    "cardinality": "single",
                    "value": "pure-rust",
                    "confidence": 0.91f64,
                    "source_event_seq": seq,
                    "source_blob_id": bid
                }]
            })
        } else {
            json_obj!({
                "atoms": [{
                    "subject": "norma",
                    "slot": "tags",
                    "cardinality": "single",
                    "value": "zero-python",
                    "confidence": 0.88f64,
                    "source_event_seq": seq,
                    "source_blob_id": bid
                }]
            })
        };
        (
            200,
            to_json_string(&json_obj!({
                "choices": [{ "message": { "content": (to_json_string(&content)) } }]
            })),
        )
    });

    let fail_attempts = Arc::new(AtomicUsize::new(0));
    let fail_attempts_srv = Arc::clone(&fail_attempts);
    let dec_503_srv = MockHttpGuard::spawn(move |_| {
        fail_attempts_srv.fetch_add(1, Ordering::SeqCst);
        (503, "overloaded".to_string())
    });

    store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "mode change".into(),
            data: b"Decision: Norma switched to pure-rust mode.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-fb-1".into(),
            now_ms: Some(1_796_980_030_000),
        })
        .expect("put blob mode");

    let mut cfg = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", llm_srv.base_url()),
        "deepseek-v4.1-flash",
    );
    cfg.decision_url = Some(format!("{}/v1/systemone", dec_503_srv.base_url()));
    cfg.max_retries = 2;
    cfg.retry_base_delay = Duration::from_millis(5);
    let worker = DistillWorker::new(Arc::clone(&store), cfg);
    worker.set_cursor_seq(seed_b_resp.event_seq);

    let r1 = worker.run_once();
    assert_eq!(fail_attempts.load(Ordering::SeqCst), 3);
    assert_eq!(r1.arbitration_calls, 1);
    assert_eq!(r1.arbitration_fallbacks, 1);
    assert_eq!(r1.written_atoms, 1);
    assert_eq!(r1.superseded_atoms, 1);
    assert_eq!(r1.errors, 0);

    let old_a = store
        .get_atom(&seed_a_resp.atom.atom_id)
        .expect("old a")
        .expect("exists");
    assert_eq!(old_a.status, LifecycleState::Superseded);

    let closed_listener = TcpListener::bind("127.0.0.1:0").expect("temp port");
    let closed_addr = closed_listener.local_addr().expect("addr");
    drop(closed_listener);

    store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "tag addition".into(),
            data: b"Architecture invariant: add zero-python tag.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-fb-2".into(),
            now_ms: Some(1_796_980_040_000),
        })
        .expect("put blob tag");

    let mut cfg_unreach = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", llm_srv.base_url()),
        "deepseek-v4.1-flash",
    );
    cfg_unreach.decision_url = Some(format!("http://{closed_addr}/v1/systemone"));
    cfg_unreach.max_retries = 1;
    cfg_unreach.retry_base_delay = Duration::from_millis(5);
    let worker_unreach = DistillWorker::new(Arc::clone(&store), cfg_unreach);
    worker_unreach.set_cursor_seq(r1.end_seq);

    let r2 = worker_unreach.run_once();
    assert_eq!(r2.arbitration_calls, 1);
    assert_eq!(r2.arbitration_fallbacks, 1);
    assert_eq!(r2.written_atoms, 1);
    assert_eq!(r2.superseded_atoms, 0);
    assert_eq!(r2.errors, 0);

    let old_b = store
        .get_atom(&seed_b_resp.atom.atom_id)
        .expect("old b")
        .expect("exists");
    assert_eq!(old_b.status, LifecycleState::Active);
}

#[test]
fn fast_write_path_stays_decoupled_from_slow_async_distill() {
    let (_dir, store) = open_temp_store();
    let slow_srv = MockHttpGuard::spawn(|_| {
        std::thread::sleep(Duration::from_millis(250));
        (
            200,
            to_json_string(&json_obj!({
                "choices": [{ "message": { "content": "{\"atoms\":[]}" } }]
            })),
        )
    });

    let mut cfg = DistillWorkerConfig::new(
        format!("{}/v1/chat/completions", slow_srv.base_url()),
        "deepseek-v4.1-flash",
    );
    cfg.poll_interval = Duration::from_millis(100);
    let bg_handle = spawn_distill_worker(Arc::clone(&store), cfg);

    let started = Instant::now();
    let _blob = store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "fast write".into(),
            data: b"Remember this: fast write path must never block on LLM.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-fast".into(),
            now_ms: Some(1_796_980_050_000),
        })
        .expect("fast put_blob");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(100),
        "fast write path took {elapsed:?}"
    );

    bg_handle.shutdown();
}

#[test]
fn parse_sync_delta_page_parses_forward_ordered_events() {
    let (_dir, store) = open_temp_store();
    store
        .put_blob(PutBlobRequest {
            space_id: "infra-lab".into(),
            kind: BlobKind::TextUtf8,
            hint: "delta".into(),
            data: b"Decision: test sync delta page parsing.".to_vec(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-delta".into(),
            now_ms: Some(1_796_980_060_000),
        })
        .expect("put blob");
    let events = store.inspect_events(None, None, 10).expect("events");
    let payload = to_json_string(&json_obj!({
        "head_seq": (events.last().map_or(0u64, |e| e.seq)),
        "events": (events.to_json()),
    }));
    let parsed = parse_sync_delta_page(&payload).expect("parse delta");
    assert_eq!(parsed.events.len(), 1);
    assert_eq!(parsed.head_seq, parsed.events[0].seq);
}

#[test]
fn consolidator_default_off_and_e0_quarantine_isolation_and_redaction() {
    let (_dir, store) = open_temp_store();
    let synthetic_secret = format!("{}{}{}", "sk-", "live-canary", "9876543210abcdef9876543210");

    let mut off_cfg = DistillWorkerConfig::deterministic();
    off_cfg.mode = ConsolidatorMode::Off;
    let off_worker = DistillWorker::new(Arc::clone(&store), off_cfg);

    store
        .put_blob(PutBlobRequest {
            space_id: "eval-iso".into(),
            kind: BlobKind::TextUtf8,
            hint: "user update".into(),
            data: format!("User: I moved to Kyoto yesterday and my secret is {synthetic_secret}.")
                .into_bytes(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-iso".into(),
            now_ms: Some(1_796_980_000_000),
        })
        .expect("put blob");

    let off_rep = off_worker.run_once();
    assert_eq!(off_rep.scanned_events, 0);
    assert_eq!(off_rep.written_atoms, 0);

    let e0_req = AssertRequest::new(
        "eval-iso",
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:e0".into(),
            slot: "draft".into(),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal("User: I moved to Atlantis today.".into()),
        },
        WitnessKind::ModelAssertion,
    );
    let e0_resp = store.assert_atom(e0_req).expect("e0 assert");
    assert_eq!(e0_resp.atom.status, LifecycleState::Quarantine);

    let worker = DistillWorker::new(Arc::clone(&store), DistillWorkerConfig::deterministic());
    let rep = worker.run_once();
    assert!(rep.written_atoms >= 1);
    assert_eq!(rep.errors, 0);

    let mut recall_req = RecallRequest::new("eval-iso", "Kyoto Atlantis residence");
    recall_req.limit = 64;
    let recall = store.recall(&recall_req).expect("recall");
    assert!(
        recall.hits.iter().any(|h| {
            matches!(&h.atom.kind, AtomKind::State { value: AtomValue::Literal(v), .. } if v.contains("Kyoto") && v.contains("2026-12-10"))
        }),
        "expected consolidated residence with resolved ISO date"
    );
    for hit in &recall.hits {
        if let AtomKind::State {
            value: AtomValue::Literal(v),
            ..
        } = &hit.atom.kind
        {
            assert!(
                !v.contains(&synthetic_secret),
                "secret leaked into consolidated atom"
            );
            assert!(
                !v.contains("Atlantis"),
                "E0 quarantined source must not consolidate"
            );
        }
        assert!(
            hit.atom.token_len <= 120,
            "consolidated atom exceeded 120 tokens: {}",
            hit.atom.token_len
        );
    }
}

#[test]
fn consolidator_knowledge_update_supersession_meets_90pct_bar() {
    let (_dir, store) = open_temp_store();
    let worker = DistillWorker::new(Arc::clone(&store), DistillWorkerConfig::deterministic());

    let cases: &[(&str, &str, &str, &str, &str)] = &[
        (
            "ku-01",
            "User: I live in Boston.",
            "User: I moved to Seattle yesterday.",
            "Where does user live now? residence",
            "Seattle",
        ),
        (
            "ku-02",
            "User: I work at AcmeCorp.",
            "User: I switched jobs to DeepRustLabs today.",
            "Where does user work now? occupation",
            "DeepRustLabs",
        ),
        (
            "ku-03",
            "User: My budget is 1200 USD.",
            "User: My budget increased to 2400 USD.",
            "What is user budget now?",
            "2400",
        ),
        (
            "ku-04",
            "User: My salary is 95000.",
            "User: My salary increased to 135000.",
            "What is user salary now?",
            "135000",
        ),
        (
            "ku-05",
            "User: The price is 49 dollars.",
            "User: The price dropped to 29 dollars.",
            "What is the current price?",
            "29",
        ),
        (
            "ku-06",
            "User: My phone number is 555-0101.",
            "User: My new phone is 555-0999.",
            "What is user phone number?",
            "555-0999",
        ),
        (
            "ku-07",
            "User: My email is old@example.org.",
            "User: My new email is fresh@example.org.",
            "What is user email?",
            "fresh@example.org",
        ),
        (
            "ku-08",
            "Alice: I live in Austin.",
            "Alice: I relocated to Denver.",
            "Where does Alice live residence?",
            "Denver",
        ),
        (
            "ku-09",
            "Norma: active config using LegacyEngineV1.",
            "Norma: switched to ZeroVecMicrokernelV5.",
            "What active_config is Norma using?",
            "ZeroVecMicrokernelV5",
        ),
        (
            "ku-10",
            "User: 我现在住在上海。",
            "User: 我昨天搬到了杭州。",
            "user residence 杭州 住在哪里",
            "杭州",
        ),
    ];

    let mut passed = 0usize;
    let mut superseded_total = 0usize;
    for (idx, (space, old_msg, new_msg, query, expected_new)) in cases.iter().enumerate() {
        let base_ts = 1_796_980_000_000i64 + (idx as i64) * 86_400_000;
        store
            .put_blob(PutBlobRequest {
                space_id: (*space).into(),
                kind: BlobKind::TextUtf8,
                hint: format!("turn1-{space}"),
                data: old_msg.as_bytes().to_vec(),
                actor_harness: "dsh".into(),
                actor_agent: "agent".into(),
                session_id: format!("sess-{space}"),
                now_ms: Some(base_ts),
            })
            .expect("put old");
        let _ = worker.run_once();

        store
            .put_blob(PutBlobRequest {
                space_id: (*space).into(),
                kind: BlobKind::TextUtf8,
                hint: format!("turn2-{space}"),
                data: new_msg.as_bytes().to_vec(),
                actor_harness: "dsh".into(),
                actor_agent: "agent".into(),
                session_id: format!("sess-{space}"),
                now_ms: Some(base_ts + 3_600_000),
            })
            .expect("put new");
        let rep2 = worker.run_once();
        superseded_total = superseded_total.saturating_add(rep2.superseded_atoms);

        let mut creq = norma_store::CompileRequest::new(*space);
        creq.query = (*query).into();
        creq.budget_tokens = 1_200;
        let compile = store.compile(creq).expect("compile bare kernel");
        if compile.full_text.contains(expected_new) {
            passed += 1;
        }
    }

    assert!(
        superseded_total >= 9,
        "expected >= 9 G14 supersession edges, got {superseded_total}"
    );
    assert!(
        passed * 100 >= cases.len() * 90,
        "knowledge-update accuracy below 90%: {passed}/{}",
        cases.len()
    );
}

#[test]
fn consolidator_single_session_preference_partition_meets_80pct_bar() {
    let (_dir, store) = open_temp_store();
    let worker = DistillWorker::new(Arc::clone(&store), DistillWorkerConfig::deterministic());

    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "pref-01",
            "User: I am allergic to peanuts and prefer vegan sushi.",
            "Recommend a dinner restaurant for me based on my preference",
            "peanuts",
        ),
        (
            "pref-02",
            "User: Please keep it concise with bullet points, no fluff.",
            "How should you format answers according to my preference?",
            "concise",
        ),
        (
            "pref-03",
            "User: I always use Neovim in dark mode for Rust projects.",
            "What editor tool do I prefer?",
            "Neovim",
        ),
        (
            "pref-04",
            "User: I prefer window seats on long flights.",
            "Book a flight considering my travel preference",
            "window seats",
        ),
        (
            "pref-05",
            "User: I really enjoy sci-fi books and jazz music.",
            "Suggest weekend media matching my preference",
            "sci-fi",
        ),
        (
            "pref-06",
            "User: I am a night owl and dislike early morning meetings.",
            "Schedule a meeting respecting my schedule preference",
            "night owl",
        ),
        (
            "pref-07",
            "User: 我对花生过敏，平时吃素，优先推荐清淡食物。",
            "帮我推荐午餐，注意我的饮食偏好 preference",
            "花生过敏",
        ),
        (
            "pref-08",
            "User: 以后回复太啰嗦我就不看了，直接给结论和简洁要点。",
            "回答风格偏好 preference",
            "直接给结论",
        ),
    ];

    let mut passed = 0usize;
    let mut partition_hits = 0usize;
    for (space, msg, query, expected) in cases {
        store
            .put_blob(PutBlobRequest {
                space_id: (*space).into(),
                kind: BlobKind::TextUtf8,
                hint: format!("pref-{space}"),
                data: msg.as_bytes().to_vec(),
                actor_harness: "dsh".into(),
                actor_agent: "agent".into(),
                session_id: format!("sess-{space}"),
                now_ms: Some(1_796_980_000_000),
            })
            .expect("put pref blob");
        let rep = worker.run_once();
        assert!(
            rep.preference_atoms >= 1,
            "expected preference atom for {space}"
        );

        let recall = store
            .recall(&RecallRequest::new(*space, "user:profile preference"))
            .expect("recall pref");
        if recall.hits.iter().any(|h| {
            norma_core::classify_pinned_partition(&h.atom)
                == norma_core::PinnedPartition::UserProfilePreference
        }) {
            partition_hits += 1;
        }

        let mut creq = norma_store::CompileRequest::new(*space);
        creq.query = (*query).into();
        creq.budget_tokens = 1_200;
        let compile = store.compile(creq).expect("compile bare kernel");
        if compile.full_text.contains(expected) {
            passed += 1;
        }
    }

    assert_eq!(
        partition_hits,
        cases.len(),
        "all preference atoms must mount UserProfilePreference"
    );
    assert!(
        passed * 100 >= cases.len() * 80,
        "single-session-preference accuracy below 80%: {passed}/{}",
        cases.len()
    );
}

#[test]
fn consolidator_long_document_chapter_folding_doctree_meets_75pct_lru_bar() {
    let (_dir, store) = open_temp_store();
    let worker = DistillWorker::new(Arc::clone(&store), DistillWorkerConfig::deterministic());

    let filler = "Routine observation logs were archived cleanly without incident across the relay stations. ".repeat(8);
    let long_doc = format!(
        "# Expedition Chronicle\n\n\
         ## Chapter 1 Departure\n\
         Captain Mara departed HarborSeven on 2026-01-12 aboard Icebreaker Aurora with 14 crew members. {filler}\n\n\
         ## Chapter 2 Storm Crossing\n\
         During the gale Mara discovered a magnetic anomaly near RidgeDelta and decided to reroute north. {filler}\n\n\
         ## Chapter 3 Frozen Outpost\n\
         At OutpostNine engineer Lin revealed that ReactorCore7 had failed because coolant valves froze solid. {filler}\n\n\
         ## Chapter 4 Recovery\n\
         Finally Mara and Lin replaced the thermal manifold with TitaniumBypass9 and restored full power on 2026-02-04. {filler}\n"
    );

    store
        .put_blob(PutBlobRequest {
            space_id: "lru-book".into(),
            kind: BlobKind::TextUtf8,
            hint: "chronicle".into(),
            data: long_doc.into_bytes(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-lru".into(),
            now_ms: Some(1_796_980_000_000),
        })
        .expect("put long doc");

    let rep = worker.run_once();
    assert!(
        rep.folded_narrative_nodes >= 4,
        "expected >= 4 folded chapter narrative nodes, got {}",
        rep.folded_narrative_nodes
    );

    let queries: &[(&str, &str)] = &[
        ("Who departed HarborSeven aboard Icebreaker Aurora?", "Mara"),
        ("What happened near RidgeDelta during the storm?", "anomaly"),
        ("Why did ReactorCore7 fail at OutpostNine?", "ReactorCore7"),
        (
            "How did Mara and Lin restore power in Chapter 4?",
            "TitaniumBypass9",
        ),
    ];
    let mut hits = 0usize;
    for (q, expected) in queries {
        let mut creq = norma_store::CompileRequest::new("lru-book");
        creq.query = (*q).into();
        creq.budget_tokens = 1_200;
        let compile = store.compile(creq).expect("compile lru");
        if compile.full_text.contains(expected) {
            hits += 1;
        }
    }
    assert!(
        hits * 100 >= queries.len() * 75,
        "LRU accuracy below 75%: {hits}/{}",
        queries.len()
    );
}

#[test]
fn consolidator_routes_preferences_to_stratum0_doctree_arc_anchors_and_rare_entities() {
    let (_dir, store) = open_temp_store();
    let filler =
        "Regular status meetings occurred every Friday morning with the engineering group. "
            .repeat(10);
    let doc = format!(
        "# Field Notes\n\n\
         User: I prefer concise bullet points and I am allergic to peanuts.\n\
         User: Remember that satellite beacon Zephyr-941 transmitted telemetry from Station Borealis.\n\n\
         ## Chapter 1 Arrival\n\
         Director Chen arrived at Station Borealis on 2026-03-01 to inspect the antenna array. {filler}\n\n\
         ## Chapter 2 Calibration\n\
         Finally Chen recalibrated Zephyr-941 and verified nominal signal lock. {filler}\n"
    );

    store
        .put_blob(PutBlobRequest {
            space_id: "v2-bridge".into(),
            kind: BlobKind::TextUtf8,
            hint: "field-notes".into(),
            data: doc.into_bytes(),
            actor_harness: "dsh".into(),
            actor_agent: "agent".into(),
            session_id: "sess-v2".into(),
            now_ms: Some(1_796_980_000_000),
        })
        .expect("put doc blob");

    let rep = crate::distill_worker::consolidate_space_events_deterministic(
        &store,
        Some("v2-bridge"),
        0,
        64,
    );
    assert!(rep.preference_atoms >= 1);
    assert!(rep.folded_narrative_nodes >= 2);

    let atoms = store
        .list_all_atoms_in_space("v2-bridge")
        .expect("list space atoms");
    let has_doctree_arc_with_blob_span = atoms.iter().any(|a| {
        matches!(
            &a.kind,
            norma_core::AtomKind::State {
                subject,
                slot,
                value: norma_core::AtomValue::Literal(v),
                ..
            } if subject.starts_with("doc:")
                && slot.starts_with("dt_arc_")
                && v.contains("@blob:")
                && v.contains("..")
        )
    });
    assert!(
        has_doctree_arc_with_blob_span,
        "expected dt_arc_* node mounted on DocTree top level with @blob byte span anchor"
    );

    let has_rare_verbatim = atoms.iter().any(|a| {
        matches!(
            &a.kind,
            norma_core::AtomKind::State {
                subject,
                slot,
                value: norma_core::AtomValue::Literal(v),
                ..
            } if subject.starts_with("entity:")
                && slot == "verbatim_entity"
                && (v.contains("Zephyr-941") || v.contains("Station Borealis"))
        )
    });
    assert!(
        has_rare_verbatim,
        "expected high-IDF rare entity verbatim_entity atom"
    );

    let mut creq = norma_store::CompileRequest::new("v2-bridge");
    creq.query = "What is the status of Zephyr-941?".into();
    creq.budget_tokens = 1_200;
    let c1 = store.compile(creq.clone()).expect("first compile");
    assert!(
        c1.prefix_block.contains("user:profile.preference_"),
        "expected UserProfilePreference pinned in Stratum 0 [FROZEN_PREFIX], got:\n{}",
        c1.prefix_block
    );
    assert!(
        c1.full_text.contains("Zephyr-941"),
        "expected rare entity verbatim sentence in compiled context"
    );

    creq.known_prefix_hash = Some(c1.prefix_hash.clone());
    let c2 = store.compile(creq).expect("second compile");
    assert!(
        c2.prefix_unchanged,
        "Stratum 0 prefix with UserProfilePreference must stay KV-cache stable"
    );
}

#[test]
fn distill_worker_config_debug_redacts_bearers() {
    let distill_val = "distill-header-value-alpha";
    let decision_val = "decision-header-value-beta";
    let mut cfg = DistillWorkerConfig::new("http://127.0.0.1:18080/v1/chat", "mock-model");
    cfg.distill_bearer = Some(distill_val.to_string());
    cfg.decision_bearer = Some(decision_val.to_string());
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(distill_val), "distill_bearer leaked: {dbg}");
    assert!(!dbg.contains(decision_val), "decision_bearer leaked: {dbg}");
    assert!(dbg.contains("[REDACTED]"), "missing [REDACTED]: {dbg}");
}
