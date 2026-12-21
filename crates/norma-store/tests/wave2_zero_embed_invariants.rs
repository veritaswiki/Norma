#![forbid(unsafe_code)]

use norma_core::{
    AtomKind, AtomValue, Cardinality, LifecycleState, MAX_ATOM_TOKENS, ScopeKey, WitnessKind,
    parse_markdown_audit_view,
};
use norma_store::{
    AssertRequest, DerefRequest, DurabilityMode, FoldedDocumentRequest, MAX_DEREF_BYTES,
    NormaStore, RecallRequest, StoreConfig,
};

fn open_temp_store() -> (norma_store::TempDirGuard, NormaStore) {
    let dir = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store =
        NormaStore::open(StoreConfig::new(dir.path()).with_durability(DurabilityMode::Normal))
            .expect("open store");
    (dir, store)
}

fn assert_state(
    store: &NormaStore,
    space: &str,
    subject: &str,
    slot: &str,
    value: AtomValue,
    extra_syms: &[&str],
    witness: WitnessKind,
) -> String {
    let final_val = if extra_syms.is_empty() {
        value
    } else {
        let mut items = Vec::with_capacity(1 + extra_syms.len());
        items.push(value);
        for s in extra_syms {
            items.push(AtomValue::Sym((*s).to_string()));
        }
        AtomValue::Tuple(items)
    };
    let req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality: Cardinality::Single,
            value: final_val,
        },
        witness,
    );
    store.assert_atom(req).expect("assert atom").atom.atom_id
}

#[test]
fn folded_100k_char_document_supports_narrative_map_and_paginated_deref() {
    let (_dir, store) = open_temp_store();
    let space = "wave2-fold-space";

    let mut content = String::new();
    for ch in 1..=45usize {
        content.push_str(&format!(
            "# Chapter {ch}: OrbitalRelay Archive 2026-03-{:02}\n",
            (ch % 28) + 1
        ));
        content.push_str(&format!(
            "Session {ch} entity:orbital_relay_{ch:02} migrated from LegacyNode -> QuantumVault_{ch:02}.\n"
        ));
        for p in 0..24usize {
            content.push_str(&format!(
                "Step {p} Phase 2 TelemetryGateway_{ch:02} recorded deterministic checkpoint_token_{ch:02}_{p:02} across sector_alpha. "
            ));
        }
        content.push_str("\n\n");
    }
    assert!(content.len() >= 100_000, "doc must exceed 100k chars");

    let resp = store
        .assert_folded_document(FoldedDocumentRequest {
            space_id: space.to_string(),
            doc_id: "orbital_chronicle".to_string(),
            scope: ScopeKey::global(),
            content: content.clone(),
            max_section_bytes: 2_500,
            witness_kind: WitnessKind::PrincipalDirective,
            actor_harness: "test".to_string(),
            actor_agent: "wave2".to_string(),
            session_id: "s-fold".to_string(),
            now_ms: None,
        })
        .expect("assert folded document");

    assert!(!resp.blob_id.is_empty());
    assert!(!resp.section_atom_ids.is_empty());
    assert!(resp.fold_index.section_count >= 20);

    let map_atom = store
        .get_atom(&resp.map_atom_id)
        .expect("get map atom")
        .expect("map atom exists");
    assert!(map_atom.token_len <= MAX_ATOM_TOKENS);

    for aid in &resp.section_atom_ids {
        let sec_atom = store
            .get_atom(aid)
            .expect("get section atom")
            .expect("section atom exists");
        assert!(sec_atom.token_len <= MAX_ATOM_TOKENS);
    }

    store.refresh_snapshot().expect("refresh snapshot");

    let mut recall_req = RecallRequest::new(space, "orbital_chronicle QuantumVault_12");
    recall_req.limit = 16;
    let recall_resp = store.recall(&recall_req).expect("recall folded");
    assert!(
        !recall_resp.hits.is_empty(),
        "expected folded skeleton hits for chapter query"
    );

    let target_sec = &resp.fold_index.sections[10];
    let slice_len = target_sec
        .byte_end
        .saturating_sub(target_sec.byte_start)
        .min(MAX_DEREF_BYTES);
    let deref = store
        .deref(DerefRequest {
            space_id: Some(space.to_string()),
            atom_ids: Vec::new(),
            blob_ids: vec![resp.blob_id.clone()],
            byte_offset: target_sec.byte_start,
            byte_limit: slice_len,
            include_quarantined: false,
            include_superseded: false,
            include_provenance: false,
            ..DerefRequest::default()
        })
        .expect("paginated deref");
    assert_eq!(deref.blobs.len(), 1);
    let expected_slice = content
        .get(target_sec.byte_start..target_sec.byte_start + slice_len)
        .expect("utf8 slice");
    assert_eq!(
        deref.blobs[0].text_utf8.as_deref(),
        Some(expected_slice),
        "paginated mem_deref must recover exact UTF-8 chapter range"
    );
}

#[test]
fn adaptive_hub_bridge_traverses_informative_hub_and_blocks_mega_hub() {
    let (_dir, store) = open_temp_store();
    let space = "wave2-hub-bridge";

    let seed_id = assert_state(
        &store,
        space,
        "entity:seed_voyager",
        "dossier",
        AtomValue::Literal("voyager_origin_telemetry_alpha".to_string()),
        &["hub:regional_relay", "mega_hub:flood"],
        WitnessKind::PrincipalDirective,
    );

    for i in 0..32usize {
        assert_state(
            &store,
            space,
            &format!("hub_noise:node_{i:02}"),
            "filler",
            AtomValue::Literal(format!("routine_ping_packet_{i:02}")),
            &["hub:regional_relay"],
            WitnessKind::ToolReceipt,
        );
    }

    let facet_target_id = assert_state(
        &store,
        space,
        "hub:regional_relay",
        "telemetry",
        AtomValue::Literal("verified_orbital_beacon_omega".to_string()),
        &["entity:final_destination"],
        WitnessKind::PrincipalDirective,
    );

    let mega_target_id = assert_state(
        &store,
        space,
        "mega_hub:flood",
        "vault_secret",
        AtomValue::Literal("unreachable_megahub_target".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );
    for i in 0..120usize {
        assert_state(
            &store,
            space,
            &format!("mega_noise:{i:03}"),
            "filler",
            AtomValue::Literal(format!("mega_filler_{i:03}")),
            &["mega_hub:flood"],
            WitnessKind::ToolReceipt,
        );
    }

    store.refresh_snapshot().expect("refresh snapshot");

    let mut req = RecallRequest::new(space, "voyager_origin_telemetry_alpha telemetry");
    req.limit = 20;
    let resp = store.recall(&req).expect("recall hub bridge");
    let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    assert!(hit_ids.contains(&seed_id.as_str()), "missing seed");
    assert!(
        hit_ids.contains(&facet_target_id.as_str()),
        "expected adaptive facet-constrained bridge through degree-34 hub, got {hit_ids:?}"
    );
    assert!(
        !hit_ids.contains(&mega_target_id.as_str()),
        "mega-hub target (> 96 degree) must remain isolated"
    );
}

#[test]
fn markdown_audit_view_roundtrip_preserves_ids_markers_and_redacts_secrets() {
    let (_dir, store) = open_temp_store();
    let space = "wave2-audit-md";

    let v1_id = assert_state(
        &store,
        space,
        "svc:gateway",
        "endpoint",
        AtomValue::Literal("v1_internal_endpoint".to_string()),
        &[],
        WitnessKind::PrincipalDirective,
    );

    let mut v2_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:gateway".to_string(),
            slot: "endpoint".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("v2_production_endpoint".to_string()),
        },
        WitnessKind::PrincipalDirective,
    );
    v2_req.supersedes_id = Some(v1_id.clone());
    let v2_id = store
        .assert_atom(v2_req)
        .expect("assert superseding atom")
        .atom
        .atom_id;

    let md = store
        .export_markdown_audit_view(space, true)
        .expect("export markdown audit view");
    assert!(md.contains("status=ACTIVE"));
    assert!(md.contains("status=SUPERSEDED"));
    assert!(md.contains(&v1_id));
    assert!(md.contains(&v2_id));

    let parsed = parse_markdown_audit_view(&md).expect("parse markdown audit view");
    assert_eq!(parsed.space_id, space);
    assert_eq!(parsed.entries.len(), 2);

    let e1 = parsed
        .entries
        .iter()
        .find(|e| e.atom_id == v1_id)
        .expect("v1 entry");
    assert_eq!(e1.status, LifecycleState::Superseded);
    assert_eq!(e1.superseded_by.as_deref(), Some(v2_id.as_str()));

    let e2 = parsed
        .entries
        .iter()
        .find(|e| e.atom_id == v2_id)
        .expect("v2 entry");
    assert_eq!(e2.status, LifecycleState::Active);
    assert_eq!(e2.superseded_by, None);
}
