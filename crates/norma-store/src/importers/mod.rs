pub mod agents;
pub mod distill;
mod guard;
pub mod nowledge;
mod stats;

use std::time::Instant;

use crate::NormaStore;
use crate::bulk::{BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use crate::error::StoreError;

pub use agents::AgentsSourceConfig;
pub use distill::{
    DEFAULT_MAX_BLOB_BYTES, DocKind, DocLifecycle, DocumentInput, SessionInput, SessionTurn,
};
pub use guard::is_excluded_path;
pub use nowledge::NowledgeSourceConfig;
pub use stats::{ImportConfig, ImportDeduper, ImportSummary, SourceImportStats};

pub(crate) struct BatchFlusher<'a> {
    store: &'a NormaStore,
    chunk_size: usize,
    buf: Vec<BulkIngestItem>,
    pub stats: SourceImportStats,
}

impl<'a> BatchFlusher<'a> {
    pub(crate) fn new(store: &'a NormaStore, name: impl Into<String>, chunk_size: usize) -> Self {
        let cap = chunk_size.clamp(64, 8_192);
        Self {
            store,
            chunk_size: cap,
            buf: Vec::with_capacity(cap),
            stats: SourceImportStats::new(name),
        }
    }

    pub(crate) fn push(&mut self, item: BulkIngestItem) -> Result<(), StoreError> {
        self.buf.push(item);
        if self.buf.len() >= self.chunk_size {
            self.flush()?;
        }
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> Result<(), StoreError> {
        if !self.buf.is_empty() {
            let batch = std::mem::replace(&mut self.buf, Vec::with_capacity(self.chunk_size));
            self.stats
                .absorb_bulk_report(&self.store.ingest_batch(batch)?);
        }
        Ok(())
    }

    pub(crate) fn finish(mut self, started: Instant) -> Result<SourceImportStats, StoreError> {
        self.flush()?;
        self.stats.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(self.stats)
    }
}

pub fn import_nowledge(
    store: &NormaStore,
    cfg: &NowledgeSourceConfig,
) -> Result<SourceImportStats, StoreError> {
    nowledge::import_nowledge_with_deduper(
        store,
        cfg,
        &mut ImportDeduper::new(),
        DEFAULT_BULK_CHUNK_SIZE,
        DEFAULT_MAX_BLOB_BYTES,
    )
}

pub fn import_agent_sessions(
    store: &NormaStore,
    cfg: &AgentsSourceConfig,
) -> Result<Vec<SourceImportStats>, StoreError> {
    agents::import_agents_with_deduper(
        store,
        cfg,
        &mut ImportDeduper::new(),
        DEFAULT_BULK_CHUNK_SIZE,
        DEFAULT_MAX_BLOB_BYTES,
    )
}

pub fn import_all(store: &NormaStore, cfg: &ImportConfig) -> Result<ImportSummary, StoreError> {
    let start = Instant::now();
    let chunk = cfg.chunk_size.max(64);
    let max_b = if cfg.max_blob_bytes == 0 {
        DEFAULT_MAX_BLOB_BYTES
    } else {
        cfg.max_blob_bytes
    };
    let (mut summary, mut deduper) = (ImportSummary::default(), ImportDeduper::new());
    if let Some(ref nc) = cfg.nowledge {
        summary.push_source(nowledge::import_nowledge_with_deduper(
            store,
            nc,
            &mut deduper,
            chunk,
            max_b,
        )?);
    }
    if let Some(ref ac) = cfg.agents {
        for st in agents::import_agents_with_deduper(store, ac, &mut deduper, chunk, max_b)? {
            summary.push_source(st);
        }
    }
    summary.elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(summary)
}
