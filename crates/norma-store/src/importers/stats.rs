use std::collections::{BTreeMap, HashSet};

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson};

use crate::bulk::{BulkIngestReport, DEFAULT_BULK_CHUNK_SIZE};
use crate::store_json::{as_obj, req_field, write_field};

use super::agents::AgentsSourceConfig;
use super::distill::DEFAULT_MAX_BLOB_BYTES;
use super::nowledge::NowledgeSourceConfig;

pub(crate) fn rate_per_sec(count: u64, elapsed_ms: u64) -> f64 {
    if count == 0 {
        0.0
    } else {
        (count as f64) / ((elapsed_ms.max(1) as f64) / 1_000.0)
    }
}

#[derive(Clone, Debug)]
pub struct ImportConfig {
    pub nowledge: Option<NowledgeSourceConfig>,
    pub agents: Option<AgentsSourceConfig>,
    pub chunk_size: usize,
    pub max_blob_bytes: usize,
}

impl Default for ImportConfig {
    fn default() -> Self {
        Self::host_defaults()
    }
}

impl ImportConfig {
    #[must_use]
    pub fn host_defaults() -> Self {
        Self {
            nowledge: Some(NowledgeSourceConfig::host_defaults()),
            agents: Some(AgentsSourceConfig::host_defaults()),
            ..Self::empty()
        }
    }
    #[must_use]
    pub fn empty() -> Self {
        Self {
            nowledge: None,
            agents: None,
            chunk_size: DEFAULT_BULK_CHUNK_SIZE,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceImportStats {
    pub source_name: String,
    pub docs_processed: u64,
    pub sessions_processed: u64,
    pub atoms_inserted: u64,
    pub atoms_superseded: u64,
    pub atoms_deduped: u64,
    pub blobs_inserted: u64,
    pub blobs_deduped: u64,
    pub blob_bytes_ingested: u64,
    pub skipped_deduped: u64,
    pub skipped_excluded: u64,
    pub redact_hits: u64,
    pub nonfatal_errors: u64,
    pub elapsed_ms: u64,
}

impl SourceImportStats {
    #[must_use]
    pub fn new(source_name: impl Into<String>) -> Self {
        Self {
            source_name: source_name.into(),
            ..Self::default()
        }
    }
    pub fn absorb_bulk_report(&mut self, r: &BulkIngestReport) {
        self.atoms_inserted = self.atoms_inserted.saturating_add(r.atoms_inserted);
        self.atoms_superseded = self.atoms_superseded.saturating_add(r.atoms_superseded);
        self.atoms_deduped = self.atoms_deduped.saturating_add(r.atoms_deduped);
        self.blobs_inserted = self.blobs_inserted.saturating_add(r.blobs_inserted);
        self.blobs_deduped = self.blobs_deduped.saturating_add(r.blobs_deduped);
        self.blob_bytes_ingested = self
            .blob_bytes_ingested
            .saturating_add(r.blob_bytes_ingested);
        self.redact_hits = self.redact_hits.saturating_add(r.redact_hits_total);
    }
    #[must_use]
    pub fn atoms_per_sec(&self) -> f64 {
        rate_per_sec(
            self.atoms_inserted.saturating_add(self.atoms_deduped),
            self.elapsed_ms,
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub sources: Vec<SourceImportStats>,
    pub total_docs: u64,
    pub total_sessions: u64,
    pub total_atoms_inserted: u64,
    pub total_atoms_superseded: u64,
    pub total_atoms_deduped: u64,
    pub total_blobs_inserted: u64,
    pub total_blobs_deduped: u64,
    pub total_blob_bytes: u64,
    pub total_skipped_deduped: u64,
    pub total_skipped_excluded: u64,
    pub total_redact_hits: u64,
    pub total_nonfatal_errors: u64,
    pub elapsed_ms: u64,
}

impl ImportSummary {
    pub fn push_source(&mut self, st: SourceImportStats) {
        self.total_docs = self.total_docs.saturating_add(st.docs_processed);
        self.total_sessions = self.total_sessions.saturating_add(st.sessions_processed);
        self.total_atoms_inserted = self.total_atoms_inserted.saturating_add(st.atoms_inserted);
        self.total_atoms_superseded = self
            .total_atoms_superseded
            .saturating_add(st.atoms_superseded);
        self.total_atoms_deduped = self.total_atoms_deduped.saturating_add(st.atoms_deduped);
        self.total_blobs_inserted = self.total_blobs_inserted.saturating_add(st.blobs_inserted);
        self.total_blobs_deduped = self.total_blobs_deduped.saturating_add(st.blobs_deduped);
        self.total_blob_bytes = self.total_blob_bytes.saturating_add(st.blob_bytes_ingested);
        self.total_skipped_deduped = self
            .total_skipped_deduped
            .saturating_add(st.skipped_deduped);
        self.total_skipped_excluded = self
            .total_skipped_excluded
            .saturating_add(st.skipped_excluded);
        self.total_redact_hits = self.total_redact_hits.saturating_add(st.redact_hits);
        self.total_nonfatal_errors = self
            .total_nonfatal_errors
            .saturating_add(st.nonfatal_errors);
        self.sources.push(st);
    }
    #[must_use]
    pub fn atoms_per_sec(&self) -> f64 {
        rate_per_sec(
            self.total_atoms_inserted
                .saturating_add(self.total_atoms_deduped),
            self.elapsed_ms,
        )
    }
    #[must_use]
    pub fn docs_per_sec(&self) -> f64 {
        rate_per_sec(self.total_docs, self.elapsed_ms)
    }
    #[must_use]
    pub fn sessions_per_sec(&self) -> f64 {
        rate_per_sec(self.total_sessions, self.elapsed_ms)
    }
}

impl ToJson for SourceImportStats {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("source_name".into(), self.source_name.to_json());
        m.insert("docs_processed".into(), self.docs_processed.to_json());
        m.insert(
            "sessions_processed".into(),
            self.sessions_processed.to_json(),
        );
        m.insert("atoms_inserted".into(), self.atoms_inserted.to_json());
        m.insert("atoms_superseded".into(), self.atoms_superseded.to_json());
        m.insert("atoms_deduped".into(), self.atoms_deduped.to_json());
        m.insert("blobs_inserted".into(), self.blobs_inserted.to_json());
        m.insert("blobs_deduped".into(), self.blobs_deduped.to_json());
        m.insert(
            "blob_bytes_ingested".into(),
            self.blob_bytes_ingested.to_json(),
        );
        m.insert("skipped_deduped".into(), self.skipped_deduped.to_json());
        m.insert("skipped_excluded".into(), self.skipped_excluded.to_json());
        m.insert("redact_hits".into(), self.redact_hits.to_json());
        m.insert("nonfatal_errors".into(), self.nonfatal_errors.to_json());
        m.insert("elapsed_ms".into(), self.elapsed_ms.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "source_name", &self.source_name);
        write_field(out, &mut first, "docs_processed", &self.docs_processed);
        write_field(
            out,
            &mut first,
            "sessions_processed",
            &self.sessions_processed,
        );
        write_field(out, &mut first, "atoms_inserted", &self.atoms_inserted);
        write_field(out, &mut first, "atoms_superseded", &self.atoms_superseded);
        write_field(out, &mut first, "atoms_deduped", &self.atoms_deduped);
        write_field(out, &mut first, "blobs_inserted", &self.blobs_inserted);
        write_field(out, &mut first, "blobs_deduped", &self.blobs_deduped);
        write_field(
            out,
            &mut first,
            "blob_bytes_ingested",
            &self.blob_bytes_ingested,
        );
        write_field(out, &mut first, "skipped_deduped", &self.skipped_deduped);
        write_field(out, &mut first, "skipped_excluded", &self.skipped_excluded);
        write_field(out, &mut first, "redact_hits", &self.redact_hits);
        write_field(out, &mut first, "nonfatal_errors", &self.nonfatal_errors);
        write_field(out, &mut first, "elapsed_ms", &self.elapsed_ms);
        out.push('}');
    }
}

impl FromJson for SourceImportStats {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "SourceImportStats")?;
        Ok(Self {
            source_name: req_field(m, "source_name", "SourceImportStats")?,
            docs_processed: req_field(m, "docs_processed", "SourceImportStats")?,
            sessions_processed: req_field(m, "sessions_processed", "SourceImportStats")?,
            atoms_inserted: req_field(m, "atoms_inserted", "SourceImportStats")?,
            atoms_superseded: req_field(m, "atoms_superseded", "SourceImportStats")?,
            atoms_deduped: req_field(m, "atoms_deduped", "SourceImportStats")?,
            blobs_inserted: req_field(m, "blobs_inserted", "SourceImportStats")?,
            blobs_deduped: req_field(m, "blobs_deduped", "SourceImportStats")?,
            blob_bytes_ingested: req_field(m, "blob_bytes_ingested", "SourceImportStats")?,
            skipped_deduped: req_field(m, "skipped_deduped", "SourceImportStats")?,
            skipped_excluded: req_field(m, "skipped_excluded", "SourceImportStats")?,
            redact_hits: req_field(m, "redact_hits", "SourceImportStats")?,
            nonfatal_errors: req_field(m, "nonfatal_errors", "SourceImportStats")?,
            elapsed_ms: req_field(m, "elapsed_ms", "SourceImportStats")?,
        })
    }
}

impl ToJson for ImportSummary {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("sources".into(), self.sources.to_json());
        m.insert("total_docs".into(), self.total_docs.to_json());
        m.insert("total_sessions".into(), self.total_sessions.to_json());
        m.insert(
            "total_atoms_inserted".into(),
            self.total_atoms_inserted.to_json(),
        );
        m.insert(
            "total_atoms_superseded".into(),
            self.total_atoms_superseded.to_json(),
        );
        m.insert(
            "total_atoms_deduped".into(),
            self.total_atoms_deduped.to_json(),
        );
        m.insert(
            "total_blobs_inserted".into(),
            self.total_blobs_inserted.to_json(),
        );
        m.insert(
            "total_blobs_deduped".into(),
            self.total_blobs_deduped.to_json(),
        );
        m.insert("total_blob_bytes".into(), self.total_blob_bytes.to_json());
        m.insert(
            "total_skipped_deduped".into(),
            self.total_skipped_deduped.to_json(),
        );
        m.insert(
            "total_skipped_excluded".into(),
            self.total_skipped_excluded.to_json(),
        );
        m.insert("total_redact_hits".into(), self.total_redact_hits.to_json());
        m.insert(
            "total_nonfatal_errors".into(),
            self.total_nonfatal_errors.to_json(),
        );
        m.insert("elapsed_ms".into(), self.elapsed_ms.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "sources", &self.sources);
        write_field(out, &mut first, "total_docs", &self.total_docs);
        write_field(out, &mut first, "total_sessions", &self.total_sessions);
        write_field(
            out,
            &mut first,
            "total_atoms_inserted",
            &self.total_atoms_inserted,
        );
        write_field(
            out,
            &mut first,
            "total_atoms_superseded",
            &self.total_atoms_superseded,
        );
        write_field(
            out,
            &mut first,
            "total_atoms_deduped",
            &self.total_atoms_deduped,
        );
        write_field(
            out,
            &mut first,
            "total_blobs_inserted",
            &self.total_blobs_inserted,
        );
        write_field(
            out,
            &mut first,
            "total_blobs_deduped",
            &self.total_blobs_deduped,
        );
        write_field(out, &mut first, "total_blob_bytes", &self.total_blob_bytes);
        write_field(
            out,
            &mut first,
            "total_skipped_deduped",
            &self.total_skipped_deduped,
        );
        write_field(
            out,
            &mut first,
            "total_skipped_excluded",
            &self.total_skipped_excluded,
        );
        write_field(
            out,
            &mut first,
            "total_redact_hits",
            &self.total_redact_hits,
        );
        write_field(
            out,
            &mut first,
            "total_nonfatal_errors",
            &self.total_nonfatal_errors,
        );
        write_field(out, &mut first, "elapsed_ms", &self.elapsed_ms);
        out.push('}');
    }
}

impl FromJson for ImportSummary {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "ImportSummary")?;
        Ok(Self {
            sources: req_field(m, "sources", "ImportSummary")?,
            total_docs: req_field(m, "total_docs", "ImportSummary")?,
            total_sessions: req_field(m, "total_sessions", "ImportSummary")?,
            total_atoms_inserted: req_field(m, "total_atoms_inserted", "ImportSummary")?,
            total_atoms_superseded: req_field(m, "total_atoms_superseded", "ImportSummary")?,
            total_atoms_deduped: req_field(m, "total_atoms_deduped", "ImportSummary")?,
            total_blobs_inserted: req_field(m, "total_blobs_inserted", "ImportSummary")?,
            total_blobs_deduped: req_field(m, "total_blobs_deduped", "ImportSummary")?,
            total_blob_bytes: req_field(m, "total_blob_bytes", "ImportSummary")?,
            total_skipped_deduped: req_field(m, "total_skipped_deduped", "ImportSummary")?,
            total_skipped_excluded: req_field(m, "total_skipped_excluded", "ImportSummary")?,
            total_redact_hits: req_field(m, "total_redact_hits", "ImportSummary")?,
            total_nonfatal_errors: req_field(m, "total_nonfatal_errors", "ImportSummary")?,
            elapsed_ms: req_field(m, "elapsed_ms", "ImportSummary")?,
        })
    }
}

#[derive(Default)]
pub struct ImportDeduper {
    seen_doc_hashes: HashSet<[u8; 32]>,
    seen_session_keys: HashSet<String>,
}

impl ImportDeduper {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn mark_doc_content(&mut self, title: &str, content: &str) -> bool {
        let mut h = blake3::Hasher::new();
        h.update(b"norma:import_doc:v1\0")
            .update(title.trim().as_bytes())
            .update(b"\0")
            .update(content.trim().as_bytes());
        self.seen_doc_hashes.insert(*h.finalize().as_bytes())
    }
    pub fn mark_session(&mut self, raw_session_id: &str) -> bool {
        let key = canonical_session_key(raw_session_id);
        key.is_empty() || self.seen_session_keys.insert(key)
    }
}

#[must_use]
pub(crate) fn canonical_session_key(raw: &str) -> String {
    let t = raw.trim();
    for p in ["cx-", "pi-", "ag-", "alma-", "cc-", "import__codex__"] {
        if let Some(rest) = t.strip_prefix(p)
            && rest.len() >= 8
        {
            return rest.to_ascii_lowercase();
        }
    }
    t.to_ascii_lowercase()
}
