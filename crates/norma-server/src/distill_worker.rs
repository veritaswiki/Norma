use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use norma_core::distill_contract::{
    build_openai_consolidator_payload, frozen_consolidator_prefix_blake3, is_preference_draft,
    is_single_valued_canonical_slot, normalize_preference_draft,
};
use norma_core::{
    ArbitrationSource, Cardinality, DEFAULT_DECISION_MODEL,
    DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI, DistillCandidateInput, DistilledAtomDraft,
    NoiseGateDecision, SlotArbitrationOutcome, SlotCollisionCase,
    build_decision_arbitration_payload, build_openai_distill_payload,
    deterministic_slot_arbitration_fallback, evaluate_noise_gate, frozen_distill_prefix_blake3,
    normalize_value_iso_dates, parse_decision_arbitration_response, parse_openai_distill_response,
    validate_distill_model,
};
use norma_store::NormaStore;
use norma_store::importers::distill::extract_deterministic_consolidations;

use crate::distill_http::{
    DistillHttpError, HttpRetryPolicy, parse_http_endpoint, post_json_with_retry,
};

#[path = "distill_store_bridge.rs"]
mod bridge;

pub use bridge::{
    DistillEventPage, EventCursorSource, StoreEventCursor, consolidate_space_events_deterministic,
    consolidate_store_events_deterministic, parse_sync_delta_page,
};
use bridge::{
    ExistingSlotCollision, build_derived_assert_request, extract_candidates_from_events,
    find_slot_collision_sync, mount_long_document_to_doctree, resolve_draft_source,
};

pub const ENV_NORMA_CONSOLIDATOR_MODE: &str = "NORMA_CONSOLIDATOR_MODE";
pub const ENV_NORMA_ZERO_LLM_STRICT: &str = "NORMA_ZERO_LLM_STRICT";
pub const ENV_NORMA_DISTILL_URL: &str = "NORMA_DISTILL_URL";
pub const ENV_NORMA_DISTILL_MODEL: &str = "NORMA_DISTILL_MODEL";
pub const ENV_NORMA_DISTILL_BEARER: &str = "NORMA_DISTILL_BEARER";
pub const ENV_NORMA_DECISION_URL: &str = "NORMA_DECISION_URL";
pub const ENV_NORMA_DECISION_MODEL: &str = "NORMA_DECISION_MODEL";
pub const ENV_NORMA_DECISION_BEARER: &str = "NORMA_DECISION_BEARER";
pub const ENV_NORMA_DISTILL_POLL_MS: &str = "NORMA_DISTILL_POLL_MS";
pub const ENV_NORMA_DISTILL_BATCH_SIZE: &str = "NORMA_DISTILL_BATCH_SIZE";
pub const ENV_NORMA_DISTILL_TIMEOUT_MS: &str = "NORMA_DISTILL_TIMEOUT_MS";
pub const ENV_NORMA_DECISION_TIMEOUT_MS: &str = "NORMA_DECISION_TIMEOUT_MS";
pub const ENV_NORMA_DISTILL_MAX_RETRIES: &str = "NORMA_DISTILL_MAX_RETRIES";
pub const ENV_NORMA_DISTILL_MIN_CONFIDENCE_MILLI: &str = "NORMA_DISTILL_MIN_CONFIDENCE_MILLI";

const DEFAULT_DISTILL_MODEL: &str = "deepseek-v4.1-flash";
const DEFAULT_POLL_MS: u64 = 1_500;
const DEFAULT_BATCH_SIZE: usize = 16;
const DEFAULT_MAX_TOKENS: u32 = 1_024;
const DEFAULT_DISTILL_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_DECISION_TIMEOUT_MS: u64 = 3_000;
const DEFAULT_MAX_RETRIES: u8 = 2;
const DEFAULT_RETRY_BASE_MS: u64 = 50;
const DEFAULT_MIN_CONFIDENCE_MILLI: u16 = 600;
const DEFAULT_ACTIVE_CONFIDENCE_MILLI: u16 = 750;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConsolidatorMode {
    #[default]
    Off,
    Deterministic,
    HybridLlm,
}

#[must_use]
pub fn zero_llm_strict_from_env() -> bool {
    std::env::var(ENV_NORMA_ZERO_LLM_STRICT).map_or(true, |v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

impl ConsolidatorMode {
    #[must_use]
    pub fn from_env() -> Self {
        let strict = zero_llm_strict_from_env();
        match env_non_empty(ENV_NORMA_CONSOLIDATOR_MODE).as_deref() {
            Some(m)
                if m.eq_ignore_ascii_case("off") || m == "0" || m.eq_ignore_ascii_case("false") =>
            {
                Self::Off
            }
            Some(m)
                if m.eq_ignore_ascii_case("deterministic") || m.eq_ignore_ascii_case("local") =>
            {
                Self::Deterministic
            }
            _ if !strict && env_non_empty(ENV_NORMA_DISTILL_URL).is_some() => Self::HybridLlm,
            _ => Self::Off,
        }
    }
}

#[derive(Clone)]
pub struct DistillWorkerConfig {
    pub mode: ConsolidatorMode,
    pub distill_url: String,
    pub distill_model: String,
    pub distill_bearer: Option<String>,
    pub decision_url: Option<String>,
    pub decision_model: String,
    pub decision_bearer: Option<String>,
    pub poll_interval: Duration,
    pub batch_size: usize,
    pub max_tokens: u32,
    pub distill_timeout: Duration,
    pub decision_timeout: Duration,
    pub max_retries: u8,
    pub retry_base_delay: Duration,
    pub min_confidence_milli: u16,
    pub active_confidence_milli: u16,
    pub decision_supersede_threshold_milli: u16,
    pub use_v2_prompt: bool,
    pub normalize_consolidator_drafts: bool,
    pub fold_long_documents: bool,
}

impl fmt::Debug for DistillWorkerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistillWorkerConfig")
            .field("distill_url", &self.distill_url)
            .field("distill_model", &self.distill_model)
            .field(
                "distill_bearer",
                &self.distill_bearer.as_ref().map(|_| "[REDACTED]"),
            )
            .field("decision_url", &self.decision_url)
            .field("decision_model", &self.decision_model)
            .field(
                "decision_bearer",
                &self.decision_bearer.as_ref().map(|_| "[REDACTED]"),
            )
            .field("poll_interval", &self.poll_interval)
            .field("batch_size", &self.batch_size)
            .field("max_tokens", &self.max_tokens)
            .field("distill_timeout", &self.distill_timeout)
            .field("decision_timeout", &self.decision_timeout)
            .field("max_retries", &self.max_retries)
            .field("min_confidence_milli", &self.min_confidence_milli)
            .field("active_confidence_milli", &self.active_confidence_milli)
            .field(
                "decision_supersede_threshold_milli",
                &self.decision_supersede_threshold_milli,
            )
            .finish()
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn env_u64(key: &str, default: u64, min: u64, max: u64) -> u64 {
    env_non_empty(key)
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(default, |n| n.clamp(min, max))
}

impl DistillWorkerConfig {
    #[must_use]
    pub fn new(distill_url: impl Into<String>, distill_model: impl Into<String>) -> Self {
        Self {
            mode: ConsolidatorMode::HybridLlm,
            distill_url: distill_url.into(),
            distill_model: distill_model.into(),
            distill_bearer: None,
            decision_url: None,
            decision_model: DEFAULT_DECISION_MODEL.to_string(),
            decision_bearer: None,
            poll_interval: Duration::from_millis(DEFAULT_POLL_MS),
            batch_size: DEFAULT_BATCH_SIZE,
            max_tokens: DEFAULT_MAX_TOKENS,
            distill_timeout: Duration::from_millis(DEFAULT_DISTILL_TIMEOUT_MS),
            decision_timeout: Duration::from_millis(DEFAULT_DECISION_TIMEOUT_MS),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_delay: Duration::from_millis(DEFAULT_RETRY_BASE_MS),
            min_confidence_milli: DEFAULT_MIN_CONFIDENCE_MILLI,
            active_confidence_milli: DEFAULT_ACTIVE_CONFIDENCE_MILLI,
            decision_supersede_threshold_milli: DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI,
            use_v2_prompt: false,
            normalize_consolidator_drafts: false,
            fold_long_documents: false,
        }
    }

    #[must_use]
    pub fn deterministic() -> Self {
        let mut cfg = Self::new(String::new(), DEFAULT_DISTILL_MODEL);
        cfg.mode = ConsolidatorMode::Deterministic;
        cfg.normalize_consolidator_drafts = true;
        cfg.fold_long_documents = true;
        cfg
    }

    #[must_use]
    pub fn hybrid_consolidator(
        distill_url: impl Into<String>,
        distill_model: impl Into<String>,
    ) -> Self {
        let mut cfg = Self::new(distill_url, distill_model);
        cfg.use_v2_prompt = true;
        cfg.normalize_consolidator_drafts = true;
        cfg.fold_long_documents = true;
        cfg
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.mode == ConsolidatorMode::Off {
            return Ok(());
        }
        if self.mode == ConsolidatorMode::HybridLlm {
            parse_http_endpoint(&self.distill_url).map_err(|e| e.to_string())?;
            validate_distill_model(&self.distill_model).map_err(|e| e.to_string())?;
        }
        if let Some(ref url) = self.decision_url {
            parse_http_endpoint(url).map_err(|e| e.to_string())?;
            validate_distill_model(&self.decision_model).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    #[must_use]
    pub fn from_env() -> Option<Self> {
        let strict = zero_llm_strict_from_env();
        let mode = ConsolidatorMode::from_env();
        let mut cfg = match mode {
            ConsolidatorMode::Off => return None,
            ConsolidatorMode::Deterministic => Self::deterministic(),
            ConsolidatorMode::HybridLlm => {
                let distill_url = env_non_empty(ENV_NORMA_DISTILL_URL)?;
                let distill_model = env_non_empty(ENV_NORMA_DISTILL_MODEL)
                    .unwrap_or_else(|| DEFAULT_DISTILL_MODEL.into());
                let is_hyb = env_non_empty(ENV_NORMA_CONSOLIDATOR_MODE).is_some_and(|m| {
                    m.eq_ignore_ascii_case("hybrid") || m.eq_ignore_ascii_case("consolidator")
                });
                if is_hyb {
                    Self::hybrid_consolidator(distill_url, distill_model)
                } else {
                    Self::new(distill_url, distill_model)
                }
            }
        };
        if !strict {
            cfg.distill_bearer = env_non_empty(ENV_NORMA_DISTILL_BEARER);
            cfg.decision_url = env_non_empty(ENV_NORMA_DECISION_URL);
            if let Some(dm) = env_non_empty(ENV_NORMA_DECISION_MODEL) {
                cfg.decision_model = dm;
            }
            cfg.decision_bearer = env_non_empty(ENV_NORMA_DECISION_BEARER);
        }
        let to_ms = |k, def, lo, hi| Duration::from_millis(env_u64(k, def, lo, hi));
        cfg.poll_interval = to_ms(ENV_NORMA_DISTILL_POLL_MS, DEFAULT_POLL_MS, 100, 60_000);
        cfg.batch_size =
            usize::try_from(env_u64(ENV_NORMA_DISTILL_BATCH_SIZE, 16, 1, 64)).unwrap_or(16);
        cfg.distill_timeout = to_ms(
            ENV_NORMA_DISTILL_TIMEOUT_MS,
            DEFAULT_DISTILL_TIMEOUT_MS,
            200,
            120_000,
        );
        cfg.decision_timeout = to_ms(
            ENV_NORMA_DECISION_TIMEOUT_MS,
            DEFAULT_DECISION_TIMEOUT_MS,
            200,
            30_000,
        );
        cfg.max_retries =
            u8::try_from(env_u64(ENV_NORMA_DISTILL_MAX_RETRIES, 2, 0, 3)).unwrap_or(2);
        cfg.min_confidence_milli = u16::try_from(env_u64(
            ENV_NORMA_DISTILL_MIN_CONFIDENCE_MILLI,
            600,
            0,
            1_000,
        ))
        .unwrap_or(600);
        if let Err(err) = cfg.validate() {
            eprintln!("WARN distill_worker disabled due to invalid env config: {err}");
            return None;
        }
        Some(cfg)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DistillTickReport {
    pub start_seq: u64,
    pub end_seq: u64,
    pub scanned_events: usize,
    pub skipped_noise: usize,
    pub compiled_candidates: usize,
    pub distill_calls: usize,
    pub distill_http_status: Option<u16>,
    pub prefix_blake3: Option<String>,
    pub written_atoms: usize,
    pub superseded_atoms: usize,
    pub skipped_low_confidence: usize,
    pub skipped_duplicate: usize,
    pub arbitration_calls: usize,
    pub arbitration_fallbacks: usize,
    pub folded_narrative_nodes: usize,
    pub preference_atoms: usize,
    pub errors: usize,
}

pub struct DistillWorker {
    store: Arc<NormaStore>,
    cursor_source: Arc<dyn EventCursorSource>,
    config: DistillWorkerConfig,
    cursor_seq: AtomicU64,
}

impl DistillWorker {
    #[must_use]
    pub fn new(store: Arc<NormaStore>, config: DistillWorkerConfig) -> Self {
        let cursor_source: Arc<dyn EventCursorSource> =
            Arc::new(StoreEventCursor::new(Arc::clone(&store)));
        Self::with_cursor_source(store, cursor_source, config)
    }

    #[must_use]
    pub fn with_cursor_source(
        store: Arc<NormaStore>,
        cursor_source: Arc<dyn EventCursorSource>,
        config: DistillWorkerConfig,
    ) -> Self {
        Self {
            store,
            cursor_source,
            config,
            cursor_seq: AtomicU64::new(0),
        }
    }

    #[must_use]
    pub fn cursor_seq(&self) -> u64 {
        self.cursor_seq.load(Ordering::Acquire)
    }

    pub fn set_cursor_seq(&self, seq: u64) {
        self.cursor_seq.store(seq, Ordering::Release);
    }

    pub fn run_once(&self) -> DistillTickReport {
        let since_seq = self.cursor_seq();
        let mut report = DistillTickReport {
            start_seq: since_seq,
            end_seq: since_seq,
            ..DistillTickReport::default()
        };
        if self.config.mode == ConsolidatorMode::Off {
            return report;
        }

        let page = match self
            .cursor_source
            .fetch_after(since_seq, self.config.batch_size)
        {
            Ok(p) => p,
            Err(err) => {
                eprintln!(
                    "WARN distill_worker cursor fetch failed since_seq={since_seq} error={err}"
                );
                report.errors += 1;
                return report;
            }
        };

        if page.events.is_empty() {
            return report;
        }
        report.scanned_events = page.events.len();
        let max_event_seq = page
            .events
            .iter()
            .map(|ev| ev.seq)
            .max()
            .unwrap_or(since_seq);

        let extracted = extract_candidates_from_events(&self.store, &page.events);

        let mut accepted: Vec<(u8, DistillCandidateInput)> = Vec::new();
        for cand in extracted {
            if self.config.fold_long_documents
                && let Ok(n) = mount_long_document_to_doctree(&self.store, &cand, page.head_seq)
            {
                report.folded_narrative_nodes = report.folded_narrative_nodes.saturating_add(n);
            }
            match evaluate_noise_gate(&cand) {
                NoiseGateDecision::Skip { .. } => {
                    report.skipped_noise += 1;
                }
                NoiseGateDecision::Compile { priority, .. } => {
                    accepted.push((priority, cand));
                }
            }
        }

        if accepted.is_empty() {
            self.set_cursor_seq(max_event_seq);
            report.end_seq = max_event_seq;
            return report;
        }

        accepted.sort_by(|(pa, a), (pb, b)| pb.cmp(pa).then_with(|| a.event_seq.cmp(&b.event_seq)));
        let batch: Vec<DistillCandidateInput> = accepted.into_iter().map(|(_, c)| c).collect();
        report.compiled_candidates = batch.len();

        let drafts: Vec<DistilledAtomDraft> = match self.config.mode {
            ConsolidatorMode::Off => Vec::new(),
            ConsolidatorMode::Deterministic => batch
                .iter()
                .flat_map(extract_deterministic_consolidations)
                .collect(),
            ConsolidatorMode::HybridLlm => {
                let payload = if self.config.use_v2_prompt {
                    report.prefix_blake3 = Some(frozen_consolidator_prefix_blake3());
                    build_openai_consolidator_payload(
                        &self.config.distill_model,
                        &batch,
                        self.config.max_tokens,
                    )
                } else {
                    report.prefix_blake3 = Some(frozen_distill_prefix_blake3());
                    build_openai_distill_payload(
                        &self.config.distill_model,
                        &batch,
                        self.config.max_tokens,
                    )
                };
                report.distill_calls += 1;
                let retry_policy = HttpRetryPolicy {
                    timeout: self.config.distill_timeout,
                    max_retries: self.config.max_retries,
                    retry_base_delay: self.config.retry_base_delay,
                };
                let resp = match post_json_with_retry(
                    "distill_compile",
                    &self.config.distill_url,
                    &payload,
                    self.config.distill_bearer.as_deref(),
                    retry_policy,
                ) {
                    Ok(r) => r,
                    Err(err) => {
                        eprintln!("WARN distill_worker compile call failed error={err}");
                        report.errors += 1;
                        return report;
                    }
                };
                report.distill_http_status = Some(resp.status);
                if !(200..300).contains(&resp.status) {
                    report.errors += 1;
                    return report;
                }
                let fallback_anchor = batch
                    .first()
                    .map(|c| c.anchor_iso_date.as_str())
                    .unwrap_or("1970-01-01");
                match parse_openai_distill_response(&resp.body, fallback_anchor) {
                    Ok(d) => d,
                    Err(err) => {
                        eprintln!("WARN distill_worker response parse failed error={err}");
                        report.errors += 1;
                        return report;
                    }
                }
            }
        };

        let by_seq: BTreeMap<u64, &DistillCandidateInput> =
            batch.iter().map(|c| (c.event_seq, c)).collect();
        let by_blob: BTreeMap<&str, &DistillCandidateInput> = batch
            .iter()
            .filter_map(|c| c.blob_id.as_deref().map(|b| (b, c)))
            .collect();

        for mut draft in drafts {
            if draft.confidence_milli < self.config.min_confidence_milli {
                report.skipped_low_confidence += 1;
                continue;
            }
            let Some(source) = resolve_draft_source(&draft, &batch, &by_seq, &by_blob) else {
                report.errors += 1;
                continue;
            };
            draft.value = normalize_value_iso_dates(&draft.value, &source.anchor_iso_date);
            if self.config.normalize_consolidator_drafts {
                normalize_preference_draft(&mut draft);
            }

            let collision =
                self.find_active_collision(&source.space_id, &draft.subject, &draft.slot);

            if let Some(ref existing) = collision
                && existing
                    .value_text
                    .trim()
                    .eq_ignore_ascii_case(draft.value.trim())
            {
                report.skipped_duplicate += 1;
                continue;
            }

            let (resolved_cardinality, supersede_target) = if let Some(ref existing) = collision {
                let case = SlotCollisionCase {
                    space_id: source.space_id.clone(),
                    subject: draft.subject.clone(),
                    slot: draft.slot.clone(),
                    existing_atom_id: existing.atom.atom_id.clone(),
                    existing_value: existing.value_text.clone(),
                    existing_cardinality: existing.cardinality,
                    candidate_value: draft.value.clone(),
                    candidate_cardinality: draft.cardinality,
                    candidate_confidence_milli: draft.confidence_milli,
                };
                report.arbitration_calls += 1;
                let mut outcome = self.arbitrate_slot_collision(&case);
                if matches!(
                    outcome.source,
                    ArbitrationSource::DeterministicFallback { .. }
                ) {
                    report.arbitration_fallbacks += 1;
                    if self.config.mode == ConsolidatorMode::Deterministic
                        && !outcome.supersede_existing
                        && draft.cardinality == Cardinality::Single
                        && is_single_valued_canonical_slot(&draft.slot)
                        && draft.confidence_milli >= 800
                    {
                        outcome.resolved_cardinality = Cardinality::Single;
                        outcome.supersede_existing = true;
                    }
                }
                let target = if outcome.supersede_existing
                    && outcome.resolved_cardinality == Cardinality::Single
                {
                    Some(existing.atom.clone())
                } else {
                    None
                };
                (outcome.resolved_cardinality, target)
            } else {
                (draft.cardinality, None)
            };

            let req = build_derived_assert_request(
                source,
                &draft,
                resolved_cardinality,
                supersede_target.as_ref(),
                page.head_seq,
                self.config.active_confidence_milli,
            );
            match self.store.assert_atom(req) {
                Ok(assert_resp) => {
                    report.written_atoms += 1;
                    if is_preference_draft(&draft.subject, &draft.slot, &draft.value) {
                        report.preference_atoms += 1;
                    }
                    if !assert_resp.superseded_ids.is_empty() {
                        report.superseded_atoms += assert_resp.superseded_ids.len();
                    }
                }
                Err(err) => {
                    eprintln!(
                        "WARN distill_worker write-back assert_atom failed space_id={} subject={} slot={} error={err}",
                        source.space_id, draft.subject, draft.slot
                    );
                    report.errors += 1;
                }
            }
        }

        self.set_cursor_seq(max_event_seq);
        report.end_seq = max_event_seq;
        report
    }

    fn find_active_collision(
        &self,
        space_id: &str,
        subject: &str,
        slot: &str,
    ) -> Option<ExistingSlotCollision> {
        find_slot_collision_sync(&self.store, space_id, subject, slot)
    }

    fn arbitrate_slot_collision(&self, case: &SlotCollisionCase) -> SlotArbitrationOutcome {
        let Some(ref decision_url) = self.config.decision_url else {
            return deterministic_slot_arbitration_fallback(case, "decision_url_unconfigured");
        };
        let payload = build_decision_arbitration_payload(&self.config.decision_model, case);
        let policy = HttpRetryPolicy {
            timeout: self.config.decision_timeout,
            max_retries: self.config.max_retries,
            retry_base_delay: self.config.retry_base_delay,
        };
        match post_json_with_retry(
            "decision_arbiter",
            decision_url,
            &payload,
            self.config.decision_bearer.as_deref(),
            policy,
        ) {
            Ok(resp) => parse_decision_arbitration_response(
                resp.status,
                &resp.body,
                case,
                self.config.decision_supersede_threshold_milli,
            ),
            Err(err) => {
                let reason = match err {
                    DistillHttpError::Timeout { .. } => "timeout",
                    DistillHttpError::Transport { .. } => "transport_error",
                    DistillHttpError::UnsupportedScheme(_) => "unsupported_scheme",
                    DistillHttpError::InvalidUrl(_) => "invalid_url",
                    DistillHttpError::ResponseTooLarge => "response_too_large",
                    DistillHttpError::InvalidResponse(_) => "invalid_response",
                };
                deterministic_slot_arbitration_fallback(case, reason)
            }
        }
    }
}

pub struct DistillWorkerHandle {
    shutdown_tx: Option<mpsc::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl DistillWorkerHandle {
    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for DistillWorkerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

#[must_use]
pub fn spawn_distill_worker(
    store: Arc<NormaStore>,
    config: DistillWorkerConfig,
) -> DistillWorkerHandle {
    let poll = config.poll_interval;
    let worker = Arc::new(DistillWorker::new(store, config));
    let (tx, rx) = mpsc::channel::<()>();
    let join_handle = std::thread::spawn(move || {
        loop {
            let _ = worker.run_once();
            match rx.recv_timeout(poll) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    });
    DistillWorkerHandle {
        shutdown_tx: Some(tx),
        join_handle: Some(join_handle),
    }
}

#[must_use]
pub fn maybe_spawn_from_env(store: Arc<NormaStore>) -> Option<DistillWorkerHandle> {
    let cfg = DistillWorkerConfig::from_env()?;
    eprintln!(
        "INFO distill_worker spawned mode={:?} distill_url={} distill_model={} decision_enabled={}",
        cfg.mode,
        cfg.distill_url,
        cfg.distill_model,
        cfg.decision_url.is_some()
    );
    Some(spawn_distill_worker(store, cfg))
}

#[cfg(test)]
#[path = "distill_worker_test.rs"]
mod tests;
