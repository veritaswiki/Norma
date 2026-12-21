mod db_io;
mod db_stream;
mod fixture_seed;
mod probe_sampler;
mod probes_g11;
mod probes_g11_g13;
mod probes_g12;
mod probes_g13;
mod reservoir;
mod types;

#[cfg(test)]
mod db_io_test;
#[cfg(test)]
mod db_stream_test;
#[cfg(test)]
mod probes_g11_g13_test;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use norma_core::fxhash::FxHashSet;
use norma_store::bulk::{BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use norma_store::{DurabilityMode, NormaStore, StoreConfig};

use crate::harness::{DeterministicRng, TempWorkDir};

pub use db_io::inspect_active_atoms_readonly;
pub use types::{
    BaselineMetrics, BenchQuery, BilingualProbe, CorpusMode, ExactProbe, InspectedAtom,
    LatencyUsSummary, MultiHopChain, SpaceIsolationProbe, UltraStrictConfig,
    compute_latency_us_from_ns,
};

use db_io::{
    clone_db_readonly_to_workdir, count_blobs_readonly, resolve_db_arg,
    stream_corpus_samples_readonly,
};
use fixture_seed::seed_bilingual_real_shaped_fixture;
use probes_g11_g13::{prepare_g11_probes_and_distractors, prepare_g13_multihop_chains};
use probes_g12::prepare_g12_bilingual_probes;

pub struct EvalCorpus {
    pub mode: CorpusMode,
    pub work_dir: TempWorkDir,
    work_db_path: PathBuf,
    store: RwLock<Option<Arc<NormaStore>>>,
    pub config: UltraStrictConfig,
    pub baselines: BaselineMetrics,
    pub initial_active_atoms: usize,
    pub initial_blob_count: usize,
    pub initial_spaces: Vec<String>,
    pub g11_probes: Vec<ExactProbe>,
    pub g11_distractor_ids: FxHashSet<String>,
    pub g11_distractor_count: usize,
    pub g12_probes: Vec<BilingualProbe>,
    pub g12_isolation_probes: Vec<SpaceIsolationProbe>,
    pub g13_chains: Vec<MultiHopChain>,
    pub g13_total_operators_in_space: usize,
    pub g13_real_blob_samples: Vec<(String, String, String)>,
    pub bench_queries: Vec<BenchQuery>,
    pub ground_truth_benign_literals: Vec<String>,
}

impl EvalCorpus {
    pub fn prepare(config: UltraStrictConfig) -> Result<Self, String> {
        let baselines = BaselineMetrics::load(&config.baseline_json)?;
        let work_dir = TempWorkDir::new("ultra-strict")?;
        let mut rng = DeterministicRng::new(config.seed ^ 0xA11C_E000_0000_0011);

        let mut prep_items: Vec<BulkIngestItem> = Vec::with_capacity(2_600);

        let (mode, store, samples, initial_blob_count) = if let Some(ref db_arg) = config.db_path {
            let (source_dir, source_db) = resolve_db_arg(db_arg)?;
            clone_db_readonly_to_workdir(&source_db, work_dir.path())?;
            let cloned_db = work_dir.path().join(norma_store::config::NMG1_SEGMENT_FILE);

            let samples = stream_corpus_samples_readonly(&cloned_db, &mut rng)?;
            let initial_blob_count = count_blobs_readonly(&cloned_db)?;

            let cfg = StoreConfig::new(work_dir.path())
                .with_durability(DurabilityMode::Normal)
                .with_read_pool_size(4);
            let st = NormaStore::open(cfg)
                .map_err(|e| format!("failed to open cloned NormaStore: {e}"))?;
            (
                CorpusMode::RealImportedDb {
                    source_dir,
                    source_db,
                },
                Arc::new(st),
                samples,
                initial_blob_count,
            )
        } else {
            let cfg = StoreConfig::new(work_dir.path())
                .with_durability(DurabilityMode::Normal)
                .with_read_pool_size(4);
            let st = NormaStore::open(cfg)
                .map_err(|e| format!("failed to open fixture NormaStore: {e}"))?;
            seed_bilingual_real_shaped_fixture(&st, &mut rng)?;
            let samples = stream_corpus_samples_readonly(st.db_path(), &mut rng)?;
            let initial_blob_count = count_blobs_readonly(st.db_path())?;
            (
                CorpusMode::SelfContainedFixture,
                Arc::new(st),
                samples,
                initial_blob_count,
            )
        };

        let initial_active_atoms = samples.initial_active_atoms;
        let initial_spaces = samples.initial_spaces;

        let (g11_probes, g11_distractor_ids, g11_distractor_count) =
            prepare_g11_probes_and_distractors(
                samples.g11_ip,
                samples.g11_host,
                samples.g11_path,
                samples.g11_cfg,
                &mut prep_items,
                &mut rng,
            )?;

        let (g12_probes, g12_isolation_probes) = prepare_g12_bilingual_probes(
            samples.g12_cjk,
            samples.g12_mixed,
            &mut prep_items,
            &mut rng,
        )?;

        let (g13_chains, g13_total_operators_in_space, g13_real_blob_samples) =
            prepare_g13_multihop_chains(
                samples.g13_existing_ops,
                samples.g13_real_blob_samples,
                &mut prep_items,
                &mut rng,
            )?;

        if !prep_items.is_empty() {
            store
                .ingest_batch_chunked(prep_items, DEFAULT_BULK_CHUNK_SIZE)
                .map_err(|e| format!("ingest unified G11-G13 prep batch: {e}"))?;
        }

        let mut bench_queries = Vec::with_capacity(140);
        for cohort in [
            "ip_port",
            "hostname_service",
            "filesystem_path",
            "config_invariant",
        ] {
            for p in g11_probes.iter().filter(|x| x.cohort == cohort).take(16) {
                bench_queries.push(BenchQuery {
                    space_id: p.space_id.clone(),
                    scope: p.scope.clone(),
                    query: p.query.clone(),
                    expected_substring: p.expected_literal.clone(),
                    category: p.cohort,
                });
            }
        }
        for cohort in ["pure_cjk", "mixed_cjk_ascii", "voice_alias"] {
            for p in g12_probes.iter().filter(|x| x.cohort == cohort).take(12) {
                let exp = p.expected_substrings.first().cloned().unwrap_or_default();
                bench_queries.push(BenchQuery {
                    space_id: p.space_id.clone(),
                    scope: p.scope.clone(),
                    query: p.query.clone(),
                    expected_substring: exp,
                    category: p.cohort,
                });
            }
        }
        for c in g13_chains.iter().take(24) {
            bench_queries.push(BenchQuery {
                space_id: c.space_id.clone(),
                scope: c.scope.clone(),
                query: c.query.clone(),
                expected_substring: c.nmem_expected_lit.clone(),
                category: "multi_hop",
            });
        }

        let mut gt_set = BTreeSet::new();
        for p in &g11_probes {
            gt_set.insert(p.expected_literal.clone());
        }
        let ground_truth_benign_literals: Vec<String> = gt_set.into_iter().collect();

        let work_db_path = store.db_path().to_path_buf();
        Ok(Self {
            mode,
            work_dir,
            work_db_path,
            store: RwLock::new(Some(store)),
            config,
            baselines,
            initial_active_atoms,
            initial_blob_count,
            initial_spaces,
            g11_probes,
            g11_distractor_ids,
            g11_distractor_count,
            g12_probes,
            g12_isolation_probes,
            g13_chains,
            g13_total_operators_in_space,
            g13_real_blob_samples,
            bench_queries,
            ground_truth_benign_literals,
        })
    }

    pub fn store(&self) -> Result<Arc<NormaStore>, String> {
        {
            let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref st) = *guard {
                return Ok(Arc::clone(st));
            }
        }
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        if let Some(ref st) = *guard {
            return Ok(Arc::clone(st));
        }
        let cfg = StoreConfig::new(self.work_dir.path())
            .with_durability(DurabilityMode::Normal)
            .with_read_pool_size(4);
        let reopened = Arc::new(
            NormaStore::open(cfg)
                .map_err(|e| format!("failed to reopen EvalCorpus NormaStore: {e}"))?,
        );
        *guard = Some(Arc::clone(&reopened));
        Ok(reopened)
    }

    pub fn close_store(&self) {
        let dropped = {
            let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        drop(dropped);
    }

    #[must_use]
    pub fn audit_target_paths(&self) -> (&Path, &Path) {
        match &self.mode {
            CorpusMode::RealImportedDb {
                source_dir,
                source_db,
            } => (source_dir.as_path(), source_db.as_path()),
            CorpusMode::SelfContainedFixture => (self.work_dir.path(), self.work_db_path.as_path()),
        }
    }
}

impl Drop for EvalCorpus {
    fn drop(&mut self) {
        self.close_store();
    }
}
