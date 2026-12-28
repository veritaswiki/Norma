use std::collections::BTreeMap;
use std::time::Instant;

use norma_core::{
    DEFAULT_PREFIX_RATIO_MILLI, JsonValue, MAX_COMPILE_BYTES, MAX_PREFIX_RATIO_MILLI, ScopeKey,
    ToJson, json_obj, parse_json_slice, to_json_string,
};
use norma_store::{
    BlobSlice, CompileRequest, CompileResponse, DerefRequest, DerefResponse, MAX_DEREF_BYTES,
    NormaStore, SpaceSummaryRow, StatusResponse, StoreError,
};

use crate::auth_policy::{CallerContext, SpacePermission};
use crate::blob_bridge::{
    build_evidence_sufficiency_report, cap_deref_blobs_json, resolve_effective_budget,
};
use crate::firewall::{ServerMetrics, audit_ingress, inspect_ingress_text, scrub_text_unified};
use crate::iterative_planner::{run_bounded_iterative_compile, run_evidence_verifier_gate};
use crate::mcp_dispatch::args::{FlatArgs, parse_budget_tokens, parse_prefix_ratio_f64};
use crate::mcp_dispatch::{
    MAX_DEREF_HANDLES, cap_redacted_text, opt_non_empty, truncate_utf8_in_place,
};

pub(crate) mod batch;
mod conflict;
pub(crate) mod jev_compile;
mod mcp;
pub(crate) mod uds_ops;
mod wiki_explain;
mod wire_compile;

pub(crate) use wire_compile::WireCompilePayload;

pub(crate) enum ServiceError {
    BadRequest(String),
    BadJson(JsonValue),
    Forbidden(String),
    SecretRejected(String),
    Internal(String),
}

// Error payloads may include the original JSON request or data from a store.
impl std::fmt::Debug for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let variant = match self {
            Self::BadRequest(_) => "BadRequest",
            Self::BadJson(_) => "BadJson",
            Self::Forbidden(_) => "Forbidden",
            Self::SecretRejected(_) => "SecretRejected",
            Self::Internal(_) => "Internal",
        };
        f.debug_tuple(variant).finish_non_exhaustive()
    }
}

impl From<String> for ServiceError {
    fn from(s: String) -> Self {
        Self::BadRequest(s)
    }
}

impl From<StoreError> for ServiceError {
    fn from(e: StoreError) -> Self {
        Self::Internal(e.to_string())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CompileOptions {
    pub(super) omitted: bool,
    pub(super) trunc: bool,
    pub(super) auto_deref: bool,
    pub(super) deref_limit: Option<usize>,
    pub(super) include_evidence_report: bool,
    pub(super) dynamic_budget: bool,
    pub(super) max_compile_rounds: u8,
    pub(super) verify_evidence: bool,
    pub(super) explain: bool,
    pub(super) mcp: bool,
}

pub(crate) struct NormaService<'a> {
    pub(crate) store: &'a NormaStore,
    pub(crate) caller: &'a CallerContext,
    pub(crate) metrics: Option<&'a ServerMetrics>,
}

pub(crate) fn elapsed_us(t0: Instant) -> u64 {
    u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX)
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    norma_core::hex::encode(bytes)
}

pub(crate) fn merge_status_rows<'a>(
    rows: impl Iterator<Item = &'a StatusResponse>,
    drop_zero: bool,
) -> (u64, u64, u64, BTreeMap<String, u64>, BTreeMap<String, u64>) {
    let (mut h, mut atoms, mut evs, mut bs, mut bt) =
        (0u64, 0u64, 0u64, BTreeMap::new(), BTreeMap::new());
    for st in rows {
        (h, atoms, evs) = (
            h.max(st.head_seq),
            atoms.saturating_add(st.total_atoms),
            evs.saturating_add(st.total_events),
        );
        for (k, &v) in &st.counts_by_status {
            if !drop_zero || v > 0 {
                *bs.entry(k.clone()).or_insert(0) += v;
            }
        }
        for (k, &v) in &st.counts_by_tier {
            *bt.entry(k.clone()).or_insert(0) += v;
        }
    }
    (h, atoms, evs, bs, bt)
}

pub(super) fn parse_body_json(body: &[u8]) -> Result<JsonValue, ServiceError> {
    parse_json_slice(body).map_err(|e| {
        let detail = cap_redacted_text(&e.to_string(), 512);
        ServiceError::BadJson(json_obj!({ "error": "invalid_request", "detail": detail }))
    })
}

pub(super) fn parse_body_flat(body: &[u8]) -> Result<FlatArgs, ServiceError> {
    let val = parse_body_json(body)?;
    let obj = val.as_object().ok_or_else(|| {
        ServiceError::BadJson(
            json_obj!({ "error": "invalid_request", "detail": "expected JSON object" }),
        )
    })?;
    FlatArgs::from_map(obj).map_err(|e| {
        let detail = cap_redacted_text(&e, 512);
        ServiceError::BadJson(json_obj!({ "error": "invalid_request", "detail": detail }))
    })
}

pub(super) fn deref_blobs_json(blobs: Vec<BlobSlice>) -> Vec<JsonValue> {
    blobs
        .into_iter()
        .map(|s| {
            let mut m = BTreeMap::new();
            m.insert("meta".into(), s.meta.to_json());
            m.insert("byte_offset".into(), s.byte_offset.to_json());
            m.insert("byte_len".into(), s.byte_len.to_json());
            m.insert("total_bytes".into(), s.total_bytes.to_json());
            m.insert("truncated".into(), s.truncated.to_json());
            match s.text_utf8 {
                Some(t) => {
                    m.insert("text_utf8".into(), t.to_json());
                }
                None => {
                    m.insert("data_hex".into(), hex_lower(&s.data).to_json());
                }
            }
            JsonValue::Object(m)
        })
        .collect()
}

pub(super) fn attach_guidance(val: &mut JsonValue, g: Option<(Vec<String>, String)>) {
    if let (Some(o), Some((spaces, hint))) = (val.as_object_mut(), g) {
        o.insert("available_spaces".into(), spaces.to_json());
        o.insert("space_hint".into(), hint.to_json());
    }
}

pub(super) fn fit_or_step(
    val: &mut JsonValue,
    max: usize,
    mut step: impl FnMut(&mut JsonValue) -> bool,
) -> String {
    loop {
        let mut s = to_json_string(val);
        if s.len() <= max {
            return s;
        }
        if !step(val) {
            truncate_utf8_in_place(&mut s, max);
            return s;
        }
    }
}

pub(super) fn collect_active_spaces(
    rows: &[SpaceSummaryRow],
    exclude: Option<&str>,
    c: &CallerContext,
) -> Vec<String> {
    let mut out = Vec::new();
    for row in rows {
        if exclude != Some(row.space_id.as_str())
            && row.active_atoms > 0
            && c.allows_space(&row.space_id)
        {
            let sp = scrub_text_unified(&row.space_id).into_owned();
            if !sp.is_empty() && !out.contains(&sp) {
                out.push(sp);
            }
        }
    }
    out
}

impl<'a> NormaService<'a> {
    pub(crate) fn new(
        store: &'a NormaStore,
        caller: &'a CallerContext,
        metrics: Option<&'a ServerMetrics>,
    ) -> Self {
        Self {
            store,
            caller,
            metrics,
        }
    }

    pub(crate) fn req_perm(
        &self,
        sp: Option<&str>,
        perm: SpacePermission,
    ) -> Result<(), ServiceError> {
        let c = self.caller;
        sp.map_or_else(|| c.require_permission(perm), |s| c.require(s, perm))
            .map_err(ServiceError::Forbidden)
    }

    pub(crate) fn check_read(
        &self,
        sp: &str,
        omitted: bool,
        q: &mut String,
    ) -> Result<(), ServiceError> {
        self.req_perm((!omitted).then_some(sp), SpacePermission::Read)?;
        let scan = inspect_ingress_text("query", q, self.caller.strict_ingress_reject);
        let (clean, dirty) = audit_ingress(scan, self.metrics, &self.caller.key_id, sp)
            .map_err(ServiceError::SecretRejected)?;
        if dirty {
            *q = clean;
        }
        Ok(())
    }

    pub(super) fn scrub_opt_ingress(
        &self,
        sp: &str,
        field: &str,
        val: &mut Option<String>,
    ) -> Result<(), ServiceError> {
        if let Some(text) = val.as_mut() {
            let scan = inspect_ingress_text(field, text, self.caller.strict_ingress_reject);
            let (clean, dirty) = audit_ingress(scan, self.metrics, &self.caller.key_id, sp)
                .map_err(ServiceError::SecretRejected)?;
            if dirty {
                *text = clean;
            }
        }
        Ok(())
    }

    pub(super) fn empty_space_guidance(
        &self,
        sp: &str,
        omitted: bool,
    ) -> Option<(Vec<String>, String)> {
        let rows = self.store.list_spaces_summary().ok()?;
        let exists = rows.iter().any(|row| {
            row.space_id == sp
                && (row.total_atoms > 0 || row.head_seq > 0)
                && self.caller.allows_space(&row.space_id)
        });
        if exists && !omitted && sp != "global" {
            return None;
        }
        let avail = collect_active_spaces(&rows, Some(sp), self.caller);
        if avail.is_empty() {
            return None;
        }
        let list = avail.join(", ");
        let hint = if omitted {
            format!(
                "No space_id was provided, so Norma defaulted to 'global' which returned 0 hits. Pass an explicit space_id from available_spaces ({list}) to query active memory."
            )
        } else if sp == "global" {
            format!(
                "Space 'global' returned 0 hits, while other spaces contain active memory. Pass an explicit space_id from available_spaces ({list})."
            )
        } else {
            let safe = scrub_text_unified(sp);
            format!(
                "Space '{safe}' does not exist in this store. Pass an explicit space_id from available_spaces ({list})."
            )
        };
        Some((avail, hint))
    }

    pub(super) fn unpack_uds_q(
        &self,
        body: &[u8],
        hsid: Option<String>,
    ) -> Result<(FlatArgs, String, bool, ScopeKey, Option<String>), ServiceError> {
        self.req_perm(None, SpacePermission::Read)?;
        let mut p = parse_body_flat(body)?;
        let exp = opt_non_empty(p.space_id.take());
        let scope = p.take_scope();
        let sid = opt_non_empty(p.session_id.take())
            .or_else(|| scope.session.clone())
            .or(hsid);
        let om = exp.is_none();
        Ok((p, exp.unwrap_or_else(|| "global".into()), om, scope, sid))
    }

    pub(super) fn compile(
        &self,
        mut req: CompileRequest,
        opts: CompileOptions,
    ) -> Result<(WireCompilePayload, u64), ServiceError> {
        let t0 = Instant::now();
        let known_prefix_hash = req.known_prefix_hash.take();
        self.check_read(&req.space_id, opts.omitted, &mut req.query)?;
        self.scrub_opt_ingress(&req.space_id, "question_date", &mut req.question_date)?;
        req.budget_tokens = resolve_effective_budget(
            req.budget_tokens,
            &req.query,
            req.active_symbols.len(),
            0,
            opts.dynamic_budget,
        );
        let query_for_report = if opts.include_evidence_report || opts.max_compile_rounds > 1 {
            req.query.clone()
        } else {
            String::new()
        };
        let explain_req = opts.explain.then(|| Self::compile_explain_req(&req));
        let req_for_jev = req.clone();
        let req_for_iter = (opts.max_compile_rounds > 1).then(|| req.clone());
        let (mut resp, g) = if opts.omitted && !self.caller.allows_space(&req.space_id) {
            let g = self.empty_space_guidance(&req.space_id, true);
            (CompileResponse::empty(req.space_id, req.budget_tokens), g)
        } else {
            let mut resp = self
                .store
                .compile_for_service(req)
                .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
            let empty = !resp.prefix_unchanged
                && resp.pinned_prefix.is_empty()
                && resp.delta_exposed.is_empty()
                && resp.emitted_blobs.is_empty()
                && resp.tier0_direct_answer.is_none();
            let g = empty
                .then(|| self.empty_space_guidance(&resp.space_id, opts.omitted))
                .flatten();
            if opts.trunc {
                for b in [
                    &mut resp.prefix_block,
                    &mut resp.handles_block,
                    &mut resp.delta_block,
                    &mut resp.full_text,
                ] {
                    truncate_utf8_in_place(b, MAX_COMPILE_BYTES);
                }
                if let Some(ans) = &mut resp.tier0_direct_answer {
                    truncate_utf8_in_place(ans, MAX_COMPILE_BYTES);
                }
            }
            (resp, g)
        };
        let iterative_trace = if let Some(base_req) = req_for_iter {
            Some(
                run_bounded_iterative_compile(
                    self.store,
                    &base_req,
                    &mut resp,
                    opts.max_compile_rounds,
                )
                .map_err(|e| ServiceError::BadRequest(e.to_string()))?,
            )
        } else {
            None
        };
        jev_compile::maybe_refine_compile_l2(self.store, &req_for_jev, &mut resp);
        let contested_slots = if self.caller.allows_space(&resp.space_id) {
            conflict::inject_value_free_conflict_directives(self.store, &req_for_jev, &mut resp)?
        } else {
            Vec::new()
        };
        let (dereferenced_blobs, deref_truncated) =
            if opts.auto_deref && !resp.emitted_blobs.is_empty() {
                let cap = opts
                    .deref_limit
                    .unwrap_or(MAX_DEREF_BYTES)
                    .clamp(1, MAX_DEREF_BYTES);
                let (dresp, _) = self.deref(
                    DerefRequest {
                        space_id: Some(resp.space_id.clone()),
                        atom_ids: Vec::new(),
                        blob_ids: resp.emitted_blobs.clone(),
                        byte_offset: 0,
                        byte_limit: cap,
                        include_quarantined: false,
                        include_superseded: false,
                        include_provenance: false,
                        neighbor_turn_radius: 0,
                        section_id: None,
                    },
                    opts.mcp,
                )?;
                let (capped, hit_cap) = cap_deref_blobs_json(deref_blobs_json(dresp.blobs), cap);
                (Some(capped), Some(dresp.truncated || hit_cap))
            } else {
                (None, None)
            };
        let exposed_atoms = if opts.include_evidence_report || opts.verify_evidence {
            let mut atom_ids: Vec<String> = resp
                .pinned_prefix
                .iter()
                .chain(resp.delta_exposed.iter())
                .map(|(id, _)| id.clone())
                .take(MAX_DEREF_HANDLES)
                .collect();
            atom_ids.sort();
            atom_ids.dedup();
            if atom_ids.is_empty() {
                Some(Vec::new())
            } else {
                self.store
                    .deref(DerefRequest {
                        space_id: Some(resp.space_id.clone()),
                        atom_ids,
                        blob_ids: Vec::new(),
                        byte_offset: 0,
                        byte_limit: MAX_DEREF_BYTES,
                        include_quarantined: false,
                        include_superseded: false,
                        include_provenance: false,
                        neighbor_turn_radius: 0,
                        section_id: None,
                    })
                    .map(|d| Some(d.atoms))
                    .map_err(|_| ServiceError::Internal("Evidence lookup failed".into()))?
            }
        } else {
            None
        };
        let evidence_report = if opts.include_evidence_report {
            let mut rep = build_evidence_sufficiency_report(
                &query_for_report,
                &resp,
                dereferenced_blobs.as_deref(),
                deref_truncated.unwrap_or(false),
                exposed_atoms.as_deref(),
            );
            crate::drilldown_s2::enrich_evidence_report_s2(
                self.store,
                &resp.space_id,
                &query_for_report,
                &resp,
                &mut rep,
            );
            if !contested_slots.is_empty() {
                conflict::apply_contested_matches_to_report(
                    &contested_slots,
                    exposed_atoms.as_deref().unwrap_or(&[]),
                    &mut rep,
                );
            }
            Some(rep)
        } else {
            None
        };
        let (arithmetic_headers, verification_report) = if opts.verify_evidence {
            let atoms_slice = exposed_atoms.as_deref().unwrap_or(&[]);
            let (arith, vrep) = run_evidence_verifier_gate(None, atoms_slice);
            (Some(arith), Some(vrep))
        } else {
            (None, None)
        };
        let explanation = self.run_compile_explain(explain_req.as_ref());
        let (available_spaces, space_hint) = g.map_or((None, None), |(s, h)| (Some(s), Some(h)));
        resp.omit_known_prefix(known_prefix_hash.as_deref());
        Ok((
            WireCompilePayload {
                resp,
                available_spaces,
                space_hint,
                dereferenced_blobs,
                deref_truncated,
                evidence_report,
                iterative_trace,
                arithmetic_headers,
                verification_report,
                explanation,
            },
            elapsed_us(t0),
        ))
    }

    pub(crate) fn compile_uds(
        &self,
        body: &[u8],
        hsid: Option<String>,
        external_semantic_seeds: Vec<(String, u64)>,
        hybrid_mode: bool,
    ) -> Result<(WireCompilePayload, u64), ServiceError> {
        let (p, sp, om, scope, sid) = self.unpack_uds_q(body, hsid)?;
        let budget = parse_budget_tokens(p.max_tokens.or(p.budget_tokens), "budget_tokens")
            .map_err(|d| {
                ServiceError::BadJson(json_obj!({ "error": "invalid_budget", "detail": d }))
            })?;
        let ratio = match (p.prefix_ratio_milli, p.prefix_ratio) {
            (Some(v), _) if v > MAX_PREFIX_RATIO_MILLI => {
                return Err(ServiceError::BadJson(json_obj!({
                    "error": "invalid_prefix_ratio",
                    "detail": (format!("prefix_ratio_milli {v} exceeds {MAX_PREFIX_RATIO_MILLI}"))
                })));
            }
            (Some(v), _) => v,
            (None, Some(f)) => parse_prefix_ratio_f64(f).ok_or_else(|| {
                ServiceError::BadJson(json_obj!({
                    "error": "invalid_prefix_ratio",
                    "detail": (format!("prefix_ratio {f} out of bounds (0.0..=0.8)"))
                }))
            })?,
            (None, None) => DEFAULT_PREFIX_RATIO_MILLI,
        };
        let check_anchors = p.check_file_anchors;
        let opts = CompileOptions {
            omitted: om,
            trunc: true,
            auto_deref: p.auto_deref_blobs,
            deref_limit: p.deref_byte_limit,
            include_evidence_report: p.include_evidence_report,
            dynamic_budget: p.dynamic_budget,
            max_compile_rounds: p.max_compile_rounds.unwrap_or(1).clamp(1, 3),
            verify_evidence: p.verify_evidence,
            explain: p.explain,
            mcp: false,
        };
        let mut req = p.into_compile_request(
            sp,
            scope,
            sid.unwrap_or_else(|| "uds-compile".into()),
            budget,
            ratio,
            check_anchors,
        );
        (req.external_semantic_seeds, req.hybrid_mode) = (external_semantic_seeds, hybrid_mode);
        self.compile(req, opts)
    }

    pub(super) fn deref(
        &self,
        req: DerefRequest,
        mcp: bool,
    ) -> Result<(DerefResponse, u64), ServiceError> {
        let t0 = Instant::now();
        let requested_section = req
            .section_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let explicit_space = req
            .space_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if requested_section {
            if !self.caller.allow_all_spaces && explicit_space.is_none() {
                return Err(ServiceError::Forbidden(if mcp {
                    "forbidden: field='space_id' — scoped caller must pass an explicit authorized 'space_id' when dereferencing 'section_id'".into()
                } else {
                    "forbidden: scoped caller must pass an explicit authorized 'space_id' for section_id".into()
                }));
            }
            let target_space = explicit_space.as_deref().unwrap_or("default");
            self.req_perm(Some(target_space), SpacePermission::Read)?;
        } else {
            self.req_perm(explicit_space.as_deref(), SpacePermission::Read)?;
        }
        let handle_count = req.atom_ids.len().saturating_add(req.blob_ids.len());
        if handle_count > MAX_DEREF_HANDLES {
            return Err(ServiceError::BadRequest(format!(
                "deref handle count {handle_count} exceeds maximum {MAX_DEREF_HANDLES}"
            )));
        }
        let mut resp = self
            .store
            .deref(req)
            .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
        if !self.caller.allow_all_spaces {
            let deny = |k: &str| {
                ServiceError::Forbidden(if mcp {
                    format!(
                        "forbidden: field='space_id' — requested {k} belongs to an unauthorized space (expected: space within caller's allowed_spaces; fix: pass an authorized 'space_id' or omit cross-space {k}_id)"
                    )
                } else {
                    format!("forbidden: requested {k} belongs to an unauthorized space")
                })
            };
            if resp
                .atoms
                .iter()
                .any(|a| !self.caller.allows_space(&a.space_id))
            {
                return Err(deny("atom"));
            }
            for b in &resp.blobs {
                let is_authorized_section = requested_section
                    && b.meta.hint.starts_with("doctree_v3:")
                    && explicit_space.as_deref().is_some_and(|sp| {
                        self.caller.allows_space(sp)
                            && b.meta
                                .blob_id
                                .strip_prefix("section:")
                                .and_then(|r| r.strip_prefix(sp))
                                .is_some_and(|tail| tail.starts_with(':'))
                    });
                if !is_authorized_section
                    && !self
                        .store
                        .blob_accessible_in_spaces(&b.meta.blob_id, &self.caller.allowed_spaces)
                        .map_err(|e| ServiceError::BadRequest(e.to_string()))?
                {
                    return Err(deny("blob"));
                }
            }
            resp.provenance
                .retain(|ev| self.caller.allows_space(&ev.space_id));
        }
        Ok((resp, elapsed_us(t0)))
    }
}
