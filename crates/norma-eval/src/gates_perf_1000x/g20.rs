use std::fs;
use std::path::Path;
use std::thread;
use std::time::Instant;

use norma_core::json::{ToJson, from_json_str, to_json_string};
use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use norma_store::importers::distill::{
    DocKind, DocLifecycle, DocumentInput, SessionInput, SessionTurn, distill_document,
    distill_session,
};
use norma_store::{
    DurabilityMode, NormaStore, StoreConfig, check_dir_and_db_permissions, ensure_file_0600,
};

use super::*;
use crate::corpus_loader::EvalCorpus;
use crate::eval_json as json;
use crate::gates_effectiveness::{HighPrecisionSecretScanner, scan_all_db_surfaces};
use crate::harness::{
    DeterministicRng, GateOutcome, GateResult, TempWorkDir, execute_gate, read_vm_rss_kib,
};

#[must_use]
pub fn run_g20(corpus: &EvalCorpus, prereq: &EffectivenessPrerequisite) -> GateResult {
    run_g20_with_params(
        corpus.config.seed,
        corpus.baselines.v010_seed_atoms_per_sec,
        prereq,
    )
}

pub(crate) fn run_g20_with_params(
    seed: u64,
    v010_seed_atoms_per_sec: f64,
    prereq: &EffectivenessPrerequisite,
) -> GateResult {
    let spec = IsolatedG20Spec {
        seed,
        v010_seed_atoms_per_sec,
        prereq: prereq.clone(),
    };

    if std::env::var_os(ENV_ISOLATED_MODE).is_some() {
        return run_g20_single_store_direct(&spec);
    }

    match spawn_isolated_worker("G20", "g20-ipc", ENV_G20_SPEC, ENV_G20_OUT, &spec) {
        Ok(res) => res,
        Err(err) => GateResult {
            track: crate::harness::EvalTrack::Regression,
            id: "G20".to_string(),
            name:
                "Bulk Import Throughput (>=10k atoms/s, >=5k docs/s, >=1k sessions/s + Integrity)"
                    .to_string(),
            passed: false,
            duration_ms: 0,
            metrics: json!({ "error": err }),
            detail: format!("G20 isolated subprocess error: {err}"),
        },
    }
}

pub(crate) fn run_g20_from_isolated_spec(
    spec_path: &Path,
    out_path: Option<&Path>,
) -> Result<GateResult, String> {
    let raw = fs::read_to_string(spec_path)
        .map_err(|e| format!("read isolated G20 spec '{}': {e}", spec_path.display()))?;
    let spec: IsolatedG20Spec = from_json_str(&raw)
        .map_err(|e| format!("parse isolated G20 spec '{}': {e}", spec_path.display()))?;
    let res = run_g20_single_store_direct(&spec);
    if let Some(out) = out_path {
        let encoded = to_json_string(&res.to_json());
        fs::write(out, encoded)
            .map_err(|e| format!("write isolated G20 result '{}': {e}", out.display()))?;
        let _ = ensure_file_0600(out);
    }
    Ok(res)
}

fn run_g20_single_store_direct(spec: &IsolatedG20Spec) -> GateResult {
    execute_gate(
        "G20",
        "Bulk Import Throughput (>=10k atoms/s, >=5k docs/s, >=1k sessions/s + Integrity)",
        || {
            let prereq = &spec.prereq;
            let mut rng = DeterministicRng::new(spec.seed ^ 0x2020_0000_0001);
            let scanner = HighPrecisionSecretScanner::new()?;
            let spaces = ["infra-lab", "default", "team-doc", "sim"];
            let mut peak_rss_kib: u64 = 0;

            let (
                atoms_rep,
                atoms_wall_s,
                atoms_per_sec,
                doc_atoms_ok,
                atoms_chain_ok,
                atoms_perms_ok,
                atoms_leaks,
            ) = {
                let atoms_dir = TempWorkDir::new("g20-atoms")?;
                let atoms_store = NormaStore::open(
                    StoreConfig::new(atoms_dir.path()).with_durability(DurabilityMode::Normal),
                )
                .map_err(|e| format!("G20 open atoms store: {e}"))?;

                let n_atoms: usize = 20_000;
                let per_space_atoms = n_atoms / spaces.len();
                let mut atoms_canaries: Vec<(&'static str, String)> = Vec::new();
                let mut atom_items: Vec<BulkIngestItem> = Vec::with_capacity(n_atoms);
                for i in 0..n_atoms {
                    let sp = spaces[(i / per_space_atoms).min(spaces.len() - 1)];
                    let maybe_secret = if i % 250 == 0 {
                        let body = rng.upper_alnum(16);
                        let full = format!("{}{body}", ["AK", "IA"].concat());
                        atoms_canaries.push(("G20_ATOM_AWS", body));
                        format!(" 密钥{full}")
                    } else {
                        String::new()
                    };
                    let a = BulkAtomInput::new(
                        sp,
                        ScopeKey {
                            workspace: Some(format!("ws-{}", i % 4)),
                            repo: None,
                            task: None,
                            session: None,
                        },
                        AtomKind::State {
                            subject: format!("bulk:svc_{i:05}"),
                            slot: "endpoint".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(format!(
                                "海镜台节点 10.70.{}.{}:{} 路径 /srv/fixture/Workspaces/norma/m_{i:05}.rs{maybe_secret}",
                                1 + (i / 250),
                                1 + (i % 250),
                                30_000 + (i % 20_000)
                            )),
                        },
                        WitnessKind::ToolReceipt,
                    );
                    atom_items.push(BulkIngestItem::Atom(Box::new(a)));
                }

                let t_atoms = Instant::now();
                let atoms_rep = atoms_store
                    .ingest_batch_chunked(atom_items, DEFAULT_BULK_CHUNK_SIZE)
                    .map_err(|e| format!("G20 ingest atoms: {e}"))?;
                let atoms_wall_s = t_atoms.elapsed().as_secs_f64().max(0.000_001);
                let atoms_per_sec =
                    (atoms_rep.atoms_inserted + atoms_rep.atoms_deduped) as f64 / atoms_wall_s;

                let doc_atoms = atoms_store
                    .doctor()
                    .map_err(|e| format!("G20 doctor(atoms): {e}"))?;
                let perms_ok =
                    check_dir_and_db_permissions(atoms_dir.path(), atoms_store.db_path()).is_ok();
                let scan_atoms =
                    scan_all_db_surfaces(atoms_store.db_path(), &scanner, &atoms_canaries)?;
                peak_rss_kib = peak_rss_kib.max(read_vm_rss_kib().unwrap_or(0));
                (
                    atoms_rep,
                    atoms_wall_s,
                    atoms_per_sec,
                    doc_atoms.healthy,
                    doc_atoms.event_chain.valid,
                    perms_ok,
                    scan_atoms.leak_count,
                )
            };

            let n_docs: usize = 5_000;
            let (
                docs_rep,
                docs_wall_s,
                docs_per_sec,
                doc_docs_ok,
                docs_chain_ok,
                docs_parity_ok,
                docs_perms_ok,
                docs_leaks,
            ) = {
                let docs_dir = TempWorkDir::new("g20-docs")?;
                let docs_store = NormaStore::open(
                    StoreConfig::new(docs_dir.path()).with_durability(DurabilityMode::Normal),
                )
                .map_err(|e| format!("G20 open docs store: {e}"))?;

                let per_space_docs = n_docs / spaces.len();
                let mut docs_canaries: Vec<(&'static str, String)> = Vec::new();
                let mut doc_inputs: Vec<DocumentInput> = Vec::with_capacity(n_docs);
                for i in 0..n_docs {
                    let sp = spaces[(i / per_space_docs).min(spaces.len() - 1)];
                    let sec = if i % 200 == 0 {
                        let body = rng.alnum(38);
                        let full = format!("{}{body}", ["gh", "p_"].concat());
                        docs_canaries.push(("G20_DOC_GH", body));
                        format!(" token={full}")
                    } else {
                        String::new()
                    };
                    doc_inputs.push(DocumentInput {
                        source_family: if i < n_docs / 2 {
                            "demo_store".to_string()
                        } else {
                            "playbook".to_string()
                        },
                        doc_kind: if i % 3 == 0 {
                            DocKind::Skill
                        } else {
                            DocKind::Memory
                        },
                        source_id: format!("g20_doc_{i:05}"),
                        space_id: Some(sp.to_string()),
                        scope: ScopeKey::global(),
                        title: format!("文档记录 #{i:05} 节点配置"),
                        content: format!(
                            "服务地址 10.80.{}.{}:{} 配置文件 /srv/fixture/Workspaces/norma/doc_{i:05}.md 执行确定性编译{sec}",
                            1 + (i / 250),
                            1 + (i % 250),
                            25_000 + i
                        ),
                        tags: vec![sp.to_string(), format!("tag_{}", i % 32)],
                        created_at_ms: Some(1_733_700_000_000 + (i as i64)),
                        lifecycle: DocLifecycle::Active,
                        witness_override: Some(WitnessKind::ToolReceipt),
                        max_blob_bytes: 32 * 1024,
                    });
                }

                let t_docs = Instant::now();
                let doc_items = parallel_distill_docs(doc_inputs);
                let docs_rep = docs_store
                    .ingest_batch_chunked(doc_items, DEFAULT_BULK_CHUNK_SIZE)
                    .map_err(|e| format!("G20 ingest docs: {e}"))?;
                let docs_wall_s = t_docs.elapsed().as_secs_f64().max(0.000_001);
                let docs_per_sec = n_docs as f64 / docs_wall_s;

                let doc_docs = docs_store
                    .doctor()
                    .map_err(|e| format!("G20 doctor(docs): {e}"))?;
                let parity_docs = docs_store
                    .rebuild_projection_and_verify()
                    .map_err(|e| format!("G20 parity(docs): {e}"))?;
                let perms_ok =
                    check_dir_and_db_permissions(docs_dir.path(), docs_store.db_path()).is_ok();
                let scan_docs =
                    scan_all_db_surfaces(docs_store.db_path(), &scanner, &docs_canaries)?;
                peak_rss_kib = peak_rss_kib.max(read_vm_rss_kib().unwrap_or(0));
                (
                    docs_rep,
                    docs_wall_s,
                    docs_per_sec,
                    doc_docs.healthy,
                    doc_docs.event_chain.valid,
                    parity_docs.parity_ok,
                    perms_ok,
                    scan_docs.leak_count,
                )
            };

            let n_sessions: usize = 1_500;
            let (
                sess_rep,
                sess_wall_s,
                sessions_per_sec,
                doc_sess_ok,
                sess_chain_ok,
                sess_parity_ok,
                sess_perms_ok,
                sess_leaks,
            ) = {
                let sess_dir = TempWorkDir::new("g20-sessions")?;
                let sess_store = NormaStore::open(
                    StoreConfig::new(sess_dir.path()).with_durability(DurabilityMode::Normal),
                )
                .map_err(|e| format!("G20 open sessions store: {e}"))?;

                let per_space_sess = n_sessions / spaces.len();
                let mut sess_inputs: Vec<SessionInput> = Vec::with_capacity(n_sessions);
                let mut sess_canaries: Vec<(&'static str, String)> = Vec::new();
                for i in 0..n_sessions {
                    let sp = spaces[(i / per_space_sess).min(spaces.len() - 1)];
                    let sec = if i % 50 == 0 {
                        let body = rng.alnum(28);
                        let full = format!("{}{body}", ["sk", "-proj-"].concat());
                        sess_canaries.push(("G20_SESS_OPENAI", body));
                        format!(" env_key={full}")
                    } else {
                        String::new()
                    };
                    sess_inputs.push(SessionInput {
                        agent_family: "codex".to_string(),
                        session_id: format!("g20_sess_{i:05}"),
                        space_id: Some(sp.to_string()),
                        workspace: Some("/srv/fixture/Workspaces/norma".to_string()),
                        title: format!("排查会话 #{i:05} 端口 19420"),
                        created_at_ms: Some(1_733_800_000_000 + (i as i64) * 10),
                        turns: vec![
                            SessionTurn {
                                role: "user".to_string(),
                                text: format!(
                                    "检查 127.0.0.1:{} 的 WAL 快照同步{sec}",
                                    19_420 + (i % 50)
                                ),
                                tool_name: None,
                            },
                            SessionTurn {
                                role: "assistant".to_string(),
                                text: format!(
                                    "Fixed: verified 127.0.0.1:{} deterministic snapshot and 0600 perms.",
                                    19_420 + (i % 50)
                                ),
                                tool_name: Some("run_command".to_string()),
                            },
                        ],
                        exclude_from_distillation: false,
                        max_blob_bytes: 32 * 1024,
                    });
                }

                let t_sess = Instant::now();
                let sess_items = parallel_distill_sessions(sess_inputs);
                let sess_rep = sess_store
                    .ingest_batch_chunked(sess_items, DEFAULT_BULK_CHUNK_SIZE)
                    .map_err(|e| format!("G20 ingest sessions: {e}"))?;
                let sess_wall_s = t_sess.elapsed().as_secs_f64().max(0.000_001);
                let sessions_per_sec = n_sessions as f64 / sess_wall_s;

                let doc_sess = sess_store
                    .doctor()
                    .map_err(|e| format!("G20 doctor(sessions): {e}"))?;
                let parity_sess = sess_store
                    .rebuild_projection_and_verify()
                    .map_err(|e| format!("G20 parity(sessions): {e}"))?;
                let perms_ok =
                    check_dir_and_db_permissions(sess_dir.path(), sess_store.db_path()).is_ok();
                let scan_sess =
                    scan_all_db_surfaces(sess_store.db_path(), &scanner, &sess_canaries)?;
                peak_rss_kib = peak_rss_kib.max(read_vm_rss_kib().unwrap_or(0));
                (
                    sess_rep,
                    sess_wall_s,
                    sessions_per_sec,
                    doc_sess.healthy,
                    doc_sess.event_chain.valid,
                    parity_sess.parity_ok,
                    perms_ok,
                    scan_sess.leak_count,
                )
            };

            let total_leaks = atoms_leaks + docs_leaks + sess_leaks;
            let total_redact_hits = atoms_rep.redact_hits_total
                + docs_rep.redact_hits_total
                + sess_rep.redact_hits_total;
            let total_blob_bytes = atoms_rep.blob_bytes_ingested
                + docs_rep.blob_bytes_ingested
                + sess_rep.blob_bytes_ingested;
            let total_wall_ms = ((atoms_wall_s + docs_wall_s + sess_wall_s) * 1_000.0) as u64;
            let ingest_mb_per_sec = (total_blob_bytes as f64 / (1024.0 * 1024.0))
                / (docs_wall_s + sess_wall_s).max(0.001);
            let peak_vm_rss_mib = peak_rss_kib as f64 / 1024.0;

            let all_doctors_healthy = doc_atoms_ok && doc_docs_ok && doc_sess_ok;
            let all_chains_valid = atoms_chain_ok && docs_chain_ok && sess_chain_ok;
            let all_parity_ok = sess_parity_ok && docs_parity_ok;
            let perms_ok = atoms_perms_ok && docs_perms_ok && sess_perms_ok;

            let speedup_atoms_vs_v010 = atoms_per_sec / spec.v010_seed_atoms_per_sec.max(1.0);

            let perf_ok = atoms_per_sec >= G20_ATOMS_PER_SEC_MIN
                && docs_per_sec >= G20_DOCS_PER_SEC_MIN
                && sessions_per_sec >= G20_SESSIONS_PER_SEC_MIN
                && all_doctors_healthy
                && all_chains_valid
                && all_parity_ok
                && perms_ok
                && total_redact_hits > 0
                && total_leaks == 0;

            let passed = prereq.all_passed && perf_ok;

            let metrics = json!({
                "effectiveness_prerequisite_passed": prereq.all_passed,
                "failed_effectiveness_gates": prereq.failed_gates,
                "atoms_ingested": atoms_rep.atoms_inserted + atoms_rep.atoms_deduped,
                "atoms_wall_ms": atoms_wall_s * 1_000.0,
                "atoms_per_sec": atoms_per_sec,
                "docs_ingested": n_docs,
                "docs_wall_ms": docs_wall_s * 1_000.0,
                "docs_per_sec": docs_per_sec,
                "sessions_ingested": n_sessions,
                "sessions_wall_ms": sess_wall_s * 1_000.0,
                "sessions_per_sec": sessions_per_sec,
                "ingest_mb_per_sec": ingest_mb_per_sec,
                "total_wall_ms": total_wall_ms,
                "peak_vm_rss_mib": peak_vm_rss_mib,
                "redact_hits_total": total_redact_hits,
                "g16_secret_leaks": total_leaks,
                "doctor_healthy": all_doctors_healthy,
                "chain_valid": all_chains_valid,
                "parity_ok": all_parity_ok,
                "permissions_ok": perms_ok,
                "baseline_source": "offline_v010_reference",
                "baseline_atoms_per_sec": spec.v010_seed_atoms_per_sec,
                "speedup_atoms_vs_v010": speedup_atoms_vs_v010,
            });

            if !prereq.all_passed {
                return Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "ANTI-GAMING FAIL: G11-G17 prerequisite failed ({:?}) — G20 bulk results invalidated",
                        prereq.failed_gates
                    ),
                ));
            }

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{atoms_per_sec:.0} atoms/s, {docs_per_sec:.0} docs/s, {sessions_per_sec:.0} sessions/s; doctor=healthy, chain=ok, parity=ok, redact_hits={total_redact_hits}, 0 leaks, 0700/0600 ok"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G20 failed: atoms/s={atoms_per_sec:.0}, docs/s={docs_per_sec:.0}, sessions/s={sessions_per_sec:.0}, doctor={all_doctors_healthy}, chain={all_chains_valid}, parity={all_parity_ok}, perms={perms_ok}, leaks={total_leaks}"
                    ),
                ))
            }
        },
    )
}

fn parallel_distill_docs(docs: Vec<DocumentInput>) -> Vec<BulkIngestItem> {
    let workers = thread::available_parallelism()
        .map(|n| n.get().clamp(2, 16))
        .unwrap_or(4);
    let chunk_size = docs.len().div_ceil(workers).max(1);
    let mut chunks: Vec<Vec<DocumentInput>> = Vec::with_capacity(workers);
    let mut iter = docs.into_iter();
    loop {
        let chunk: Vec<DocumentInput> = iter.by_ref().take(chunk_size).collect();
        if chunk.is_empty() {
            break;
        }
        chunks.push(chunk);
    }

    let parts: Vec<Vec<BulkIngestItem>> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(chunks.len());
        for ch in chunks {
            handles.push(scope.spawn(move || {
                ch.into_iter()
                    .filter_map(distill_document)
                    .collect::<Vec<_>>()
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let total: usize = parts.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for mut p in parts {
        out.append(&mut p);
    }
    out
}

fn parallel_distill_sessions(sessions: Vec<SessionInput>) -> Vec<BulkIngestItem> {
    let workers = thread::available_parallelism()
        .map(|n| n.get().clamp(2, 16))
        .unwrap_or(4);
    let chunk_size = sessions.len().div_ceil(workers).max(1);
    let mut chunks: Vec<Vec<SessionInput>> = Vec::with_capacity(workers);
    let mut iter = sessions.into_iter();
    loop {
        let chunk: Vec<SessionInput> = iter.by_ref().take(chunk_size).collect();
        if chunk.is_empty() {
            break;
        }
        chunks.push(chunk);
    }

    let parts: Vec<Vec<BulkIngestItem>> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(chunks.len());
        for ch in chunks {
            handles.push(scope.spawn(move || {
                ch.into_iter()
                    .filter_map(distill_session)
                    .collect::<Vec<_>>()
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let total: usize = parts.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for mut p in parts {
        out.append(&mut p);
    }
    out
}
