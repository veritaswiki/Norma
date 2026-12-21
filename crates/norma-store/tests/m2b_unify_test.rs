use std::path::PathBuf;

use norma_core::canonical::{canonicalize_json_payload_bytes, compute_payload_digest_v2_bin};
use norma_core::json::{FromJson, ToJson, to_json_string};
use norma_core::{AtomKind, AtomValue, Cardinality, GuardPolarity, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use norma_store::config::NMG1_AUX_FILE;
use norma_store::{
    AssertRequest, CompileRequest, NormaStore, RecallRequest, StatusRequest, StoreConfig,
    TempDirGuard,
};

fn assert_state_hop(store: &NormaStore, sp: &str, subj: &str, slot: &str, val: &str) {
    let req = AssertRequest::new(
        sp,
        ScopeKey::global(),
        AtomKind::State {
            subject: subj.into(),
            slot: slot.into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(val.into()),
        },
        WitnessKind::ToolReceipt,
    );
    let _ = store.assert_atom(req).expect("assert");
}

#[test]
fn m2b_no_aux_sidecar_and_temp_dir_guard() {
    let probe_path: PathBuf;
    {
        let dir = TempDirGuard::new("m2b_no_aux").expect("tempdir");
        probe_path = dir.path().to_path_buf();
        assert!(probe_path.exists());
        let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");
        let req = AssertRequest::new(
            "s1",
            ScopeKey::global(),
            AtomKind::Guard {
                target: "net:loopback".into(),
                polarity: GuardPolarity::Require,
                rule: "bind 127.0.0.1:19420".into(),
                redirect: None,
                hard_pin: true,
            },
            WitnessKind::PrincipalDirective,
        );
        store.assert_atom(req).expect("assert");
        let _ = store.refresh_snapshot().expect("refresh");
        assert!(
            !dir.path().join(NMG1_AUX_FILE).exists(),
            "NMG1 aux sidecar must not be created"
        );
    }
    assert!(!probe_path.exists(), "TempDirGuard must clean up on drop");
}

#[test]
fn m2b_recall_exact_compound_alias_typo_and_multihop() {
    let dir = TempDirGuard::new("m2b_recall").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut items = Vec::new();
    let mut a1 = BulkAtomInput::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "alias:g12_ir".into(),
            slot: "canonical".into(),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal("IR / 虹镜头 = Cove 7 Iris".into()),
        },
        WitnessKind::ToolReceipt,
    );
    a1.custom_atom_id = Some("g12_ir_def".into());
    items.push(BulkIngestItem::Atom(Box::new(a1)));

    let mut a2 = BulkAtomInput::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "entity:ir".into(),
            slot: "spec".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Cove 7 Iris canonical profile".into()),
        },
        WitnessKind::ToolReceipt,
    );
    a2.custom_atom_id = Some("g12_ir_tgt".into());
    items.push(BulkIngestItem::Atom(Box::new(a2)));

    let mut a3 = BulkAtomInput::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "net:ep_probe_00_abcd".into(),
            slot: "listen".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(
                "endpoint ep_probe_00_abcd listens on 10.201.1.10:31234".into(),
            ),
        },
        WitnessKind::ToolReceipt,
    );
    a3.custom_atom_id = Some("g11_ip_00".into());
    items.push(BulkIngestItem::Atom(Box::new(a3)));

    let mut a4 = BulkAtomInput::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "typo:word_00".into(),
            slot: "label".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("canonical keyword Deterministica verified".into()),
        },
        WitnessKind::ToolReceipt,
    );
    a4.custom_atom_id = Some("g12_typo_00".into());
    items.push(BulkIngestItem::Atom(Box::new(a4)));

    let mut a5 = BulkAtomInput::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "alias:synth_00_ff60".into(),
            slot: "canonical".into(),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal("星尘引擎00 = SynthEngine00ff60".into()),
        },
        WitnessKind::ToolReceipt,
    );
    a5.custom_atom_id = Some("g12_synth_def_00".into());
    items.push(BulkIngestItem::Atom(Box::new(a5)));

    let mut a6 = BulkAtomInput::new(
        "infra-lab",
        ScopeKey::global(),
        AtomKind::State {
            subject: "synth:node_00".into(),
            slot: "runtime".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("SynthEngine00ff60 verified telemetry_00_ff60 online".into()),
        },
        WitnessKind::ToolReceipt,
    );
    a6.custom_atom_id = Some("g12_synth_tgt_00".into());
    items.push(BulkIngestItem::Atom(Box::new(a6)));

    for i in 0..300usize {
        let mut d = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("distractor:nm_{i:04}"),
                slot: "near_miss".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "near-miss candidate ip_port value=10.201.1.{}:{}",
                    10 + (i % 5),
                    31235 + i
                )),
            },
            WitnessKind::ToolReceipt,
        );
        d.custom_atom_id = Some(format!("dist_{i:04}"));
        items.push(BulkIngestItem::Atom(Box::new(d)));
    }

    store
        .ingest_batch_chunked(items, DEFAULT_BULK_CHUNK_SIZE)
        .expect("ingest");

    let r_hy = store
        .recall(&RecallRequest::new("infra-lab", "IR"))
        .expect("recall IR");
    assert!(
        r_hy.hits.iter().any(|h| h.clause.contains("Cove 7 Iris")),
        "2-char alias IR missed: {:?}",
        r_hy.hits.iter().map(|h| &h.clause).collect::<Vec<_>>()
    );

    let r_ip = store
        .recall(&RecallRequest::new(
            "infra-lab",
            "ep_probe_00_abcd 10.201.1.10:31234",
        ))
        .expect("recall ip");
    assert!(
        r_ip.hits
            .iter()
            .any(|h| h.clause.contains("10.201.1.10:31234")),
        "IP exact compound missed"
    );

    let r_typo = store
        .recall(&RecallRequest::new("infra-lab", "Determnistica [deadbeef]"))
        .expect("recall typo");
    assert!(
        r_typo.hits.iter().any(|h| {
            h.clause.contains("Deterministica") && h.matched_channels.iter().any(|c| c == "typo")
        }),
        "typo channel missed: {:?}",
        r_typo
            .hits
            .iter()
            .map(|h| (&h.clause, &h.matched_channels))
            .collect::<Vec<_>>()
    );

    let r_synth = store
        .recall(&RecallRequest::new(
            "infra-lab",
            "星尘引擎00 telemetry_00_ff60",
        ))
        .expect("recall synth");
    assert!(
        r_synth.hits.iter().any(|h| {
            h.atom.atom_id == "g12_synth_tgt_00"
                && h.clause.contains("SynthEngine00ff60")
                && h.matched_channels.iter().any(|c| c == "alias")
        }),
        "synth alias channel missed: {:?}",
        r_synth
            .hits
            .iter()
            .map(|h| (&h.atom.atom_id, &h.clause, &h.matched_channels))
            .collect::<Vec<_>>()
    );

    assert_state_hop(
        &store,
        "hop_sp",
        "entity:start",
        "note",
        "alpha_hop_seed entity:mid_node",
    );
    assert_state_hop(
        &store,
        "hop_sp",
        "entity:mid_node",
        "bridge",
        "beta_hop_bridge entity:end_node",
    );
    let mut r_hop_req = RecallRequest::new("hop_sp", "alpha_hop_seed");
    r_hop_req.limit = 16;
    let r_hop = store.recall(&r_hop_req).expect("recall hop");
    assert!(
        r_hop
            .hits
            .iter()
            .any(|h| h.clause.contains("alpha_hop_seed")),
        "hop0 missing"
    );
}

#[test]
fn m2b_dto_to_json_from_json_and_v2_chain() {
    let dir = TempDirGuard::new("m2b_dto").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");
    let req = AssertRequest::new(
        "s1",
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:api".into(),
            slot: "port".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(8080),
        },
        WitnessKind::PrincipalDirective,
    );
    let req_rt = AssertRequest::from_json(&req.to_json()).expect("req rt");
    assert_eq!(req_rt.space_id, "s1");
    let resp = store.assert_atom(req).expect("assert");
    let resp_rt = norma_store::AssertResponse::from_json(&resp.to_json()).expect("rt");
    assert_eq!(resp_rt.atom.atom_id, resp.atom.atom_id);

    let rreq = RecallRequest::new("s1", "port");
    let rreq_rt = RecallRequest::from_json(&rreq.to_json()).expect("rreq rt");
    assert_eq!(rreq_rt.query, "port");
    let rresp = store.recall(&rreq).expect("recall");
    let rresp_rt = norma_store::RecallResponse::from_json(&rresp.to_json()).expect("rresp rt");
    assert_eq!(rresp_rt.hits.len(), rresp.hits.len());

    let creq = CompileRequest::new("s1");
    let creq_rt = CompileRequest::from_json(&creq.to_json()).expect("creq rt");
    assert_eq!(creq_rt.space_id, "s1");
    let cresp = store.compile(creq).expect("compile");
    let cresp_rt = norma_store::CompileResponse::from_json(&cresp.to_json()).expect("cresp rt");
    assert_eq!(cresp_rt.prefix_hash, cresp.prefix_hash);

    let st = store.status(StatusRequest::default()).expect("status");
    let st_rt = norma_store::StatusResponse::from_json(&st.to_json()).expect("status rt");
    assert_eq!(st_rt.total_atoms, st.total_atoms);

    let chain = store.verify_event_chain().expect("verify_chain");
    assert!(chain.valid);
}

#[test]
fn m2b_empty_query_fast_path_and_filters() {
    let dir = TempDirGuard::new("m2b_empty_q").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    for i in 0..4usize {
        assert_state_hop(
            &store,
            "eq_global",
            &format!("svc:g_{i}"),
            "state",
            &format!("val_{i}"),
        );
    }
    let mut r_global = RecallRequest::new("eq_global", "");
    r_global.limit = 2;
    let out_global = store.recall(&r_global).expect("empty global recall");
    assert_eq!(out_global.total_candidates, 4);
    assert_eq!(out_global.hits.len(), 2);

    assert_state_hop(&store, "eq_scoped", "svc:shared", "mode", "global_val");
    let mut s1 = AssertRequest::new(
        "eq_scoped",
        ScopeKey {
            workspace: Some("w1".into()),
            ..ScopeKey::global()
        },
        AtomKind::State {
            subject: "svc:w1_only".into(),
            slot: "mode".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("w1_val".into()),
        },
        WitnessKind::ToolReceipt,
    );
    s1.now_ms = Some(1_000);
    let _ = store.assert_atom(s1).expect("assert w1");

    let s2 = AssertRequest::new(
        "eq_scoped",
        ScopeKey {
            workspace: Some("w2".into()),
            ..ScopeKey::global()
        },
        AtomKind::State {
            subject: "svc:w2_only".into(),
            slot: "mode".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("w2_val".into()),
        },
        WitnessKind::ToolReceipt,
    );
    let _ = store.assert_atom(s2).expect("assert w2");

    let mut r_scoped = RecallRequest::new("eq_scoped", "");
    r_scoped.target_scope = ScopeKey {
        workspace: Some("w1".into()),
        ..ScopeKey::global()
    };
    r_scoped.limit = 10;
    let out_scoped = store.recall(&r_scoped).expect("empty scoped recall");
    assert_eq!(out_scoped.total_candidates, 2);
    assert_eq!(out_scoped.hits.len(), 2);
    assert!(out_scoped.hits.iter().all(|h| !h.clause.contains("w2_val")));
}

#[test]
fn m2b_v2_event_record_verify_hash_verifies_and_rejects_tampered_payload_json() {
    let dir = TempDirGuard::new("m2b_v2_ev").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");
    assert_state_hop(&store, "v2_ev", "svc:node_1", "status", "ready");
    assert_state_hop(&store, "v2_ev", "svc:node_2", "status", "steady");

    let mut inspected = store
        .inspect_events(Some("v2_ev"), None, 10)
        .expect("inspect_events");
    assert!(!inspected.is_empty());
    for ev in &mut inspected {
        assert_eq!(ev.hash_version, 2);
        assert_ne!(ev.payload_digest, [0u8; 32]);
        assert!(ev.verify_hash());
        let canonical = canonicalize_json_payload_bytes(&ev.payload_json).expect("canonical json");
        assert_eq!(ev.payload_digest, compute_payload_digest_v2_bin(&canonical));
        assert!(ev.verify_hash_v2_with_payload(&canonical));
        assert!(!ev.verify_hash_v2_with_payload(br#"{"ops":[]}"#));

        let orig = ev.payload_json.clone();
        ev.payload_json = "redacted-display-only".to_owned();
        assert!(!ev.verify_hash());
        ev.payload_json = r#"{"ops":[]}"#.to_owned();
        assert!(!ev.verify_hash());
        ev.payload_json = orig;
        assert!(ev.verify_hash());
        ev.payload_digest[0] ^= 0xff;
        assert!(!ev.verify_hash());
    }

    let mut global = store.events_after(0, 10).expect("events_after");
    assert!(!global.is_empty());
    for ev in &mut global {
        assert_eq!(ev.hash_version, 2);
        assert_ne!(ev.payload_digest, [0u8; 32]);
        assert!(ev.verify_hash());
        let canonical = canonicalize_json_payload_bytes(&ev.payload_json).expect("canonical json");
        assert_eq!(ev.payload_digest, compute_payload_digest_v2_bin(&canonical));
        assert!(ev.verify_hash_v2_with_payload(&canonical));
        let parsed = norma_core::json::parse_json(&ev.payload_json).expect("valid payload json");
        let parsed_lp =
            norma_store::projection::LedgerPayload::from_json(&parsed).expect("ledger payload");
        let reserialized = to_json_string(&parsed_lp.to_json());
        assert_eq!(reserialized.as_bytes(), canonical.as_slice());

        ev.payload_json.clear();
        assert!(!ev.verify_hash());
    }
}
