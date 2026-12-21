use std::sync::{Arc, Mutex};

use norma_core::{FromJson, JsonValue, ToJson, json_obj};
use norma_store::{DerefRequest, MAX_DEREF_BYTES, NormaStore};

use crate::auth_policy::{CallerContext, SpacePermission};
use crate::embed_spi::{EmbedQueryPeek, EmbedSpiClient};
use crate::firewall::ServerMetrics;
use crate::mcp_dispatch::{cap_redacted_text, opt_non_empty};
use crate::query_view::{CachedDoctor, event_to_json};

use super::{NormaService, ServiceError, deref_blobs_json, parse_body_json};

pub(crate) fn run_compile_op(
    store: &Arc<NormaStore>,
    embed_spi: &Arc<EmbedSpiClient>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    body: &[u8],
) -> Result<String, ServiceError> {
    let (seeds, hybrid) = if let Some((sp, q)) = EmbedQueryPeek::from_slice(body) {
        let (s, m) = embed_spi.resolve_query_seeds(store, &sp, &q);
        (s, m == crate::embed_spi::RecallMode::Hybrid)
    } else {
        (Vec::new(), false)
    };
    let svc = NormaService::new(store, caller, metrics);
    let (payload, _) = svc.compile_uds(body, None, seeds, hybrid)?;
    Ok(payload.into_wire_json())
}

pub(crate) fn run_recall_op(
    store: &Arc<NormaStore>,
    embed_spi: &Arc<EmbedSpiClient>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    body: &[u8],
) -> Result<JsonValue, ServiceError> {
    let seeds = if let Some((sp, q)) = EmbedQueryPeek::from_slice(body) {
        embed_spi.resolve_query_seeds(store, &sp, &q).0
    } else {
        Vec::new()
    };
    let svc = NormaService::new(store, caller, metrics);
    svc.recall_uds(body, None, seeds)
}

pub(crate) fn run_deref_op(
    store: &Arc<NormaStore>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    body: &[u8],
) -> Result<JsonValue, ServiceError> {
    let svc = NormaService::new(store, caller, metrics);
    svc.req_perm(None, SpacePermission::Read)?;
    let raw = parse_body_json(body)?;
    let mut req = DerefRequest::from_json(&raw).map_err(|e| {
        let detail = cap_redacted_text(&e.to_string(), 512);
        ServiceError::BadJson(json_obj!({ "error": "invalid_request", "detail": detail }))
    })?;
    let clean = |ids: Vec<String>, pfx| {
        ids.into_iter()
            .map(|s| s.trim().strip_prefix(pfx).unwrap_or(s.trim()).into())
            .filter(|s: &String| !s.is_empty())
            .collect()
    };
    (req.atom_ids, req.blob_ids) = (clean(req.atom_ids, "@atom:"), clean(req.blob_ids, "@blob:"));
    req.section_id = opt_non_empty(req.section_id);
    if req.neighbor_turn_radius > norma_core::MAX_NEIGHBOR_TURN_RADIUS {
        return Err(ServiceError::BadJson(json_obj!({
            "error": "invalid_request",
            "detail": "neighbor_turn_radius must be within 0..=5"
        })));
    }
    if req.atom_ids.is_empty() && req.blob_ids.is_empty() && req.section_id.is_none() {
        return Err(ServiceError::BadJson(json_obj!({
            "error": "invalid_request",
            "detail": "deref requires at least one atom_id, blob_id, or section_id"
        })));
    }
    (req.space_id, req.byte_limit) = (
        opt_non_empty(req.space_id),
        req.byte_limit.min(MAX_DEREF_BYTES),
    );
    let (d, us) = svc.deref(req, false)?;
    let prov: Vec<JsonValue> = d.provenance.into_iter().map(event_to_json).collect();
    Ok(json_obj!({
        "atoms": (d.atoms.to_json()),
        "blobs": (JsonValue::Array(deref_blobs_json(d.blobs))),
        "provenance": (JsonValue::Array(prov)),
        "excluded_ids": (d.excluded_ids.to_json()),
        "not_found_ids": (d.not_found_ids.to_json()),
        "total_bytes": (d.total_bytes),
        "truncated": (d.truncated),
        "elapsed_us": us
    }))
}

pub(crate) fn run_assert_batch_op(
    store: &Arc<NormaStore>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    body: &[u8],
) -> Result<JsonValue, ServiceError> {
    NormaService::new(store, caller, metrics).ingest_batch_uds(body)
}

pub(crate) fn run_ingest_sessions_op(
    store: &Arc<NormaStore>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    body: &[u8],
) -> Result<JsonValue, ServiceError> {
    NormaService::new(store, caller, metrics).ingest_sessions_http(body)
}

pub(crate) fn run_status_op(
    store: &Arc<NormaStore>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    doctor_cache: &Mutex<Option<CachedDoctor>>,
    socket_path: &str,
) -> Result<(JsonValue, bool), ServiceError> {
    NormaService::new(store, caller, metrics).status_uds(doctor_cache, socket_path)
}

pub(crate) fn run_prefix_hash_op(
    store: &Arc<NormaStore>,
    caller: &CallerContext,
    metrics: Option<&ServerMetrics>,
    body: &[u8],
) -> Result<JsonValue, ServiceError> {
    let val = if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(ServiceError::BadJson(
            json_obj!({ "error": "space_id must not be empty" }),
        ));
    } else {
        parse_body_json(body)?
    };
    let space = val
        .get("space_id")
        .or_else(|| val.get("space"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if space.is_empty() {
        return Err(ServiceError::BadJson(
            json_obj!({ "error": "space_id must not be empty" }),
        ));
    }
    let svc = NormaService::new(store, caller, metrics);
    svc.req_perm(Some(space), SpacePermission::Read)?;
    let info = svc.store.get_space_prefix_info(space)?;
    Ok(info.to_json())
}
