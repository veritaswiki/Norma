#![forbid(unsafe_code)]

use std::path::PathBuf;

use norma_core::{
    AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind, redact::Redactor, tokenize_query,
};
use norma_store::{AssertRequest, CompileRequest, NormaStore, RecallRequest, StoreConfig};

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "norma_prop_bugs_{name}_{}_{}",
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

fn assert_req(
    space: &str,
    kind: AtomKind,
    now_ms: i64,
    override_supersession: bool,
) -> AssertRequest {
    AssertRequest {
        space_id: space.to_string(),
        scope: ScopeKey::default(),
        kind,
        witness_kind: WitnessKind::PrincipalDirective,
        evidence_ref: "prop-bugs".to_string(),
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
        override_supersession,
        attribution_verdict: None,
        learning_edge: None,
        custom_atom_id: None,
        now_ms: Some(now_ms),
    }
}

#[test]
fn prop_idf_dominance_and_inflection_over_1000_cases() {
    let (dir, store) = open_temp_store("idf_1000");
    let mut rng = SplitMix64::new(0x1DF0_2026_1206);
    let rare_pairs = [
        ("sunrise", "painted"),
        ("aurora", "sketched"),
        ("glacier", "photographed"),
        ("comet", "observed"),
    ];

    for i in 0..16usize {
        let subj = format!("distractor_{i:02}");
        let val = format!("Orla discussed routine notes number {i} in studio");
        let _ = store
            .assert_atom(assert_req(
                "idf-prop",
                mk_state(&subj, "log", &val),
                1_700_000_000_000 + (i as i64),
                false,
            ))
            .expect("seed distractor");
    }

    for case in 0..1_000usize {
        let (rare_noun, past_verb) = rare_pairs[case % rare_pairs.len()];
        let unique_tag = format!("tag{case:04}");
        let subj = format!("target_{case:04}");
        let val = format!("Orla {past_verb} that {rare_noun} {unique_tag}");
        let res = store
            .assert_atom(assert_req(
                "idf-prop",
                mk_state(&subj, "event", &val),
                1_700_001_000_000 + (case as i64),
                false,
            ))
            .expect("assert target");

        let query = format!("When did Orla {rare_noun} {unique_tag}?");
        let mut req = RecallRequest::new("idf-prop", query);
        req.limit = 3;
        let recall = store.recall(&req).expect("recall");

        assert!(
            recall
                .hits
                .iter()
                .take(3)
                .any(|a| a.atom.atom_id == res.atom.atom_id),
            "rare term target missing from top-3 on case {case}"
        );

        let cjk_toks = tokenize_query("中文记忆检索测试 01JP02CH40S000000000000001");
        assert!(!cjk_toks.is_empty());
        let _ = rng.next_u64();
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prop_utf8_slicing_and_redaction_firewall_1000() {
    let redactor = Redactor::default();
    let mut rng = SplitMix64::new(0xF1F2_F3F4_2026);
    let fragments = [
        "中文",
        "日本語テスト",
        "👩🏽‍🔬",
        "🦀",
        "\u{0007}",
        "\n",
        "hello ",
        "world ",
    ];

    for case in 0..1_000usize {
        let dyn_secret = [
            "sk",
            "proj",
            "canary",
            &format!("{case:04}abcdef1234567890"),
        ]
        .join("-");
        let mut payload = String::new();
        let segs = 3 + rng.gen_range(5);
        for _ in 0..segs {
            payload.push_str(fragments[rng.gen_range(fragments.len())]);
        }
        payload.push_str(" token=");
        payload.push_str(&dyn_secret);
        payload.push_str(" tail");

        let redacted = redactor.redact_text(&payload);
        assert!(
            !redacted.contains(&dyn_secret),
            "plaintext secret leaked on case {case}"
        );
        let _ = tokenize_query(&redacted);
    }
}

#[test]
fn prop_space_isolation_and_g06_anti_resurrection_1000() {
    let (dir, store) = open_temp_store("iso_g06_1000");
    let mut rng = SplitMix64::new(0x6060_2026_1206);

    for case in 0..1_000usize {
        let space_a = format!("space-a-{}", case % 8);
        let space_b = format!("space-b-{}", case % 8);
        let subj = format!("subj-{case}");
        let v1 = format!("v1-{case}-{}", rng.next_u64());
        let v2 = format!("v2-{case}-{}", rng.next_u64());
        let now = 1_700_002_000_000 + (case as i64) * 10;

        let r1 = store
            .assert_atom(assert_req(&space_a, mk_state(&subj, "k", &v1), now, false))
            .expect("assert r1");

        let mut rec_req = RecallRequest::new(space_b, v1.clone());
        rec_req.limit = 5;
        let rec_b = store.recall(&rec_req).expect("recall space_b");
        assert!(
            !rec_b.hits.iter().any(|a| a.atom.atom_id == r1.atom.atom_id),
            "cross-space leak on case {case}"
        );

        let mut req_r2 = assert_req(&space_a, mk_state(&subj, "k", &v2), now + 1, false);
        req_r2.supersedes_id = Some(r1.atom.atom_id.clone());
        let r2 = store.assert_atom(req_r2).expect("assert r2");
        assert_ne!(r1.atom.atom_id, r2.atom.atom_id);

        let blocked = store.assert_atom(assert_req(
            &space_a,
            mk_state(&subj, "k", &v1),
            now + 2,
            false,
        ));
        assert!(
            blocked.is_err(),
            "G06 failed to block resurrection on case {case}"
        );

        let resurrected = store
            .assert_atom(assert_req(
                &space_a,
                mk_state(&subj, "k", &v1),
                now + 3,
                true,
            ))
            .expect("override_supersession must succeed");
        assert!(!resurrected.atom.atom_id.is_empty());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prop_frozen_prefix_byte_determinism_1000() {
    let (dir, store) = open_temp_store("prefix_1000");
    let mut rng = SplitMix64::new(0xF802_2026_1206);

    for i in 0..8usize {
        let _ = store
            .assert_atom(assert_req(
                "prefix-prop",
                mk_state(
                    &format!("rule_{i}"),
                    "invariant",
                    &format!("frozen rule {i}"),
                ),
                1_700_003_000_000 + (i as i64),
                false,
            ))
            .expect("seed rule");
    }

    let mut first_req = CompileRequest::new("prefix-prop");
    first_req.session_id = "sess-prefix".to_string();
    first_req.query = "frozen rule".to_string();
    let first = store.compile(first_req).expect("first compile");

    for case in 0..1_000usize {
        let mut req = CompileRequest::new("prefix-prop");
        req.session_id = "sess-prefix".to_string();
        req.query = format!("frozen rule {}", rng.gen_range(8));
        req.known_prefix_hash = Some(first.prefix_hash.clone());
        let out = store.compile(req).expect("repeat compile");
        assert_eq!(
            out.prefix_hash, first.prefix_hash,
            "prefix hash drifted at {case}"
        );
        assert!(
            out.prefix_unchanged,
            "prefix_unchanged must be true at {case}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
