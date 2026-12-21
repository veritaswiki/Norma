#![forbid(unsafe_code)]

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use norma_core::{
    AtomKind, AtomValue, Cardinality, JsonValue, ScopeKey, WitnessKind, json_obj, parse_json_slice,
    to_json_string,
};
use norma_server::{
    EmbedSpiClient, EmbedSpiConfig, MAX_REQUEST_BODY_BYTES, RecallMode, STATUS_OK, StdioConfig,
    UDS_IO_TIMEOUT, UdsConfig, UdsOpcode, read_nrm2_frame, run_stdio_io_with_embed_spi,
    spawn_uds_with_embed_spi, write_nrm2_frame,
};
use norma_store::{
    AssertRequest, NormaStore, StoreConfig, TempDirGuard, TransitionAction, TransitionRequest,
};

struct MockEmbedGuard {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockEmbedGuard {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock embed");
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
                        let mut buf = [0u8; 1024];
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

    fn hit_count(&self) -> usize {
        self.hits.load(Ordering::Acquire)
    }

    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn state_atom(subject: &str, slot: &str, text: &str, cardinality: Cardinality) -> AtomKind {
    AtomKind::State {
        subject: subject.to_owned(),
        slot: slot.to_owned(),
        cardinality,
        value: AtomValue::Literal(text.to_owned()),
    }
}

fn uds_post_json(
    sock_path: &Path,
    opcode: UdsOpcode,
    req_id: u64,
    payload: &JsonValue,
) -> (u16, String) {
    let mut stream = UnixStream::connect(sock_path).expect("connect uds");
    stream
        .set_read_timeout(Some(UDS_IO_TIMEOUT))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(UDS_IO_TIMEOUT))
        .expect("write timeout");
    let raw = to_json_string(payload).into_bytes();
    write_nrm2_frame(&mut stream, opcode as u16, 0, 0, req_id, &raw).expect("write nrm2");
    let (hdr, body) = read_nrm2_frame(&mut stream, MAX_REQUEST_BODY_BYTES)
        .expect("read nrm2")
        .expect("nrm2 frame");
    (hdr.status_code, String::from_utf8(body).expect("utf8"))
}

#[test]
fn retired_embed_spi_enforces_zero_vector_deterministic_recall_across_uds_and_stdio() {
    let tmp = TempDirGuard::new("embed_spi_retired").expect("tempdir");
    let store =
        Arc::new(NormaStore::open(StoreConfig::new(tmp.path().join("store"))).expect("open"));
    let space = "zero-vec-space";

    let active_target = store
        .assert_atom(AssertRequest::new(
            space,
            ScopeKey::global(),
            state_atom(
                "net:incident",
                "root_cause",
                "BGP peering router flap caused silent packet drops during blackout",
                Cardinality::Single,
            ),
            WitnessKind::ToolReceipt,
        ))
        .expect("seed target")
        .atom;

    let doomed_target = store
        .assert_atom(AssertRequest::new(
            space,
            ScopeKey::global(),
            state_atom(
                "net:stale",
                "diagnosis",
                "stale BGP peering router flap hypothesis",
                Cardinality::Single,
            ),
            WitnessKind::ToolReceipt,
        ))
        .expect("seed doomed")
        .atom;

    store
        .transition_atom(TransitionRequest {
            space_id: space.to_owned(),
            atom_id: doomed_target.atom_id.clone(),
            expected_rev: None,
            action: TransitionAction::Retract,
            witness_kind: WitnessKind::PrincipalDirective,
            evidence_ref: String::new(),
            reason: Some("retired".into()),
            actor_harness: "test".into(),
            actor_agent: "test".into(),
            session_id: "test".into(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: None,
        })
        .expect("tombstone doomed");

    let embed_srv = MockEmbedGuard::spawn();
    let embed_cfg = EmbedSpiConfig::from_url(
        &format!("http://{}/v1/embeddings", embed_srv.addr),
        "mock-qwen3-embedding-0.6b",
        250,
    )
    .expect("embed config");
    let embed_spi = Arc::new(EmbedSpiClient::new(Some(embed_cfg)));

    assert!(!embed_spi.is_enabled());
    assert_eq!(embed_spi.index_missing_atoms(&store, space, 64), 0);
    let (seeds, mode_live) =
        embed_spi.resolve_query_seeds(&store, space, "BGP peering router flap blackout");
    assert!(seeds.is_empty());
    assert_eq!(mode_live, RecallMode::DeterministicFallback);

    let sock_path = tmp.path().join("norma.sock");
    let uds_handle = spawn_uds_with_embed_spi(
        Arc::clone(&store),
        UdsConfig::new(&sock_path),
        Arc::clone(&embed_spi),
    )
    .expect("spawn norma");

    let (st_rec, body_rec) = uds_post_json(
        &sock_path,
        UdsOpcode::Recall,
        1,
        &json_obj!({
            "space_id": space,
            "query": "BGP peering router flap blackout",
            "limit": 5u64
        }),
    );
    assert_eq!(st_rec, STATUS_OK);
    let recall_json = parse_json_slice(body_rec.as_bytes()).expect("recall json");
    let hits = recall_json["hits"].as_array().expect("hits array");
    let hit_ids: Vec<&str> = hits
        .iter()
        .filter_map(|h| h["atom"]["atom_id"].as_str())
        .collect();
    assert!(hit_ids.contains(&active_target.atom_id.as_str()));
    assert!(!hit_ids.contains(&doomed_target.atom_id.as_str()));

    let (st_comp, body_comp) = uds_post_json(
        &sock_path,
        UdsOpcode::Compile,
        2,
        &json_obj!({
            "space_id": space,
            "query": "BGP peering router flap blackout",
            "budget_tokens": 1200u32
        }),
    );
    assert_eq!(st_comp, STATUS_OK);
    let compile_json = parse_json_slice(body_comp.as_bytes()).expect("compile json");
    let full_text = compile_json["full_text"].as_str().expect("full_text");
    assert!(full_text.contains("BGP peering router flap caused silent packet drops"));
    assert!(!full_text.contains("stale BGP peering router flap hypothesis"));

    let stdio_req = format!(
        "{}\n",
        to_json_string(&json_obj!({
            "jsonrpc": "2.0",
            "id": 2i64,
            "method": "tools/call",
            "params": {
                "name": "mem_compile",
                "arguments": {
                    "space_id": space,
                    "query": "BGP peering router flap blackout",
                    "max_tokens": 1200u32
                }
            }
        }))
    );
    let mut stdio_out = Vec::new();
    run_stdio_io_with_embed_spi(
        Arc::clone(&store),
        StdioConfig::default(),
        Arc::clone(&embed_spi),
        BufReader::new(stdio_req.as_bytes()),
        &mut stdio_out,
    )
    .expect("stdio compile");
    let stdio_str = String::from_utf8(stdio_out).expect("utf8");
    assert!(stdio_str.contains("BGP peering router flap caused silent packet drops"));

    uds_handle.shutdown().expect("shutdown uds");
    let hits_observed = embed_srv.hit_count();
    embed_srv.shutdown();
    assert_eq!(
        hits_observed, 0,
        "retired EmbedSpiClient must make zero external embedding HTTP calls"
    );
}
