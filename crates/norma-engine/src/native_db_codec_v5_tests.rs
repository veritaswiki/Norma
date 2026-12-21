use norma_core::compact_codec::{compress_frame, compress_frame_high};
use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, Cardinality, CompactStep, CreditStats, EpistemicTier,
    EventType, GuardPolarity, LifecycleState, RedactMode, ScopeKey, WitnessKind, compute_body_hash,
    compute_slot_key, extract_subjects,
};

use super::pool::{hex_decode_12, write_pooled_kind};
use super::{
    ATOM_F_BODY_DERIVED, ATOM_F_DEFAULT_CREDIT, ATOM_F_REV_ONE, ATOM_F_SAME_SPACE,
    ATOM_F_SLOT_DERIVED, ATOM_F_SUBJ_DERIVED, ATOM_F_UPD_EQ_CREATED, ATOM_F_VERIFIED_EQ_ORIGIN,
    EV_F_ATOM_IDX, EV_F_ID_DERIVED, EV_F_READ_CUT_ZERO, EV_F_REV_ONE, EV_F_SAME_SPACE,
    EV_F_SELF_REF_OP, EV_F_TS_EQ_PREV, SPACE_SECTION_MAGIC, SPACE_SECTION_VERSION_V4, StrPool,
    V4_FLAGS_COLUMNAR_V5, V4_FLAGS_LEGACY, decode_space_events_into, decode_space_events_slice,
    decode_space_v4_atoms, decode_space_v4_with_events, encode_space_v4, mint_atom_id_expected,
    mint_event_id_expected, space_section_contains_atom_id,
};
use crate::epistemic::{EpistemicResult, EpistemicState, SpaceMeta, SupersessionEdge};
use crate::error::EngineError;
use crate::frame_store::FrameRecord;
use crate::ledger::codec::{
    BinaryWriter, event_type_to_u8, lifecycle_to_u8, tier_to_u8, witness_to_u8,
};
use crate::ledger::record_codec::compute_record_hash;
use crate::ledger::{EventRecord, LedgerOp, LedgerPayload};
use crate::native_db::space::SpaceState;

fn build_rich_space() -> EpistemicResult<(SpaceState, Vec<EventRecord>)> {
    let space_id = "sp-v5-test".to_owned();
    let base_ts = 1_700_000_000_000i64;
    let mut ep = EpistemicState::new().with_redact_mode(RedactMode::Redact);
    ep.spaces.insert(
        space_id.clone(),
        SpaceMeta {
            space_id: space_id.clone(),
            head_seq: 4,
            prefix_epoch: 2,
            prefix_hash: "ph-v5".into(),
            created_at_ms: base_ts,
        },
    );

    let sc1 = ScopeKey {
        workspace: Some("ws".into()),
        repo: Some("norma".into()),
        task: None,
        session: Some("s1".into()),
    };
    let k1 = AtomKind::State {
        subject: "session:s1:user".into(),
        slot: "turn_01_001".into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal("remember my favorite color is cobalt blue".into()),
    };
    let bh1 = compute_body_hash(&k1);
    let ts1 = base_ts + 10;
    let id1 = mint_atom_id_expected(1, &space_id, &bh1, ts1);

    let k2 = AtomKind::State {
        subject: "session:s1:assistant".into(),
        slot: "turn_01_002".into(),
        cardinality: Cardinality::Set,
        value: AtomValue::Literal("remember my favorite color is cobalt blue".into()),
    };
    let bh2 = compute_body_hash(&k2);
    let ts2 = base_ts + 20;
    let id2 = "aabbccddeeff001122334455".to_owned();

    let k3 = AtomKind::Operator {
        domain: "deploy".into(),
        match_terms: vec!["cargo".into(), "release".into()],
        steps: vec![CompactStep {
            cmd: "cargo test".into(),
            expect: Some("ok".into()),
        }],
        postcondition: "green".into(),
    };
    let bh3 = compute_body_hash(&k3);
    let ts3 = base_ts + 30;
    let id3 = "custom-non-hex-id-3".to_owned();

    let k4 = AtomKind::Guard {
        target: "db".into(),
        polarity: GuardPolarity::Forbid,
        rule: "raw-unwrap".into(),
        redirect: Some("propagate".into()),
        hard_pin: true,
    };
    let bh4 = compute_body_hash(&k4);
    let ts4 = base_ts + 40;
    let id4 = mint_atom_id_expected(4, &space_id, &bh4, ts4);

    let atoms = vec![
        Atom {
            atom_id: id1.clone(),
            space_id: space_id.clone(),
            revision: 1,
            scope: sc1.clone(),
            kind: k1.clone(),
            slot_key: compute_slot_key(&space_id, &sc1, &k1),
            subjects: extract_subjects(&k1),
            body_hash: bh1,
            tier: EpistemicTier::E2Verified,
            status: LifecycleState::Active,
            origin_seq: 1,
            verified_seq: Some(1),
            superseded_by: None,
            conflict_group: Some("cg-1".into()),
            anchors: vec![Anchor::SchemaRev {
                target: "codec".into(),
                rev: 5,
            }],
            credit: CreditStats {
                alpha_milli: 1200,
                beta_milli: 300,
                exposures: 5,
                citations: 3,
                ghost_exposures: 1,
                last_outcome_seq: 4,
            },
            token_len: 12,
            deref_blobs: vec!["blob-1".into()],
            created_at_ms: ts1,
            updated_at_ms: ts1 + 5,
        },
        Atom {
            atom_id: id2.clone(),
            space_id: space_id.clone(),
            revision: 2,
            scope: sc1.clone(),
            kind: k2,
            slot_key: Some("explicit-slot".into()),
            subjects: vec!["custom-subj".into()],
            body_hash: bh2,
            tier: EpistemicTier::E0Hypothesis,
            status: LifecycleState::Superseded,
            origin_seq: 2,
            verified_seq: None,
            superseded_by: Some(id1.clone()),
            conflict_group: None,
            anchors: Vec::new(),
            credit: CreditStats::default(),
            token_len: 9,
            deref_blobs: Vec::new(),
            created_at_ms: ts2,
            updated_at_ms: ts2,
        },
        Atom {
            atom_id: id3.clone(),
            space_id: space_id.clone(),
            revision: 1,
            scope: ScopeKey::global(),
            kind: k3.clone(),
            slot_key: compute_slot_key(&space_id, &ScopeKey::global(), &k3),
            subjects: extract_subjects(&k3),
            body_hash: bh3,
            tier: EpistemicTier::E1Corroborated,
            status: LifecycleState::Active,
            origin_seq: 3,
            verified_seq: Some(3),
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            credit: CreditStats::default(),
            token_len: 8,
            deref_blobs: Vec::new(),
            created_at_ms: ts3,
            updated_at_ms: ts3,
        },
        Atom {
            atom_id: id4.clone(),
            space_id: space_id.clone(),
            revision: 1,
            scope: sc1,
            kind: k4.clone(),
            slot_key: compute_slot_key(&space_id, &ScopeKey::global(), &k4),
            subjects: extract_subjects(&k4),
            body_hash: bh4,
            tier: EpistemicTier::E3Axiom,
            status: LifecycleState::Active,
            origin_seq: 4,
            verified_seq: Some(4),
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            credit: CreditStats::default(),
            token_len: 7,
            deref_blobs: Vec::new(),
            created_at_ms: ts4,
            updated_at_ms: ts4,
        },
    ];

    for a in &atoms {
        ep.upsert_atom_state(a.clone());
    }
    ep.add_supersession_edge_state(SupersessionEdge {
        old_atom_id: id2.clone(),
        new_atom_id: id1.clone(),
        relation: "supersedes".into(),
        event_seq: 2,
        created_at_ms: ts2,
    });
    ep.tombstone_body_hashes.insert(
        (
            space_id.clone(),
            "global".into(),
            Some("slot-x".into()),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
        ),
        ("tb-1".into(), Some(id1.clone())),
    );
    ep.idempotency_keys
        .insert("idem-1".into(), b"payload-1".to_vec());
    ep.frames.insert(FrameRecord {
        frame_id: "frame-1".into(),
        space_id: space_id.clone(),
        session_id: "s1".into(),
        epoch_num: 1,
        epoch_base_seq: 0,
        read_seq: 4,
        prefix_hash: "ph-v5".into(),
        pinned_atoms: vec![(id1.clone(), 1)],
        delta_exposed: vec![id3.clone()],
        used_tokens: 42,
        budget_tokens: 2048,
        created_at_ms: ts1,
        expires_at_ms: ts1 + 60_000,
    })?;

    let mut events = Vec::new();
    let mut prev_hash = [0u8; 32];
    for (idx, a) in atoms.iter().enumerate() {
        let event_seq = (idx + 1) as u64;
        let payload = if idx == 2 {
            LedgerPayload {
                ops: vec![LedgerOp::AddSupersessionEdge {
                    old_atom_id: id2.clone(),
                    new_atom_id: id1.clone(),
                    relation: "supersedes".into(),
                }],
                frame_id: Some("frame-1".into()),
                note: Some("note-v5".into()),
            }
        } else {
            LedgerPayload {
                ops: vec![LedgerOp::UpsertAtomRef {
                    atom_id: a.atom_id.clone(),
                    space_id: space_id.clone(),
                    body_hash: a.body_hash.clone(),
                    revision: a.revision,
                    status: a.status,
                    blob_ids: Vec::new(),
                }],
                frame_id: None,
                note: None,
            }
        };
        let mut ev = EventRecord {
            event_seq,
            event_id: mint_event_id_expected(event_seq, &space_id, &a.atom_id, a.created_at_ms),
            space_id: space_id.clone(),
            atom_id: a.atom_id.clone(),
            event_kind: EventType::Assert,
            witness_kind: WitnessKind::PrincipalDirective,
            actor_harness: "norma-test".into(),
            actor_agent: "m2b".into(),
            session_id: "s1".into(),
            read_cut_seq: if idx == 1 { 1 } else { 0 },
            expected_rev: if idx == 1 { Some(1) } else { None },
            resulting_rev: a.revision,
            evidence_ref: "ev-shared".into(),
            causal_parents: if idx == 1 { vec![1] } else { Vec::new() },
            payload,
            created_at_ms: if idx == 3 { ts3 } else { a.created_at_ms },
            prev_hash,
            event_hash: [0u8; 32],
        };
        ev.event_hash = compute_record_hash(&ev)?;
        prev_hash = ev.event_hash;
        ep.ledger.push_verified(ev.clone())?;
        events.push(ev);
    }

    let mut orig = norma_core::fxhash::FxHashMap::default();
    orig.insert(id3, "s1".into());
    let doc_order = vec![id1, id4, id2, "doc-only-ghost".into()];
    let space = SpaceState::from_decoded_lazy(
        space_id,
        ep,
        doc_order,
        vec![(0, "rel-x".into(), 1, 512)],
        3,
        orig,
        false,
        events.len() as u64,
        None,
    )?;
    Ok((space, events))
}

#[test]
fn v5_lossless_roundtrip_all_variants_and_events() -> EpistemicResult<()> {
    let (space, orig_events) = build_rich_space()?;
    let encoded = encode_space_v4(&space)?;
    assert_eq!(encoded.get(0..4), Some(SPACE_SECTION_MAGIC.as_slice()));
    assert_eq!(
        encoded.get(4..6),
        Some(SPACE_SECTION_VERSION_V4.to_le_bytes().as_slice())
    );
    assert_eq!(
        encoded.get(6..8),
        Some(V4_FLAGS_COLUMNAR_V5.to_le_bytes().as_slice())
    );

    let (decoded_space, decoded_events) =
        decode_space_v4_with_events(&encoded, RedactMode::Redact, 0, 100)?;
    assert_eq!(decoded_space.space_id, space.space_id);
    assert_eq!(decoded_space.doc_to_atom, space.doc_to_atom);
    assert_eq!(decoded_space.custom_edges, space.custom_edges);
    assert_eq!(decoded_space.origin_sessions, space.origin_sessions);
    assert_eq!(
        decoded_space.epistemic.atoms().len(),
        space.epistemic.atoms().len()
    );
    for (aid, expected) in space.epistemic.atoms() {
        let actual = decoded_space.epistemic.get_atom(aid);
        assert_eq!(actual, Some(expected));
    }
    assert_eq!(
        decoded_space.epistemic.supersession_edges().len(),
        space.epistemic.supersession_edges().len()
    );
    assert_eq!(
        decoded_space.epistemic.tombstone_body_hashes.len(),
        space.epistemic.tombstone_body_hashes.len()
    );
    assert_eq!(
        decoded_space.epistemic.idempotency_keys,
        space.epistemic.idempotency_keys
    );
    assert_eq!(decoded_events, orig_events);

    let mut atoms_only = decode_space_v4_atoms(&encoded, RedactMode::Redact)?;
    assert_eq!(atoms_only.epistemic.ledger().len(), 0);
    decode_space_events_into(&encoded, &mut atoms_only.epistemic)?;
    assert_eq!(
        atoms_only.epistemic.ledger().records(),
        orig_events.as_slice()
    );

    let slice = decode_space_events_slice(&encoded, &atoms_only.epistemic, 1, 2)?;
    assert_eq!(slice.len(), 2);
    assert_eq!(slice.first(), orig_events.get(1));
    assert_eq!(slice.get(1), orig_events.get(2));

    assert!(space_section_contains_atom_id(
        &encoded,
        "custom-non-hex-id-3"
    )?);
    assert!(space_section_contains_atom_id(&encoded, "doc-only-ghost")?);
    assert!(!space_section_contains_atom_id(&encoded, "missing-atom")?);
    Ok(())
}

#[test]
fn v4_legacy_flags_zero_backward_compat_decode() -> EpistemicResult<()> {
    let space_id = "sp-v4-legacy";
    let base_ts = 1_700_000_000_000i64;
    let kind = AtomKind::State {
        subject: "svc".into(),
        slot: "status".into(),
        cardinality: Cardinality::Single,
        value: AtomValue::Sym("healthy".into()),
    };
    let bhash = compute_body_hash(&kind);
    let aid = mint_atom_id_expected(1, space_id, &bhash, base_ts);

    let mut str_pool = StrPool::new();
    let sp_idx = str_pool.intern(space_id)?;
    let ph_idx = str_pool.intern("ph-v4")?;

    let mut atoms_body = BinaryWriter::with_capacity(256);
    atoms_body.write_len(1)?;
    let raw12 = hex_decode_12(&aid).ok_or_else(|| EngineError::Codec("hex12".into()))?;
    atoms_body.write_u8(1);
    for b in raw12 {
        atoms_body.write_u8(b);
    }
    atoms_body.write_len(1)?;

    atoms_body.write_len(1)?;
    atoms_body.write_u32(0);
    let flags = ATOM_F_SAME_SPACE
        | ATOM_F_REV_ONE
        | ATOM_F_BODY_DERIVED
        | ATOM_F_SLOT_DERIVED
        | ATOM_F_SUBJ_DERIVED
        | ATOM_F_VERIFIED_EQ_ORIGIN
        | ATOM_F_DEFAULT_CREDIT
        | ATOM_F_UPD_EQ_CREATED;
    atoms_body.write_u16_le(flags);
    atoms_body.write_u8(0);
    write_pooled_kind(&mut atoms_body, &kind, &mut str_pool)?;
    atoms_body.write_u8(
        (tier_to_u8(EpistemicTier::E2Verified) & 0x0F)
            | ((lifecycle_to_u8(LifecycleState::Active) & 0x0F) << 4),
    );
    atoms_body.write_i64(1);
    atoms_body.write_u32(4);
    atoms_body.write_i64(0);
    for _ in 0..5 {
        atoms_body.write_len(0)?;
    }

    let mut atoms_w = BinaryWriter::with_capacity(512);
    str_pool.write_to(&mut atoms_w)?;
    atoms_w.write_u32(sp_idx);
    atoms_w.write_u64(1);
    atoms_w.write_u32(1);
    atoms_w.write_u32(ph_idx);
    atoms_w.write_i64(base_ts);
    let atoms_comp = compress_frame(&[atoms_w.into_bytes(), atoms_body.into_bytes()].concat());

    let mut ev = EventRecord {
        event_seq: 1,
        event_id: mint_event_id_expected(1, space_id, &aid, base_ts),
        space_id: space_id.to_owned(),
        atom_id: aid.clone(),
        event_kind: EventType::Assert,
        witness_kind: WitnessKind::ToolReceipt,
        actor_harness: "norma".into(),
        actor_agent: "m2b".into(),
        session_id: "s1".into(),
        read_cut_seq: 0,
        expected_rev: None,
        resulting_rev: 1,
        evidence_ref: "ev-v4".into(),
        causal_parents: Vec::new(),
        payload: LedgerPayload {
            ops: vec![LedgerOp::UpsertAtomRef {
                atom_id: aid.clone(),
                space_id: space_id.to_owned(),
                body_hash: bhash,
                revision: 1,
                status: LifecycleState::Active,
                blob_ids: Vec::new(),
            }],
            frame_id: None,
            note: None,
        },
        created_at_ms: base_ts,
        prev_hash: [0u8; 32],
        event_hash: [0u8; 32],
    };
    ev.event_hash = compute_record_hash(&ev)?;

    let mut ev_pool = StrPool::new();
    let mut ev_body = BinaryWriter::with_capacity(128);
    let ef = EV_F_SAME_SPACE
        | EV_F_ID_DERIVED
        | EV_F_ATOM_IDX
        | EV_F_READ_CUT_ZERO
        | EV_F_REV_ONE
        | EV_F_SELF_REF_OP
        | EV_F_TS_EQ_PREV;
    ev_body.write_len(1)?;
    ev_body.write_u16_le(ef);
    ev_body.write_u32(0);
    ev_body.write_u8(
        (event_type_to_u8(ev.event_kind) & 0x0F) | ((witness_to_u8(ev.witness_kind) & 0x0F) << 4),
    );
    ev_body.write_u32(ev_pool.intern(&ev.actor_harness)?);
    ev_body.write_u32(ev_pool.intern(&ev.actor_agent)?);
    ev_body.write_u32(ev_pool.intern(&ev.session_id)?);
    ev_body.write_u32(ev_pool.intern(&ev.evidence_ref)?);
    ev_body.write_u8(lifecycle_to_u8(LifecycleState::Active));

    let mut ev_w = BinaryWriter::with_capacity(256);
    ev_pool.write_to(&mut ev_w)?;
    let ev_comp = compress_frame_high(&[ev_w.into_bytes(), ev_body.into_bytes()].concat());

    let mut section = Vec::new();
    section.extend_from_slice(&SPACE_SECTION_MAGIC);
    section.extend_from_slice(&SPACE_SECTION_VERSION_V4.to_le_bytes());
    section.extend_from_slice(&V4_FLAGS_LEGACY.to_le_bytes());
    section.extend_from_slice(&(atoms_comp.len() as u32).to_le_bytes());
    section.extend_from_slice(&(ev_comp.len() as u32).to_le_bytes());
    section.extend_from_slice(&1u64.to_le_bytes());
    section.extend_from_slice(&atoms_comp);
    section.extend_from_slice(&ev_comp);

    let (decoded_sp, decoded_evs) =
        decode_space_v4_with_events(&section, RedactMode::Redact, 0, 10)?;
    assert_eq!(decoded_sp.epistemic.atoms().len(), 1);
    assert_eq!(decoded_evs, vec![ev.clone()]);
    assert!(space_section_contains_atom_id(&section, &aid)?);

    let mut atoms_only = decode_space_v4_atoms(&section, RedactMode::Redact)?;
    decode_space_events_into(&section, &mut atoms_only.epistemic)?;
    assert_eq!(atoms_only.epistemic.ledger().records(), &[ev.clone()]);
    assert_eq!(
        decode_space_events_slice(&section, &atoms_only.epistemic, 0, 5)?,
        vec![ev]
    );
    Ok(())
}
