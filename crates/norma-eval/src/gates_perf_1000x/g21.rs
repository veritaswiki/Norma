use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use norma_core::compact_codec::{compress_frame, decompress_frame};
use norma_core::json::{JsonValue, ToJson, from_json_str, to_json_string};
use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    DurabilityMode, NormaStore, RecallRequest, StoreConfig, ensure_file_0600, sidecar_field_path,
    sidecar_wal_path,
};

use super::{
    ENV_G21_OUT, ENV_G21_SPEC, ENV_ISOLATED_MODE, EffectivenessPrerequisite, IsolatedG21Spec,
    spawn_isolated_worker,
};
use crate::corpus_loader::EvalCorpus;
use crate::eval_json as json;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, TempWorkDir, execute_gate};

#[path = "g21_kernel.rs"]
mod kernel;

#[cfg(test)]
#[path = "g21_test.rs"]
mod tests;

const G21_WAL_MAX_BYTES: u64 = 4 * 1024 * 1024;
const G21_CODEC_MIN_RATIO: f64 = 1.5;
const G21_COLD_START_SPACES: usize = 12;
const G21_COLD_START_ATOMS_PER_SPACE: usize = 200;
const G21_COLD_START_RUNS: usize = 5;
const G21_COLD_START_MAX_MS: f64 = 2.0;
const G21_BATCH_ATOMS: usize = 2_000;
const G21_BATCH_MIN_ATOMS_PER_SEC: f64 = 10_000.0;

struct WalHygieneResult {
    passed: bool,
    wal_bytes: u64,
    wal_limit_bytes: u64,
    compression_ratio: f64,
    codec_roundtrip_ok: bool,
    temp_cleanup_ok: bool,
}

impl ToJson for WalHygieneResult {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("passed".into(), self.passed.to_json());
        m.insert("wal_bytes".into(), self.wal_bytes.to_json());
        m.insert("wal_limit_bytes".into(), self.wal_limit_bytes.to_json());
        m.insert("compression_ratio".into(), self.compression_ratio.to_json());
        m.insert(
            "codec_roundtrip_ok".into(),
            self.codec_roundtrip_ok.to_json(),
        );
        m.insert("temp_cleanup_ok".into(), self.temp_cleanup_ok.to_json());
        JsonValue::Object(m)
    }
}

struct ColdStartResult {
    passed: bool,
    median_ms: f64,
    limit_ms: f64,
    samples_ms: Vec<f64>,
    field_image_present: bool,
    target_found_all: bool,
    lazy_isolation_ok: bool,
    materialized_spaces: usize,
    total_spaces: usize,
    temp_cleanup_ok: bool,
}

impl ToJson for ColdStartResult {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("passed".into(), self.passed.to_json());
        m.insert("median_ms".into(), self.median_ms.to_json());
        m.insert("limit_ms".into(), self.limit_ms.to_json());
        m.insert("samples_ms".into(), self.samples_ms.to_json());
        m.insert(
            "field_image_present".into(),
            self.field_image_present.to_json(),
        );
        m.insert("target_found_all".into(), self.target_found_all.to_json());
        m.insert("lazy_isolation_ok".into(), self.lazy_isolation_ok.to_json());
        m.insert(
            "materialized_spaces".into(),
            self.materialized_spaces.to_json(),
        );
        m.insert("total_spaces".into(), self.total_spaces.to_json());
        m.insert("temp_cleanup_ok".into(), self.temp_cleanup_ok.to_json());
        JsonValue::Object(m)
    }
}

struct BatchParityResult {
    passed: bool,
    atoms_inserted: u64,
    atoms_per_sec: f64,
    min_atoms_per_sec: f64,
    elapsed_ms: f64,
    delta_probes_matched: usize,
    delta_probes_total: usize,
    temp_cleanup_ok: bool,
}

impl ToJson for BatchParityResult {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("passed".into(), self.passed.to_json());
        m.insert("atoms_inserted".into(), self.atoms_inserted.to_json());
        m.insert("atoms_per_sec".into(), self.atoms_per_sec.to_json());
        m.insert("min_atoms_per_sec".into(), self.min_atoms_per_sec.to_json());
        m.insert("elapsed_ms".into(), self.elapsed_ms.to_json());
        m.insert(
            "delta_probes_matched".into(),
            self.delta_probes_matched.to_json(),
        );
        m.insert(
            "delta_probes_total".into(),
            self.delta_probes_total.to_json(),
        );
        m.insert("temp_cleanup_ok".into(), self.temp_cleanup_ok.to_json());
        JsonValue::Object(m)
    }
}

fn make_state_item(
    space_id: impl Into<String>,
    subject: impl Into<String>,
    slot: impl Into<String>,
    cardinality: Cardinality,
    value: impl Into<String>,
) -> BulkIngestItem {
    BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
        space_id,
        ScopeKey::global(),
        AtomKind::State {
            subject: subject.into(),
            slot: slot.into(),
            cardinality,
            value: AtomValue::Literal(value.into()),
        },
        WitnessKind::ToolReceipt,
    )))
}

fn open_normal_store(dir: &Path, label: &str) -> Result<NormaStore, String> {
    NormaStore::open(StoreConfig::new(dir).with_durability(DurabilityMode::Normal))
        .map_err(|e| format!("G21 open {label}: {e}"))
}

fn recall_contains(
    store: &NormaStore,
    space_id: impl Into<String>,
    query: &str,
    limit: usize,
    needle: &str,
    label: &str,
) -> Result<bool, String> {
    let mut req = RecallRequest::new(space_id, query);
    req.limit = limit;
    let resp = store
        .recall(&req)
        .map_err(|e| format!("G21 {label}: {e}"))?;
    Ok(resp.hits.iter().any(|h| h.clause.contains(needle)))
}

fn elapsed_ms_since(t0: Instant) -> f64 {
    let elapsed_ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
    elapsed_ns as f64 / 1_000_000.0
}

fn median_f64(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        let lo = sorted.get(mid.saturating_sub(1)).copied().unwrap_or(0.0);
        let hi = sorted.get(mid).copied().unwrap_or(0.0);
        (lo + hi) * 0.5
    } else {
        sorted.get(mid).copied().unwrap_or(0.0)
    }
}

fn verify_storage_and_wal_hygiene(seed: u64) -> Result<WalHygieneResult, String> {
    let mut rng = DeterministicRng::new(seed ^ 0x2101_0001);
    let mut raw_payload = Vec::with_capacity(64 * 1024);
    for idx in 0..512usize {
        let tag = rng.next_usize(16);
        let line = format!(
            "telemetry_record sector=north_{tag:02} slot=beacon_state status=active revision={idx:04} checksum=steady_frame_payload\n"
        );
        raw_payload.extend_from_slice(line.as_bytes());
    }
    let compressed = compress_frame(&raw_payload);
    let decompressed = decompress_frame(&compressed)
        .map_err(|e| format!("G21 compact_codec decompress failed: {e}"))?;
    let codec_roundtrip_ok = decompressed.as_ref() == raw_payload.as_slice();
    let compression_ratio = raw_payload.len() as f64 / (compressed.len().max(1) as f64);

    let dir_path;
    let wal_bytes = {
        let work_dir = TempWorkDir::new("g21-wal")?;
        dir_path = work_dir.path().to_path_buf();
        let store = open_normal_store(work_dir.path(), "wal store")?;
        let items: Vec<BulkIngestItem> = (0..512usize)
            .map(|i| {
                make_state_item(
                    "hygiene_sp",
                    format!("unit:hygiene_{i:04}"),
                    "status",
                    Cardinality::Single,
                    format!("synthetic hygiene frame {i:04} steady checkpoint payload"),
                )
            })
            .collect();
        let _ = store
            .assert_batch(items)
            .map_err(|e| format!("G21 wal batch ingest: {e}"))?;
        let wal_path = sidecar_wal_path(store.db_path());
        let bytes = if wal_path.is_file() {
            fs::metadata(&wal_path)
                .map_err(|e| format!("G21 stat WAL '{}': {e}", wal_path.display()))?
                .len()
        } else {
            0
        };
        drop(store);
        bytes
    };

    let temp_cleanup_ok = !dir_path.exists();
    let passed = codec_roundtrip_ok
        && compression_ratio > G21_CODEC_MIN_RATIO
        && wal_bytes <= G21_WAL_MAX_BYTES
        && temp_cleanup_ok;

    Ok(WalHygieneResult {
        passed,
        wal_bytes,
        wal_limit_bytes: G21_WAL_MAX_BYTES,
        compression_ratio,
        codec_roundtrip_ok,
        temp_cleanup_ok,
    })
}

fn verify_lazy_cold_start() -> Result<ColdStartResult, String> {
    let dir_path;
    let mut samples_ms = Vec::with_capacity(G21_COLD_START_RUNS);
    let field_image_present;
    let mut target_found_all = true;
    let mut materialized_spaces = 0usize;
    let mut total_spaces = 0usize;

    {
        let work_dir = TempWorkDir::new("g21-cold-start")?;
        dir_path = work_dir.path().to_path_buf();
        let db_path;
        {
            let store = open_normal_store(work_dir.path(), "cold-start seed store")?;
            db_path = store.db_path().to_path_buf();
            let total_items = G21_COLD_START_SPACES * G21_COLD_START_ATOMS_PER_SPACE;
            let mut items = Vec::with_capacity(total_items);
            for sp_idx in 0..G21_COLD_START_SPACES {
                let space_id = format!("space_{sp_idx:02}");
                for a_idx in 0..G21_COLD_START_ATOMS_PER_SPACE {
                    let val = if sp_idx == 5 && a_idx == 99 {
                        "cobalt_beacon_0599 primary calibration marker".to_string()
                    } else {
                        format!(
                            "synthetic_record sp={sp_idx:02} item={a_idx:03} token=marker_{sp_idx:02}_{a_idx:03}"
                        )
                    };
                    items.push(make_state_item(
                        space_id.clone(),
                        format!("entity:s{sp_idx:02}_a{a_idx:03}"),
                        "state",
                        Cardinality::Single,
                        val,
                    ));
                }
            }
            let _ = store
                .assert_batch(items)
                .map_err(|e| format!("G21 cold-start seed batch: {e}"))?;
            store
                .refresh_snapshot()
                .map_err(|e| format!("G21 cold-start flush snapshot: {e}"))?;
        }

        field_image_present = sidecar_field_path(&db_path).is_file();

        for _ in 0..G21_COLD_START_RUNS {
            let t0 = Instant::now();
            let store = NormaStore::open(
                StoreConfig::new(work_dir.path())
                    .with_durability(DurabilityMode::Normal)
                    .with_read_pool_size(1),
            )
            .map_err(|e| format!("G21 cold-open store: {e}"))?;
            let found = recall_contains(
                &store,
                "space_05",
                "cobalt_beacon_0599",
                5,
                "cobalt_beacon_0599",
                "cold-start recall",
            )?;
            samples_ms.push(elapsed_ms_since(t0));
            if !found {
                target_found_all = false;
            }
            materialized_spaces = store
                .materialized_spaces_count()
                .map_err(|e| format!("G21 materialized_spaces_count: {e}"))?;
            total_spaces = store
                .snapshot_stats()
                .map_err(|e| format!("G21 cold-start snapshot_stats: {e}"))?
                .spaces_count;
        }
    }

    let temp_cleanup_ok = !dir_path.exists();
    let median_ms = median_f64(&samples_ms);
    let lazy_isolation_ok = materialized_spaces == 1 && total_spaces >= G21_COLD_START_SPACES;
    let passed = field_image_present
        && target_found_all
        && median_ms <= G21_COLD_START_MAX_MS
        && lazy_isolation_ok
        && temp_cleanup_ok;

    Ok(ColdStartResult {
        passed,
        median_ms,
        limit_ms: G21_COLD_START_MAX_MS,
        samples_ms,
        field_image_present,
        target_found_all,
        lazy_isolation_ok,
        materialized_spaces,
        total_spaces,
        temp_cleanup_ok,
    })
}

fn verify_batch_ingest_and_delta_parity() -> Result<BatchParityResult, String> {
    let dir_path;
    let atoms_inserted;
    let elapsed_ms;
    let atoms_per_sec;
    let probe_indices: [usize; 8] = [0, 127, 499, 777, 1024, 1500, 1888, 1999];
    let mut delta_probes_matched = 0usize;

    {
        let work_dir = TempWorkDir::new("g21-batch")?;
        dir_path = work_dir.path().to_path_buf();
        let store = open_normal_store(work_dir.path(), "batch store")?;
        let items: Vec<BulkIngestItem> = (0..G21_BATCH_ATOMS)
            .map(|i| {
                make_state_item(
                    format!("batch_sp_{}", i % 4),
                    format!("node:batch_{i:04}"),
                    "probe",
                    Cardinality::Single,
                    format!("delta_probe_{i:04} synthetic batch entry payload"),
                )
            })
            .collect();

        let t0 = Instant::now();
        let report = store
            .assert_batch(items)
            .map_err(|e| format!("G21 assert_batch: {e}"))?;
        let elapsed_s = t0.elapsed().as_secs_f64().max(0.000_001);
        elapsed_ms = elapsed_s * 1_000.0;
        atoms_inserted = report.atoms_inserted;
        atoms_per_sec =
            (report.atoms_inserted.saturating_add(report.atoms_deduped)) as f64 / elapsed_s;

        for &idx in &probe_indices {
            let needle = format!("delta_probe_{idx:04}");
            if recall_contains(
                &store,
                format!("batch_sp_{}", idx % 4),
                &needle,
                5,
                &needle,
                &format!("delta parity recall({idx})"),
            )? {
                delta_probes_matched += 1;
            }
        }
    }

    let temp_cleanup_ok = !dir_path.exists();
    let passed = atoms_inserted >= (G21_BATCH_ATOMS as u64)
        && atoms_per_sec >= G21_BATCH_MIN_ATOMS_PER_SEC
        && delta_probes_matched == probe_indices.len()
        && temp_cleanup_ok;

    Ok(BatchParityResult {
        passed,
        atoms_inserted,
        atoms_per_sec,
        min_atoms_per_sec: G21_BATCH_MIN_ATOMS_PER_SEC,
        elapsed_ms,
        delta_probes_matched,
        delta_probes_total: probe_indices.len(),
        temp_cleanup_ok,
    })
}

fn build_g21_metrics(
    prereq: &EffectivenessPrerequisite,
    wal: &WalHygieneResult,
    cold: &ColdStartResult,
    batch: &BatchParityResult,
    kernel: &kernel::KernelAccuracyResult,
) -> JsonValue {
    json!({
        "effectiveness_prerequisite_passed": prereq.all_passed,
        "failed_effectiveness_gates": prereq.failed_gates,
        "pillar_a_wal_hygiene": wal,
        "pillar_b_lazy_cold_start": cold,
        "pillar_c_batch_delta_parity": batch,
        "pillar_d_model_kernel": kernel
    })
}

fn evaluate_g21_outcome(
    prereq: &EffectivenessPrerequisite,
    wal: &WalHygieneResult,
    cold: &ColdStartResult,
    batch: &BatchParityResult,
    kernel: &kernel::KernelAccuracyResult,
) -> GateOutcome {
    let metrics = build_g21_metrics(prereq, wal, cold, batch, kernel);
    if !prereq.all_passed {
        return GateOutcome::fail(
            metrics,
            format!(
                "ANTI-GAMING FAIL: G11-G17 prerequisite failed ({:?}) — G21 results invalidated",
                prereq.failed_gates
            ),
        );
    }
    if wal.passed && cold.passed && batch.passed && kernel.passed {
        GateOutcome::pass(
            metrics,
            format!(
                "wal={}B (ratio={:.2}x); cold_start={:.2}ms (lazy spaces={}/{}); batch={:.0} atoms/s (delta={}/{}); 3hop=ok, knn={:.2}ms/100%, fold=rank1, date_diff={}d, qual=ok",
                wal.wal_bytes,
                wal.compression_ratio,
                cold.median_ms,
                cold.materialized_spaces,
                cold.total_spaces,
                batch.atoms_per_sec,
                batch.delta_probes_matched,
                batch.delta_probes_total,
                kernel.knn_median_ms,
                kernel.date_diff_days
            ),
        )
    } else {
        GateOutcome::fail(
            metrics,
            format!(
                "G21 pillar failure: wal={}, cold={:.2}ms(ok={}, lazy={}/{}), batch={:.0}a/s(ok={}), kernel(ok={}: 3hop={}/{}, knn={:.2}ms/{:.0}%, fold={}/{}, date={}/{}, qual={}/{})",
                wal.passed,
                cold.median_ms,
                cold.passed,
                cold.materialized_spaces,
                cold.total_spaces,
                batch.atoms_per_sec,
                batch.passed,
                kernel.passed,
                kernel.hop3_forward_ok,
                kernel.hop3_reverse_ok,
                kernel.knn_median_ms,
                kernel.knn_accuracy_pct,
                kernel.folding_lossless_ok,
                kernel.folding_rank1_ok,
                kernel.date_single_ok,
                kernel.date_diff_ok,
                kernel.qualifier_mismatch_flagged,
                kernel.qualifier_match_clean
            ),
        )
    }
}

#[must_use]
pub fn run_g21(corpus: &EvalCorpus, prereq: &EffectivenessPrerequisite) -> GateResult {
    run_g21_with_seed(corpus.config.seed, prereq)
}

pub(crate) fn run_g21_isolated(seed: u64, prereq: &EffectivenessPrerequisite) -> GateResult {
    let spec = IsolatedG21Spec {
        seed,
        prereq: prereq.clone(),
    };

    if std::env::var_os(ENV_ISOLATED_MODE).is_some() {
        return run_g21_with_seed(spec.seed, &spec.prereq);
    }

    match spawn_isolated_worker("G21", "g21-ipc", ENV_G21_SPEC, ENV_G21_OUT, &spec) {
        Ok(res) => res,
        Err(err) => GateResult {
            track: crate::harness::gate_eval_track("G21"),
            id: "G21".to_string(),
            name: "Wave 5 100x Throughput, Lazy Cold-Start & Model-Native Kernel".to_string(),
            passed: false,
            duration_ms: 0,
            metrics: json!({ "error": err }),
            detail: format!("G21 isolated subprocess error: {err}"),
        },
    }
}

pub(crate) fn run_g21_from_isolated_spec(
    spec_path: &Path,
    out_path: Option<&Path>,
) -> Result<GateResult, String> {
    let raw = fs::read_to_string(spec_path)
        .map_err(|e| format!("read isolated G21 spec '{}': {e}", spec_path.display()))?;
    let spec: IsolatedG21Spec = from_json_str(&raw)
        .map_err(|e| format!("parse isolated G21 spec '{}': {e}", spec_path.display()))?;
    let res = run_g21_with_seed(spec.seed, &spec.prereq);
    if let Some(out) = out_path {
        let encoded = to_json_string(&res.to_json());
        fs::write(out, encoded)
            .map_err(|e| format!("write isolated G21 result '{}': {e}", out.display()))?;
        let _ = ensure_file_0600(out);
    }
    Ok(res)
}

#[must_use]
pub fn run_g21_with_seed(seed: u64, prereq: &EffectivenessPrerequisite) -> GateResult {
    execute_gate(
        "G21",
        "Wave 5 100x Throughput, Lazy Cold-Start & Model-Native Kernel",
        || {
            let wal = verify_storage_and_wal_hygiene(seed)?;
            let cold = verify_lazy_cold_start()?;
            let batch = verify_batch_ingest_and_delta_parity()?;
            let kernel = kernel::verify_model_kernel(seed)?;
            Ok(evaluate_g21_outcome(prereq, &wal, &cold, &batch, &kernel))
        },
    )
}
