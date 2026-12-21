use std::collections::BTreeMap;

use norma_core::{CoreError, JsonValue, ToJson, json_obj};
use norma_store::{StatusRequest, StoreError};

use crate::auth_policy::SpacePermission;
use crate::blob_bridge::offload_oversized_assert;
use crate::firewall::{audit_ingress, inspect_ingress_json_value};
use crate::mcp_dispatch::args::{
    parse_assert_args, parse_blob_put_args, parse_compile_args, parse_deref_args,
    parse_feedback_args, parse_status_args, parse_transition_args, parse_wiki_export_args,
};
use crate::mcp_dispatch::{
    MAX_COMPILE_EGRESS_BYTES, MAX_STANDARD_EGRESS_BYTES, serialize_capped_json,
    take_idempotency_key, truncate_utf8_in_place,
};
use crate::schemas::{
    TOOL_MEM_ASSERT, TOOL_MEM_ASSERT_BATCH, TOOL_MEM_BLOB_PUT, TOOL_MEM_COMPILE, TOOL_MEM_DEREF,
    TOOL_MEM_FEEDBACK, TOOL_MEM_STATUS, TOOL_MEM_TRANSITION, TOOL_MEM_WIKI_EXPORT,
};

use super::{
    CompileOptions, NormaService, ServiceError, attach_guidance, collect_active_spaces,
    deref_blobs_json, fit_or_step, merge_status_rows,
};

fn opt_space_arg(args: &JsonValue) -> Option<String> {
    args.get("space_id")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(ToOwned::to_owned)
}

impl NormaService<'_> {
    fn audit_write(&self, args: &mut JsonValue, sp: &str) -> Result<Option<String>, ServiceError> {
        let scan =
            inspect_ingress_json_value(args, self.caller.strict_ingress_reject).map(|r| ((), r));
        audit_ingress(scan, self.metrics, &self.caller.key_id, sp)
            .map_err(ServiceError::SecretRejected)?;
        Ok(take_idempotency_key(args)?)
    }

    fn write_op<Req, Resp: ToJson>(
        &self,
        args: &mut JsonValue,
        perm: SpacePermission,
        audit_tag: Option<&str>,
        parse: impl FnOnce(JsonValue) -> Result<Req, String>,
        check_req: impl FnOnce(&Req) -> Result<(), ServiceError>,
        exec: impl FnOnce(Req, Option<&str>) -> Result<Resp, StoreError>,
    ) -> Result<String, ServiceError> {
        let sp = opt_space_arg(args).or_else(|| audit_tag.is_none().then(|| "global".into()));
        self.req_perm(sp.as_deref(), perm)?;
        let idem = self.audit_write(args, sp.as_deref().or(audit_tag).unwrap_or("global"))?;
        let req = parse(std::mem::replace(args, JsonValue::Null))?;
        check_req(&req)?;
        let out = exec(req, idem.as_deref()).map_err(|e| e.to_string())?;
        Ok(serialize_capped_json(&out, MAX_STANDARD_EGRESS_BYTES)?)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mcp_tool(
        &self,
        tool: &str,
        mut args: JsonValue,
        h: &str,
        a: &str,
        s: &str,
        external_semantic_seeds: Vec<(String, u64)>,
        hybrid_mode: bool,
    ) -> Result<String, ServiceError> {
        match tool {
            TOOL_MEM_COMPILE => {
                let mut parsed = parse_compile_args(args, s)?;
                parsed.req.external_semantic_seeds = external_semantic_seeds;
                parsed.req.hybrid_mode = hybrid_mode;
                let (payload, _) = self.compile(
                    parsed.req,
                    CompileOptions {
                        omitted: parsed.omitted,
                        trunc: false,
                        auto_deref: parsed.auto_deref,
                        deref_limit: parsed.deref_limit,
                        include_evidence_report: parsed.include_evidence_report,
                        dynamic_budget: parsed.dynamic_budget,
                        max_compile_rounds: parsed.max_compile_rounds,
                        verify_evidence: parsed.verify_evidence,
                        explain: parsed.explain,
                        mcp: true,
                    },
                )?;
                Ok(payload.into_capped_json(MAX_COMPILE_EGRESS_BYTES))
            }
            TOOL_MEM_DEREF => {
                let (resp, _) = self.deref(parse_deref_args(args)?, true)?;
                let mut out = json_obj!({
                    "atoms": (resp.atoms.to_json()),
                    "blobs": (JsonValue::Array(deref_blobs_json(resp.blobs))),
                    "provenance": (resp.provenance.to_json()),
                    "excluded_ids": (resp.excluded_ids.to_json()),
                    "not_found_ids": (resp.not_found_ids.to_json()),
                    "total_bytes": (resp.total_bytes),
                    "truncated": (resp.truncated)
                });
                let mut trimmed = false;
                Ok(fit_or_step(&mut out, MAX_STANDARD_EGRESS_BYTES, |v| {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("truncated".into(), JsonValue::from(true));
                    }
                    if v.get_mut("provenance")
                        .and_then(JsonValue::as_array_mut)
                        .and_then(Vec::pop)
                        .is_some()
                    {
                        return true;
                    }
                    if !trimmed {
                        trimmed = true;
                        for b in v
                            .get_mut("blobs")
                            .and_then(JsonValue::as_array_mut)
                            .into_iter()
                            .flatten()
                        {
                            let mut hit = false;
                            for k in ["text_utf8", "data_hex"] {
                                if let Some(JsonValue::String(x)) = b.get_mut(k)
                                    && x.len() > 256
                                {
                                    truncate_utf8_in_place(x, 256);
                                    hit = true;
                                }
                            }
                            if hit && let Some(bm) = b.as_object_mut() {
                                bm.insert("truncated".into(), JsonValue::from(true));
                            }
                        }
                        return true;
                    }
                    v.get_mut("atoms")
                        .and_then(JsonValue::as_array_mut)
                        .is_some_and(|x| x.len() > 1 && x.pop().is_some())
                }))
            }
            TOOL_MEM_ASSERT => self.write_op(
                &mut args,
                SpacePermission::Write,
                None,
                |v| parse_assert_args(v, h, a, s),
                |(r, _)| self.req_perm(Some(&r.space_id), SpacePermission::Write),
                |(mut r, auto_offload), k| match self.store.assert_atom_idempotent(r.clone(), k) {
                    Err(StoreError::Core(CoreError::AtomTooLarge { .. })) if auto_offload => {
                        let offloaded = offload_oversized_assert(self.store, &mut r)?;
                        let res = self.store.assert_atom_idempotent(r, k);
                        if res.is_err()
                            && let Some(ref bid) = offloaded
                        {
                            let _ = self.store.sweep_unreferenced_blob(bid);
                        }
                        res
                    }
                    other => other,
                },
            ),
            TOOL_MEM_BLOB_PUT => self.write_op(
                &mut args,
                SpacePermission::Write,
                None,
                |v| parse_blob_put_args(v, h, a, s),
                |r| self.req_perm(Some(&r.space_id), SpacePermission::Write),
                |r, k| self.store.put_blob_idempotent(r, k),
            ),
            TOOL_MEM_TRANSITION => self.write_op(
                &mut args,
                SpacePermission::Transition,
                Some("transition"),
                |v| parse_transition_args(v, h, a, s),
                |req| {
                    if !req.space_id.is_empty() {
                        self.req_perm(Some(&req.space_id), SpacePermission::Transition)?;
                    }
                    if !self.caller.allow_all_spaces
                        && !req.atom_id.is_empty()
                        && let Some(atom) = self
                            .store
                            .get_atom(&req.atom_id)
                            .map_err(|e| e.to_string())?
                    {
                        self.req_perm(Some(&atom.space_id), SpacePermission::Transition)?;
                    }
                    Ok(())
                },
                |r, k| self.store.transition_atom_idempotent(r, k),
            ),
            TOOL_MEM_FEEDBACK => self.write_op(
                &mut args,
                SpacePermission::Write,
                Some("feedback"),
                |v| parse_feedback_args(v, h, a, s),
                |(req, _)| {
                    if !self.caller.allow_all_spaces
                        && let Some(sp) = self
                            .store
                            .frame_space_id(&req.frame_id)
                            .map_err(|e| e.to_string())?
                    {
                        self.req_perm(Some(&sp), SpacePermission::Write)?;
                    }
                    Ok(())
                },
                |(r, outcome_kind), k| {
                    let frame_space = self.store.frame_space_id(&r.frame_id)?;
                    let resp = self.store.apply_feedback_idempotent(r, k)?;
                    if let (Some(sp), Some(kind)) = (frame_space, outcome_kind) {
                        let _ = self.store.apply_space_outcome_telemetry(&sp, kind, 0xFF)?;
                    }
                    Ok(resp)
                },
            ),
            TOOL_MEM_STATUS => {
                let req = parse_status_args(args)?;
                let requested = req.space_id.clone();
                self.req_perm(requested.as_deref(), SpacePermission::Read)?;
                let subs = if requested.is_none() && !self.caller.allow_all_spaces {
                    self.caller
                        .allowed_spaces
                        .iter()
                        .map(|sp| {
                            self.store
                                .status(StatusRequest {
                                    space_id: Some(sp.clone()),
                                    ..req
                                })
                                .map_err(|e| e.to_string())
                        })
                        .collect::<Result<Vec<_>, _>>()?
                } else {
                    vec![self.store.status(req.clone()).map_err(|e| e.to_string())?]
                };
                let (mut val, total_atoms) = if requested.is_none() && !self.caller.allow_all_spaces
                {
                    let (hs, ta, te, bs, bt) = merge_status_rows(subs.iter(), false);
                    let (mut q, mut ct, mut dr) = (vec![], vec![], vec![]);
                    for st in subs {
                        q.extend(st.quarantined_atoms);
                        ct.extend(st.contested_atoms);
                        dr.extend(st.drifted_atoms);
                    }
                    [&mut q, &mut ct, &mut dr]
                        .into_iter()
                        .for_each(|v| v.truncate(req.limit));
                    let mut m = BTreeMap::new();
                    m.insert("space_id".into(), JsonValue::Null);
                    m.insert("head_seq".into(), hs.to_json());
                    m.insert("prefix_epoch".into(), 0u32.to_json());
                    m.insert("prefix_hash".into(), "".to_json());
                    m.insert("total_atoms".into(), ta.to_json());
                    m.insert("total_blobs".into(), 0u64.to_json());
                    m.insert("total_events".into(), te.to_json());
                    m.insert("counts_by_status".into(), bs.to_json());
                    m.insert("counts_by_tier".into(), bt.to_json());
                    m.insert("quarantined_atoms".into(), q.to_json());
                    m.insert("contested_atoms".into(), ct.to_json());
                    m.insert("drifted_atoms".into(), dr.to_json());
                    (JsonValue::Object(m), ta)
                } else {
                    let st = subs
                        .into_iter()
                        .next()
                        .ok_or_else(|| "missing status".to_string())?;
                    let ta = st.total_atoms;
                    (st.to_json(), ta)
                };
                match requested.as_deref() {
                    None => {
                        let sps = collect_active_spaces(
                            &self.store.list_spaces_summary().unwrap_or_default(),
                            None,
                            self.caller,
                        );
                        if !sps.is_empty()
                            && let Some(o) = val.as_object_mut()
                        {
                            o.insert("available_spaces".into(), sps.to_json());
                        }
                    }
                    Some(sp) if total_atoms == 0 => {
                        attach_guidance(&mut val, self.empty_space_guidance(sp, false))
                    }
                    Some(_) => {}
                }
                Ok(fit_or_step(&mut val, MAX_STANDARD_EGRESS_BYTES, |v| {
                    ["quarantined_atoms", "contested_atoms", "drifted_atoms"]
                        .into_iter()
                        .fold(false, |acc, k| {
                            acc | v
                                .get_mut(k)
                                .and_then(JsonValue::as_array_mut)
                                .and_then(Vec::pop)
                                .is_some()
                        })
                }))
            }
            TOOL_MEM_ASSERT_BATCH => self.mcp_assert_batch(args, h, a, s),
            TOOL_MEM_WIKI_EXPORT => {
                let (sp, include_superseded, page) = parse_wiki_export_args(args)?;
                self.req_perm(sp.as_deref(), SpacePermission::Read)?;
                let mut bundle = self
                    .store
                    .render_markdown_wiki(sp.as_deref(), include_superseded)
                    .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
                if !self.caller.allow_all_spaces {
                    bundle
                        .pages
                        .retain(|p| p.space_id == "all" || self.caller.allows_space(&p.space_id));
                }
                if let Some(target_page) = page {
                    bundle.pages.retain(|p| p.rel_path == target_page);
                }
                Ok(serialize_capped_json(&bundle, MAX_COMPILE_EGRESS_BYTES)?)
            }
            other => Err(ServiceError::BadRequest(format!("unknown tool: {other}"))),
        }
    }
}
