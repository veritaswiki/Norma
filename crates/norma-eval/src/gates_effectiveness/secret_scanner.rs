use std::fs::File;
use std::io::Read;
use std::path::Path;

use norma_store::NormaStore;
use norma_store::config::{
    NMG1_AUX_FILE, NMG1_BLOBS_FILE, NMG1_META_FILE, NMG1_SEGMENT_FILE, NMG1_WAL_FILE,
};
use regex::RegexSet;
use regex::bytes::{RegexSet as BytesRegexSet, RegexSetBuilder as BytesRegexSetBuilder};

pub(crate) struct HighPrecisionSecretScanner {
    set: RegexSet,
    bytes_set: BytesRegexSet,
    labels: Vec<&'static str>,
}

impl HighPrecisionSecretScanner {
    pub(crate) fn new() -> Result<Self, String> {
        let rules: &[(&'static str, &'static str)] = &[
            (
                "PEM_PRIVATE_KEY",
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?[A-Z0-9 ]*-----",
            ),
            (
                "AWS_ACCESS_KEY",
                r"(?-u:\b)(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}(?-u:\b)",
            ),
            (
                "ALIBABA_ACCESS_KEY",
                r"(?-u:\b)LTAI[0-9A-Za-z]{16,24}(?-u:\b)",
            ),
            (
                "TENCENT_SECRET_ID",
                r"(?-u:\b)AKID[0-9A-Za-z]{28,40}(?-u:\b)",
            ),
            ("GCP_API_KEY", r"(?-u:\b)AIza[0-9A-Za-z_-]{35}"),
            (
                "GITHUB_TOKEN",
                r"(?-u:\b)(?:gh[pousr]_[A-Za-z0-9_]{36,}|github_pat_[A-Za-z0-9_]{22,})",
            ),
            (
                "GITLAB_TOKEN",
                r"(?-u:\b)gl(?:pat|oas|rt|dt)-[A-Za-z0-9_-]{20,}",
            ),
            (
                "OPENAI_ANTHROPIC_KEY",
                r"(?-u:\b)sk-(?:proj-|ant-|svcacct-|admin-)[A-Za-z0-9_-]{20,}",
            ),
            (
                "SLACK_TOKEN",
                r"(?-u:\b)(?:xox[baprs]-[0-9A-Za-z-]{14,}|xapp-\d-[A-Za-z0-9-]{16,})",
            ),
            (
                "STRIPE_KEY",
                r"(?-u:\b)(?:[srp]k_(?:live|test)|whsec)_[0-9A-Za-z]{20,}(?-u:\b)",
            ),
            ("HUGGINGFACE_TOKEN", r"(?-u:\b)hf_[A-Za-z0-9]{20,}(?-u:\b)"),
            ("GROQ_API_KEY", r"(?-u:\b)gsk_[A-Za-z0-9]{20,}(?-u:\b)"),
            ("XAI_API_KEY", r"(?-u:\b)xai-[A-Za-z0-9_-]{20,}"),
            ("NPM_TOKEN", r"(?-u:\b)npm_[A-Za-z0-9]{30,}(?-u:\b)"),
            ("PYPI_TOKEN", r"(?-u:\b)pypi-[A-Za-z0-9_-]{20,}"),
            (
                "JWT",
                r"(?-u:\b)eyJ[A-Za-z0-9_-]{12,}\.eyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}",
            ),
            (
                "AUTH_HEADER",
                r"(?i)(?-u:\b)Authorization:\s*(?:Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{16,}",
            ),
            (
                "CREDENTIAL_URI",
                r"(?i)(?-u:\b)(?:postgres|postgresql|mysql|redis|mongodb(?:\+srv)?|amqps?|socks5h?)://[^:\s/@]{2,32}:[^@\s/\[REDACTED]{8,}@",
            ),
        ];
        let patterns: Vec<&str> = rules.iter().map(|r| r.1).collect();
        let labels: Vec<&'static str> = rules.iter().map(|r| r.0).collect();
        let set = RegexSet::new(&patterns).map_err(|e| format!("compile secret scanner: {e}"))?;
        let bytes_set = BytesRegexSetBuilder::new(&patterns)
            .unicode(false)
            .build()
            .map_err(|e| format!("compile raw-byte secret scanner: {e}"))?;
        Ok(Self {
            set,
            bytes_set,
            labels,
        })
    }

    pub(crate) fn scan_text(&self, text: &str) -> Vec<&'static str> {
        if text.is_empty() {
            return Vec::new();
        }
        self.set
            .matches(text)
            .into_iter()
            .filter_map(|i| self.labels.get(i).copied())
            .collect()
    }

    pub(crate) fn scan_bytes(&self, bytes: &[u8]) -> Vec<&'static str> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.bytes_set
            .matches(bytes)
            .into_iter()
            .filter_map(|i| self.labels.get(i).copied())
            .collect()
    }
}

pub(crate) struct SurfaceScanReport {
    pub atoms_rows: usize,
    pub events_rows: usize,
    pub fts_rows: usize,
    pub blobs_rows: usize,
    pub raw_files_bytes: u64,
    pub leak_count: usize,
    pub leak_findings: Vec<String>,
}

pub(crate) fn scan_all_db_surfaces(
    db_path: &Path,
    scanner: &HighPrecisionSecretScanner,
    canaries: &[(&'static str, String)],
) -> Result<SurfaceScanReport, String> {
    let data_dir = if db_path.is_dir() {
        db_path
    } else {
        db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    };
    let store = NormaStore::open_readonly_dir(data_dir)
        .map_err(|e| format!("open readonly NMG1 store '{}': {e}", data_dir.display()))?;

    let active_canaries: Vec<(&'static str, String)> = canaries
        .iter()
        .filter(|(_, c)| !c.is_empty())
        .cloned()
        .collect();
    let canary_set: Option<BytesRegexSet> = if active_canaries.is_empty() {
        None
    } else {
        let escaped: Vec<String> = active_canaries
            .iter()
            .map(|(_, c)| regex::escape(c))
            .collect();
        Some(
            BytesRegexSetBuilder::new(&escaped)
                .unicode(false)
                .build()
                .map_err(|e| format!("compile canary BytesRegexSet: {e}"))?,
        )
    };

    let mut report = SurfaceScanReport {
        atoms_rows: 0,
        events_rows: 0,
        fts_rows: 0,
        blobs_rows: 0,
        raw_files_bytes: 0,
        leak_count: 0,
        leak_findings: Vec::new(),
    };

    const BATCH_BYTES: usize = 64 * 1024;
    const RAW_CHUNK_BYTES: usize = 4 * 1024 * 1024;
    const RAW_OVERLAP_BYTES: usize = 4 * 1024;

    let scan_slice_bytes = |report: &mut SurfaceScanReport, surface: &str, bytes: &[u8]| {
        if bytes.is_empty() {
            return;
        }
        for rule in scanner.scan_bytes(bytes) {
            report.leak_count += 1;
            if report.leak_findings.len() < 16 {
                report
                    .leak_findings
                    .push(format!("{surface}:pattern:{rule}"));
            }
        }
        if let Some(ref cset) = canary_set {
            for idx in cset.matches(bytes) {
                report.leak_count += 1;
                if report.leak_findings.len() < 16
                    && let Some((cat, _)) = active_canaries.get(idx)
                {
                    report.leak_findings.push(format!("{surface}:canary:{cat}"));
                }
            }
        }
    };

    let scan_large_slice_bytes = |report: &mut SurfaceScanReport, surface: &str, bytes: &[u8]| {
        if bytes.len() <= RAW_CHUNK_BYTES {
            scan_slice_bytes(report, surface, bytes);
            return;
        }
        let mut offset = 0usize;
        while offset < bytes.len() {
            let end = (offset + RAW_CHUNK_BYTES).min(bytes.len());
            if let Some(chunk) = bytes.get(offset..end) {
                scan_slice_bytes(report, surface, chunk);
            }
            if end == bytes.len() {
                break;
            }
            offset = end.saturating_sub(RAW_OVERLAP_BYTES);
        }
    };

    let mut batch: Vec<u8> = Vec::with_capacity(BATCH_BYTES + 4096);
    let push_col_bytes =
        |report: &mut SurfaceScanReport, batch: &mut Vec<u8>, surface: &str, slice: &[u8]| {
            if slice.is_empty() {
                return;
            }
            if slice.len() >= BATCH_BYTES {
                if !batch.is_empty() {
                    scan_slice_bytes(report, surface, batch);
                    batch.clear();
                }
                scan_large_slice_bytes(report, surface, slice);
                return;
            }
            if batch.len() + slice.len() + 1 > BATCH_BYTES {
                scan_slice_bytes(report, surface, batch);
                batch.clear();
            }
            batch.extend_from_slice(slice);
            batch.push(b'\n');
        };

    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces for surface scan: {e}"))?;

    for sp in &spaces {
        let atoms = store
            .list_all_atoms_in_space(&sp.space_id)
            .map_err(|e| format!("list atoms for surface scan: {e}"))?;
        for atom in &atoms {
            report.atoms_rows += 1;
            let json = norma_core::json::to_json_vec(atom);
            push_col_bytes(&mut report, &mut batch, "atoms", &json);
        }
    }
    scan_slice_bytes(&mut report, "atoms", &batch);
    batch.clear();

    let mut cursor = 0u64;
    loop {
        let evs = store
            .events_after(cursor, 2_000)
            .map_err(|e| format!("list events for surface scan: {e}"))?;
        if evs.is_empty() {
            break;
        }
        let last_seq = evs.last().map_or(cursor, |e| e.seq);
        let len = evs.len();
        for ev in &evs {
            report.events_rows += 1;
            let json = norma_core::json::to_json_vec(ev);
            push_col_bytes(&mut report, &mut batch, "events", &json);
        }
        if len < 2_000 || last_seq <= cursor {
            break;
        }
        cursor = last_seq;
    }
    scan_slice_bytes(&mut report, "events", &batch);
    batch.clear();

    let blob_ids = store.list_blob_ids();
    for bid in &blob_ids {
        report.blobs_rows += 1;
        if let Ok(sl) = store.get_blob_slice(bid, 0, 1024 * 1024) {
            push_col_bytes(&mut report, &mut batch, "blobs.data", &sl.data);
        }
    }
    scan_slice_bytes(&mut report, "blobs.data", &batch);
    drop(batch);
    drop(store);

    let raw_files = [
        ("raw_seg", data_dir.join(NMG1_SEGMENT_FILE)),
        ("raw_wal", data_dir.join(NMG1_WAL_FILE)),
        ("raw_blobs", data_dir.join(NMG1_BLOBS_FILE)),
        ("raw_meta", data_dir.join(NMG1_META_FILE)),
        ("raw_aux", data_dir.join(NMG1_AUX_FILE)),
    ];
    let mut buf = vec![0u8; RAW_OVERLAP_BYTES + RAW_CHUNK_BYTES];
    for (label, path) in raw_files {
        if !path.is_file() {
            continue;
        }
        let mut file = File::open(&path)
            .map_err(|e| format!("open raw file '{}' for scan: {e}", path.display()))?;
        let mut carry_len: usize = 0;
        while let Some(dst) = buf.get_mut(carry_len..carry_len + RAW_CHUNK_BYTES) {
            let n = file
                .read(dst)
                .map_err(|e| format!("read raw file '{}': {e}", path.display()))?;
            if n == 0 {
                break;
            }
            report.raw_files_bytes += n as u64;
            let total = carry_len + n;
            if let Some(window) = buf.get(..total) {
                scan_slice_bytes(&mut report, label, window);
            }
            let next_carry = total.min(RAW_OVERLAP_BYTES);
            buf.copy_within(total - next_carry..total, 0);
            carry_len = next_carry;
        }
    }

    Ok(report)
}
