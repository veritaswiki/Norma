mod auto_blob;
mod ce02_wire;
#[cfg(test)]
mod tests;

use norma_core::json::{JsonValue, parse_json};
use norma_server::McpDispatcher;

use crate::eval_json as json;

pub(super) use super::ratchet_csr::verify_three_hop_csr_bridge_ratchet;
pub(super) use auto_blob::verify_auto_blob_offload_deref_ratchet;
pub(super) use ce02_wire::verify_ce02_wire_kv_prefix_ratchet;

fn is_mcp_error(resp: &JsonValue) -> bool {
    resp.get("error").is_some()
        || resp
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool)
            == Some(true)
}

fn extract_tool_text<'a>(resp: &'a JsonValue, label: &str) -> Result<&'a str, String> {
    resp.get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("{label}: missing mcp content[0].text"))
}

fn extract_tool_payload(resp: &JsonValue, label: &str) -> Result<JsonValue, String> {
    let text = extract_tool_text(resp, label)?;
    parse_json(text).map_err(|e| format!("{label}: invalid mcp payload json: {e}"))
}

fn call_mcp_tool(
    dispatcher: &McpDispatcher,
    tool: &str,
    args: JsonValue,
) -> Result<JsonValue, String> {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": args
        }
    });
    dispatcher
        .handle_json_rpc(req, "norma-eval", "g13-auto-blob", "sess-ratchet")
        .ok_or_else(|| format!("auto-blob ratchet: empty response for {tool}"))
}
