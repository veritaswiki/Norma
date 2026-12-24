use std::collections::HashSet;

use norma_core::{JsonValue, ToJson, json_obj, parse_json_slice};
use norma_store::SessionFormat;
use norma_store::bulk::{BulkIngestItem, BulkIngestReport, canonicalize_bulk_dialogue_items};

use crate::auth_policy::SpacePermission;
use crate::distill_worker::{ENV_NORMA_CONSOLIDATOR_MODE, consolidate_space_events_deterministic};
use crate::firewall::{audit_ingress, inspect_ingress_json_value};
use crate::mcp_dispatch::{MAX_STANDARD_EGRESS_BYTES, cap_redacted_text, serialize_capped_json};
use crate::service::{NormaService, ServiceError};

#[path = "batch_parse.rs"]
mod batch_parse;

#[cfg(test)]
#[path = "batch_test.rs"]
mod batch_test;

#[cfg(test)]
pub(crate) use batch_parse::parse_assert_batch_items;
pub(crate) use batch_parse::parse_assert_batch_items_with_limit;

pub const MAX_ASSERT_BATCH_ITEMS: usize = 2_048;
pub const MAX_UDS_ASSERT_BATCH_ITEMS: usize = 8_192;

impl NormaService<'_> {
    fn run_assert_batch(
        &self,
        mut raw: JsonValue,
        h: &str,
        a: &str,
        s: &str,
        max_items: usize,
    ) -> Result<BulkIngestReport, ServiceError> {
        self.req_perm(None, SpacePermission::Write)?;
        let audit_space = raw
            .get("space_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .unwrap_or("global")
            .to_owned();
        let scan = inspect_ingress_json_value(&mut raw, self.caller.strict_ingress_reject)
            .map(|r| ((), r));
        audit_ingress(scan, self.metrics, &self.caller.key_id, &audit_space)
            .map_err(ServiceError::SecretRejected)?;

        let env_consolidate = std::env::var(ENV_NORMA_CONSOLIDATOR_MODE)
            .ok()
            .is_some_and(|v| {
                let m = v.trim();
                m.eq_ignore_ascii_case("deterministic")
                    || m.eq_ignore_ascii_case("local")
                    || m.eq_ignore_ascii_case("hybrid")
                    || m.eq_ignore_ascii_case("hybrid_llm")
            });
        let consolidate_opt_in = raw
            .get("consolidate")
            .and_then(JsonValue::as_bool)
            .unwrap_or(env_consolidate);
        let canonicalize_dialogue = raw
            .get("canonicalize_dialogue")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let (mut items, mut spaces) = parse_assert_batch_items_with_limit(raw, h, a, s, max_items)?;
        for sp in &spaces {
            self.req_perm(Some(sp), SpacePermission::Write)?;
        }
        let bitemp_cfg = self.store.bitemporal_config();
        if canonicalize_dialogue && bitemp_cfg.enabled {
            let (canon_items, _, _) = canonicalize_bulk_dialogue_items(items, &bitemp_cfg);
            if canon_items.len() > max_items {
                return Err(ServiceError::BadRequest(format!(
                    "invalid batch ingest args: canonicalized items count {} exceeds maximum {max_items}",
                    canon_items.len()
                )));
            }
            let mut seen_spaces = HashSet::new();
            let mut derived_spaces = Vec::new();
            let mut record_space = |sp: &str| {
                if seen_spaces.insert(sp.to_owned()) {
                    derived_spaces.push(sp.to_owned());
                }
            };
            for item in &canon_items {
                match item {
                    BulkIngestItem::Atom(a) => record_space(&a.space_id),
                    BulkIngestItem::Blob(b) => record_space(&b.space_id),
                    BulkIngestItem::DocumentWithAtoms { blob, atoms } => {
                        record_space(&blob.space_id);
                        for atom in atoms {
                            record_space(&atom.space_id);
                        }
                    }
                    BulkIngestItem::SupersessionEdge { space_id, .. } => record_space(space_id),
                }
            }
            for sp in &derived_spaces {
                self.req_perm(Some(sp), SpacePermission::Write)?;
            }
            spaces = derived_spaces;
            items = canon_items;
        }
        let item_count = items.len();
        let pre_seqs: Vec<(String, u64)> = if consolidate_opt_in {
            spaces
                .iter()
                .map(|sp| {
                    let seq = self
                        .store
                        .get_space_prefix_info(sp)
                        .ok()
                        .map_or(0, |info| info.head_seq);
                    (sp.clone(), seq)
                })
                .collect()
        } else {
            Vec::new()
        };
        let report = self
            .store
            .assert_batch(items)
            .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
        if consolidate_opt_in {
            let cap = item_count.clamp(16, max_items);
            for (sp, pre_seq) in pre_seqs {
                let _ = consolidate_space_events_deterministic(self.store, Some(&sp), pre_seq, cap);
            }
        }
        Ok(report)
    }

    pub(crate) fn ingest_batch_uds(&self, body: &[u8]) -> Result<JsonValue, ServiceError> {
        let raw = parse_json_slice(body).map_err(|e| {
            let detail = cap_redacted_text(&e.to_string(), 512);
            ServiceError::BadJson(json_obj!({
                "error": "invalid_request",
                "detail": detail
            }))
        })?;
        let report = self.run_assert_batch(
            raw,
            "uds",
            "batch_api",
            "uds_batch",
            MAX_UDS_ASSERT_BATCH_ITEMS,
        )?;
        Ok(report.to_json())
    }

    pub(crate) fn ingest_sessions_http(&self, body: &[u8]) -> Result<JsonValue, ServiceError> {
        let mut raw = parse_json_slice(body).map_err(|e| {
            let detail = cap_redacted_text(&e.to_string(), 512);
            ServiceError::BadJson(json_obj!({
                "error": "invalid_request",
                "detail": detail
            }))
        })?;
        self.req_perm(None, SpacePermission::Write)?;
        let space_id = raw
            .get("space_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .unwrap_or("default")
            .to_owned();
        self.req_perm(Some(&space_id), SpacePermission::Write)?;
        let scan = inspect_ingress_json_value(&mut raw, self.caller.strict_ingress_reject)
            .map(|r| ((), r));
        audit_ingress(scan, self.metrics, &self.caller.key_id, &space_id)
            .map_err(ServiceError::SecretRejected)?;

        let fmt_str = raw
            .get("format")
            .and_then(JsonValue::as_str)
            .unwrap_or("jsonl");
        let format = SessionFormat::parse(fmt_str).ok_or_else(|| {
            ServiceError::BadRequest(format!(
                "unsupported session format '{fmt_str}'; expected jsonl|locomo|longmemeval|mab|mcp-transcript"
            ))
        })?;
        let input = raw
            .get("input")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| ServiceError::BadRequest("missing 'input' string field".into()))?;
        let cfg = self.store.bitemporal_config();
        let rep = self
            .store
            .ingest_sessions(&space_id, format, input, &cfg)
            .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
        Ok(json_obj!({
            "space_id": space_id,
            "turns_ingested": (rep.turns_ingested as u64),
            "eav_atoms_derived": (rep.eav_atoms_derived as u64),
            "exemplars_mounted": (rep.exemplars_mounted as u64),
            "atoms_inserted": (rep.bulk_report.atoms_inserted),
            "atoms_superseded": (rep.bulk_report.atoms_superseded),
            "head_seq": (rep.bulk_report.head_seq),
        }))
    }

    pub(crate) fn mcp_assert_batch(
        &self,
        args: JsonValue,
        h: &str,
        a: &str,
        s: &str,
    ) -> Result<String, ServiceError> {
        let report = self.run_assert_batch(args, h, a, s, MAX_ASSERT_BATCH_ITEMS)?;
        Ok(serialize_capped_json(&report, MAX_STANDARD_EGRESS_BYTES)?)
    }
}
