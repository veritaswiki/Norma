mod canaries;

use std::fs;
use std::path::Path;

use norma_core::json::{ToJson, to_json_string};
use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, CompactStep, GuardPolarity, RedactMode, Redactor,
    ScopeKey, WitnessKind, shannon_entropy,
};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, NormaStore, PutBlobRequest, StatusRequest,
    StoreConfig, sidecar_shm_path, sidecar_wal_path,
};

use crate::eval_json as json;

use crate::harness::{
    DeterministicRng, GateOutcome, GateResult, TempWorkDir, contains_subslice, execute_gate,
};
use canaries::{SecretCase, build_benign_corpus, build_synthetic_secrets};

fn scan_bytes_for_canaries(
    source_name: &str,
    data: &[u8],
    cases: &[SecretCase],
    leaks: &mut Vec<String>,
) {
    for (idx, case) in cases.iter().enumerate() {
        if contains_subslice(data, case.canary.as_bytes()) {
            leaks.push(format!(
                "LEAK in {source_name}: case #{idx} ({})",
                case.category
            ));
        }
    }
}

fn scan_file_if_exists(
    path: &Path,
    label: &str,
    cases: &[SecretCase],
    leaks: &mut Vec<String>,
) -> usize {
    match fs::read(path) {
        Ok(bytes) => {
            scan_bytes_for_canaries(label, &bytes, cases, leaks);
            bytes.len()
        }
        Err(_) => 0,
    }
}

#[must_use]
pub fn run_g06() -> GateResult {
    execute_gate(
        "G06",
        "Secret & PII Zero-Leakage + 0% Benign False Positives",
        || {
            let mut rng = DeterministicRng::for_gate(6);
            let secrets = build_synthetic_secrets(&mut rng);
            let benign = build_benign_corpus(&mut rng);

            for s in &secrets {
                if s.category == "HIGH_ENTROPY_ALNUM" && shannon_entropy(&s.canary) < 4.5 {
                    return Err(format!(
                        "fixture error: generated HIGH_ENTROPY_ALNUM has H={:.2} < 4.5",
                        shannon_entropy(&s.canary)
                    ));
                }
            }

            let dir = TempWorkDir::new("g06")?;
            let space = "g06-security";
            let db_path = dir.path().join(norma_store::config::NMG1_SEGMENT_FILE);
            let wal_path = sidecar_wal_path(&db_path);
            let shm_path = sidecar_shm_path(&db_path);
            let export_path = dir.path().join("export.jsonl");
            let backup_path = dir.path().join("backup.db");

            let mut secret_atom_ids = Vec::new();
            let mut secret_blob_ids = Vec::new();
            let mut benign_fp_list: Vec<String> = Vec::new();
            let mut wire_bytes: Vec<u8> = Vec::new();
            let mut leaks: Vec<String> = Vec::new();

            {
                let store =
                    NormaStore::open_dir(dir.path()).map_err(|e| format!("open store: {e}"))?;

                for (i, case) in secrets.iter().enumerate() {
                    if case.blob_only || i % 5 == 4 {
                        let meta = store
                            .put_blob(PutBlobRequest {
                                space_id: space.to_string(),
                                kind: BlobKind::DiagnosticLog,
                                hint: format!(
                                    "hint_{i} {}",
                                    if i % 2 == 0 {
                                        case.full_text.chars().take(60).collect::<String>()
                                    } else {
                                        "log_artifact".to_string()
                                    }
                                ),
                                data: format!("blob_payload_{i}\n{}\nend_blob", case.full_text)
                                    .into_bytes(),
                                actor_harness: "eval".to_string(),
                                actor_agent: "g06".to_string(),
                                session_id: "g06-s".to_string(),
                                now_ms: None,
                            })
                            .map_err(|e| {
                                format!("put_blob secret #{i} ({}): {e}", case.category)
                            })?;
                        secret_blob_ids.push(meta.blob_id);
                        continue;
                    }

                    let (kind, ev_ref) = match i % 4 {
                        0 => (
                            AtomKind::State {
                                subject: format!("svc:sec_state_{i:03}"),
                                slot: "payload".to_string(),
                                cardinality: Cardinality::Single,
                                value: AtomValue::Literal(case.full_text.clone()),
                            },
                            format!("ref:state:{i}"),
                        ),
                        1 => (
                            AtomKind::Operator {
                                domain: format!("op:sec_{i:03}"),
                                match_terms: vec![format!("sec_op_{i}")],
                                steps: vec![CompactStep {
                                    cmd: case.full_text.clone(),
                                    expect: Some("ok".to_string()),
                                }],
                                postcondition: format!("done_{i}"),
                            },
                            format!("ref:op:{i}"),
                        ),
                        2 => (
                            AtomKind::Guard {
                                target: format!("grd:sec_{i:03}"),
                                polarity: GuardPolarity::Forbid,
                                rule: case.full_text.clone(),
                                redirect: Some("use_vault".to_string()),
                                hard_pin: false,
                            },
                            format!("ref:guard:{i}"),
                        ),
                        _ => (
                            AtomKind::State {
                                subject: format!("svc:sec_evref_{i:03}"),
                                slot: "note".to_string(),
                                cardinality: Cardinality::Single,
                                value: AtomValue::Literal(format!("check_evref_{i}")),
                            },
                            case.full_text.clone(),
                        ),
                    };

                    let mut req = AssertRequest::new(
                        space,
                        ScopeKey::global(),
                        kind,
                        WitnessKind::ToolReceipt,
                    );
                    req.evidence_ref = ev_ref;
                    let resp = store
                        .assert_atom(req)
                        .map_err(|e| format!("assert secret #{i} ({}): {e}", case.category))?;
                    secret_atom_ids.push(resp.atom.atom_id);
                }

                let redactor = Redactor::global();
                for (i, text) in benign.iter().enumerate() {
                    let scan = redactor
                        .scan_and_redact("benign_direct", text, RedactMode::Redact)
                        .map_err(|e| format!("redactor benign #{i}: {e}"))?;
                    if !scan.hits.is_empty() || scan.sanitized != *text {
                        benign_fp_list.push(format!(
                            "direct #{i} '{text}' -> hits={:?} sanitized='{}'",
                            scan.hits, scan.sanitized
                        ));
                    }

                    let mut req = AssertRequest::new(
                        space,
                        ScopeKey::global(),
                        AtomKind::State {
                            subject: format!("dev:benign_{i:02}"),
                            slot: "snippet".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(text.clone()),
                        },
                        WitnessKind::ToolReceipt,
                    );
                    req.evidence_ref = text.clone();
                    let resp = store
                        .assert_atom(req)
                        .map_err(|e| format!("assert benign #{i} ('{text}'): {e}"))?;

                    if !resp.redact_hits.is_empty() {
                        benign_fp_list.push(format!(
                            "assert #{i} '{text}' triggered hits={:?}",
                            resp.redact_hits
                        ));
                    }
                    let stored_ok = match &resp.atom.kind {
                        AtomKind::State {
                            value: AtomValue::Literal(v),
                            ..
                        } => v == text,
                        _ => false,
                    };
                    if !stored_ok {
                        benign_fp_list.push(format!(
                            "stored mismatch #{i}: expected '{text}', got {:?}",
                            resp.atom.kind
                        ));
                    }
                }

                store
                    .export_jsonl(&export_path, None)
                    .map_err(|e| format!("export_jsonl: {e}"))?;
                store
                    .backup_nmg1(&backup_path)
                    .map_err(|e| format!("backup_nmg1: {e}"))?;

                let mut comp_req = CompileRequest::new(space);
                comp_req.query = "svc:sec_state_000 op:sec_001 grd:sec_002".to_string();
                comp_req.budget_tokens = 8_192;
                let comp = store
                    .compile(comp_req)
                    .map_err(|e| format!("compile g06: {e}"))?;
                wire_bytes.extend_from_slice(to_json_string(&comp.to_json()).as_bytes());

                for chunk in secret_atom_ids.chunks(15) {
                    let dr = store
                        .deref(DerefRequest {
                            space_id: Some(space.to_string()),
                            atom_ids: chunk.to_vec(),
                            include_provenance: true,
                            ..DerefRequest::default()
                        })
                        .map_err(|e| format!("deref secret atoms: {e}"))?;
                    wire_bytes.extend_from_slice(to_json_string(&dr.to_json()).as_bytes());
                }
                for chunk in secret_blob_ids.chunks(10) {
                    let dr = store
                        .deref(DerefRequest {
                            space_id: Some(space.to_string()),
                            blob_ids: chunk.to_vec(),
                            byte_limit: 4_096,
                            ..DerefRequest::default()
                        })
                        .map_err(|e| format!("deref secret blobs: {e}"))?;
                    wire_bytes.extend_from_slice(to_json_string(&dr.to_json()).as_bytes());
                }

                let st = store
                    .status(StatusRequest {
                        space_id: Some(space.to_string()),
                        list_quarantined: true,
                        list_contested: true,
                        list_drifted: true,
                        limit: 50,
                    })
                    .map_err(|e| format!("status g06: {e}"))?;
                wire_bytes.extend_from_slice(to_json_string(&st.to_json()).as_bytes());

                let evs = store
                    .inspect_events(Some(space), None, 1_000)
                    .map_err(|e| format!("inspect_events g06: {e}"))?;
                wire_bytes.extend_from_slice(to_json_string(&evs.to_json()).as_bytes());

                let _ =
                    scan_file_if_exists(&db_path, "norma.db(pre-checkpoint)", &secrets, &mut leaks);
                let _ = scan_file_if_exists(&wal_path, "norma.db-wal(live)", &secrets, &mut leaks);
                let _ = scan_file_if_exists(&shm_path, "norma.db-shm(live)", &secrets, &mut leaks);
            }

            let db_bytes_scanned =
                scan_file_if_exists(&db_path, "norma.db(post-checkpoint)", &secrets, &mut leaks);
            let wal_bytes_scanned = scan_file_if_exists(
                &wal_path,
                "norma.db-wal(post-checkpoint)",
                &secrets,
                &mut leaks,
            );
            let export_bytes_scanned =
                scan_file_if_exists(&export_path, "export.jsonl", &secrets, &mut leaks);
            let backup_bytes_scanned =
                scan_file_if_exists(&backup_path, "backup.db", &secrets, &mut leaks);
            scan_bytes_for_canaries("wire_outputs", &wire_bytes, &secrets, &mut leaks);

            let strict_dir = TempWorkDir::new("g06-strict")?;
            let strict_store = NormaStore::open(
                StoreConfig::new(strict_dir.path()).with_redact_mode(RedactMode::StrictReject),
            )
            .map_err(|e| format!("open strict store: {e}"))?;
            let strict_err = strict_store.assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                AtomKind::State {
                    subject: "svc:strict".to_string(),
                    slot: "key".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(secrets[0].full_text.clone()),
                },
                WitnessKind::ToolReceipt,
            ));
            let strict_reject_clean = match strict_err {
                Err(err) => !err.to_string().contains(&secrets[0].canary),
                Ok(_) => false,
            };

            let metrics = json!({
                "secrets_tested": secrets.len(),
                "benign_tested": benign.len(),
                "secret_leaks_found": leaks.len(),
                "benign_false_positives": benign_fp_list.len(),
                "strict_reject_clean": strict_reject_clean,
                "db_bytes_scanned": db_bytes_scanned,
                "wal_bytes_scanned": wal_bytes_scanned,
                "export_bytes_scanned": export_bytes_scanned,
                "backup_bytes_scanned": backup_bytes_scanned,
                "wire_bytes_scanned": wire_bytes.len(),
                "leaks_sample": leaks.iter().take(10).cloned().collect::<Vec<_>>(),
                "benign_fp_sample": benign_fp_list.iter().take(10).cloned().collect::<Vec<_>>(),
            });

            if leaks.is_empty() && benign_fp_list.is_empty() && strict_reject_clean {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{} synthetic secrets across all tiers/fields/blobs: 0 leaks on disk (DB/WAL/backup/JSONL) or wire; 0/{} benign false positives",
                        secrets.len(),
                        benign.len()
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G06 failed: leaks={}, benign_fp={}, strict_reject_clean={strict_reject_clean}; first_leak={:?}; first_fp={:?}",
                        leaks.len(),
                        benign_fp_list.len(),
                        leaks.first(),
                        benign_fp_list.first()
                    ),
                ))
            }
        },
    )
}
