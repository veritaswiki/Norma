#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use norma_core::{
    AtomKind, AtomValue, BitemporalAblationConfig, Cardinality, Embedder, NoopEmbedder, ScopeKey,
    WitnessKind, ZERO_EMBEDDING_RUNTIME_ENFORCED,
};
use norma_engine::TempDirGuard;
use norma_store::recall::{CompileRequest, DiagnoseRequest, RecallRequest, diagnose_query};
use norma_store::{AssertRequest, NormaStore, SessionFormat, StoreConfig};

struct MockTrapServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockTrapServer {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind trap server");
        let addr = listener.local_addr().expect("local addr");
        let _ = listener.set_nonblocking(true);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        hits_bg.fetch_add(1, Ordering::AcqRel);
                        let mut buf = [0u8; 512];
                        let _ = stream.read(&mut buf);
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.hits.load(Ordering::Acquire)
    }
}

fn run_store_roundtrip_workload() {
    let dir = TempDirGuard::new("zero_vec_iso").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");

    let target = store
        .assert_atom(AssertRequest::new(
            "sp_zero",
            ScopeKey::global(),
            AtomKind::State {
                subject: "kernel:runtime".into(),
                slot: "mode".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("Deterministic pure-Rust kernel on port 19420.".into()),
            },
            WitnessKind::PrincipalDirective,
        ))
        .expect("assert target");

    let decoy = store
        .assert_atom(AssertRequest::new(
            "sp_zero",
            ScopeKey::global(),
            AtomKind::State {
                subject: "cooking:recipe".into(),
                slot: "soup".into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal("Simmer tomato basil soup for twenty minutes.".into()),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert decoy");

    let jsonl = "{\"session_id\":\"s1\",\"timestamp\":\"2026-04-10\",\"role\":\"user\",\"content\":\"I prefer deterministic zero-vector workflows.\"}\n";
    store
        .ingest_sessions(
            "sp_zero",
            SessionFormat::Jsonl,
            jsonl,
            &BitemporalAblationConfig::all_enabled(),
        )
        .expect("ingest sessions");

    let mut hybrid_req = RecallRequest::new("sp_zero", "What port does the kernel runtime use?");
    hybrid_req.external_semantic_seeds = vec![(decoy.atom.atom_id.clone(), 9_999)];
    let rec = store.recall(&hybrid_req).expect("recall");
    assert!(!rec.hits.is_empty());
    assert_eq!(rec.hits[0].atom.atom_id, target.atom.atom_id);
    assert!(
        !rec.hits
            .iter()
            .any(|h| h.matched_channels.iter().any(|c| c == "external_vec")),
        "external_vec channel must never appear in matched_channels"
    );

    let mut comp_req = CompileRequest::new("sp_zero");
    comp_req.query = "What port does the kernel runtime use?".into();
    comp_req.hybrid_mode = true;
    comp_req.external_semantic_seeds = vec![(decoy.atom.atom_id, 9_999)];
    let comp = store.compile(comp_req).expect("compile");
    assert!(comp.full_text.contains("19420"));

    assert!(!dir.path().join("nmg1.vecidx").exists());
}

#[test]
fn zero_vector_and_zero_llm_isolation_under_trap_env_urls() {
    const { assert!(ZERO_EMBEDDING_RUNTIME_ENFORCED) };
    let noop = NoopEmbedder;
    let vecs = noop.embed_batch(&["test"]).expect("noop embedder");
    assert!(vecs.is_empty() || vecs[0].is_empty());

    if std::env::var_os("NORMA_ZERO_VEC_CHILD").is_some() {
        run_store_roundtrip_workload();
        return;
    }

    run_store_roundtrip_workload();

    let trap = MockTrapServer::spawn();
    let trap_url = format!("http://{}/v1/trap", trap.addr);
    let exe = std::env::current_exe().expect("current_exe");
    let status = Command::new(exe)
        .arg("--exact")
        .arg("zero_vector_and_zero_llm_isolation_under_trap_env_urls")
        .env("NORMA_ZERO_VEC_CHILD", "1")
        .env("NORMA_EMBED_URL", &trap_url)
        .env("NORMA_DECISION_URL", &trap_url)
        .env("NORMA_DISTILL_URL", &trap_url)
        .env("NORMA_ZERO_LLM_STRICT", "1")
        .status()
        .expect("spawn child test");
    assert!(status.success(), "child isolation test failed");

    let observed_hits = trap.shutdown();
    assert_eq!(
        observed_hits, 0,
        "NORMA_EMBED_URL / NORMA_DECISION_URL / NORMA_DISTILL_URL triggered {observed_hits} unexpected network calls"
    );
}

#[test]
fn diagnose_query_produces_seven_stage_waterfall_and_decision2_verdicts_fast() {
    let dir = TempDirGuard::new("d2_diagnose").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    store
        .assert_atom(AssertRequest::new(
            "sp_diag",
            ScopeKey::global(),
            AtomKind::State {
                subject: "user:self".into(),
                slot: "ramen_pref".into(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal("I prefer miso ramen with extra scallions.".into()),
            },
            WitnessKind::Corroboration,
        ))
        .expect("assert pref");
    store
        .assert_atom(AssertRequest::new(
            "sp_diag",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:norma".into(),
                slot: "port".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("Norma listens on loopback port 19420.".into()),
            },
            WitnessKind::PrincipalDirective,
        ))
        .expect("assert port");

    let mut req = DiagnoseRequest::new("sp_diag", "Recommend a ramen spot for me");
    req.budget_tokens = 600;
    let _warm = diagnose_query(&store, &req).expect("warmup diagnose");

    let t0 = Instant::now();
    let rep = store.diagnose_query(&req).expect("diagnose_query");
    let elapsed_us = t0.elapsed().as_micros();

    assert_eq!(rep.waterfall.len(), 7);
    for (idx, st) in rep.waterfall.iter().enumerate() {
        assert_eq!(st.stage_index as usize, idx + 1);
    }
    assert!(rep.decision_engine_enabled);
    assert!(rep.zero_embedding_enforced);
    assert_eq!(rep.vector_calls, 0);
    assert_eq!(rep.llm_calls, 0);
    assert!(rep.budget.tokens_used <= rep.budget.budget_tokens);
    assert!(
        rep.decision_verdicts
            .iter()
            .any(|v| v.question_key == "inject_user_profile" && v.spread_confidence_milli > 0),
        "expected Decision-2 profile verdict with spread confidence: {:?}",
        rep.decision_verdicts
    );
    assert!(
        rep.decision_verdicts
            .iter()
            .any(|v| v.question_key == "query_intent" && v.question_kind == "Choice"),
        "expected Decision-2 Choice verdict: {:?}",
        rep.decision_verdicts
    );
    assert!(
        rep.decision_verdicts
            .iter()
            .any(|v| v.question_key == "evidence_rubric_5" && v.question_kind == "Score"),
        "expected Decision-2 Score verdict: {:?}",
        rep.decision_verdicts
    );
    let budget_us: u128 = if cfg!(debug_assertions) {
        15_000
    } else {
        2_000
    };
    assert!(
        elapsed_us < budget_us,
        "warm diagnose_query must run < {budget_us}us, took {elapsed_us}us"
    );
}
