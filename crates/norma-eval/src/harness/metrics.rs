use std::collections::BTreeMap;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson};

#[derive(Clone, Debug)]
pub struct LatencySummary {
    pub count: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub mean_ms: f64,
}

impl ToJson for LatencySummary {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("count".into(), self.count.to_json());
        m.insert("p50_ms".into(), self.p50_ms.to_json());
        m.insert("p95_ms".into(), self.p95_ms.to_json());
        m.insert("p99_ms".into(), self.p99_ms.to_json());
        m.insert("max_ms".into(), self.max_ms.to_json());
        m.insert("mean_ms".into(), self.mean_ms.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for LatencySummary {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = v
            .as_object()
            .ok_or_else(|| JsonError::new("expected object for LatencySummary"))?;
        let req_usize = |k: &str| {
            m.get(k)
                .ok_or_else(|| JsonError::new(format!("missing field '{k}'")))
                .and_then(usize::from_json)
        };
        let req_f64 = |k: &str| {
            m.get(k)
                .ok_or_else(|| JsonError::new(format!("missing field '{k}'")))
                .and_then(f64::from_json)
        };
        Ok(Self {
            count: req_usize("count")?,
            p50_ms: req_f64("p50_ms")?,
            p95_ms: req_f64("p95_ms")?,
            p99_ms: req_f64("p99_ms")?,
            max_ms: req_f64("max_ms")?,
            mean_ms: req_f64("mean_ms")?,
        })
    }
}

#[must_use]
pub fn compute_latency_summary(samples_us: &mut [u64]) -> LatencySummary {
    if samples_us.is_empty() {
        return LatencySummary {
            count: 0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
            mean_ms: 0.0,
        };
    }
    samples_us.sort_unstable();
    let count = samples_us.len();
    let sum_us: u128 = samples_us.iter().map(|&v| u128::from(v)).sum();
    let mean_ms = (sum_us as f64 / count as f64) / 1_000.0;
    let max_ms = samples_us.last().copied().unwrap_or(0) as f64 / 1_000.0;
    LatencySummary {
        count,
        p50_ms: percentile_us(samples_us, 50) as f64 / 1_000.0,
        p95_ms: percentile_us(samples_us, 95) as f64 / 1_000.0,
        p99_ms: percentile_us(samples_us, 99) as f64 / 1_000.0,
        max_ms,
        mean_ms,
    }
}

fn percentile_us(sorted: &[u64], pct: usize) -> u64 {
    let idx = sorted
        .len()
        .saturating_mul(pct)
        .saturating_add(99)
        .saturating_div(100)
        .saturating_sub(1)
        .min(sorted.len().saturating_sub(1));
    sorted.get(idx).copied().unwrap_or(0)
}

#[must_use]
pub fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn verify_norm1_framing(full_text: &str) -> Result<(), String> {
    if std::str::from_utf8(full_text.as_bytes()).is_err() {
        return Err("full_text is not valid UTF-8".to_string());
    }
    let Some(first_line) = full_text.lines().next() else {
        return Err("full_text is empty".to_string());
    };
    if !first_line.starts_with("=== NORM/1 prefix_hash=b3:") || !first_line.ends_with(" ===") {
        return Err(format!("malformed NORM/1 header line: {first_line}"));
    }
    if !first_line.contains(" epoch=")
        || !first_line.contains(" cut_seq=")
        || !first_line.contains(" tok=")
    {
        return Err(format!(
            "NORM/1 header missing metadata fields: {first_line}"
        ));
    }
    if !full_text.contains("[SCOPED_DELTA]") || !full_text.contains("[/SCOPED_DELTA]") {
        return Err("missing [SCOPED_DELTA] / [/SCOPED_DELTA] markers".to_string());
    }
    let has_prefix_open = full_text.contains("[FROZEN_PREFIX]");
    let has_prefix_close = full_text.contains("[/FROZEN_PREFIX]");
    if has_prefix_open != has_prefix_close {
        return Err("unbalanced [FROZEN_PREFIX] framing tags".to_string());
    }
    let has_handles_open = full_text.contains("[LAZY_HANDLES]");
    let has_handles_close = full_text.contains("[/LAZY_HANDLES]");
    if has_handles_open != has_handles_close {
        return Err("unbalanced [LAZY_HANDLES] framing tags".to_string());
    }
    Ok(())
}
