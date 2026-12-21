use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use norma_core::{JsonValue, MAX_COMPILE_BYTES, RedactMode, ToJson, json_obj, to_json_string};
use norma_store::{MAX_DEREF_BYTES, NormaStore};

use crate::MCP_PROTOCOL_VERSION;
use crate::auth_policy::CallerContext;
use crate::embed_spi::{EmbedQueryPeek, EmbedSpiClient, RecallMode};
use crate::firewall::{ServerMetrics, scrub_egress_json, scrub_text_unified};
use crate::schemas::{
    TOOL_MEM_ASSERT, TOOL_MEM_ASSERT_BATCH, TOOL_MEM_BLOB_PUT, TOOL_MEM_COMPILE, TOOL_MEM_DEREF,
    TOOL_MEM_FEEDBACK, TOOL_MEM_STATUS, TOOL_MEM_TRANSITION, TOOL_MEM_WIKI_EXPORT,
};
use crate::service::{NormaService, ServiceError};

pub const MAX_JSONRPC_BATCH_SIZE: usize = 32;
pub const MAX_DEREF_HANDLES: usize = 128;
pub(crate) const MAX_COMPILE_EGRESS_BYTES: usize = MAX_COMPILE_BYTES;
pub(crate) const MAX_STANDARD_EGRESS_BYTES: usize = MAX_DEREF_BYTES;
const MAX_ERROR_EGRESS_BYTES: usize = 4 * 1024;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub(crate) const JSONRPC_FORBIDDEN: i64 = -32003;
pub(crate) const JSONRPC_SECRET_REJECTED: i64 = -32022;

pub(crate) mod args;
mod args_ops;

#[derive(Clone)]
pub struct McpDispatcher {
    store: Arc<NormaStore>,
    embed_spi: Arc<EmbedSpiClient>,
}

impl McpDispatcher {
    #[must_use]
    pub fn new(store: Arc<NormaStore>) -> Self {
        Self::with_embed_spi(store, Arc::new(EmbedSpiClient::from_env()))
    }

    #[must_use]
    pub fn with_embed_spi(store: Arc<NormaStore>, embed_spi: Arc<EmbedSpiClient>) -> Self {
        Self { store, embed_spi }
    }

    #[must_use]
    pub fn tool_definitions() -> Vec<JsonValue> {
        crate::schemas::tool_definitions()
    }

    #[must_use]
    pub fn handle_json_rpc(
        &self,
        raw: JsonValue,
        h: &str,
        a: &str,
        sid: &str,
    ) -> Option<JsonValue> {
        let strict = self.store.config().redact_mode == RedactMode::StrictReject;
        self.handle_json_rpc_with_caller(
            raw,
            h,
            a,
            sid,
            &CallerContext::local_admin_with_strict(strict),
            None,
        )
    }

    #[must_use]
    pub fn handle_json_rpc_with_caller(
        &self,
        raw: JsonValue,
        h: &str,
        a: &str,
        sid: &str,
        caller: &CallerContext,
        metrics: Option<Arc<ServerMetrics>>,
    ) -> Option<JsonValue> {
        self.handle_json_rpc_with_caller_and_mode(raw, h, a, sid, caller, metrics)
            .0
    }

    pub(crate) fn handle_json_rpc_with_caller_and_mode(
        &self,
        raw: JsonValue,
        h: &str,
        a: &str,
        sid: &str,
        caller: &CallerContext,
        metrics: Option<Arc<ServerMetrics>>,
    ) -> (Option<JsonValue>, Option<RecallMode>) {
        let inv = |msg| {
            (
                Some(jsonrpc_error(JsonValue::Null, JSONRPC_INVALID_REQUEST, msg)),
                None,
            )
        };
        let (mut out, mode) = match raw {
            JsonValue::Object(_) => self.handle_one(raw, h, a, sid, caller, metrics.as_ref()),
            JsonValue::Array(xs) if xs.is_empty() => inv("Invalid Request: empty JSON-RPC batch"),
            JsonValue::Array(xs) if xs.len() > MAX_JSONRPC_BATCH_SIZE => inv(&format!(
                "Invalid Request: JSON-RPC batch exceeds maximum size ({MAX_JSONRPC_BATCH_SIZE})"
            )),
            JsonValue::Array(xs) => {
                let mut batch = Vec::with_capacity(xs.len());
                let mut batch_mode: Option<RecallMode> = None;
                for item in xs {
                    let (resp_opt, item_mode) =
                        self.handle_one(item, h, a, sid, caller, metrics.as_ref());
                    if let Some(m) = item_mode {
                        batch_mode = match (batch_mode, m) {
                            (Some(RecallMode::Hybrid), _) | (_, RecallMode::Hybrid) => {
                                Some(RecallMode::Hybrid)
                            }
                            _ => Some(m),
                        };
                    }
                    if let Some(resp) = resp_opt {
                        batch.push(resp);
                    }
                }
                (
                    (!batch.is_empty()).then_some(JsonValue::Array(batch)),
                    batch_mode,
                )
            }
            _ => inv("Invalid Request: expected JSON object or batch array"),
        };
        if let Some(ref mut resp) = out {
            scrub_egress_json(resp, metrics.as_deref(), &caller.key_id, "mcp");
        }
        (out, mode)
    }

    fn handle_one(
        &self,
        raw: JsonValue,
        h: &str,
        a: &str,
        sid: &str,
        caller: &CallerContext,
        metrics: Option<&Arc<ServerMetrics>>,
    ) -> (Option<JsonValue>, Option<RecallMode>) {
        let inv = |id, msg| (Some(jsonrpc_error(id, JSONRPC_INVALID_REQUEST, msg)), None);
        let Some(obj) = raw.as_object() else {
            return inv(JsonValue::Null, "Invalid Request: expected JSON object");
        };
        let id_opt = obj.get("id").cloned();
        if obj
            .get("jsonrpc")
            .is_some_and(|v| v.as_str() != Some("2.0"))
        {
            return inv(
                id_opt.unwrap_or(JsonValue::Null),
                "Invalid Request: jsonrpc must be '2.0'",
            );
        }
        let Some(method) = obj.get("method").and_then(JsonValue::as_str) else {
            return inv(
                id_opt.unwrap_or(JsonValue::Null),
                "Invalid Request: missing string 'method'",
            );
        };
        if method.starts_with("notifications/") {
            return (None, None);
        }
        let Some(id) = id_opt else {
            return (None, None);
        };
        let params = obj
            .get("params")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(BTreeMap::new()));
        match method {
            "initialize" => (
                Some(jsonrpc_result(
                    id,
                    json_obj!({
                        "protocolVersion": MCP_PROTOCOL_VERSION,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "norma", "version": (env!("CARGO_PKG_VERSION")) }
                    }),
                )),
                None,
            ),
            "ping" => (
                Some(jsonrpc_result(id, JsonValue::Object(BTreeMap::new()))),
                None,
            ),
            "tools/list" => (
                Some(jsonrpc_result(
                    id,
                    json_obj!({ "tools": (JsonValue::Array(Self::tool_definitions())) }),
                )),
                None,
            ),
            "tools/call" => {
                let (val, mode) = self.handle_tools_call(id, params, h, a, sid, caller, metrics);
                (Some(val), mode)
            }
            other => (
                Some(jsonrpc_error(
                    id,
                    JSONRPC_METHOD_NOT_FOUND,
                    &format!("Method not found: {other}"),
                )),
                None,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_tools_call(
        &self,
        id: JsonValue,
        params: JsonValue,
        h: &str,
        a: &str,
        sid: &str,
        caller: &CallerContext,
        metrics: Option<&Arc<ServerMetrics>>,
    ) -> (JsonValue, Option<RecallMode>) {
        let Some(obj) = params.as_object() else {
            return (
                jsonrpc_error(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    "Invalid params: expected JSON object",
                ),
                None,
            );
        };
        let Some(tool_name) = obj.get("name").and_then(JsonValue::as_str) else {
            return (
                jsonrpc_error(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    "Invalid params: missing tool 'name' (expected one of: mem_compile|mem_deref|mem_assert|mem_blob_put|mem_transition|mem_feedback|mem_status; example: {\"name\":\"mem_status\",\"arguments\":{}})",
                ),
                None,
            );
        };
        let arguments = match obj.get("arguments") {
            None | Some(JsonValue::Null) => JsonValue::Object(BTreeMap::new()),
            Some(v @ JsonValue::Object(_)) => v.clone(),
            Some(_) => {
                return (
                    jsonrpc_error(
                        id,
                        JSONRPC_INVALID_PARAMS,
                        "Invalid params: 'arguments' must be a JSON object (example: {\"name\":\"mem_compile\",\"arguments\":{\"space_id\":\"global\",\"query\":\"auth\"}})",
                    ),
                    None,
                );
            }
        };
        if !matches!(
            tool_name,
            TOOL_MEM_COMPILE
                | TOOL_MEM_DEREF
                | TOOL_MEM_ASSERT
                | TOOL_MEM_ASSERT_BATCH
                | TOOL_MEM_BLOB_PUT
                | TOOL_MEM_TRANSITION
                | TOOL_MEM_FEEDBACK
                | TOOL_MEM_STATUS
                | TOOL_MEM_WIKI_EXPORT
        ) {
            return (
                jsonrpc_error(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    &format!("Unknown tool: {tool_name}"),
                ),
                None,
            );
        }
        let (ext_seeds, recall_mode) = if tool_name == TOOL_MEM_COMPILE {
            if let Some((sp, q)) = EmbedQueryPeek::from_value(&arguments) {
                let (seeds, mode) = self.embed_spi.resolve_query_seeds(&self.store, &sp, &q);
                (seeds, Some(mode))
            } else {
                (Vec::new(), Some(RecallMode::DeterministicFallback))
            }
        } else {
            (Vec::new(), None)
        };
        let hybrid_mode = recall_mode == Some(RecallMode::Hybrid);
        let (hh, aa, ss) = (
            non_empty_owned(h, "mcp"),
            non_empty_owned(a, "agent"),
            non_empty_owned(sid, "default"),
        );
        let res = NormaService::new(&self.store, caller, metrics.map(Arc::as_ref)).mcp_tool(
            tool_name,
            arguments,
            &hh,
            &aa,
            &ss,
            ext_seeds,
            hybrid_mode,
        );
        let terr = |msg: &str| {
            let clean = cap_redacted_text(msg, MAX_ERROR_EGRESS_BYTES);
            jsonrpc_result(
                id.clone(),
                json_obj!({
                    "isError": true,
                    "content": [{ "type": "text", "text": clean }]
                }),
            )
        };
        let out = match res {
            Ok(text) => jsonrpc_result(
                id,
                json_obj!({
                    "isError": false,
                    "content": [{ "type": "text", "text": text }]
                }),
            ),
            Err(ServiceError::Forbidden(r)) => {
                if let Some(m) = metrics {
                    m.space_denied_total.fetch_add(1, Ordering::Relaxed);
                }
                jsonrpc_error(id, JSONRPC_FORBIDDEN, &r)
            }
            Err(ServiceError::SecretRejected(rid)) => jsonrpc_error(
                id,
                JSONRPC_SECRET_REJECTED,
                &format!(
                    "secret_detected: ingress firewall rejected payload (rule_id={rid}; fix: remove or mask secret matching '{rid}' before retrying; example: {{\"value\":\"[REDACTED]\"}})"
                ),
            ),
            Err(ServiceError::BadRequest(m) | ServiceError::Internal(m)) => terr(&m),
            Err(ServiceError::BadJson(v)) => terr(&v.to_string()),
        };
        (out, recall_mode)
    }
}

pub(crate) fn jsonrpc_result(id: JsonValue, result: JsonValue) -> JsonValue {
    json_obj!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub(crate) fn jsonrpc_error(id: JsonValue, code: i64, message: &str) -> JsonValue {
    let clean = cap_redacted_text(message, MAX_ERROR_EGRESS_BYTES);
    json_obj!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": clean }
    })
}

pub(crate) fn non_empty_owned(val: &str, fallback: &str) -> String {
    let t = val.trim();
    if t.is_empty() {
        fallback.into()
    } else {
        t.into()
    }
}

pub(crate) fn opt_non_empty(val: Option<String>) -> Option<String> {
    val.and_then(|s| norma_core::has_visible_text(s.trim()).then(|| s.trim().to_string()))
}

pub(crate) fn take_idempotency_key(arguments: &mut JsonValue) -> Result<Option<String>, String> {
    match arguments
        .as_object_mut()
        .and_then(|o| o.remove("idempotency_key"))
    {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(opt_non_empty(Some(s))),
        Some(_) => Err("invalid 'idempotency_key': expected string".into()),
    }
}

pub(crate) fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub(crate) fn cap_redacted_text(raw: &str, max_bytes: usize) -> String {
    match scrub_text_unified(raw) {
        Cow::Borrowed(s) => truncate_utf8_bytes(s, max_bytes),
        Cow::Owned(mut s) => {
            truncate_utf8_in_place(&mut s, max_bytes);
            s
        }
    }
}

fn utf8_floor(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        s.into()
    } else {
        s.get(..utf8_floor(s, max_bytes)).unwrap_or("").into()
    }
}

pub(crate) fn truncate_utf8_in_place(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        s.truncate(utf8_floor(s, max_bytes));
    }
}

pub(crate) fn serialize_capped_json<T: ToJson>(
    value: &T,
    max_bytes: usize,
) -> Result<String, String> {
    Ok(cap_redacted_text(
        &to_json_string(&value.to_json()),
        max_bytes,
    ))
}
