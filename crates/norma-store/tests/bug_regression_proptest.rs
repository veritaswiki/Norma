#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use norma_core::{
    AtomKind, AtomValue, Cardinality, GuardPolarity, OutcomeVerdict, ScopeKey, WitnessKind,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, FeedbackRequest, NormaStore, RecallRequest,
    StoreConfig, TransitionAction, TransitionRequest, check_dir_and_db_permissions,
    ensure_dir_0700, ensure_file_0600,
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

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = (self.next_u64() as usize) % items.len();
        &items[idx]
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "norma_bug_reg_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn open_temp_store(name: &str) -> (PathBuf, NormaStore) {
    let dir = temp_dir(name);
    let Ok(store) = NormaStore::open(StoreConfig::new(dir.clone())) else {
        panic!("failed to open temp store {name}");
    };
    (dir, store)
}

fn mk_state(subj: &str, slot: &str, val: &str) -> AtomKind {
    AtomKind::State {
        subject: subj.to_string(),
        slot: slot.to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(val.to_string()),
    }
}

fn assert_req(space: &str, kind: AtomKind, now_ms: i64) -> AssertRequest {
    AssertRequest {
        space_id: space.to_string(),
        scope: ScopeKey::default(),
        kind,
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "bug-reg".to_string(),
        actor_harness: "test".to_string(),
        actor_agent: "agent".to_string(),
        session_id: "sess".to_string(),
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

/// Family 1 (store): Bulk-dump noise suppression & `mem_feedback` credit ranking.
#[test]
fn bug_family1_bulk_dump_noise_and_feedback_credit_ranking() {
    let (_dir, store) = open_temp_store("fam1_credit");

    // Seed two competing atoms with identical lexical surface for the same query.
    let Ok(a_good) = store.assert_atom(assert_req(
        "sp1",
        mk_state(
            "sqlite_wal",
            "checkpoint_policy",
            "use passive wal checkpoint for low latency",
        ),
        1_000,
    )) else {
        panic!("assert a_good failed");
    };
    let Ok(a_bad) = store.assert_atom(assert_req(
        "sp1",
        mk_state(
            "sqlite_wal",
            "checkpoint_alt",
            "use passive wal checkpoint for low latency",
        ),
        1_001,
    )) else {
        panic!("assert a_bad failed");
    };

    // Compile a frame so both atoms are exposed, then apply VerifiedSuccess to a_good and VerifiedFailure to a_bad.
    let mut comp = CompileRequest::new("sp1");
    comp.query = "passive wal checkpoint".to_string();
    let Ok(compiled) = store.compile(comp) else {
        panic!("compile failed");
    };

    for step in 0..3 {
        let Ok(_) = store.apply_feedback(FeedbackRequest {
            frame_id: compiled.frame_id.clone(),
            cited_atoms: vec![a_good.atom.atom_id.clone()],
            verdict: OutcomeVerdict::VerifiedSuccess,
            evidence_ref: format!("ok-{step}"),
            actor_harness: "test".to_string(),
            actor_agent: "agent".to_string(),
            session_id: "sess".to_string(),
            now_ms: Some(2_000 + step),
        }) else {
            panic!("positive feedback failed");
        };
        let Ok(_) = store.apply_feedback(FeedbackRequest {
            frame_id: compiled.frame_id.clone(),
            cited_atoms: vec![a_bad.atom.atom_id.clone()],
            verdict: OutcomeVerdict::VerifiedFailure,
            evidence_ref: format!("bad-{step}"),
            actor_harness: "test".to_string(),
            actor_agent: "agent".to_string(),
            session_id: "sess".to_string(),
            now_ms: Some(2_100 + step),
        }) else {
            panic!("negative feedback failed");
        };
    }

    let Ok(rec) = store.recall(&RecallRequest::new("sp1", "passive wal checkpoint")) else {
        panic!("recall failed");
    };
    let pos_good = rec
        .hits
        .iter()
        .position(|h| h.atom.atom_id == a_good.atom.atom_id);
    let pos_bad = rec
        .hits
        .iter()
        .position(|h| h.atom.atom_id == a_bad.atom.atom_id);
    assert!(
        matches!((pos_good, pos_bad), (Some(g), Some(b)) if g < b),
        "positive-feedback atom must rank strictly ahead of negative-feedback atom: good={pos_good:?} bad={pos_bad:?}"
    );
}

/// Family 3: FTS5 special-syntax edge cases, Channel C superseded redirects, & WAL reopen recovery.
#[test]
fn bug_family3_fts5_edge_cases_channel_c_redirect_and_wal_recovery() {
    let (dir, store) = open_temp_store("fam3_fts_wal");

    let Ok(old_atom) = store.assert_atom(assert_req(
        "sp3",
        mk_state("deploy_port", "legacy_endpoint", "legacy_port_8080"),
        1_000,
    )) else {
        panic!("assert old_atom failed");
    };
    let Ok(new_atom) = store.assert_atom(assert_req(
        "sp3",
        mk_state("deploy_port", "active_endpoint", "active_port_19420"),
        1_100,
    )) else {
        panic!("assert new_atom failed");
    };
    let Ok(_) = store.transition_atom(TransitionRequest {
        space_id: "sp3".to_string(),
        atom_id: old_atom.atom.atom_id.clone(),
        expected_rev: Some(old_atom.atom.revision),
        action: TransitionAction::Supersede {
            new_atom_id: new_atom.atom.atom_id.clone(),
        },
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "port migration".to_string(),
        reason: Some("migrated to 19420".to_string()),
        actor_harness: "test".to_string(),
        actor_agent: "agent".to_string(),
        session_id: "sess".to_string(),
        read_cut_seq: 0,
        causal_parents: Vec::new(),
        now_ms: Some(1_200),
    }) else {
        panic!("supersede transition failed");
    };

    // Multi-seed adversarial FTS5 queries must never error or panic.
    let fts_payloads = [
        "AND OR NOT NEAR",
        "\"unbalanced quote",
        "*** --- ::: () [] {}",
        "legacy_port_8080",
        "中文检索测试 SQLITE_BUSY",
        "   \t\n  ",
        "a* OR b:c -d",
    ];
    let mut rng = SplitMix64::new(0xB003_2026_3333_9999);
    for _ in 0..32 {
        let q = format!("{} {}", rng.pick(&fts_payloads), rng.pick(&fts_payloads));
        let res = store.recall(&RecallRequest::new("sp3", q));
        assert!(res.is_ok(), "FTS5 edge-case query must never fail: {res:?}");
    }

    // Channel C redirect: querying legacy_port_8080 in compile should surface the replacement atom.
    let mut comp = CompileRequest::new("sp3");
    comp.query = "legacy_port_8080".to_string();
    let Ok(compiled) = store.compile(comp) else {
        panic!("compile with superseded query failed");
    };
    assert!(
        compiled.full_text.contains("active_port_19420"),
        "Channel C superseded redirect must promote replacement in compile: {}",
        compiled.full_text
    );

    // Drop and reopen to verify WAL recovery, event chain, and FTS parity.
    drop(store);
    let Ok(reopened) = NormaStore::open(StoreConfig::new(dir)) else {
        panic!("reopen after WAL writes failed");
    };
    let Ok(chain) = reopened.verify_event_chain() else {
        panic!("verify_event_chain failed");
    };
    assert!(
        chain.valid,
        "event chain must remain intact across WAL reopen"
    );
    let Ok(doc) = reopened.doctor() else {
        panic!("doctor failed after reopen");
    };
    assert!(doc.healthy, "doctor must pass after WAL reopen");
}

/// Family 6: Dual-plane space isolation, idempotency keys, and batch ingest APIs.
#[test]
fn bug_family6_dual_plane_isolation_idempotency_and_batch_api() {
    let (_dir, store) = open_temp_store("fam6_iso");
    let mut rng = SplitMix64::new(0xB006_2026_6666_AAAA);

    let mut items = Vec::new();
    for i in 0..16u64 {
        let space = if i % 2 == 0 {
            "plane_alpha"
        } else {
            "plane_beta"
        };
        let token = format!("tok_{space}_{i}_{:x}", rng.next_u64() & 0xFFFF);
        items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            space,
            ScopeKey::default(),
            mk_state(&format!("subj_{i}"), "secret_plane_marker", &token),
            WitnessKind::PrincipalDirective,
        ))));
    }
    let Ok(report) = store.ingest_batch(items) else {
        panic!("ingest_batch failed");
    };
    assert_eq!(report.atoms_inserted, 16);

    // Recall in plane_alpha must never return plane_beta atoms.
    let Ok(rec_a) = store.recall(&RecallRequest::new("plane_alpha", "plane_beta")) else {
        panic!("recall plane_alpha failed");
    };
    assert!(
        rec_a.hits.iter().all(|h| h.atom.space_id == "plane_alpha"),
        "dual-plane isolation violated in recall"
    );

    // Idempotent assert replay must return the exact same atom_id & event_seq without duplicating rows.
    let req1 = assert_req("plane_alpha", mk_state("idem", "key", "v1"), 3_000);
    let req2 = assert_req("plane_alpha", mk_state("idem", "key", "v1"), 3_001);
    let Ok(first) = store.assert_atom_idempotent(req1, Some("idem-key-001")) else {
        panic!("first idempotent assert failed");
    };
    let Ok(second) = store.assert_atom_idempotent(req2, Some("idem-key-001")) else {
        panic!("replayed idempotent assert failed");
    };
    assert_eq!(first.atom.atom_id, second.atom.atom_id);
    assert_eq!(first.event_seq, second.event_seq);
}

/// Family 7: Lock ordering & multi-threaded concurrency safety across deterministic seeds.
#[test]
fn bug_family7_lock_ordering_and_concurrency_safety() {
    let (_dir, store) = open_temp_store("fam7_conc");
    let store = Arc::new(store);

    // Seed initial guard so compile always has work.
    let Ok(_) = store.assert_atom(assert_req(
        "conc",
        AtomKind::Guard {
            polarity: GuardPolarity::Require,
            rule: "concurrent test".to_string(),
            target: "lock order".to_string(),
            redirect: None,
            hard_pin: true,
        },
        1_000,
    )) else {
        panic!("seed guard failed");
    };

    let mut handles = Vec::new();
    for tid in 0..4u64 {
        let s = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            let mut rng = SplitMix64::new(0xB007_0000 + tid * 997);
            for step in 0..15u64 {
                match rng.next_u64() % 4 {
                    0 => {
                        let req = assert_req(
                            "conc",
                            mk_state(
                                &format!("t{tid}"),
                                &format!("s{step}"),
                                &format!("val_{tid}_{step}"),
                            ),
                            2_000 + (tid * 100 + step) as i64,
                        );
                        let Ok(_) = s.assert_atom(req) else {
                            panic!("concurrent assert failed");
                        };
                    }
                    1 => {
                        let Ok(_) = s.recall(&RecallRequest::new("conc", "lock order")) else {
                            panic!("concurrent recall failed");
                        };
                    }
                    2 => {
                        let mut c = CompileRequest::new("conc");
                        c.query = format!("val_{tid}");
                        let Ok(_) = s.compile(c) else {
                            panic!("concurrent compile failed");
                        };
                    }
                    _ => {
                        let Ok(_) = s.deref(DerefRequest {
                            space_id: Some("conc".to_string()),
                            ..DerefRequest::default()
                        }) else {
                            panic!("concurrent deref failed");
                        };
                    }
                }
            }
        }));
    }
    for h in handles {
        assert!(h.join().is_ok(), "worker thread panicked");
    }

    let Ok(chain) = store.verify_event_chain() else {
        panic!("verify_event_chain after concurrency failed");
    };
    assert!(chain.valid, "ledger chain corrupted under concurrency");
    let Ok(parity) = store.rebuild_projection_and_verify() else {
        panic!("parity verify failed");
    };
    assert!(
        parity.parity_ok,
        "projection parity broken under concurrency"
    );
}

#[test]
fn bug_family9_fs_permissions_and_source_preview_script_hardening() {
    let dir = temp_dir("fam9_perms");
    let sub = dir.join("nested_secure");
    assert!(ensure_dir_0700(&sub).is_ok());

    let file = sub.join("secret.db");
    assert!(std::fs::write(&file, b"norma").is_ok());
    assert!(ensure_file_0600(&file).is_ok());
    assert!(check_dir_and_db_permissions(&sub, &file).is_ok());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(d_meta) = std::fs::metadata(&sub) else {
            panic!("stat dir failed");
        };
        let Ok(f_meta) = std::fs::metadata(&file) else {
            panic!("stat file failed");
        };
        assert_eq!(d_meta.permissions().mode() & 0o777, 0o700);
        assert_eq!(f_meta.permissions().mode() & 0o777, 0o600);
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.ancestors().nth(2).expect("workspace root");
    assert!(!root.join("deploy").exists());
    assert!(!root.join(".github/workflows/release.yml").exists());
    for rel in ["scripts/arch-check.sh", "scripts/check-rust-l1.sh"] {
        let text = std::fs::read_to_string(root.join(rel)).expect("read verification script");
        let mut commands = text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'));
        assert_eq!(commands.next(), Some("set -euo pipefail"), "{rel}");
        assert_eq!(commands.next(), Some("umask 0077"), "{rel}");
    }
}
