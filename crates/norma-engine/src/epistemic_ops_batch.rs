use norma_core::fxhash::FxHashSet;
use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, CreditStats, EpistemicTier, LearningEdge, LifecycleState,
    MAX_ATOM_TOKENS, RedactError, RedactHit, RedactMode, Redactor, ScopeKey, WitnessKind,
    compute_body_hash, compute_slot_key, estimate_tokens, extract_subjects, format_atom_clause,
    ingest_policy, redact_atom_kind, validate_attribution_write_gate,
};

use crate::epistemic::helpers::{SanitizedActor, non_empty_or, redact_anchors, scan_field};
use crate::epistemic::{AssertRequest, EpistemicError, EpistemicResult};

const PARALLEL_SANITIZE_THRESHOLD: usize = 128;
const CLEAN_SCAN_CACHE_CAP: usize = 2_048;
const CLEAN_SCAN_MAX_STR_LEN: usize = 64;

#[derive(Default)]
pub(crate) struct CleanScanCache {
    clean: FxHashSet<String>,
}

impl CleanScanCache {
    fn scan_field_cached(
        &mut self,
        r: &Redactor,
        field: &str,
        val: &str,
        mode: RedactMode,
        hits: &mut Vec<RedactHit>,
    ) -> Result<String, RedactError> {
        if val.len() <= CLEAN_SCAN_MAX_STR_LEN && self.clean.contains(val) {
            return Ok(val.to_owned());
        }
        if mode == RedactMode::Redact && !r.contains_secret(val) {
            if val.len() <= CLEAN_SCAN_MAX_STR_LEN && self.clean.len() < CLEAN_SCAN_CACHE_CAP {
                self.clean.insert(val.to_owned());
            }
            return Ok(val.to_owned());
        }
        let out = r.scan_and_redact(field, val, mode)?;
        if out.hits.is_empty() && out.sanitized == val {
            if val.len() <= CLEAN_SCAN_MAX_STR_LEN && self.clean.len() < CLEAN_SCAN_CACHE_CAP {
                self.clean.insert(val.to_owned());
            }
            return Ok(out.sanitized);
        }
        hits.extend(out.hits);
        Ok(out.sanitized)
    }

    fn scan_clean_only(
        &mut self,
        r: &Redactor,
        field: &str,
        val: &str,
        mode: RedactMode,
    ) -> Result<bool, RedactError> {
        if val.len() <= CLEAN_SCAN_MAX_STR_LEN && self.clean.contains(val) {
            return Ok(true);
        }
        if mode == RedactMode::Redact {
            if !r.contains_secret(val) {
                if val.len() <= CLEAN_SCAN_MAX_STR_LEN && self.clean.len() < CLEAN_SCAN_CACHE_CAP {
                    self.clean.insert(val.to_owned());
                }
                return Ok(true);
            }
            return Ok(false);
        }
        let out = r.scan_and_redact(field, val, mode)?;
        if out.hits.is_empty() && out.sanitized == val {
            if val.len() <= CLEAN_SCAN_MAX_STR_LEN && self.clean.len() < CLEAN_SCAN_CACHE_CAP {
                self.clean.insert(val.to_owned());
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn redact_scope_key_cached(
        &mut self,
        sc: &ScopeKey,
        r: &Redactor,
        mode: RedactMode,
        hits: &mut Vec<RedactHit>,
    ) -> Result<ScopeKey, RedactError> {
        let mut opt = |f, v: &Option<String>| {
            v.as_deref()
                .map(|s| self.scan_field_cached(r, f, s, mode, hits))
                .transpose()
        };
        Ok(ScopeKey {
            workspace: opt("scope.workspace", &sc.workspace)?,
            repo: opt("scope.repo", &sc.repo)?,
            task: opt("scope.task", &sc.task)?,
            session: opt("scope.session", &sc.session)?,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn redact_actor_cached(
        &mut self,
        r: &Redactor,
        mode: RedactMode,
        harness: &str,
        agent: &str,
        session: &str,
        evidence_ref: &str,
        hits: &mut Vec<RedactHit>,
    ) -> Result<SanitizedActor, RedactError> {
        Ok(SanitizedActor {
            harness: self.scan_field_cached(
                r,
                "actor_harness",
                non_empty_or(harness, "engine"),
                mode,
                hits,
            )?,
            agent: self.scan_field_cached(
                r,
                "actor_agent",
                non_empty_or(agent, "agent"),
                mode,
                hits,
            )?,
            session: self.scan_field_cached(
                r,
                "session_id",
                non_empty_or(session, "default"),
                mode,
                hits,
            )?,
            evidence_ref: self.scan_field_cached(r, "evidence_ref", evidence_ref, mode, hits)?,
        })
    }

    fn redact_atom_kind_cached(
        &mut self,
        kind: &AtomKind,
        r: &Redactor,
        mode: RedactMode,
    ) -> Result<(AtomKind, Vec<RedactHit>), RedactError> {
        if let AtomKind::State {
            subject,
            slot,
            value,
            ..
        } = kind
        {
            let subj_clean = self.scan_clean_only(r, "state.subject", subject, mode)?;
            let slot_clean = subj_clean && self.scan_clean_only(r, "state.slot", slot, mode)?;
            if slot_clean {
                let val_clean = match value {
                    AtomValue::Int(_) | AtomValue::Bool(_) => true,
                    AtomValue::Sym(s) => self.scan_clean_only(r, "state.value.sym", s, mode)?,
                    AtomValue::Literal(s) => {
                        self.scan_clean_only(r, "state.value.literal", s, mode)?
                    }
                    AtomValue::BlobRef(_) | AtomValue::Tuple(_) => false,
                };
                if val_clean {
                    return Ok((kind.clone(), Vec::new()));
                }
            }
        }
        redact_atom_kind(kind, r, mode)
    }
}

pub(crate) struct PreSanitizedAtom {
    pub(crate) req: AssertRequest,
    pub(crate) space_id: String,
    pub(crate) idem_scoped: Option<String>,
    pub(crate) redact_mode: RedactMode,
    pub(crate) scope: ScopeKey,
    pub(crate) kind: AtomKind,
    pub(crate) actor: SanitizedActor,
    pub(crate) anchors: Vec<Anchor>,
    pub(crate) deref_blobs: Vec<String>,
    pub(crate) tier: EpistemicTier,
    pub(crate) default_status: LifecycleState,
    pub(crate) credit: CreditStats,
    pub(crate) slot_key: Option<String>,
    pub(crate) body_hash: String,
    pub(crate) subjects: Vec<String>,
    pub(crate) now: i64,
    pub(crate) pre_token_len: Option<u16>,
    pub(crate) redact_hits: Vec<RedactHit>,
}

pub(crate) struct PreSanitizeFailure {
    pub(crate) space_id: Option<String>,
    pub(crate) idem_scoped: Option<String>,
    pub(crate) err: EpistemicError,
}

pub(crate) type PreSanitizedItem = Result<PreSanitizedAtom, PreSanitizeFailure>;

struct SanitizedParts {
    scope: ScopeKey,
    kind: AtomKind,
    actor: SanitizedActor,
    anchors: Vec<Anchor>,
    deref_blobs: Vec<String>,
    tier: EpistemicTier,
    default_status: LifecycleState,
    credit: CreditStats,
    slot_key: Option<String>,
    body_hash: String,
    subjects: Vec<String>,
    now: i64,
    pre_token_len: Option<u16>,
    redact_hits: Vec<RedactHit>,
}

fn pre_sanitize_inner(
    req: &AssertRequest,
    space_id: &str,
    redact_mode: RedactMode,
    default_now: i64,
    cache: &mut CleanScanCache,
) -> EpistemicResult<SanitizedParts> {
    if matches!(
        req.witness_kind,
        WitnessKind::SystemGc | WitnessKind::OutcomeFeedback
    ) {
        return Err(EpistemicError::InvalidInput(format!(
            "witness_kind '{}' is not valid for assert_atom",
            req.witness_kind
        )));
    }
    let (r, mut hits) = (Redactor::global(), Vec::new());
    let scope = cache.redact_scope_key_cached(&req.scope, r, redact_mode, &mut hits)?;
    let (kind, kh) = cache.redact_atom_kind_cached(&req.kind, r, redact_mode)?;
    hits.extend(kh);
    let actor = cache.redact_actor_cached(
        r,
        redact_mode,
        &req.actor_harness,
        &req.actor_agent,
        &req.session_id,
        &req.evidence_ref,
        &mut hits,
    )?;
    let anchors = redact_anchors(&req.anchors, r, redact_mode, &mut hits)?;
    let mut deref_blobs = Vec::new();
    for b in req
        .deref_blobs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !deref_blobs.iter().any(|x| x == b) {
            deref_blobs.push(cache.scan_field_cached(
                r,
                "deref_blob",
                b,
                redact_mode,
                &mut hits,
            )?);
        }
    }
    kind.validate()?;
    let (tier, default_status, credit) = ingest_policy(req.witness_kind);
    let edge = req
        .learning_edge
        .as_ref()
        .map(|e| -> Result<LearningEdge, RedactError> {
            Ok(LearningEdge {
                failure_pattern: scan_field(
                    r,
                    "learning_failure_pattern",
                    &e.failure_pattern,
                    redact_mode,
                    &mut hits,
                )?,
                root_cause: scan_field(
                    r,
                    "learning_root_cause",
                    &e.root_cause,
                    redact_mode,
                    &mut hits,
                )?,
                splitter_rule_update: scan_field(
                    r,
                    "learning_splitter_rule_update",
                    &e.splitter_rule_update,
                    redact_mode,
                    &mut hits,
                )?,
            })
        })
        .transpose()?;
    validate_attribution_write_gate(tier, req.attribution_verdict, edge.as_ref())?;

    let now = req.now_ms.unwrap_or(default_now);
    let slot_key = compute_slot_key(space_id, &scope, &kind);
    let body_hash = compute_body_hash(&kind);
    let subjects = extract_subjects(&kind);
    let has_custom = req
        .custom_atom_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let pre_token_len = if !has_custom {
        let probe = Atom {
            atom_id: "00000000".into(),
            space_id: space_id.to_owned(),
            revision: 1,
            scope: ScopeKey::global(),
            kind: kind.clone(),
            slot_key: None,
            subjects: Vec::new(),
            body_hash: String::new(),
            tier,
            status: default_status,
            origin_seq: 1,
            verified_seq: None,
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            credit,
            token_len: 1,
            deref_blobs: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let tok = estimate_tokens(&format_atom_clause(&probe)).max(1);
        if tok > u32::from(MAX_ATOM_TOKENS) {
            return Err(norma_core::CoreError::AtomTooLarge {
                tokens: tok,
                max: MAX_ATOM_TOKENS,
            }
            .into());
        }
        Some(u16::try_from(tok).unwrap_or(MAX_ATOM_TOKENS))
    } else {
        None
    };
    Ok(SanitizedParts {
        scope,
        kind,
        actor,
        anchors,
        deref_blobs,
        tier,
        default_status,
        credit,
        slot_key,
        body_hash,
        subjects,
        now,
        pre_token_len,
        redact_hits: hits,
    })
}

pub(crate) fn pre_sanitize_assert(
    req: AssertRequest,
    redact_mode: RedactMode,
    default_now: i64,
    cache: &mut CleanScanCache,
) -> PreSanitizedItem {
    let space_id = req.space_id.trim().to_owned();
    if space_id.is_empty() {
        return Err(PreSanitizeFailure {
            space_id: None,
            idem_scoped: None,
            err: EpistemicError::InvalidInput("space_id must not be empty".into()),
        });
    }
    let idem_scoped = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(|k| format!("assert:{space_id}:{k}"));
    match pre_sanitize_inner(&req, &space_id, redact_mode, default_now, cache) {
        Ok(p) => Ok(PreSanitizedAtom {
            req,
            space_id,
            idem_scoped,
            redact_mode,
            scope: p.scope,
            kind: p.kind,
            actor: p.actor,
            anchors: p.anchors,
            deref_blobs: p.deref_blobs,
            tier: p.tier,
            default_status: p.default_status,
            credit: p.credit,
            slot_key: p.slot_key,
            body_hash: p.body_hash,
            subjects: p.subjects,
            now: p.now,
            pre_token_len: p.pre_token_len,
            redact_hits: p.redact_hits,
        }),
        Err(err) => Err(PreSanitizeFailure {
            space_id: Some(space_id),
            idem_scoped,
            err,
        }),
    }
}

pub(crate) fn prepare_presanitized_batch(
    mut reqs: Vec<AssertRequest>,
    redact_mode: RedactMode,
    default_now: i64,
) -> Vec<PreSanitizedItem> {
    if reqs.len() < PARALLEL_SANITIZE_THRESHOLD {
        let mut cache = CleanScanCache::default();
        return reqs
            .into_iter()
            .map(|r| pre_sanitize_assert(r, redact_mode, default_now, &mut cache))
            .collect();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .clamp(1, 8)
        .min(reqs.len());
    if workers <= 1 {
        let mut cache = CleanScanCache::default();
        return reqs
            .into_iter()
            .map(|r| pre_sanitize_assert(r, redact_mode, default_now, &mut cache))
            .collect();
    }
    let total = reqs.len();
    let chunk_sz = total.div_ceil(workers);
    let mut chunks: Vec<Vec<AssertRequest>> = Vec::with_capacity(workers);
    while !reqs.is_empty() {
        let start = reqs.len().saturating_sub(chunk_sz);
        chunks.push(reqs.split_off(start));
    }
    chunks.reverse();
    let chunk_results: Vec<Vec<PreSanitizedItem>> = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                scope.spawn(move || {
                    let mut cache = CleanScanCache::default();
                    chunk
                        .into_iter()
                        .map(|r| pre_sanitize_assert(r, redact_mode, default_now, &mut cache))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut out = Vec::with_capacity(handles.len());
        for h in handles {
            if let Ok(part) = h.join() {
                out.push(part);
            }
        }
        out
    });
    let mut flat = Vec::with_capacity(total);
    for part in chunk_results {
        flat.extend(part);
    }
    flat
}
