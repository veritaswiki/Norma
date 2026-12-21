//! Gate `G05` — Concurrent Multi-Agent Write Safety, Causal-Fork `Contested`, & CAS Exactness.

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use norma_core::{AtomKind, AtomValue, Cardinality, LifecycleState, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, CompileRequest, NormaStore, StoreConfig, StoreError};

use crate::eval_json as json;

use crate::harness::{GateOutcome, GateResult, TempWorkDir, execute_gate, locate_norma_binary};

/// `G05` — Causal-fork `Contested` + resolution, plus 16 concurrent Tokio tasks + 1 parallel
/// spawned `norma assert` child CLI process executing >= 1,000 mixed ops.
#[must_use]
pub fn run_g05() -> GateResult {
    execute_gate(
        "G05",
        "Concurrent Multi-Agent Write Safety, Causal-Fork Contested & CAS Exactness",
        || {
            let norma_bin = locate_norma_binary()?;
            let dir = TempWorkDir::new("g05")?;
            let store = Arc::new(
                NormaStore::open(StoreConfig::new(dir.path()).with_read_pool_size(8))
                    .map_err(|e| format!("open store: {e}"))?,
            );

            // --- Part 1: Causal Fork Contested & Supersession Resolution ---
            let fork_space = "g05-fork";
            let fork_scope = ScopeKey {
                workspace: Some("prod".to_string()),
                repo: Some("worker".to_string()),
                task: None,
                session: None,
            };

            let w1 = store
                .assert_atom(AssertRequest::new(
                    fork_space,
                    fork_scope.clone(),
                    AtomKind::State {
                        subject: "svc:worker".to_string(),
                        slot: "concurrency".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Int(4),
                    },
                    WitnessKind::ToolReceipt,
                ))
                .map_err(|e| format!("fork write 1: {e}"))?;

            // Second E2 write on same slot_key with `read_cut_seq < first.origin_seq` -> Contested causal fork!
            let mut w2_req = AssertRequest::new(
                fork_space,
                fork_scope.clone(),
                AtomKind::State {
                    subject: "svc:worker".to_string(),
                    slot: "concurrency".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Int(8),
                },
                WitnessKind::ToolReceipt,
            );
            w2_req.read_cut_seq = w1.atom.origin_seq.saturating_sub(1);
            let w2 = store
                .assert_atom(w2_req)
                .map_err(|e| format!("fork write 2: {e}"))?;

            let a1 = store
                .get_atom(&w1.atom.atom_id)
                .map_err(|e| format!("get fork a1: {e}"))?
                .ok_or_else(|| "fork a1 missing".to_string())?;
            let a2 = store
                .get_atom(&w2.atom.atom_id)
                .map_err(|e| format!("get fork a2: {e}"))?
                .ok_or_else(|| "fork a2 missing".to_string())?;

            if a1.status != LifecycleState::Contested
                || a2.status != LifecycleState::Contested
                || a1.conflict_group.is_none()
                || a1.conflict_group != a2.conflict_group
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "a1_status": a1.status,
                        "a2_status": a2.status,
                        "a1_group": a1.conflict_group,
                        "a2_group": a2.conflict_group,
                    }),
                    "causal fork did not mark both writes Contested under identical conflict_group",
                ));
            }

            let mut fork_compile_req = CompileRequest::new(fork_space);
            fork_compile_req.target_scope = fork_scope.clone();
            fork_compile_req.active_symbols = vec!["svc:worker".to_string()];
            fork_compile_req.budget_tokens = 1_500;
            let fork_compiled = store
                .compile(fork_compile_req)
                .map_err(|e| format!("compile contested fork: {e}"))?;

            if !fork_compiled.full_text.contains("!CONFLICT")
                || !fork_compiled.full_text.contains("=> PROBE_REQUIRED")
                || !fork_compiled.full_text.contains(a1.short_id())
                || !fork_compiled.full_text.contains(a2.short_id())
            {
                return Ok(GateOutcome::fail(
                    json!({ "full_text": fork_compiled.full_text }),
                    "compile did not emit [!CONFLICT ... => PROBE_REQUIRED] containing both contested atoms",
                ));
            }

            // Resolve causal fork via supersession at newer `read_cut_seq`.
            let mut resolve_req = AssertRequest::new(
                fork_space,
                fork_scope.clone(),
                AtomKind::State {
                    subject: "svc:worker".to_string(),
                    slot: "concurrency".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Int(16),
                },
                WitnessKind::ToolReceipt,
            );
            resolve_req.supersedes_id = Some(a1.atom_id.clone());
            resolve_req.read_cut_seq = w2.event_seq;
            let resolved = store
                .assert_atom(resolve_req)
                .map_err(|e| format!("resolve fork: {e}"))?;

            let a1_post = store
                .get_atom(&a1.atom_id)
                .map_err(|e| format!("get a1 post: {e}"))?
                .ok_or_else(|| "a1 post missing".to_string())?;
            let a2_post = store
                .get_atom(&a2.atom_id)
                .map_err(|e| format!("get a2 post: {e}"))?
                .ok_or_else(|| "a2 post missing".to_string())?;
            if resolved.atom.status != LifecycleState::Active
                || a1_post.status != LifecycleState::Superseded
                || a2_post.status != LifecycleState::Superseded
                || a1_post.superseded_by.as_deref() != Some(resolved.atom.atom_id.as_str())
                || a2_post.superseded_by.as_deref() != Some(resolved.atom.atom_id.as_str())
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "resolved_status": resolved.atom.status,
                        "a1_post": a1_post.status,
                        "a2_post": a2_post.status,
                        "superseded_ids": resolved.superseded_ids,
                    }),
                    "supersession at newer read_cut_seq failed to resolve both contested peers",
                ));
            }

            // --- Part 2: 16 Concurrent Tokio Tasks + 1 Parallel Spawned `norma assert` Child CLI Process ---
            let conc_space = "g05-conc";
            let hot_seed = store
                .assert_atom(AssertRequest::new(
                    conc_space,
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: "svc:hot_cas".to_string(),
                        slot: "counter".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Int(0),
                    },
                    WitnessKind::ToolReceipt,
                ))
                .map_err(|e| format!("seed hot CAS atom: {e}"))?;
            let hot_id = Arc::new(hot_seed.atom.atom_id);

            let cas_wins = Arc::new(AtomicUsize::new(0));
            let cas_conflicts = Arc::new(AtomicUsize::new(0));
            let write_ops = Arc::new(AtomicUsize::new(0));
            let compile_ops = Arc::new(AtomicUsize::new(0));
            let cli_ops_ok = Arc::new(AtomicUsize::new(0));
            let unexpected_errors = Arc::new(AtomicUsize::new(0));
            let first_error = Arc::new(std::sync::Mutex::new(None::<String>));

            let data_dir_owned = dir.path().to_path_buf();

            std::thread::scope(|scope| {
                for worker_id in 0..16usize {
                    let st = Arc::clone(&store);
                    let hid = Arc::clone(&hot_id);
                    let wins = Arc::clone(&cas_wins);
                    let conflicts = Arc::clone(&cas_conflicts);
                    let writes = Arc::clone(&write_ops);
                    let compiles = Arc::clone(&compile_ops);
                    let errs = Arc::clone(&unexpected_errors);
                    let first_err = Arc::clone(&first_error);

                    scope.spawn(move || {
                        for step in 0..75usize {
                            match step % 4 {
                                0 => match st.get_atom(&hid) {
                                    Ok(Some(cur)) => {
                                        let mut req = AssertRequest::new(
                                            conc_space,
                                            ScopeKey::global(),
                                            AtomKind::State {
                                                subject: "svc:hot_cas".to_string(),
                                                slot: "counter".to_string(),
                                                cardinality: Cardinality::Single,
                                                value: AtomValue::Int(
                                                    i64::try_from(worker_id * 1000 + step)
                                                        .unwrap_or(0),
                                                ),
                                            },
                                            WitnessKind::ToolReceipt,
                                        );
                                        req.session_id = format!("w-{worker_id}");
                                        req.update_atom_id = Some((*hid).clone());
                                        req.expected_rev = Some(cur.revision);
                                        match st.assert_atom(req) {
                                            Ok(_) => {
                                                wins.fetch_add(1, Ordering::Relaxed);
                                            }
                                            Err(StoreError::CasConflict { .. }) => {
                                                conflicts.fetch_add(1, Ordering::Relaxed);
                                            }
                                            Err(other) => {
                                                errs.fetch_add(1, Ordering::Relaxed);
                                                if let Ok(mut g) = first_err.lock()
                                                    && g.is_none()
                                                {
                                                    *g = Some(format!(
                                                        "worker {worker_id} CAS err: {other}"
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        errs.fetch_add(1, Ordering::Relaxed);
                                    }
                                    Err(other) => {
                                        errs.fetch_add(1, Ordering::Relaxed);
                                        if let Ok(mut g) = first_err.lock()
                                            && g.is_none()
                                        {
                                            *g = Some(format!(
                                                "worker {worker_id} get_atom err: {other}"
                                            ));
                                        }
                                    }
                                },
                                1 | 2 => {
                                    let subject = if step % 6 == 1 {
                                        format!("svc:shared_slot_{}", step % 3)
                                    } else {
                                        format!("svc:w{worker_id:02}_n{step:03}")
                                    };
                                    let mut req = AssertRequest::new(
                                        conc_space,
                                        ScopeKey {
                                            workspace: Some(format!("ws-{}", worker_id % 4)),
                                            repo: None,
                                            task: None,
                                            session: None,
                                        },
                                        AtomKind::State {
                                            subject,
                                            slot: "val".to_string(),
                                            cardinality: Cardinality::Single,
                                            value: AtomValue::Literal(format!(
                                                "w{worker_id}_s{step}"
                                            )),
                                        },
                                        WitnessKind::ToolReceipt,
                                    );
                                    req.session_id = format!("w-{worker_id}");
                                    req.read_cut_seq = 1_000_000;
                                    match st.assert_atom(req) {
                                        Ok(_) => {
                                            writes.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Err(other) => {
                                            errs.fetch_add(1, Ordering::Relaxed);
                                            if let Ok(mut g) = first_err.lock()
                                                && g.is_none()
                                            {
                                                *g = Some(format!(
                                                    "worker {worker_id} write err: {other}"
                                                ));
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    let mut creq = CompileRequest::new(conc_space);
                                    creq.session_id = format!("w-{worker_id}");
                                    creq.target_scope = ScopeKey {
                                        workspace: Some(format!("ws-{}", worker_id % 4)),
                                        repo: None,
                                        task: None,
                                        session: None,
                                    };
                                    creq.query = format!("svc:hot_cas w{worker_id}");
                                    creq.budget_tokens = 1_024;
                                    match st.compile(creq) {
                                        Ok(_) => {
                                            compiles.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Err(other) => {
                                            errs.fetch_add(1, Ordering::Relaxed);
                                            if let Ok(mut g) = first_err.lock()
                                                && g.is_none()
                                            {
                                                *g = Some(format!(
                                                    "worker {worker_id} compile err: {other}"
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    });
                }

                {
                    let bin = norma_bin.clone();
                    let dir_p = data_dir_owned.clone();
                    let cli_ok = Arc::clone(&cli_ops_ok);
                    let errs = Arc::clone(&unexpected_errors);
                    let first_err = Arc::clone(&first_error);
                    scope.spawn(move || {
                        for k in 0..20usize {
                            let out = Command::new(&bin)
                                .arg("--data-dir")
                                .arg(&dir_p)
                                .arg("assert")
                                .arg("--space")
                                .arg(conc_space)
                                .arg("--kind")
                                .arg("state")
                                .arg("--subject")
                                .arg(format!("cli:proc_{k:02}"))
                                .arg("--slot")
                                .arg("tick")
                                .arg("--value")
                                .arg(format!("cli_tick_{k}"))
                                .arg("--witness")
                                .arg("tool_receipt")
                                .arg("--json")
                                .output();
                            match out {
                                Ok(o) if o.status.success() => {
                                    cli_ok.fetch_add(1, Ordering::Relaxed);
                                }
                                Ok(o) => {
                                    errs.fetch_add(1, Ordering::Relaxed);
                                    let stderr = String::from_utf8_lossy(&o.stderr);
                                    if let Ok(mut g) = first_err.lock()
                                        && g.is_none()
                                    {
                                        *g = Some(format!(
                                            "child CLI assert #{k} exited {:?}: {stderr}",
                                            o.status.code()
                                        ));
                                    }
                                }
                                Err(e) => {
                                    errs.fetch_add(1, Ordering::Relaxed);
                                    if let Ok(mut g) = first_err.lock()
                                        && g.is_none()
                                    {
                                        *g = Some(format!("spawn child CLI #{k}: {e}"));
                                    }
                                }
                            }
                        }
                    });
                }
            });

            let total_cas_wins = cas_wins.load(Ordering::Relaxed);
            let total_cas_conflicts = cas_conflicts.load(Ordering::Relaxed);
            let total_writes = write_ops.load(Ordering::Relaxed);
            let total_compiles = compile_ops.load(Ordering::Relaxed);
            let total_cli_ok = cli_ops_ok.load(Ordering::Relaxed);
            let total_unexpected = unexpected_errors.load(Ordering::Relaxed);
            let total_ops =
                total_cas_wins + total_cas_conflicts + total_writes + total_compiles + total_cli_ok;

            let hot_final = store
                .get_atom(&hot_id)
                .map_err(|e| format!("reload hot atom: {e}"))?
                .ok_or_else(|| "hot atom missing".to_string())?;
            let chain = store
                .verify_event_chain()
                .map_err(|e| format!("verify_event_chain: {e}"))?;
            let parity = store
                .rebuild_projection_and_verify()
                .map_err(|e| format!("rebuild_projection_and_verify: {e}"))?;
            let doc = store.doctor().map_err(|e| format!("doctor: {e}"))?;

            let err_sample = first_error.lock().ok().and_then(|g| g.clone());

            let expected_wins = usize::try_from(hot_final.revision.saturating_sub(1)).unwrap_or(0);
            let cas_exact = total_cas_wins == expected_wins && total_cas_wins > 0;

            let metrics = json!({
                "causal_fork_conflict_group": a1.conflict_group,
                "causal_fork_resolved": true,
                "concurrent_tasks": 16,
                "cli_child_asserts_ok": total_cli_ok,
                "total_ops": total_ops,
                "cas_wins": total_cas_wins,
                "cas_conflicts": total_cas_conflicts,
                "hot_atom_final_rev": hot_final.revision,
                "cas_exact_match": cas_exact,
                "write_ops": total_writes,
                "compile_ops": total_compiles,
                "unexpected_errors": total_unexpected,
                "first_error": err_sample,
                "event_chain_valid": chain.valid,
                "event_count": chain.event_count,
                "projection_parity_ok": parity.parity_ok,
                "doctor_healthy": doc.healthy,
            });

            if total_ops >= 1_000
                && total_unexpected == 0
                && total_cli_ok == 20
                && cas_exact
                && chain.valid
                && parity.parity_ok
                && doc.healthy
            {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "causal-fork Contested+resolution verified; {total_ops} mixed ops (16 tasks + 20 child CLI asserts): 0 lock_timeout, exact CAS wins ({total_cas_wins} == rev-1), valid hash chain & bit-exact projection parity"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G05 concurrency/CAS invariant failed: unexpected_errors={total_unexpected}, cli_ok={total_cli_ok}/20, cas_wins={total_cas_wins} vs rev-1={expected_wins}, chain={}, parity={}, doctor={}, err={err_sample:?}",
                        chain.valid, parity.parity_ok, doc.healthy
                    ),
                ))
            }
        },
    )
}
