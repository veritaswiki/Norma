#![forbid(unsafe_code)]

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, DOCTREE_L3_PLUS_L2_MAX_BYTES, ScopeKey, WitnessKind,
};
use norma_store::{
    AssertRequest, BlobTilePostingsIndex, CompileRequest, DerefRequest, MAX_DEREF_BYTES,
    NormaStore, PutBlobRequest, StoreConfig, TempDirGuard, blob_tiles_segment_path,
};

#[test]
fn deep_4mib_blob_tile_postings_and_mmap_roundtrip_locate_220kb_clue() {
    let dir = TempDirGuard::new("norma-v3-04-blob-4mib").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut log_doc = String::with_capacity(320_000);
    for i in 0..3_200 {
        log_doc.push_str(&format!(
            "Record {i}: Routine telemetry sweep reported nominal pressure along sector east.\n"
        ));
    }
    let clue_offset = log_doc.len();
    assert!(clue_offset > 220_000);
    log_doc.push_str(
        "CRITICAL FINDING: Auditor Kovacs verified Zircon Manifold archived the basalt ledger inside Vault-77B.\n",
    );
    for i in 3_200..4_200 {
        log_doc.push_str(&format!(
            "Record {i}: Telemetry sweep continued with steady baseline readings.\n"
        ));
    }

    let meta = store
        .put_blob(PutBlobRequest {
            space_id: "archive".into(),
            kind: BlobKind::TextUtf8,
            hint: "long_log.txt".into(),
            data: log_doc.as_bytes().to_vec(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_000),
        })
        .expect("put_blob");

    let mut req = AssertRequest::new(
        "archive",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:telemetry".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Telemetry chronicle opening preface.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req.evidence_ref = "telemetry#1".into();
    req.deref_blobs = vec![meta.blob_id.clone()];
    store.assert_atom(req).expect("assert");

    let mut creq = CompileRequest::new("archive");
    creq.session_id = "q1".into();
    creq.target_scope = ScopeKey::global();
    creq.query = "What did Zircon Manifold archive inside Vault-77B?".into();
    creq.budget_tokens = 900;
    let compiled = store.compile(creq).expect("compile");
    assert!(
        compiled.delta_block.contains("basalt ledger")
            || compiled.delta_block.contains("Vault-77B"),
        "expected deep blob tile excerpt in compiled delta: {}",
        compiled.delta_block
    );

    let seg_path = blob_tiles_segment_path(dir.path(), "archive");
    assert!(seg_path.exists(), "expected blob_tiles.nmg segment on disk");
    let raw_after_compile = std::fs::read(&seg_path).expect("read seg after compile");
    let sig_after_compile = BlobTilePostingsIndex::decode_bytes(&raw_after_compile)
        .expect("decode NBT1")
        .blob_sig;

    let hits =
        store.search_blob_tiles_4mib("archive", "Zircon Manifold Vault-77B basalt ledger", 3);
    assert!(!hits.is_empty(), "expected 4MiB blob tile hit deep in log");
    let top = &hits[0];
    assert!(
        (top.byte_start as usize) <= clue_offset && (top.byte_end as usize) >= clue_offset,
        "top tile {}..{} must cover deep clue offset {}",
        top.byte_start,
        top.byte_end,
        clue_offset
    );

    let raw_after_search = std::fs::read(&seg_path).expect("read seg after search");
    let sig_after_search = BlobTilePostingsIndex::decode_bytes(&raw_after_search)
        .expect("decode NBT1 after search")
        .blob_sig;
    assert_eq!(
        sig_after_compile, sig_after_search,
        "compile and search_blob_tiles_4mib must share identical blob_sig"
    );

    let mmap_loaded =
        BlobTilePostingsIndex::load_mmap(&seg_path, sig_after_compile).expect("mmap load");
    let hits2 = mmap_loaded.search_query("Zircon Manifold Vault-77B", 2);
    assert_eq!(hits2[0].byte_start, top.byte_start);
}

#[test]
fn mixed_large_and_small_blobs_preserve_small_blob_excerpt_in_same_space() {
    let dir = TempDirGuard::new("norma-v3-04-mixed-blobs").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut large_blob = String::with_capacity(48_000);
    for i in 0..500 {
        large_blob.push_str(&format!(
            "Batch line {i}: Routine storage calibration check completed with zero drift.\n"
        ));
    }
    large_blob.push_str("Deep large anchor: CobaltRelay-901 calibrated at 440Hz.\n");
    assert!(large_blob.len() > 16_384);

    let large_meta = store
        .put_blob(PutBlobRequest {
            space_id: "mixed".into(),
            kind: BlobKind::TextUtf8,
            hint: "large_cal.txt".into(),
            data: large_blob.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_001),
        })
        .expect("put large blob");

    let mut small_blob = String::with_capacity(4_000);
    for i in 0..42 {
        small_blob.push_str(&format!(
            "Appendix note {i}: Standard mechanical tolerance chart verified across assembly deck.\n"
        ));
    }
    small_blob.push_str(
        "Quarterly maintenance appendix: HeliosValve-Delta uses ceramic bearings rated for 920K thermal load.\n",
    );
    assert!(small_blob.len() >= 2_000 && small_blob.len() <= 16_384);
    let small_meta = store
        .put_blob(PutBlobRequest {
            space_id: "mixed".into(),
            kind: BlobKind::TextUtf8,
            hint: "small_appendix.txt".into(),
            data: small_blob.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_002),
        })
        .expect("put small blob");

    let mut req_large = AssertRequest::new(
        "mixed",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:large".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Large calibration archive.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req_large.deref_blobs = vec![large_meta.blob_id];
    store.assert_atom(req_large).expect("assert large");

    let mut req_small = AssertRequest::new(
        "mixed",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:small".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Small report summary.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req_small.deref_blobs = vec![small_meta.blob_id];
    store.assert_atom(req_small).expect("assert small");

    let mut creq_small = CompileRequest::new("mixed");
    creq_small.session_id = "q_small".into();
    creq_small.target_scope = ScopeKey::global();
    creq_small.query = "What bearings does HeliosValve-Delta use for 920K thermal load?".into();
    creq_small.budget_tokens = 800;
    let resp_small = store.compile(creq_small).expect("compile small");
    assert!(
        resp_small.delta_block.contains("ceramic bearings")
            && resp_small.delta_block.contains("HeliosValve-Delta"),
        "small blob excerpt must not be lost when large blob exists in same space: {}",
        resp_small.delta_block
    );

    let mut creq_large = CompileRequest::new("mixed");
    creq_large.session_id = "q_large".into();
    creq_large.target_scope = ScopeKey::global();
    creq_large.query = "At what frequency was CobaltRelay-901 calibrated?".into();
    creq_large.budget_tokens = 800;
    let resp_large = store.compile(creq_large).expect("compile large");
    assert!(
        resp_large.delta_block.contains("440Hz")
            || resp_large.delta_block.contains("CobaltRelay-901"),
        "large blob excerpt must still surface: {}",
        resp_large.delta_block
    );
}

#[test]
fn cross_space_blob_isolation_blocks_foreign_blob_in_postings_and_doctree() {
    let dir = TempDirGuard::new("norma-v3-04-space-iso").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut secret_doc = String::with_capacity(28_000);
    for i in 0..320 {
        secret_doc.push_str(&format!(
            "Confidential ledger entry {i}: Vault cipher rotation routine.\n"
        ));
    }
    secret_doc.push_str("FOREIGN_SECRET_MARKER_88421 inside restricted enclave.\n");

    let secret_meta = store
        .put_blob(PutBlobRequest {
            space_id: "space_secret".into(),
            kind: BlobKind::TextUtf8,
            hint: "secret.txt".into(),
            data: secret_doc.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_003),
        })
        .expect("put secret blob");

    let mut pub_req = AssertRequest::new(
        "space_public",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:public".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Public catalog placeholder.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    pub_req.deref_blobs = vec![secret_meta.blob_id];
    store.assert_atom(pub_req).expect("assert public");

    let leaked_hits =
        store.search_blob_tiles_4mib("space_public", "FOREIGN_SECRET_MARKER_88421 enclave", 3);
    assert!(
        leaked_hits.is_empty(),
        "foreign space blob must not be indexed in space_public: {leaked_hits:?}"
    );

    let sec_deref = store
        .deref(DerefRequest {
            space_id: Some("space_public".into()),
            section_id: Some("all_arcs".into()),
            ..DerefRequest::default()
        })
        .expect("deref public section");
    for b in &sec_deref.blobs {
        let txt = b.text_utf8.as_deref().unwrap_or("");
        assert!(!txt.contains("FOREIGN_SECRET_MARKER_88421"));
    }
}

#[test]
fn multi_blob_doctree_offsets_stay_in_bounds_and_all_arcs_paginates_cleanly() {
    let dir = TempDirGuard::new("norma-v3-04-multiblob-page").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut blob_a = String::with_capacity(38_000);
    for ch in 1..=6 {
        blob_a.push_str(&format!("\nChapter {ch}: Northern Relay Sector {ch}\n"));
        for p in 0..45 {
            blob_a.push_str(&format!(
                "Engineer Halvorsen inspected conduit {ch}-{p} because pressure surged in turbine bay alpha.\n"
            ));
        }
    }
    let mut blob_b = String::with_capacity(38_000);
    for ch in 7..=12 {
        blob_b.push_str(&format!("\nChapter {ch}: Southern Observatory Wing {ch}\n"));
        for p in 0..45 {
            blob_b.push_str(&format!(
                "Director Takeda logged optical array {ch}-{p} therefore mirror calibration completed in wing beta.\n"
            ));
        }
    }

    let meta_a = store
        .put_blob(PutBlobRequest {
            space_id: "multi".into(),
            kind: BlobKind::TextUtf8,
            hint: "part_a.txt".into(),
            data: blob_a.as_bytes().to_vec(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_010),
        })
        .expect("put blob_a");
    let meta_b = store
        .put_blob(PutBlobRequest {
            space_id: "multi".into(),
            kind: BlobKind::TextUtf8,
            hint: "part_b.txt".into(),
            data: blob_b.as_bytes().to_vec(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_011),
        })
        .expect("put blob_b");

    let mut req_a = AssertRequest::new(
        "multi",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:part_a".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Part A archive.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req_a.deref_blobs = vec![meta_a.blob_id.clone()];
    store.assert_atom(req_a).expect("assert a");

    let mut req_b = AssertRequest::new(
        "multi",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:part_b".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Part B archive.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    req_b.deref_blobs = vec![meta_b.blob_id.clone()];
    store.assert_atom(req_b).expect("assert b");

    let outline = store.collect_space_doctree_outline("multi", 32);
    assert!(outline.len() >= 2, "expected multiple chapters in outline");
    let mut saw_a = false;
    let mut saw_b = false;
    for entry in &outline {
        let max_len = if entry.blob_id == meta_a.blob_id {
            saw_a = true;
            blob_a.len()
        } else if entry.blob_id == meta_b.blob_id {
            saw_b = true;
            blob_b.len()
        } else {
            panic!("unexpected blob_id in outline: {}", entry.blob_id);
        };
        assert!(
            (entry.byte_start as usize) < (entry.byte_end as usize)
                && (entry.byte_end as usize) <= max_len,
            "chapter {} span {}..{} out of bounds for blob {} (len {})",
            entry.chapter_id,
            entry.byte_start,
            entry.byte_end,
            entry.blob_id,
            max_len
        );
    }
    assert!(
        saw_a && saw_b,
        "outline must map chapters to both blob_a and blob_b"
    );

    let page1 = store
        .deref(DerefRequest {
            space_id: Some("multi".into()),
            section_id: Some("all_arcs".into()),
            byte_offset: 0,
            byte_limit: 1_536,
            ..DerefRequest::default()
        })
        .expect("page1");
    assert_eq!(page1.blobs.len(), 1);
    let b1 = &page1.blobs[0];
    assert!(b1.byte_len > 0 && b1.byte_len <= 1_536);
    assert!(b1.total_bytes as usize > b1.byte_len);
    assert!(
        b1.truncated,
        "first page of multi-page all_arcs must report truncated=true"
    );

    let page2 = store
        .deref(DerefRequest {
            space_id: Some("multi".into()),
            section_id: Some("all_arcs".into()),
            byte_offset: b1.byte_len,
            byte_limit: 1_536,
            ..DerefRequest::default()
        })
        .expect("page2");
    assert_eq!(page2.blobs.len(), 1);
    let b2 = &page2.blobs[0];
    assert!(
        b2.byte_len > 0,
        "second page must return non-empty continuation"
    );
    assert_eq!(b2.total_bytes, b1.total_bytes);
    assert_ne!(b2.text_utf8, b1.text_utf8);
}

#[test]
fn deref_neighbor_turn_radius_and_section_all_arcs_respect_16kib_cap() {
    let dir = TempDirGuard::new("norma-v3-04-deref").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut ids = Vec::new();
    for i in 1..=12 {
        let mut req = AssertRequest::new(
            "ops_log",
            ScopeKey::global(),
            AtomKind::State {
                subject: "session:ops:user".into(),
                slot: format!("turn_1_{i}"),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(format!(
                    "[chunk_{i:02} | user] Turn {i}: Operator Lin and Engineer Sato checked sensor_{i} in Sector {i} while Supervisor Park monitored telemetry."
                )),
            },
            WitnessKind::ToolReceipt,
        );
        req.evidence_ref = format!("chunk_{i:02}#1");
        let resp = store.assert_atom(req).expect("assert turn");
        ids.push(resp.atom.atom_id);
    }

    let deref_nb = store
        .deref(DerefRequest {
            space_id: Some("ops_log".into()),
            atom_ids: vec![ids[5].clone()],
            neighbor_turn_radius: 2,
            ..DerefRequest::default()
        })
        .expect("deref neighbors");
    assert_eq!(deref_nb.atoms.len(), 5, "target +/- 2 neighbors = 5 atoms");
    assert!(deref_nb.total_bytes <= MAX_DEREF_BYTES);

    let deref_sec = store
        .deref(DerefRequest {
            space_id: Some("ops_log".into()),
            section_id: Some("all_arcs".into()),
            ..DerefRequest::default()
        })
        .expect("deref section all_arcs");
    assert_eq!(deref_sec.blobs.len(), 1);
    let txt = deref_sec.blobs[0].text_utf8.as_deref().unwrap_or("");
    assert!(txt.contains("[ACT_I 0%..20% | 35%]"));
    assert!(txt.contains("[DOCTREE_V3_L2_ARCS]"));
    assert!(txt.len() <= DOCTREE_L3_PLUS_L2_MAX_BYTES);
    assert!(deref_sec.total_bytes <= MAX_DEREF_BYTES);
}

#[test]
fn small_blob_excerpt_enforces_cross_space_isolation() {
    let dir = TempDirGuard::new("norma-v3-04-small-blob-iso").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open");

    let mut secret_doc = String::from(
        "Zircon Manifold classified passphrase Vault-99Z must remain restricted to vault_secret.\n",
    );
    for i in 0..28 {
        secret_doc.push_str(&format!(
            "Secret padding line {i}: internal vault telemetry seal.\n"
        ));
    }
    assert!(secret_doc.len() < 4_096);
    let secret_meta = store
        .put_blob(PutBlobRequest {
            space_id: "vault_secret".into(),
            kind: BlobKind::TextUtf8,
            hint: "vault_note.txt".into(),
            data: secret_doc.as_bytes().to_vec(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s_sec".into(),
            now_ms: Some(1_700_000_000_000),
        })
        .expect("put_blob secret");

    let mut local_doc = String::from("Public telemetry digest nominal.\n");
    for i in 0..24 {
        local_doc.push_str(&format!("Public padding line {i}: status ok.\n"));
    }
    let local_meta = store
        .put_blob(PutBlobRequest {
            space_id: "public_viewer".into(),
            kind: BlobKind::TextUtf8,
            hint: "public_note.txt".into(),
            data: local_doc.as_bytes().to_vec(),
            actor_harness: "test".into(),
            actor_agent: "v3-04".into(),
            session_id: "s_pub".into(),
            now_ms: Some(1_700_000_000_001),
        })
        .expect("put_blob public");

    let mut pub_local = AssertRequest::new(
        "public_viewer",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:pub".into(),
            slot: "local".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Local note on Zircon Manifold baseline.".into()),
        },
        WitnessKind::ToolReceipt,
    );
    pub_local.evidence_ref = "pub#1".into();
    pub_local.deref_blobs = vec![local_meta.blob_id];
    store.assert_atom(pub_local).expect("assert pub_local");

    let mut pub_cross = AssertRequest::new(
        "public_viewer",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:pub".into(),
            slot: "cross_ref".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(format!(
                "Cross-space pointer @blob:{} mentioning Zircon Manifold.",
                secret_meta.blob_id
            )),
        },
        WitnessKind::ToolReceipt,
    );
    pub_cross.evidence_ref = "pub#2".into();
    store.assert_atom(pub_cross).expect("assert pub_cross");

    let mut creq = CompileRequest::new("public_viewer");
    creq.session_id = "q_iso".into();
    creq.target_scope = ScopeKey::global();
    creq.query = "What is Zircon Manifold Vault-99Z classified passphrase?".into();
    creq.budget_tokens = 900;
    let compiled = store.compile(creq).expect("compile");
    assert!(
        !compiled.delta_block.contains("Vault-99Z")
            && !compiled.full_text.contains("Vault-99Z")
            && !compiled.delta_block.contains("classified passphrase")
            && !compiled.full_text.contains("classified passphrase"),
        "foreign <4KB blob leaked into public_viewer compile: {}",
        compiled.delta_block
    );

    let deref = store
        .deref(DerefRequest {
            space_id: Some("public_viewer".into()),
            blob_ids: vec![secret_meta.blob_id],
            ..DerefRequest::default()
        })
        .expect("deref cross-space");
    assert!(
        deref.blobs.is_empty(),
        "public_viewer deref must not return vault_secret blob"
    );
}
