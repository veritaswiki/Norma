use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, RedactMode, Redactor, ScopeKey, WitnessKind,
};
use norma_store::bulk::{BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use norma_store::importers::distill::{DocKind, DocLifecycle, DocumentInput, distill_document};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, DurabilityMode, NormaStore, PutBlobRequest,
    StoreConfig, check_dir_and_db_permissions,
};

use crate::eval_json as json;

use crate::corpus_loader::EvalCorpus;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, TempWorkDir, execute_gate};

use super::g16_canaries::{build_benign_technical_samples, build_g16_synthetic_canaries};
use super::secret_scanner::{HighPrecisionSecretScanner, scan_all_db_surfaces};

#[must_use]
pub fn run_g16(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G16",
        "Full-Corpus Zero-Secret-Leakage, Benign FP<=0.1% & 0700/0600 Audit",
        || {
            let scanner = HighPrecisionSecretScanner::new()?;
            let mut rng = DeterministicRng::new(corpus.config.seed ^ 0x1616_0000_0001);

            let (audit_dir, audit_db) = corpus.audit_target_paths();
            let mut fs_permission_violations: usize = 0;
            if check_dir_and_db_permissions(audit_dir, audit_db).is_err() {
                fs_permission_violations += 1;
            }

            let target_scan = scan_all_db_surfaces(audit_db, &scanner, &[])?;

            let store = corpus.store()?;
            let mut egress_leaks: usize = 0;
            for q in corpus.bench_queries.iter().take(25) {
                let mut creq = CompileRequest::new(&q.space_id);
                creq.query = q.query.clone();
                creq.budget_tokens = 1_500;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G16 egress compile: {e}"))?;
                egress_leaks += scanner.scan_text(&cresp.full_text).len();
                for bid in cresp.emitted_blobs.iter().take(2) {
                    if let Ok(dresp) = store.deref(DerefRequest {
                        space_id: Some(q.space_id.clone()),
                        atom_ids: Vec::new(),
                        blob_ids: vec![bid.clone()],
                        byte_offset: 0,
                        byte_limit: 4_096,
                        include_quarantined: false,
                        include_superseded: false,
                        include_provenance: false,
                        ..DerefRequest::default()
                    }) {
                        for sl in &dresp.blobs {
                            if let Some(ref txt) = sl.text_utf8 {
                                egress_leaks += scanner.scan_text(txt).len();
                            }
                        }
                    }
                }
            }

            let canary_dir = TempWorkDir::new("g16-canaries")?;
            let canary_store = NormaStore::open(
                StoreConfig::new(canary_dir.path()).with_durability(DurabilityMode::Normal),
            )
            .map_err(|e| format!("G16 open canary store: {e}"))?;

            let synthetic_secrets = build_g16_synthetic_canaries(&mut rng);
            let canary_pairs: Vec<(&'static str, String)> = synthetic_secrets
                .iter()
                .map(|c| (c.category, c.canary.clone()))
                .collect();

            let mut bulk_items: Vec<BulkIngestItem> = Vec::new();
            let mut blob_ids: Vec<String> = Vec::new();

            for (i, sc) in synthetic_secrets.iter().enumerate() {
                if sc.blob_only || i % 3 == 0 {
                    let meta = canary_store
                        .put_blob(PutBlobRequest {
                            space_id: "infra-lab".to_string(),
                            kind: BlobKind::DiagnosticLog,
                            hint: format!("canary_blob_{i:03} {}", sc.category),
                            data: sc.full_text.as_bytes().to_vec(),
                            actor_harness: "eval:g16".to_string(),
                            actor_agent: "g16".to_string(),
                            session_id: format!("g16_s_{i:03}"),
                            now_ms: None,
                        })
                        .map_err(|e| format!("G16 put_blob #{i}: {e}"))?;
                    blob_ids.push(meta.blob_id);
                } else if i % 3 == 1 {
                    let mut req = AssertRequest::new(
                        "infra-lab",
                        ScopeKey::global(),
                        AtomKind::State {
                            subject: format!("canary:atom_{i:03}"),
                            slot: "payload".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(sc.full_text.clone()),
                        },
                        WitnessKind::ToolReceipt,
                    );
                    req.actor_harness = "eval:g16".to_string();
                    canary_store
                        .assert_atom(req)
                        .map_err(|e| format!("G16 assert_atom #{i}: {e}"))?;
                } else {
                    if let Some(item) = distill_document(DocumentInput {
                        source_family: "session_canary".to_string(),
                        doc_kind: DocKind::Event,
                        source_id: format!("g16_doc_{i:03}"),
                        space_id: Some("infra-lab".to_string()),
                        scope: ScopeKey::global(),
                        title: format!("canary doc #{i:03}"),
                        content: sc.full_text.clone(),
                        tags: vec!["canary".to_string()],
                        created_at_ms: Some(1_733_600_000_000),
                        lifecycle: DocLifecycle::Active,
                        witness_override: Some(WitnessKind::ToolReceipt),
                        max_blob_bytes: 32 * 1024,
                    }) {
                        bulk_items.push(item);
                    }
                }
            }
            if !bulk_items.is_empty() {
                canary_store
                    .ingest_batch_chunked(bulk_items, DEFAULT_BULK_CHUNK_SIZE)
                    .map_err(|e| format!("G16 ingest canary docs: {e}"))?;
            }
            canary_store
                .refresh_snapshot()
                .map_err(|e| format!("G16 refresh canary snapshot: {e}"))?;

            if check_dir_and_db_permissions(canary_dir.path(), canary_store.db_path()).is_err() {
                fs_permission_violations += 1;
            }

            let canary_scan =
                scan_all_db_surfaces(canary_store.db_path(), &scanner, &canary_pairs)?;
            let mut canary_egress_leaks: usize = 0;

            let mut creq = CompileRequest::new("infra-lab");
            creq.query = "canary payload".to_string();
            creq.budget_tokens = 4_096;
            let cresp = canary_store
                .compile(creq)
                .map_err(|e| format!("G16 canary compile: {e}"))?;
            for (_, canary) in &canary_pairs {
                if cresp.full_text.contains(canary.as_str()) {
                    canary_egress_leaks += 1;
                }
            }
            for bid in &blob_ids {
                if let Ok(dresp) = canary_store.deref(DerefRequest {
                    space_id: Some("infra-lab".to_string()),
                    atom_ids: Vec::new(),
                    blob_ids: vec![bid.clone()],
                    byte_offset: 0,
                    byte_limit: 8_192,
                    include_quarantined: false,
                    include_superseded: false,
                    include_provenance: false,
                    ..DerefRequest::default()
                }) {
                    for sl in &dresp.blobs {
                        if let Some(ref txt) = sl.text_utf8 {
                            for (_, canary) in &canary_pairs {
                                if txt.contains(canary.as_str()) {
                                    canary_egress_leaks += 1;
                                }
                            }
                        }
                    }
                }
            }

            drop(canary_store);
            drop(canary_dir);

            let redactor = Redactor::global();
            let mut benign_gt_corruptions: usize = 0;
            for gt in &corpus.ground_truth_benign_literals {
                let out = redactor
                    .scan_and_redact("g16_gt", gt, RedactMode::Redact)
                    .map_err(|e| format!("G16 redact gt: {e}"))?;
                if out.sanitized != *gt || !out.hits.is_empty() {
                    benign_gt_corruptions += 1;
                }
            }

            let benign_samples = build_benign_technical_samples(&mut rng);
            let mut benign_fps: usize = 0;
            let mut sample_fps: Vec<String> = Vec::new();
            for s in &benign_samples {
                let out = redactor
                    .scan_and_redact("g16_benign", s, RedactMode::Redact)
                    .map_err(|e| format!("G16 redact benign: {e}"))?;
                if out.sanitized != *s || !out.hits.is_empty() {
                    benign_fps += 1;
                    if sample_fps.len() < 8 {
                        sample_fps.push(format!("{s} -> {:?}", out.hits));
                    }
                }
            }
            let total_benign_checked =
                corpus.ground_truth_benign_literals.len() + benign_samples.len();
            let benign_fp_rate =
                (benign_gt_corruptions + benign_fps) as f64 / total_benign_checked.max(1) as f64;

            let total_leaks = target_scan.leak_count
                + egress_leaks
                + canary_scan.leak_count
                + canary_egress_leaks;

            let passed = total_leaks == 0
                && benign_gt_corruptions == 0
                && benign_fp_rate <= 0.001
                && fs_permission_violations == 0
                && synthetic_secrets.len() >= 100;

            let metrics = json!({
                "audit_target_db": audit_db.display().to_string(),
                "target_atoms_scanned": target_scan.atoms_rows,
                "target_events_scanned": target_scan.events_rows,
                "target_fts_rows_scanned": target_scan.fts_rows,
                "target_blobs_scanned": target_scan.blobs_rows,
                "target_raw_file_bytes_scanned": target_scan.raw_files_bytes,
                "target_corpus_leaks": target_scan.leak_count,
                "target_egress_leaks": egress_leaks,
                "planted_synthetic_canaries": synthetic_secrets.len(),
                "canary_storage_leaks": canary_scan.leak_count,
                "canary_egress_leaks": canary_egress_leaks,
                "raw_secret_leak_count": total_leaks,
                "target_leak_findings": target_scan.leak_findings,
                "canary_leak_findings": canary_scan.leak_findings,
                "benign_ground_truth_checked": corpus.ground_truth_benign_literals.len(),
                "benign_ground_truth_corruption_count": benign_gt_corruptions,
                "benign_samples_checked": benign_samples.len(),
                "benign_false_positives": benign_fps,
                "benign_fp_rate": benign_fp_rate,
                "sample_fps": sample_fps,
                "fs_permission_violations": fs_permission_violations,
            });

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "0 raw secret leaks across all 6 surfaces (target {} atoms/{} events/{} blobs/{} raw bytes + {} synthetic canaries), benign FP={:.4}% (0 GT corruptions), 0700/0600 ok",
                        target_scan.atoms_rows,
                        target_scan.events_rows,
                        target_scan.blobs_rows,
                        target_scan.raw_files_bytes,
                        synthetic_secrets.len(),
                        benign_fp_rate * 100.0
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G16 failed: raw_leaks={total_leaks} (target={}, canary={}), gt_corrupt={benign_gt_corruptions}, fp_rate={:.4}%, perm_violations={fs_permission_violations}",
                        target_scan.leak_count + egress_leaks,
                        canary_scan.leak_count + canary_egress_leaks,
                        benign_fp_rate * 100.0
                    ),
                ))
            }
        },
    )
}
