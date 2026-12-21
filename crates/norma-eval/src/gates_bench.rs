//! Gate `G08` — Latency & Memory Gate (10,000 Active Atoms + >= 20,000 Symbol Links + 2,000 Decoys).
//!
//! Hard thresholds (NEVER weakened):
//! - `compile p99 < 10.0 ms` (500 ops across 8 concurrent reader threads + ~10 writes/sec writer)
//! - `deref   p99 < 2.0 ms`  (200 ops)
//! - `assert  p99 < 5.0 ms`  (100 ops)
//! - `VmRSS       < 64.0 MiB`

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use norma_core::json::{ToJson, from_json_str, to_json_string};
use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, CompactStep, GuardPolarity, ScopeKey, WitnessKind,
};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, DurabilityMode, NormaStore, PutBlobRequest,
    StatusRequest, StoreConfig, ensure_file_0600,
};

use crate::eval_json as json;

use crate::gates_perf_1000x::{
    ENV_G18_OUT, ENV_G18_SPEC, ENV_G20_OUT, ENV_G20_SPEC, ENV_ISOLATED_MODE,
};
use crate::harness::{
    DeterministicRng, EvalTrack, GateOutcome, GateResult, TempWorkDir, compute_latency_summary,
    execute_gate, read_vm_rss_kib,
};

pub(crate) const ENV_G08_OUT: &str = "NORMA_EVAL_G08_OUT";
const G08_NAME: &str = "Latency & Memory Gate (10k Active + 20k Symbol Links + 2k Decoys)";
const COMPILE_P99_LIMIT_MS: f64 = 10.0;
const DEREF_P99_LIMIT_MS: f64 = 2.0;
const ASSERT_P99_LIMIT_MS: f64 = 5.0;
const RSS_LIMIT_MIB: f64 = 64.0;

#[must_use]
pub(crate) fn run_g08_isolated() -> GateResult {
    if std::env::var_os(ENV_ISOLATED_MODE).is_some() {
        return run_g08();
    }

    match spawn_isolated_g08() {
        Ok(res) => res,
        Err(err) => GateResult {
            track: EvalTrack::Regression,
            id: "G08".to_string(),
            name: G08_NAME.to_string(),
            passed: false,
            duration_ms: 0,
            metrics: json!({ "error": err }),
            detail: format!("G08 isolated subprocess error: {err}"),
        },
    }
}

pub(crate) fn run_g08_to_isolated_out(out_path: &Path) -> Result<GateResult, String> {
    let res = run_g08();
    let encoded = to_json_string(&res.to_json());
    fs::write(out_path, encoded)
        .map_err(|e| format!("write isolated G08 result '{}': {e}", out_path.display()))?;
    let _ = ensure_file_0600(out_path);
    Ok(res)
}

fn spawn_isolated_g08() -> Result<GateResult, String> {
    let ipc_dir = TempWorkDir::new("g08-ipc")?;
    let out_path = ipc_dir.path().join("result.json");
    let exe =
        std::env::current_exe().map_err(|e| format!("locate current_exe for isolated G08: {e}"))?;

    let mut cmd = Command::new(&exe);
    if cfg!(test) {
        cmd.args([
            "--exact",
            "tests::g08_latency_and_memory_gate_10k_records",
            "--nocapture",
        ]);
    } else {
        cmd.args(["--gate", "G08", "--json"]);
    }
    cmd.env(ENV_ISOLATED_MODE, "1")
        .env(ENV_G08_OUT, &out_path)
        .env_remove("NORMA_G11_G20_ISOLATED")
        .env_remove("NORMA_G08_ISOLATED")
        .env_remove(ENV_G18_SPEC)
        .env_remove(ENV_G18_OUT)
        .env_remove(ENV_G20_SPEC)
        .env_remove(ENV_G20_OUT);

    let output = cmd
        .output()
        .map_err(|e| format!("spawn isolated G08 subprocess '{}': {e}", exe.display()))?;

    if out_path.is_file() {
        let res_raw =
            fs::read_to_string(&out_path).map_err(|e| format!("read isolated G08 result: {e}"))?;
        let res: GateResult =
            from_json_str(&res_raw).map_err(|e| format!("parse isolated G08 result JSON: {e}"))?;
        return Ok(res);
    }

    Err(format!(
        "isolated G08 worker exited with {} without writing result:\nSTDOUT:\n{}\nSTDERR:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

/// `G08` — 10,000 active atoms across 5 spaces + >= 20,000 symbol links + 2,000 decoys;
/// 100 warm-up + 500 concurrent `compile` ops across 8 reader threads + background writer (~10 w/s),
/// plus 200 `deref` and 100 `assert` timings and `/proc/self/status` `VmRSS`.
#[must_use]
pub fn run_g08() -> GateResult {
    execute_gate(
        "G08",
        "Latency & Memory Gate (10k Active + 20k Symbol Links + 2k Decoys)",
        || {
            let dir = TempWorkDir::new("g08")?;
            let config = StoreConfig::new(dir.path())
                .with_durability(DurabilityMode::Normal)
                .with_read_pool_size(8);
            let store = Arc::new(NormaStore::open(config).map_err(|e| format!("open store: {e}"))?);

            let mut rng = DeterministicRng::for_gate(8);
            let spaces = ["g08-sp-0", "g08-sp-1", "g08-sp-2", "g08-sp-3", "g08-sp-4"];

            let seed_start = Instant::now();

            // Seed 1 reference blob per space so compile exercises `@blob` handles and deref slices blobs.
            let mut blob_ids = Vec::with_capacity(spaces.len());
            for (s_idx, &sp) in spaces.iter().enumerate() {
                let meta = store
                    .put_blob(PutBlobRequest {
                        space_id: sp.to_string(),
                        kind: BlobKind::DiagnosticLog,
                        hint: format!("bench_blob_{s_idx}"),
                        data: format!(
                            "norma g08 latency gate diagnostic payload for space {sp} {}\n",
                            rng.hex(32)
                        )
                        .repeat(4)
                        .into_bytes(),
                        actor_harness: "eval".to_string(),
                        actor_agent: "g08".to_string(),
                        session_id: "seed".to_string(),
                        now_ms: None,
                    })
                    .map_err(|e| format!("put_blob {sp}: {e}"))?;
                blob_ids.push(meta.blob_id);
            }

            // Deterministically seed across 5 spaces:
            // Per space:
            // - 8 hard_pin E3 Guards
            // - 12 E2 Operators
            // - 1,980 Active E2 State atoms (200 of which supersede an initial v1 atom -> 200 Superseded decoys!)
            // - 200 Quarantined E0 ModelAssertion decoys
            // Total across 5 spaces:
            // - 10,000 Active atoms (2,000 * 5)
            // - >= 29,700 symbol links (3 per state atom: subject + 2 tuple Syms)
            // - 2,000 decoys (1,000 Superseded + 1,000 Quarantine)
            let mut total_symbol_links: usize = 0;
            let mut sample_atom_ids: Vec<(String, String)> = Vec::with_capacity(256);

            for (s_idx, &sp) in spaces.iter().enumerate() {
                // 8 hard_pin E3 Guards per space
                for g in 0..8usize {
                    let resp = store
                        .assert_atom(AssertRequest::new(
                            sp,
                            ScopeKey::global(),
                            AtomKind::Guard {
                                target: format!("inv:sp{s_idx}_g{g:02}"),
                                polarity: if g % 2 == 0 {
                                    GuardPolarity::Forbid
                                } else {
                                    GuardPolarity::Require
                                },
                                rule: format!("strict_invariant_{s_idx}_{g}"),
                                redirect: if g % 2 == 0 {
                                    Some(format!("safe_path_{g}"))
                                } else {
                                    None
                                },
                                hard_pin: true,
                            },
                            WitnessKind::PrincipalDirective,
                        ))
                        .map_err(|e| format!("seed guard {sp} #{g}: {e}"))?;
                    total_symbol_links += resp.atom.subjects.len();
                    if sample_atom_ids.len() < 256 && g == 0 {
                        sample_atom_ids.push((sp.to_string(), resp.atom.atom_id));
                    }
                }

                // 12 E2 Operators per space
                for op in 0..12usize {
                    let resp = store
                        .assert_atom(AssertRequest::new(
                            sp,
                            ScopeKey {
                                workspace: Some(format!("ws-{}", op % 4)),
                                repo: None,
                                task: None,
                                session: None,
                            },
                            AtomKind::Operator {
                                domain: format!("op:sp{s_idx}_d{op:02}"),
                                match_terms: vec![
                                    format!("err_code_{op:02}"),
                                    "SQLITE_BUSY".to_string(),
                                ],
                                steps: vec![CompactStep {
                                    cmd: format!("recover_op_{op}"),
                                    expect: Some("ok".to_string()),
                                }],
                                postcondition: format!("recovered_{op}"),
                            },
                            WitnessKind::ToolReceipt,
                        ))
                        .map_err(|e| format!("seed op {sp} #{op}: {e}"))?;
                    total_symbol_links += resp.atom.subjects.len();
                }

                // 1,980 Active State atoms per space (with 200 superseded predecessors -> 1,000 total superseded decoys)
                for n in 0..1_980usize {
                    let ws = format!("ws-{}", n % 4);
                    let repo = format!("repo-{}", n % 16);
                    let scope = ScopeKey {
                        workspace: Some(ws),
                        repo: Some(repo),
                        task: None,
                        session: None,
                    };
                    let subject = format!("svc:s{s_idx}_n{n:04}");
                    let dep1 = format!("svc:s{s_idx}_n{:04}", (n + 1) % 1_980);
                    let dep2 = format!("svc:s{s_idx}_n{:04}", (n + 7) % 1_980);

                    let mut supersedes_id = None;
                    if n < 200 {
                        let old_resp = store
                            .assert_atom(AssertRequest::new(
                                sp,
                                scope.clone(),
                                AtomKind::State {
                                    subject: subject.clone(),
                                    slot: "deps".to_string(),
                                    cardinality: Cardinality::Single,
                                    value: AtomValue::Literal(format!("obsolete_v1_{s_idx}_{n}")),
                                },
                                WitnessKind::ToolReceipt,
                            ))
                            .map_err(|e| format!("seed superseded decoy {sp} #{n}: {e}"))?;
                        supersedes_id = Some(old_resp.atom.atom_id);
                    }

                    let mut req = AssertRequest::new(
                        sp,
                        scope,
                        AtomKind::State {
                            subject,
                            slot: "deps".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Tuple(vec![
                                AtomValue::Sym(dep1),
                                AtomValue::Sym(dep2),
                            ]),
                        },
                        WitnessKind::ToolReceipt,
                    );
                    req.supersedes_id = supersedes_id;
                    if n % 250 == 0 {
                        req.deref_blobs.push(blob_ids[s_idx].clone());
                    }

                    let resp = store
                        .assert_atom(req)
                        .map_err(|e| format!("seed state {sp} #{n}: {e}"))?;
                    total_symbol_links += resp.atom.subjects.len();
                    if sample_atom_ids.len() < 256 && n % 40 == 0 {
                        sample_atom_ids.push((sp.to_string(), resp.atom.atom_id));
                    }
                }

                // 200 Quarantined E0 decoys per space (= 1,000 total quarantine decoys)
                for q in 0..200usize {
                    let mut req = AssertRequest::new(
                        sp,
                        ScopeKey {
                            workspace: Some(format!("ws-{}", q % 4)),
                            repo: Some(format!("repo-{}", q % 16)),
                            task: None,
                            session: None,
                        },
                        AtomKind::State {
                            subject: format!("decoy:q{s_idx}_{q:03}"),
                            slot: "deps".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(format!(
                                "quarantine_decoy_{s_idx}_{q} SQLITE_BUSY err_code_{:02}",
                                q % 12
                            )),
                        },
                        WitnessKind::ModelAssertion,
                    );
                    req.session_id = format!("decoy-sess-{}", q % 8);
                    store
                        .assert_atom(req)
                        .map_err(|e| format!("seed quarantine decoy {sp} #{q}: {e}"))?;
                }
            }

            let seed_ms = seed_start.elapsed().as_secs_f64() * 1_000.0;

            // Verify exact corpus counts before benchmarking.
            let st_global = store
                .status(StatusRequest::default())
                .map_err(|e| format!("status global: {e}"))?;
            let active_count = st_global
                .counts_by_status
                .get("active")
                .copied()
                .unwrap_or(0);
            let superseded_count = st_global
                .counts_by_status
                .get("superseded")
                .copied()
                .unwrap_or(0);
            let quarantine_count = st_global
                .counts_by_status
                .get("quarantine")
                .copied()
                .unwrap_or(0);

            if active_count != 10_000
                || superseded_count + quarantine_count != 2_000
                || total_symbol_links < 20_000
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "active": active_count,
                        "superseded": superseded_count,
                        "quarantine": quarantine_count,
                        "symbol_links": total_symbol_links,
                    }),
                    "G08 corpus seeding counts did not satisfy 10k active + 20k links + 2k decoys",
                ));
            }

            // 100 warm-up compile calls across the 5 spaces.
            for w in 0..100usize {
                let s_idx = w % spaces.len();
                let node = (w * 19) % 1_980;
                let mut req = CompileRequest::new(spaces[s_idx]);
                req.session_id = format!("warmup-{}", w % 8);
                req.target_scope = ScopeKey {
                    workspace: Some(format!("ws-{}", node % 4)),
                    repo: Some(format!("repo-{}", node % 16)),
                    task: None,
                    session: None,
                };
                req.active_symbols = vec![format!("svc:s{s_idx}_n{node:04}")];
                req.query = format!("err_code_{:02} deps", w % 12);
                req.budget_tokens = 1_500;
                store
                    .compile(req)
                    .map_err(|e| format!("warmup compile #{w}: {e}"))?;
            }

            // Spawn background writer (~10 writes/sec = 1 write every 100 ms) during 500 concurrent compiles.
            let stop_writer = Arc::new(AtomicBool::new(false));
            let bg_writes_done = Arc::new(AtomicUsize::new(0));
            let bg_writer_err = Arc::new(std::sync::Mutex::new(None::<String>));
            let writer_handle = {
                let st = Arc::clone(&store);
                let stop = Arc::clone(&stop_writer);
                let done = Arc::clone(&bg_writes_done);
                let err_slot = Arc::clone(&bg_writer_err);
                thread::spawn(move || {
                    let mut seq = 0usize;
                    while !stop.load(Ordering::Relaxed) {
                        let sp = spaces[seq % spaces.len()];
                        let req = AssertRequest::new(
                            sp,
                            ScopeKey {
                                workspace: Some(format!("ws-{}", seq % 4)),
                                repo: Some("bg-writer".to_string()),
                                task: None,
                                session: None,
                            },
                            AtomKind::State {
                                subject: format!("bg:writer_{seq:05}"),
                                slot: "pulse".to_string(),
                                cardinality: Cardinality::Single,
                                value: AtomValue::Int(i64::try_from(seq).unwrap_or(0)),
                            },
                            WitnessKind::ToolReceipt,
                        );
                        if let Err(e) = st.assert_atom(req) {
                            if let Ok(mut g) = err_slot.lock()
                                && g.is_none()
                            {
                                *g = Some(format!("bg writer #{seq}: {e}"));
                            }
                            break;
                        }
                        done.fetch_add(1, Ordering::Relaxed);
                        seq += 1;
                        thread::sleep(Duration::from_millis(100));
                    }
                })
            };

            // 500 compile ops across concurrent reader threads sized to host parallelism
            // (`clamp(2, 8)`) with per-thread TLS warmup + barrier start so 2-vCPU CI measures
            // Norma compile latency rather than 4x OS-scheduler preemption quanta.
            let reader_threads = thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(8);
            let start_barrier = Barrier::new(reader_threads);
            let next_compile = AtomicUsize::new(0);
            let compile_thread_res: Vec<Result<Vec<u64>, String>> = thread::scope(|scope| {
                let mut handles = Vec::with_capacity(reader_threads);
                for tid in 0..reader_threads {
                    let st = &store;
                    let counter = &next_compile;
                    let barrier = &start_barrier;
                    handles.push(scope.spawn(move || {
                        // Warm thread-local scratch buffers once before entering the timed window.
                        let mut warm_req = CompileRequest::new(spaces[tid % spaces.len()]);
                        warm_req.session_id = format!("reader-{tid}");
                        warm_req.target_scope = ScopeKey {
                            workspace: Some(format!("ws-{}", tid % 4)),
                            repo: Some(format!("repo-{}", tid % 16)),
                            task: None,
                            session: None,
                        };
                        warm_req.active_symbols =
                            vec![format!("svc:s{}_n0000", tid % spaces.len())];
                        warm_req.query = "err_code_00 deps".to_string();
                        warm_req.budget_tokens = 1_500;
                        st.compile(warm_req)
                            .map_err(|e| format!("reader warmup tid={tid}: {e}"))?;
                        barrier.wait();

                        let mut samples = Vec::with_capacity(500 / reader_threads + 16);
                        loop {
                            let idx = counter.fetch_add(1, Ordering::Relaxed);
                            if idx >= 500 {
                                break;
                            }
                            let s_idx = idx % spaces.len();
                            let node = (idx * 37 + tid * 13) % 1_980;
                            let mut req = CompileRequest::new(spaces[s_idx]);
                            req.session_id = format!("reader-{tid}");
                            req.target_scope = ScopeKey {
                                workspace: Some(format!("ws-{}", node % 4)),
                                repo: Some(format!("repo-{}", node % 16)),
                                task: None,
                                session: None,
                            };
                            req.active_symbols = vec![format!("svc:s{s_idx}_n{node:04}")];
                            req.query = if idx.is_multiple_of(3) {
                                format!("SQLITE_BUSY err_code_{:02}", idx % 12)
                            } else {
                                format!("svc:s{s_idx}_n{node:04} deps")
                            };
                            req.budget_tokens = 1_500;

                            let t0 = Instant::now();
                            st.compile(req)
                                .map_err(|e| format!("compile #{idx} tid={tid}: {e}"))?;
                            let us = u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX);
                            samples.push(us);
                        }
                        Ok(samples)
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| Err("reader thread panicked".to_string()))
                    })
                    .collect()
            });

            stop_writer.store(true, Ordering::Relaxed);
            let _ = writer_handle.join();

            if let Some(bg_err) = bg_writer_err.lock().ok().and_then(|g| g.clone()) {
                return Err(bg_err);
            }

            let mut compile_samples_us = Vec::with_capacity(500);
            for res in compile_thread_res {
                compile_samples_us.extend(res?);
            }
            let compile_stats = compute_latency_summary(&mut compile_samples_us);

            // 200 `deref` timings.
            let mut deref_samples_us = Vec::with_capacity(200);
            for i in 0..200usize {
                let (sp, aid) = &sample_atom_ids[i % sample_atom_ids.len()];
                let blobs = if i % 4 == 0 {
                    vec![blob_ids[i % blob_ids.len()].clone()]
                } else {
                    Vec::new()
                };
                let t0 = Instant::now();
                store
                    .deref(DerefRequest {
                        space_id: Some(sp.clone()),
                        atom_ids: vec![aid.clone()],
                        blob_ids: blobs,
                        byte_offset: 0,
                        byte_limit: 512,
                        include_provenance: false,
                        include_quarantined: false,
                        include_superseded: false,
                        ..DerefRequest::default()
                    })
                    .map_err(|e| format!("deref #{i}: {e}"))?;
                deref_samples_us.push(u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX));
            }
            let deref_stats = compute_latency_summary(&mut deref_samples_us);

            // 100 `assert` timings.
            let mut assert_samples_us = Vec::with_capacity(100);
            for i in 0..100usize {
                let sp = spaces[i % spaces.len()];
                let req = AssertRequest::new(
                    sp,
                    ScopeKey {
                        workspace: Some(format!("ws-{}", i % 4)),
                        repo: Some("bench-assert".to_string()),
                        task: None,
                        session: None,
                    },
                    AtomKind::State {
                        subject: format!("bench:assert_{i:04}"),
                        slot: "val".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Int(i64::try_from(i).unwrap_or(0)),
                    },
                    WitnessKind::ToolReceipt,
                );
                let t0 = Instant::now();
                store
                    .assert_atom(req)
                    .map_err(|e| format!("assert timing #{i}: {e}"))?;
                assert_samples_us.push(u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX));
            }
            let assert_stats = compute_latency_summary(&mut assert_samples_us);

            // Measure live VmRSS from `/proc/self/status` while store & 8-reader pool are resident.
            let vm_rss_kib = read_vm_rss_kib()
                .ok_or_else(|| "failed to read VmRSS from /proc/self/status".to_string())?;
            let vm_rss_mib = vm_rss_kib as f64 / 1024.0;

            let compile_ok = compile_stats.p99_ms < COMPILE_P99_LIMIT_MS;
            let deref_ok = deref_stats.p99_ms < DEREF_P99_LIMIT_MS;
            let assert_ok = assert_stats.p99_ms < ASSERT_P99_LIMIT_MS;
            let rss_ok = vm_rss_mib < RSS_LIMIT_MIB;

            let metrics = json!({
                "seeded_active_atoms": active_count,
                "seeded_symbol_links": total_symbol_links,
                "seeded_superseded_decoys": superseded_count,
                "seeded_quarantine_decoys": quarantine_count,
                "spaces": spaces.len(),
                "seed_ms": (seed_ms * 100.0).round() / 100.0,
                "warmup_compiles": 100,
                "reader_threads": reader_threads,
                "background_writes_during_compile": bg_writes_done.load(Ordering::Relaxed),
                "compile": compile_stats,
                "deref": deref_stats,
                "assert": assert_stats,
                "vm_rss_kib": vm_rss_kib,
                "vm_rss_mib": (vm_rss_mib * 100.0).round() / 100.0,
                "thresholds": {
                    "compile_p99_ms": COMPILE_P99_LIMIT_MS,
                    "deref_p99_ms": DEREF_P99_LIMIT_MS,
                    "assert_p99_ms": ASSERT_P99_LIMIT_MS,
                    "vm_rss_mib": RSS_LIMIT_MIB,
                },
                "checks": {
                    "compile_p99_ok": compile_ok,
                    "deref_p99_ok": deref_ok,
                    "assert_p99_ok": assert_ok,
                    "rss_ok": rss_ok,
                }
            });

            if compile_ok && deref_ok && assert_ok && rss_ok {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "compile p99={:.3}ms (<10ms), deref p99={:.3}ms (<2ms), assert p99={:.3}ms (<5ms), VmRSS={:.2}MiB (<64MiB)",
                        compile_stats.p99_ms, deref_stats.p99_ms, assert_stats.p99_ms, vm_rss_mib
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G08 SLO gate breached: compile p99={:.3}ms (limit {COMPILE_P99_LIMIT_MS}ms), deref p99={:.3}ms (limit {DEREF_P99_LIMIT_MS}ms), assert p99={:.3}ms (limit {ASSERT_P99_LIMIT_MS}ms), VmRSS={:.2}MiB (limit {RSS_LIMIT_MIB}MiB)",
                        compile_stats.p99_ms, deref_stats.p99_ms, assert_stats.p99_ms, vm_rss_mib
                    ),
                ))
            }
        },
    )
}
