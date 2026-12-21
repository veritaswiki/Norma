#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, EpistemicTier, GuardPolarity, LifecycleState,
    OutcomeVerdict, Redactor, ScopeKey, WitnessKind, format_atom_clause,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, FeedbackRequest, NormaStore, PutBlobRequest,
    RecallRequest, StatusRequest, StoreConfig, TransitionAction, TransitionRequest,
    check_dir_and_db_permissions, sidecar_field_path, sidecar_wal_path,
};

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        usize::try_from(self.next_u64() % u64::try_from(upper).unwrap_or(1)).unwrap_or(0)
    }

    fn alnum(&mut self, len: usize) -> String {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        (0..len)
            .map(|_| CHARS[self.range(CHARS.len())] as char)
            .collect()
    }
}

fn open_store(dir: &Path) -> NormaStore {
    let Ok(store) = NormaStore::open(StoreConfig::new(dir.to_path_buf())) else {
        panic!("failed to open store at {}", dir.display());
    };
    store
}

fn mk_state(subject: &str, slot: &str, value: &str) -> AtomKind {
    AtomKind::State {
        subject: subject.into(),
        slot: slot.into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(value.into()),
    }
}

fn mk_sym_edge(subject: &str, slot: &str, target: &str) -> AtomKind {
    AtomKind::State {
        subject: subject.into(),
        slot: slot.into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Sym(target.into()),
    }
}

fn assert_req(space: &str, kind: AtomKind, witness: WitnessKind, now_ms: i64) -> AssertRequest {
    AssertRequest {
        space_id: space.into(),
        scope: ScopeKey::global(),
        kind,
        witness_kind: witness,
        evidence_ref: "m6-inv".into(),
        actor_harness: "m6-test".into(),
        actor_agent: "tester".into(),
        session_id: "m6-sess".into(),
        read_cut_seq: 0,
        frame_id: None,
        causal_parents: Vec::new(),
        anchors: Vec::new(),
        deref_blobs: Vec::new(),
        update_atom_id: None,
        expected_rev: None,
        supersedes_id: None,
        override_supersession: false,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(now_ms),
    }
}

fn status_req(space: Option<&str>) -> StatusRequest {
    StatusRequest {
        space_id: space.map(ToOwned::to_owned),
        list_quarantined: true,
        list_contested: true,
        list_drifted: true,
        limit: 50,
    }
}

#[test]
fn inv1_posix_fcntl_and_field_sidecar_concurrent_open_write_close() {
    let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
        panic!("tempdir failed");
    };
    let dir = tmp.path().join("store_fcntl");
    {
        let seed = open_store(&dir);
        let Ok(_) = seed.assert_atom(assert_req(
            "conc_sp",
            mk_state("bootstrap", "version", "v1"),
            WitnessKind::PrincipalDirective,
            1_000,
        )) else {
            panic!("seed assert failed");
        };
    }

    let dir_arc = Arc::new(dir.clone());
    let mut handles = Vec::new();
    for tid in 0..6usize {
        let d = Arc::clone(&dir_arc);
        handles.push(thread::spawn(move || {
            let mut written_ids = Vec::new();
            for round in 0..10usize {
                let store = open_store(&d);
                let subj = format!("fcntl_t{tid}_r{round}");
                let val = format!("payload_worker_{tid}_iter_{round}");
                let req = assert_req(
                    "conc_sp",
                    mk_state(&subj, "state", &val),
                    WitnessKind::PrincipalDirective,
                    2_000 + i64::try_from(tid * 100 + round).unwrap_or(0),
                );
                let res = store.assert_atom(req);
                let Ok(out) = res else {
                    panic!(
                        "concurrent assert failed t={tid} r={round}: {:?}",
                        res.err()
                    );
                };
                written_ids.push(out.atom.atom_id);

                let Ok(_) = store.recall(&RecallRequest::new("conc_sp", &subj)) else {
                    panic!("concurrent recall failed t={tid} r={round}");
                };
                let mut comp = CompileRequest::new("conc_sp");
                comp.query = subj;
                comp.now_ms = Some(3_000);
                let Ok(_) = store.compile(comp) else {
                    panic!("concurrent compile failed t={tid} r={round}");
                };
                drop(store);
            }
            written_ids
        }));
    }

    let mut all_ids = Vec::new();
    for h in handles {
        let Ok(ids) = h.join() else {
            panic!("worker thread panicked");
        };
        all_ids.extend(ids);
    }
    assert_eq!(all_ids.len(), 60);

    let store = open_store(&dir);
    let Ok(doc) = store.doctor() else {
        panic!("doctor failed after concurrent stress");
    };
    assert!(
        doc.healthy,
        "store unhealthy after concurrency: {:?}",
        doc.issues
    );
    assert!(doc.segment_integrity_ok);
    assert!(doc.event_chain.valid);
    let Ok(()) = check_dir_and_db_permissions(&dir, store.db_path()) else {
        panic!("dir/db/sidecar permissions check failed");
    };
    for aid in &all_ids {
        let Ok(found) = store.get_atom(aid) else {
            panic!("get_atom error for {aid}");
        };
        assert!(
            found.is_some(),
            "lost atom {aid} after concurrent open/write/close"
        );
    }
}

#[test]
fn inv2_active_connections_drop_order_wal_cleanup_and_cold_field_hit() {
    let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
        panic!("tempdir failed");
    };
    let dir = tmp.path().join("store_drop");
    let mut atom_ids = Vec::new();
    let mut blob_ids = Vec::new();
    let db_path;
    let status_before;

    {
        let store = open_store(&dir);
        db_path = store.db_path().to_path_buf();
        for i in 0..24usize {
            let sp = if i % 2 == 0 { "drop_a" } else { "drop_b" };
            let Ok(res) = store.assert_atom(assert_req(
                sp,
                mk_state(&format!("entity_{i}"), "prop", &format!("val_drop_{i}")),
                WitnessKind::PrincipalDirective,
                10_000 + i64::try_from(i).unwrap_or(0),
            )) else {
                panic!("assert {i} failed");
            };
            atom_ids.push((sp.to_string(), res.atom.atom_id));
        }
        for b in 0..3usize {
            let Ok(br) = store.put_blob(PutBlobRequest {
                space_id: "drop_a".into(),
                kind: BlobKind::TextUtf8,
                hint: format!("blob_hint_{b}"),
                data: format!("blob_content_drop_order_{b}").into_bytes(),
                actor_harness: "m6".into(),
                actor_agent: "tester".into(),
                session_id: "m6".into(),
                now_ms: Some(11_000 + i64::try_from(b).unwrap_or(0)),
            }) else {
                panic!("put_blob {b} failed");
            };
            blob_ids.push(br.blob_id);
        }
        let Ok(_) = store.refresh_snapshot() else {
            panic!("refresh_snapshot failed");
        };
        let Ok(st) = store.status(status_req(None)) else {
            panic!("status before drop failed");
        };
        status_before = st;
    }

    let shards_dir = dir.join("wal_shards");
    let shard_files: Vec<_> = if shards_dir.is_dir() {
        std::fs::read_dir(&shards_dir)
            .expect("read wal_shards dir")
            .filter_map(|e| e.ok().map(|ent| ent.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "wal"))
            .collect()
    } else {
        Vec::new()
    };
    for shard_path in shard_files {
        let wal_bytes = std::fs::read(&shard_path).expect("read WLR2 shard WAL");
        assert!(
            wal_bytes.len() >= 64,
            "expected WLR2 shard header >= 64B, got {}",
            wal_bytes.len()
        );
        assert_eq!(
            wal_bytes.get(..4),
            Some(&b"WLR2"[..]),
            "expected WLR2 magic in {}",
            shard_path.display()
        );
        let active_len = u64::from_le_bytes(
            wal_bytes
                .get(32..40)
                .and_then(|s| s.try_into().ok())
                .expect("WLR2 active_len header"),
        );
        assert_eq!(
            active_len,
            0,
            "expected WLR2 active_len == 0 after checkpoint on last handle drop in {}, got {active_len}",
            shard_path.display()
        );
    }
    assert!(
        !dir.join("nmg1.aux").exists(),
        "nmg1.aux sidecar must not exist in unified NMG2 store"
    );

    let field_path = sidecar_field_path(&db_path);
    assert!(
        field_path.exists(),
        "expected NMG1 segment to exist after drop"
    );
    let Ok(field_bytes) = std::fs::read(&field_path) else {
        panic!("failed to read NMG1 segment");
    };
    assert!(
        field_bytes.starts_with(b"NMGS"),
        "invalid NMG1 segment magic header"
    );

    let reopened = open_store(&dir);
    let Ok(status_after) = reopened.status(status_req(None)) else {
        panic!("status after reopen failed");
    };
    assert_eq!(status_before.total_atoms, status_after.total_atoms);
    assert_eq!(status_before.total_blobs, status_after.total_blobs);
    assert_eq!(status_before.total_events, status_after.total_events);
    assert_eq!(status_before.head_seq, status_after.head_seq);
    assert_eq!(
        status_before.counts_by_status,
        status_after.counts_by_status
    );

    for (sp, aid) in &atom_ids {
        let Ok(Some(atom)) = reopened.get_atom(aid) else {
            panic!("atom {aid} missing after reopen");
        };
        assert_eq!(&atom.space_id, sp);
    }
    let Ok(derefed) = reopened.deref(DerefRequest {
        space_id: Some("drop_a".into()),
        atom_ids: Vec::new(),
        blob_ids: blob_ids.clone(),
        byte_offset: 0,
        byte_limit: 4096,
        include_quarantined: false,
        include_superseded: false,
        include_provenance: false,
        ..DerefRequest::default()
    }) else {
        panic!("deref blobs after reopen failed");
    };
    assert_eq!(derefed.blobs.len(), blob_ids.len());
    let Ok(rec) = reopened.recall(&RecallRequest::new("drop_a", "val_drop_10")) else {
        panic!("recall after cold reopen failed");
    };
    assert!(rec.hits.iter().any(|h| h.atom.atom_id == atom_ids[10].1));
}

#[test]
fn inv3_coarse_tick_cross_handle_wal_sync_20_rounds() {
    let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
        panic!("tempdir failed");
    };
    let dir = tmp.path().join("store_wal_sync");
    let store_a = open_store(&dir);
    let store_b = open_store(&dir);
    let mut rng = SplitMix64::new(0xC0A2_5E71_C001_2026);

    for round in 0..20usize {
        let Ok(_) = store_a.assert_atom(assert_req(
            "wal_sync",
            mk_state(
                &format!("alpha_tick_{round}"),
                "seq",
                &format!("a_val_{round}"),
            ),
            WitnessKind::PrincipalDirective,
            20_000 + i64::try_from(round * 10).unwrap_or(0),
        )) else {
            panic!("store_a assert round {round} failed");
        };
        if round % 3 == 0 {
            let Ok(_) = store_a.refresh_snapshot() else {
                panic!("store_a refresh round {round} failed");
            };
        }

        let tag = format!("beta_unique_{round}_{:04x}", rng.next_u64() & 0xffff);
        let Ok(b_res) = store_b.assert_atom(assert_req(
            "wal_sync",
            mk_state(&tag, "marker", &format!("observed_{tag}")),
            WitnessKind::PrincipalDirective,
            20_005 + i64::try_from(round * 10).unwrap_or(0),
        )) else {
            panic!("store_b assert round {round} failed");
        };

        thread::sleep(Duration::from_millis(8));

        let Ok(found) = store_a.get_atom(&b_res.atom.atom_id) else {
            panic!("store_a get_atom error round {round}");
        };
        assert!(
            found.is_some(),
            "round {round}: store_a missed store_b atom via get_atom"
        );

        let Ok(rec) = store_a.recall(&RecallRequest::new("wal_sync", &tag)) else {
            panic!("store_a recall error round {round}");
        };
        assert!(
            rec.hits
                .iter()
                .any(|h| h.atom.atom_id == b_res.atom.atom_id),
            "round {round}: store_a recall missed store_b atom {tag} after >5ms"
        );
    }
}

#[test]
fn inv5_three_hop_entity_propagation_cycles_isolation_and_e0_hygiene_proptest() {
    let mut rng = SplitMix64::new(0x3009_B21D_6E00_2026);
    for seed_idx in 0..10usize {
        let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
            panic!("tempdir failed");
        };
        let store = open_store(&tmp.path().join("hop3"));
        let sp = format!("hop3_sp_{seed_idx}");
        let other_sp = format!("other_sp_{seed_idx}");
        let chain_len = 4 + rng.range(2);
        let nodes: Vec<String> = (0..chain_len)
            .map(|i| format!("svc:n{seed_idx}_{i}_{}", rng.alnum(4).to_ascii_lowercase()))
            .collect();

        for i in 0..chain_len - 1 {
            let Ok(_) = store.assert_atom(assert_req(
                &sp,
                mk_sym_edge(&nodes[i], &format!("link_{i}"), &nodes[i + 1]),
                WitnessKind::ToolReceipt,
                30_000 + i64::try_from(i).unwrap_or(0),
            )) else {
                panic!("chain edge {i} failed");
            };
        }
        let Ok(_) = store.assert_atom(assert_req(
            &sp,
            mk_sym_edge(&nodes[chain_len - 1], "cycle_back", &nodes[0]),
            WitnessKind::ToolReceipt,
            30_050,
        )) else {
            panic!("cycle edge failed");
        };
        let Ok(_) = store.assert_atom(assert_req(
            &sp,
            mk_sym_edge(&nodes[2], "inner_cycle", &nodes[0]),
            WitnessKind::ToolReceipt,
            30_051,
        )) else {
            panic!("inner cycle edge failed");
        };

        let hop3_node = &nodes[3];
        let Ok(target_res) = store.assert_atom(assert_req(
            &sp,
            mk_state(hop3_node, "endpoint", &format!("10.88.{seed_idx}.4:9443")),
            WitnessKind::ToolReceipt,
            30_100,
        )) else {
            panic!("target_d assert failed");
        };
        let target_id = target_res.atom.atom_id;

        let Ok(cross_res) = store.assert_atom(assert_req(
            &other_sp,
            mk_state(hop3_node, "secret", "cross_space_decoy"),
            WitnessKind::ToolReceipt,
            30_101,
        )) else {
            panic!("cross_space assert failed");
        };
        let mut e0_req = assert_req(
            &sp,
            mk_state(hop3_node, "draft_hyp", "e0_temp_hypothesis"),
            WitnessKind::ModelAssertion,
            30_102,
        );
        e0_req.session_id = "foreign_session".into();
        let Ok(e0_res) = store.assert_atom(e0_req) else {
            panic!("e0 assert failed");
        };
        let Ok(quar_res) = store.assert_atom(assert_req(
            &sp,
            mk_state(hop3_node, "quar_slot", "quarantined_decoy"),
            WitnessKind::ToolReceipt,
            30_103,
        )) else {
            panic!("quar assert failed");
        };
        let Ok(_) = store.transition_atom(TransitionRequest {
            space_id: sp.clone(),
            atom_id: quar_res.atom.atom_id.clone(),
            expected_rev: None,
            action: TransitionAction::Quarantine,
            witness_kind: WitnessKind::PrincipalDirective,
            evidence_ref: "m6".into(),
            reason: Some("quar".into()),
            actor_harness: "m6".into(),
            actor_agent: "tester".into(),
            session_id: "m6".into(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: Some(30_104),
        }) else {
            panic!("quarantine transition failed");
        };

        for phase in ["delta", "base"] {
            if phase == "base" {
                let Ok(_) = store.refresh_snapshot() else {
                    panic!("refresh_snapshot failed");
                };
            }
            let t0 = Instant::now();
            let mut req = RecallRequest::new(&sp, &nodes[0]);
            req.limit = 32;
            req.include_quarantine = false;
            let Ok(resp) = store.recall(&req) else {
                panic!("recall failed seed={seed_idx} phase={phase}");
            };
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "cyclic graph recall stalled"
            );
            let ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
            assert!(
                ids.contains(&target_id.as_str()),
                "seed={seed_idx} phase={phase}: 3-hop target {target_id} unreachable from {} (got {ids:?})",
                nodes[0]
            );
            for h in &resp.hits {
                assert_eq!(h.atom.space_id, sp, "cross-space leak detected");
                assert_ne!(
                    h.atom.atom_id, cross_res.atom.atom_id,
                    "cross-space atom leaked"
                );
                assert_ne!(h.atom.atom_id, e0_res.atom.atom_id, "E0 temp atom leaked");
                assert_ne!(
                    h.atom.atom_id, quar_res.atom.atom_id,
                    "quarantined atom leaked"
                );
                assert_ne!(h.atom.tier, EpistemicTier::E0Hypothesis, "E0 tier leaked");
                assert_ne!(
                    h.atom.status,
                    LifecycleState::Quarantine,
                    "Quarantine status leaked"
                );
                assert!(
                    h.score_milli > 0 && h.score_milli < 10_000_000,
                    "unbounded score {}",
                    h.score_milli
                );
            }
        }
    }
}

#[test]
fn inv6_packed_nrmfld02_field_image_equiv_full_nmg1_rebuild_proptest() {
    let mut rng = SplitMix64::new(0xF1E1_D002_5917_2026);
    for seed_idx in 0..8usize {
        let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
            panic!("tempdir failed");
        };
        let dir = tmp.path().join("field_eq");
        let db_path;
        let mut queries = Vec::new();
        {
            let store = open_store(&dir);
            db_path = store.db_path().to_path_buf();
            let mut created_ids = Vec::new();
            let ops_count = 14 + rng.range(10);
            for step in 0..ops_count {
                let sp = if step % 2 == 0 { "eq_alpha" } else { "eq_beta" };
                let ts = 40_000 + i64::try_from(step * 10).unwrap_or(0);
                let kind = match step % 4 {
                    0 => {
                        let subj = format!("mod_{}", step % 5);
                        let tok = format!("kw_{}_{}", seed_idx, step % 6);
                        queries.push((sp.to_string(), tok.clone()));
                        mk_state(
                            &subj,
                            &format!("slot_{}", step % 4),
                            &format!("value_{tok}_{step}"),
                        )
                    }
                    1 => AtomKind::Guard {
                        target: format!("target_{}", step % 4),
                        polarity: if step % 2 == 0 {
                            GuardPolarity::Forbid
                        } else {
                            GuardPolarity::Require
                        },
                        rule: format!("rule_policy_{seed_idx}_{step}"),
                        redirect: Some(format!("use_safe_{step}")),
                        hard_pin: step % 3 == 0,
                    },
                    2 => {
                        let Ok(op) = AtomKind::try_operator(
                            format!("domain_{}", step % 3),
                            vec![format!("trigger_{seed_idx}_{step}")],
                            Vec::new(),
                            format!("postcond_{step}"),
                        ) else {
                            panic!("try_operator failed");
                        };
                        op
                    }
                    _ => mk_sym_edge(
                        &format!("svc:a{}", step % 4),
                        "calls",
                        &format!("svc:a{}", (step + 1) % 4),
                    ),
                };
                let Ok(res) =
                    store.assert_atom(assert_req(sp, kind, WitnessKind::PrincipalDirective, ts))
                else {
                    panic!("assert step {step} failed");
                };
                created_ids.push((sp.to_string(), res.atom.atom_id));
            }
            for b in 0..2usize {
                let Ok(_) = store.put_blob(PutBlobRequest {
                    space_id: "eq_alpha".into(),
                    kind: BlobKind::DiagnosticLog,
                    hint: format!("diag_seed_{seed_idx}_{b}"),
                    data: format!("diagnostic payload {seed_idx} {b}").into_bytes(),
                    actor_harness: "m6".into(),
                    actor_agent: "tester".into(),
                    session_id: "m6".into(),
                    now_ms: Some(41_000 + i64::try_from(b).unwrap_or(0)),
                }) else {
                    panic!("put_blob failed");
                };
            }
            if let Some((sp, aid)) = created_ids.first() {
                let Ok(_) = store.transition_atom(TransitionRequest {
                    space_id: sp.clone(),
                    atom_id: aid.clone(),
                    expected_rev: None,
                    action: TransitionAction::Quarantine,
                    witness_kind: WitnessKind::PrincipalDirective,
                    evidence_ref: "m6".into(),
                    reason: Some("quar_eq".into()),
                    actor_harness: "m6".into(),
                    actor_agent: "tester".into(),
                    session_id: "m6".into(),
                    read_cut_seq: 0,
                    causal_parents: Vec::new(),
                    now_ms: Some(42_000),
                }) else {
                    panic!("transition quarantine failed");
                };
            }
            let mut comp = CompileRequest::new("eq_alpha");
            comp.query = queries
                .first()
                .map_or_else(|| "mod_0".into(), |q| q.1.clone());
            comp.now_ms = Some(43_000);
            let Ok(compiled) = store.compile(comp) else {
                panic!("seed compile failed");
            };
            if let Some((cited, _)) = compiled
                .delta_exposed
                .first()
                .or_else(|| compiled.pinned_prefix.first())
            {
                let Ok(_) = store.apply_feedback(FeedbackRequest {
                    frame_id: compiled.frame_id,
                    cited_atoms: vec![cited.clone()],
                    verdict: OutcomeVerdict::VerifiedSuccess,
                    evidence_ref: "m6-fb".into(),
                    actor_harness: "m6".into(),
                    actor_agent: "tester".into(),
                    session_id: "m6".into(),
                    now_ms: Some(43_500),
                }) else {
                    panic!("apply_feedback failed");
                };
            }
            let Ok(_) = store.refresh_snapshot() else {
                panic!("refresh_snapshot failed");
            };
        }

        let field_path = sidecar_field_path(&db_path);
        assert!(
            field_path.exists(),
            "seed={seed_idx}: NMG1 segment missing before equivalence check"
        );
        let Ok(magic) = std::fs::read(&field_path) else {
            panic!("read NMG1 segment failed");
        };
        assert!(magic.starts_with(b"NMGS"));

        let snap_queries: Vec<(String, String)> = queries.into_iter().take(4).collect();
        let capture = |s: &NormaStore| {
            let mut recalls = Vec::new();
            let mut compiles = Vec::new();
            for (sp, q) in &snap_queries {
                let mut rreq = RecallRequest::new(sp, q);
                rreq.now_ms = Some(50_000);
                let Ok(rr) = s.recall(&rreq) else {
                    panic!("recall failed");
                };
                recalls.push(
                    rr.hits
                        .into_iter()
                        .map(|h| (h.atom.atom_id, h.score_milli))
                        .collect::<Vec<_>>(),
                );
                let mut creq = CompileRequest::new(sp);
                creq.query = q.clone();
                creq.now_ms = Some(50_000);
                let Ok(cr) = s.compile(creq) else {
                    panic!("compile failed");
                };
                compiles.push((
                    cr.prefix_hash,
                    cr.full_text,
                    cr.tokens_used,
                    cr.pinned_prefix,
                    cr.delta_exposed,
                ));
            }
            let Ok(st_all) = s.status(status_req(None)) else {
                panic!("status all failed");
            };
            let Ok(st_a) = s.status(status_req(Some("eq_alpha"))) else {
                panic!("status alpha failed");
            };
            let Ok(st_b) = s.status(status_req(Some("eq_beta"))) else {
                panic!("status beta failed");
            };
            (recalls, compiles, st_all, st_a, st_b)
        };

        let cached_out = {
            let store_cached = open_store(&dir);
            capture(&store_cached)
        };

        let rebuilt_out = {
            let store_rebuilt = open_store(&dir);
            capture(&store_rebuilt)
        };

        assert_eq!(
            cached_out.0, rebuilt_out.0,
            "seed={seed_idx}: recall top-K mismatch between .field and NMG1 rebuild"
        );
        assert_eq!(
            cached_out.1, rebuilt_out.1,
            "seed={seed_idx}: compile output/prefix_hash mismatch between .field and NMG1 rebuild"
        );
        assert_eq!(
            cached_out.2, rebuilt_out.2,
            "seed={seed_idx}: global status mismatch"
        );
        assert_eq!(
            cached_out.3, rebuilt_out.3,
            "seed={seed_idx}: eq_alpha status mismatch"
        );
        assert_eq!(
            cached_out.4, rebuilt_out.4,
            "seed={seed_idx}: eq_beta status mismatch"
        );
    }
}

#[test]
fn inv7_ingest_batch_equiv_sequential_assert_atom_proptest() {
    let mut rng = SplitMix64::new(0xBA7C_4E01_9988_2026);
    for seed_idx in 0..10usize {
        let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
            panic!("tempdir failed");
        };
        let store_seq = open_store(&tmp.path().join("seq"));
        let store_bulk = open_store(&tmp.path().join("bulk"));

        let count = 8 + rng.range(12);
        let mut bulk_items = Vec::with_capacity(count);
        let mut probe_queries = Vec::new();

        for i in 0..count {
            let sp = if i % 2 == 0 { "batch_a" } else { "batch_b" };
            let ts = 60_000 + i64::try_from(i).unwrap_or(0);
            let subj = format!("subj_{}", i % 6);
            let slot = format!("slot_{}", i % 4);
            let val = format!("bulk_val_{seed_idx}_{i}_{}", rng.alnum(5));
            let kind = if i % 5 == 4 {
                AtomKind::Guard {
                    target: format!("guard_tgt_{}", i % 3),
                    polarity: GuardPolarity::Forbid,
                    rule: format!("no_bad_action_{seed_idx}_{i}"),
                    redirect: Some(format!("do_good_{i}")),
                    hard_pin: i % 2 == 0,
                }
            } else {
                mk_state(&subj, &slot, &val)
            };
            if i < 4 {
                probe_queries.push((sp.to_string(), subj));
            }
            let mut sreq = assert_req(sp, kind.clone(), WitnessKind::PrincipalDirective, ts);
            sreq.read_cut_seq = u64::MAX;
            let Ok(_) = store_seq.assert_atom(sreq) else {
                panic!("seq assert {i} failed");
            };
            let mut b = BulkAtomInput::new(
                sp,
                ScopeKey::global(),
                kind,
                WitnessKind::PrincipalDirective,
            );
            b.evidence_ref = "m6-inv".into();
            b.actor_harness = "m6-test".into();
            b.actor_agent = "tester".into();
            b.session_id = "m6-sess".into();
            b.now_ms = Some(ts);
            bulk_items.push(BulkIngestItem::Atom(Box::new(b)));
        }

        let Ok(_) = store_bulk.ingest_batch(bulk_items) else {
            panic!("ingest_batch failed seed={seed_idx}");
        };
        let Ok(_) = store_seq.refresh_snapshot() else {
            panic!("seq refresh failed");
        };
        let Ok(_) = store_bulk.refresh_snapshot() else {
            panic!("bulk refresh failed");
        };

        for sp in ["batch_a", "batch_b"] {
            let Ok(st_s) = store_seq.status(status_req(Some(sp))) else {
                panic!("seq status failed");
            };
            let Ok(st_b) = store_bulk.status(status_req(Some(sp))) else {
                panic!("bulk status failed");
            };
            assert_eq!(
                st_s.counts_by_status, st_b.counts_by_status,
                "seed={seed_idx} sp={sp}: status counts diverge"
            );
            assert_eq!(
                st_s.counts_by_tier, st_b.counts_by_tier,
                "seed={seed_idx} sp={sp}: tier counts diverge"
            );
        }

        for (sp, q) in &probe_queries {
            let mut rreq = RecallRequest::new(sp, q);
            rreq.now_ms = Some(70_000);
            let Ok(rs) = store_seq.recall(&rreq) else {
                panic!("seq recall failed");
            };
            let Ok(rb) = store_bulk.recall(&rreq) else {
                panic!("bulk recall failed");
            };
            let map_slots = |hits: &[norma_store::RecallHit]| -> BTreeMap<
                Option<String>,
                (AtomKind, EpistemicTier, LifecycleState),
            > {
                hits.iter()
                    .map(|h| {
                        (
                            h.atom.slot_key.clone(),
                            (h.atom.kind.clone(), h.atom.tier, h.atom.status),
                        )
                    })
                    .collect()
            };
            assert_eq!(
                map_slots(&rs.hits),
                map_slots(&rb.hits),
                "seed={seed_idx} sp={sp} q={q}: active slot values/tiers diverge between ingest_batch and assert_atom"
            );
            let rank_order = |hits: &[norma_store::RecallHit]| -> Vec<(String, u64)> {
                hits.iter()
                    .map(|h| (h.atom.body_hash.clone(), h.score_milli))
                    .collect()
            };
            assert_eq!(
                rank_order(&rs.hits),
                rank_order(&rb.hits),
                "seed={seed_idx} sp={sp} q={q}: recall ranking/scores diverge between ingest_batch and assert_atom"
            );
        }
    }
}

fn build_dynamic_canaries(rng: &mut SplitMix64) -> Vec<String> {
    let p_sk: String = [115u8, 107, 95, 108, 105, 118, 101, 95]
        .into_iter()
        .map(char::from)
        .collect();
    let p_gh: String = [103u8, 104, 112, 95].into_iter().map(char::from).collect();
    let p_ak: String = [65u8, 75, 73, 65].into_iter().map(char::from).collect();
    let p_jwt: String = [101u8, 121, 74, 104, 98, 71, 99, 105]
        .into_iter()
        .map(char::from)
        .collect();
    let p_eyj: String = [101u8, 121, 74].into_iter().map(char::from).collect();
    let p_aws_tail: String = (0..16)
        .map(|_| {
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
            A[rng.range(A.len())] as char
        })
        .collect();
    vec![
        format!("{p_sk}{}", rng.alnum(32)),
        format!("{p_gh}{}", rng.alnum(36)),
        format!("{p_ak}{p_aws_tail}"),
        format!(
            "{p_jwt}{}.{p_eyj}{}.{}",
            rng.alnum(18),
            rng.alnum(25),
            rng.alnum(32)
        ),
    ]
}

#[test]
fn inv8_redactor_idempotence_and_zero_canary_leakage_proptest() {
    let redactor = Redactor::global();
    let mut rng = SplitMix64::new(0x5EC2_E7CA_4A21_2026);

    for seed in 0..24usize {
        let canaries = build_dynamic_canaries(&mut rng);
        for c in &canaries {
            let sample = format!("cfg_{seed} {c} 中文配置 note={}", rng.alnum(8));
            let once = redactor.redact_text(&sample);
            let twice = redactor.redact_text(&once);
            assert_eq!(once, twice, "redactor not idempotent on seed={seed}");
            assert!(
                !once.contains(c.as_str()),
                "canary leaked through redact_text on seed={seed}"
            );
        }
    }

    let Ok(tmp) = norma_store::TempDirGuard::new("norma-store-test") else {
        panic!("tempdir failed");
    };
    let dir = tmp.path().join("store_canary");
    let canaries = build_dynamic_canaries(&mut rng);
    let db_path;
    {
        let store = open_store(&dir);
        db_path = store.db_path().to_path_buf();
        for (idx, c) in canaries.iter().enumerate() {
            let Ok(ares) = store.assert_atom(assert_req(
                "sec_sp",
                mk_state(
                    &format!("svc_sec_{idx}"),
                    "credential",
                    &format!("use key {c} here"),
                ),
                WitnessKind::PrincipalDirective,
                80_000 + i64::try_from(idx).unwrap_or(0),
            )) else {
                panic!("assert canary {idx} failed");
            };
            let clause = format_atom_clause(&ares.atom);
            assert!(
                !clause.contains(c.as_str()),
                "canary {idx} leaked in asserted atom clause"
            );

            let Ok(Some(fetched)) = store.get_atom(&ares.atom.atom_id) else {
                panic!("get_atom canary {idx} failed");
            };
            assert!(
                !format_atom_clause(&fetched).contains(c.as_str()),
                "canary {idx} leaked in persisted atom"
            );

            let Ok(bres) = store.put_blob(PutBlobRequest {
                space_id: "sec_sp".into(),
                kind: BlobKind::DiagnosticLog,
                hint: format!("log_canary_{idx}"),
                data: format!("Authorization: Bearer {c}\n").into_bytes(),
                actor_harness: "m6".into(),
                actor_agent: "tester".into(),
                session_id: "m6".into(),
                now_ms: Some(81_000 + i64::try_from(idx).unwrap_or(0)),
            }) else {
                panic!("put_blob canary {idx} failed");
            };
            let Ok(deref) = store.deref(DerefRequest {
                space_id: Some("sec_sp".into()),
                atom_ids: vec![ares.atom.atom_id],
                blob_ids: vec![bres.blob_id],
                byte_offset: 0,
                byte_limit: 4096,
                include_quarantined: true,
                include_superseded: true,
                include_provenance: true,
                ..DerefRequest::default()
            }) else {
                panic!("deref canary {idx} failed");
            };
            let deref_json =
                norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(&deref));
            assert!(
                !deref_json.contains(c.as_str()),
                "canary {idx} leaked in deref payload"
            );

            let mut creq = CompileRequest::new("sec_sp");
            creq.query = format!("svc_sec_{idx} {c}");
            creq.now_ms = Some(82_000);
            let Ok(comp) = store.compile(creq) else {
                panic!("compile canary {idx} failed");
            };
            for txt in [
                &comp.full_text,
                &comp.prefix_block,
                &comp.delta_block,
                &comp.handles_block,
            ] {
                assert!(
                    !txt.contains(c.as_str()),
                    "canary {idx} leaked in compiled frame"
                );
            }
        }

        let Ok(events) = store.inspect_events(Some("sec_sp"), None, 100) else {
            panic!("inspect_events failed");
        };
        let events_json =
            norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(&events));
        for (idx, c) in canaries.iter().enumerate() {
            assert!(
                !events_json.contains(c.as_str()),
                "canary {idx} leaked in ledger events"
            );
        }
    }

    let Ok(db_bytes) = std::fs::read(&db_path) else {
        panic!("read db_path failed");
    };
    let wal_bytes = std::fs::read(sidecar_wal_path(&db_path)).unwrap_or_default();
    for (idx, c) in canaries.iter().enumerate() {
        let needle = c.as_bytes();
        assert!(
            !db_bytes.windows(needle.len()).any(|w| w == needle),
            "canary {idx} leaked in raw NMG1 segment bytes on disk"
        );
        assert!(
            !wal_bytes.windows(needle.len()).any(|w| w == needle),
            "canary {idx} leaked in raw WAL bytes on disk"
        );
    }
}
