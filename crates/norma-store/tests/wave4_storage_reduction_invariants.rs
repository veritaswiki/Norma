use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use norma_core::compact_codec::{
    chunk_fastcdc, compress_frame, decode_cas_manifest, decompress_frame, encode_cas_manifest,
};
use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::config::{NMG1_BLOBS_FILE, NMG1_META_FILE, NMG1_SEGMENT_FILE, NMG1_WAL_FILE};
use norma_store::{
    AssertRequest, CompactRequest, DerefRequest, NormaStore, PutBlobRequest, RecallRequest,
    StoreConfig,
};

fn total_store_bytes(dir: &Path) -> u64 {
    let mut sum: u64 = [
        NMG1_SEGMENT_FILE,
        NMG1_WAL_FILE,
        NMG1_BLOBS_FILE,
        NMG1_META_FILE,
        "global_seq.wal",
    ]
    .iter()
    .filter_map(|name| fs::metadata(dir.join(name)).ok().map(|m| m.len()))
    .sum();
    for sub in ["wal_shards", "spaces"] {
        if let Ok(entries) = fs::read_dir(dir.join(sub)) {
            for ent in entries.flatten() {
                if let Ok(m) = ent.metadata()
                    && m.is_file()
                {
                    sum = sum.saturating_add(m.len());
                }
            }
        }
    }
    sum
}

fn make_repetitive_session_blob(session_idx: usize, repeat_blocks: usize) -> String {
    let mut out = String::with_capacity(repeat_blocks * 256);
    out.push_str(&format!("# Session transcript wave4-sess-{session_idx}\n"));
    for i in 0..repeat_blocks {
        out.push_str(&format!(
            "[turn:{i:03}] subsystem=norma-storage-kernel action=verify_invariant status=ok space=wave4-alpha payload=deterministic_repeated_structural_log_segment_for_fastcdc_and_lz77_deduplication_check_session_{session_idx}\n"
        ));
    }
    out
}

fn deref_blob(space: &str, blob_id: String, byte_limit: usize) -> DerefRequest {
    DerefRequest {
        space_id: Some(space.into()),
        atom_ids: Vec::new(),
        blob_ids: vec![blob_id],
        byte_offset: 0,
        byte_limit,
        include_quarantined: false,
        include_superseded: false,
        include_provenance: false,
        ..DerefRequest::default()
    }
}

#[test]
fn wave4_a_hashref_blob_put_stores_zero_duplicate_bytes_and_roundtrips_losslessly() {
    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");

    let sentinel = "WAVE4_UNIQUE_SENTINEL_PAYLOAD_ALPHA_998877665544332211";
    let body = format!(
        "{sentinel}\n{}",
        "repeated-line-payload-block-for-blob-put\n".repeat(120)
    );
    let meta = store
        .put_blob(PutBlobRequest {
            space_id: "wave4-a".into(),
            kind: BlobKind::DiagnosticLog,
            hint: "wave4 hashref test blob".into(),
            data: body.as_bytes().to_vec(),
            actor_agent: "wave4-test".into(),
            actor_harness: "cargo-test".into(),
            session_id: "sess-a".into(),
            now_ms: None,
        })
        .expect("put_blob");
    assert_eq!(meta.byte_len, body.len() as u64);

    let events = store
        .inspect_events(Some("wave4-a"), None, 100)
        .expect("events");
    for ev in &events {
        assert!(!ev.payload_json.contains(sentinel));
    }

    let deref = store
        .deref(deref_blob("wave4-a", meta.blob_id.clone(), body.len() + 64))
        .expect("deref");
    assert_eq!(deref.blobs.len(), 1);
    assert_eq!(deref.blobs[0].text_utf8.as_deref(), Some(body.as_str()));
    assert!(store.doctor().expect("doctor").healthy);
}

#[test]
fn wave4_b_fastcdc_lz77_achieves_ten_x_and_roundtrips_blobs() {
    let mut corpus = Vec::new();
    for s in 0..8 {
        corpus.extend_from_slice(make_repetitive_session_blob(s, 96).as_bytes());
    }
    let chunks = chunk_fastcdc(&corpus);
    assert!(chunks.len() >= 4);
    let mut unique_chunks: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut compressed_unique_bytes = 0usize;
    let mut manifest_entries = Vec::with_capacity(chunks.len());
    for ch in &chunks {
        let slice = &corpus[ch.offset..ch.offset + ch.len];
        let len_u32 = u32::try_from(ch.len).expect("chunk len u32");
        manifest_entries.push((ch.blake3, len_u32));
        if unique_chunks.insert(ch.blake3) {
            let cf = compress_frame(slice);
            assert_eq!(
                decompress_frame(&cf).expect("decompress chunk").as_ref(),
                slice
            );
            compressed_unique_bytes += cf.len();
        }
    }
    let manifest = encode_cas_manifest(corpus.len() as u64, &manifest_entries);
    let decoded = decode_cas_manifest(&manifest)
        .expect("decode manifest")
        .expect("manifest present");
    assert_eq!(decoded.raw_len, corpus.len() as u64);
    assert_eq!(decoded.chunks, manifest_entries);
    let ratio = corpus.len() as f64 / (compressed_unique_bytes + manifest.len()) as f64;
    assert!(ratio >= 10.0);

    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");
    let text = "wave4-nmg1-blob-roundtrip-check";
    let meta = store
        .put_blob(PutBlobRequest {
            space_id: "wave4-legacy".into(),
            kind: BlobKind::DiagnosticLog,
            hint: "blob".into(),
            data: text.as_bytes().to_vec(),
            actor_agent: "test".into(),
            actor_harness: "test".into(),
            session_id: "s1".into(),
            now_ms: None,
        })
        .expect("put_blob");
    let mut areq = AssertRequest::new(
        "wave4-legacy",
        ScopeKey::default(),
        AtomKind::State {
            subject: "legacy_blob".into(),
            slot: "status".into(),
            value: AtomValue::Literal("accessible".into()),
            cardinality: Cardinality::Single,
        },
        WitnessKind::ToolReceipt,
    );
    areq.deref_blobs = vec![meta.blob_id.clone()];
    store.assert_atom(areq).expect("assert");

    let deref = store
        .deref(deref_blob("wave4-legacy", meta.blob_id, 1024))
        .expect("deref");
    assert_eq!(deref.blobs.len(), 1);
    assert_eq!(deref.blobs[0].text_utf8.as_deref(), Some(text));
}

#[test]
fn wave4_d_nmg1_segment_is_compact_with_exact_recall_parity_across_reopen() {
    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let seg_path = tmp.path().join(NMG1_SEGMENT_FILE);
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");

    for i in 0..240 {
        let val = format!(
            "service_cluster_node_{:03} topology_mesh_routing_invariant_v2 region=us-west-2 shard={}",
            i,
            i % 16
        );
        let mut areq = AssertRequest::new(
            "wave4-field",
            ScopeKey::default(),
            AtomKind::State {
                subject: format!("node_{i:03}"),
                slot: "topology_config".into(),
                value: AtomValue::Literal(val),
                cardinality: Cardinality::Single,
            },
            WitnessKind::ToolReceipt,
        );
        areq.evidence_ref = format!("wave4:field:{i}");
        store.assert_atom(areq).expect("assert");
    }

    let query = "service_cluster_node_042";
    let mut rreq = RecallRequest::new("wave4-field", query);
    rreq.limit = 10;
    let before = store.recall(&rreq).expect("recall before");
    assert!(!before.hits.is_empty());
    drop(store);

    let seg_bytes = fs::metadata(&seg_path).expect("nmg1.seg must exist").len();
    assert!(seg_bytes > 64);

    let reopened = NormaStore::open(StoreConfig::new(tmp.path())).expect("reopen");
    let after = reopened.recall(&rreq).expect("recall after");
    let before_ids: Vec<&str> = before
        .hits
        .iter()
        .map(|h| h.atom.atom_id.as_str())
        .collect();
    let after_ids: Vec<&str> = after.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    assert_eq!(before_ids, after_ids);
}

#[test]
fn wave4_e_compact_reclaims_orphan_blobs_and_passes_integrity_and_perms() {
    let tmp = norma_store::TempDirGuard::new("norma-store-test").expect("tempdir");
    let seg_path = tmp.path().join(NMG1_SEGMENT_FILE);
    let store = NormaStore::open(StoreConfig::new(tmp.path())).expect("open");

    let keep_body = "kept-referenced-blob-payload-wave4\n".repeat(64);
    let keep_meta = store
        .put_blob(PutBlobRequest {
            space_id: "wave4-compact".into(),
            kind: BlobKind::DiagnosticLog,
            hint: "referenced blob".into(),
            data: keep_body.as_bytes().to_vec(),
            actor_agent: "wave4-test".into(),
            actor_harness: "cargo-test".into(),
            session_id: "sess-c".into(),
            now_ms: None,
        })
        .expect("put kept blob");

    let mut areq = AssertRequest::new(
        "wave4-compact",
        ScopeKey::default(),
        AtomKind::State {
            subject: "compaction_target".into(),
            slot: "anchor_blob".into(),
            value: AtomValue::Literal("pinned_active_fact".into()),
            cardinality: Cardinality::Single,
        },
        WitnessKind::ToolReceipt,
    );
    areq.evidence_ref = "wave4:compact:keep".into();
    areq.deref_blobs = vec![keep_meta.blob_id.clone()];
    store.assert_atom(areq).expect("assert kept atom");

    for i in 0..40 {
        let mut orphan = Vec::with_capacity(48 * 1024);
        let mut x = (i as u64 + 17).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        for _ in 0..(48 * 1024 / 8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            orphan.extend_from_slice(&x.to_le_bytes());
        }
        let _ = store
            .put_blob(PutBlobRequest {
                space_id: "wave4-compact".into(),
                kind: BlobKind::DiagnosticLog,
                hint: format!("orphan blob {i}"),
                data: orphan,
                actor_agent: "wave4-test".into(),
                actor_harness: "cargo-test".into(),
                session_id: "sess-orphan".into(),
                now_ms: None,
            })
            .expect("put orphan blob");
    }

    let before_total = total_store_bytes(tmp.path());
    let report = store
        .compact(CompactRequest {
            dry_run: false,
            keep_events: false,
            prune_diagnostic_logs: false,
        })
        .expect("compact");
    let after_total = total_store_bytes(tmp.path());

    assert!(report.blobs_swept >= 40);
    assert!(!report.merkle_root_hex.is_empty());
    assert!(report.integrity_ok);
    assert!(report.permissions_ok);
    assert!(
        after_total < before_total / 2,
        "compact must reclaim orphan storage: before={before_total} after={after_total}"
    );

    assert!(
        store
            .verify_event_chain()
            .expect("verify_event_chain")
            .valid
    );
    assert!(store.doctor().expect("doctor").healthy);

    let deref = store
        .deref(deref_blob(
            "wave4-compact",
            keep_meta.blob_id,
            keep_body.len() + 64,
        ))
        .expect("deref kept blob after compact");
    assert_eq!(
        deref.blobs[0].text_utf8.as_deref(),
        Some(keep_body.as_str())
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db_mode = fs::metadata(&seg_path)
            .expect("seg meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(db_mode, 0o600, "nmg1.seg permissions must be 0600");
    }
}
