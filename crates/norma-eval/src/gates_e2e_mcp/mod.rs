mod stdio;
mod uds;

use std::collections::BTreeSet;

use norma_core::{FromJson, JsonValue, json_obj, parse_json};
use norma_server::MCP_PROTOCOL_VERSION;
use norma_store::CompileResponse;

use crate::harness::{GateOutcome, GateResult, TempWorkDir, execute_gate, locate_norma_binary};
use stdio::run_stdio_e2e;
use uds::run_uds_e2e;

pub(super) fn str_field(v: &JsonValue, key: &str) -> Result<String, String> {
    v.get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing {key}"))
}

pub(super) fn validate_flat_schema_ast(tools: &[JsonValue]) -> Result<usize, String> {
    let prim = |t: Option<&str>| matches!(t, Some("string" | "integer" | "number" | "boolean"));
    const FORBIDDEN: [&str; 6] = ["$ref", "$defs", "definitions", "oneOf", "anyOf", "allOf"];
    fn walk(node: &JsonValue, path: &str, root: bool, n: &mut usize) -> Result<(), String> {
        *n += 1;
        match node {
            JsonValue::Object(m) => {
                if let Some(k) = FORBIDDEN.iter().find(|&&k| m.contains_key(k)) {
                    return Err(format!("forbidden keyword '{k}' at {path}"));
                }
                if !root && m.get("type").and_then(JsonValue::as_str) == Some("object") {
                    return Err(format!("nested type='object' at {path}"));
                }
                for (k, v) in m {
                    walk(v, &format!("{path}.{k}"), false, n)?;
                }
            }
            JsonValue::Array(a) => {
                for (i, item) in a.iter().enumerate() {
                    walk(item, &format!("{path}[{i}]"), false, n)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    if tools.len() != 7 {
        return Err(format!("expected 7 MCP tools, got {}", tools.len()));
    }
    let expected = BTreeSet::from([
        "mem_compile",
        "mem_deref",
        "mem_assert",
        "mem_blob_put",
        "mem_transition",
        "mem_feedback",
        "mem_status",
    ]);
    let (mut actual, mut checked) = (BTreeSet::new(), 0usize);

    for tool in tools {
        let name = tool
            .get("name")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "tool missing name".to_string())?;
        actual.insert(name);
        let schema = tool
            .get("inputSchema")
            .ok_or_else(|| format!("'{name}' missing inputSchema"))?;
        if schema.get("type").and_then(JsonValue::as_str) != Some("object")
            || schema
                .get("additionalProperties")
                .and_then(JsonValue::as_bool)
                != Some(false)
        {
            return Err(format!("'{name}' invalid root inputSchema"));
        }
        walk(schema, name, true, &mut checked)?;
        let props = schema
            .get("properties")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| format!("'{name}' missing properties"))?;
        for (pn, pv) in props {
            let pobj = pv
                .as_object()
                .ok_or_else(|| format!("{name}.{pn} not object"))?;
            let pt = pobj.get("type").and_then(JsonValue::as_str);
            let ok = prim(pt)
                || (pt == Some("array")
                    && prim(
                        pobj.get("items")
                            .and_then(|i| i.get("type"))
                            .and_then(JsonValue::as_str),
                    ));
            if !ok {
                return Err(format!("{name}.{pn} non-flat type {pt:?}"));
            }
        }
    }
    if actual != expected {
        return Err(format!("tool set mismatch: {actual:?}"));
    }
    Ok(checked)
}

pub(super) fn parse_tool_call_json(
    rpc_resp: &JsonValue,
    expected_id: i64,
    label: &str,
) -> Result<JsonValue, String> {
    if rpc_resp.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0")
        || rpc_resp.get("id").and_then(JsonValue::as_i64) != Some(expected_id)
    {
        return Err(format!("{label}: bad jsonrpc/id (want {expected_id})"));
    }
    let res = rpc_resp
        .get("result")
        .ok_or_else(|| format!("{label}: missing result"))?;
    if res.get("isError").and_then(JsonValue::as_bool) != Some(false) {
        return Err(format!("{label}: tool isError=true: {res}"));
    }
    let text = res
        .get("content")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c0| c0.get("text"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("{label}: missing content[0].text"))?;
    parse_json(text).map_err(|e| format!("{label}: invalid tool JSON: {e}"))
}

fn verify_kv_wire_invariance(
    turn_a: &JsonValue,
    turn_b: &JsonValue,
    short_circuit: &JsonValue,
    label: &str,
) -> Result<u32, String> {
    let dec = |v: &JsonValue| CompileResponse::from_json(v).map_err(|e| format!("{label}: {e}"));
    let (a, b, sc) = (dec(turn_a)?, dec(turn_b)?, dec(short_circuit)?);
    let ((pa, ta), (pb, tb)) = (a.kv_wire_split(), b.kv_wire_split());
    if a.frame_id == b.frame_id
        || a.prefix_hash != b.prefix_hash
        || !pa.starts_with("[FROZEN_PREFIX]")
        || ["seq=", "tokens=", "frame_id"]
            .iter()
            .any(|k| pa.contains(k))
        || pa != pb
        || ta.is_empty()
        || tb.is_empty()
    {
        return Err(format!("{label}: kv_wire_split prefix invariance failed"));
    }
    let (wa, wb) = (a.kv_wire_prompt(), b.kv_wire_prompt());
    if !wa.starts_with("[FROZEN_PREFIX]") || !wb.starts_with("[FROZEN_PREFIX]") {
        return Err(format!("{label}: kv_wire_prompt missing [FROZEN_PREFIX]"));
    }
    let ratio = CompileResponse::shared_wire_prefix_ratio_milli(&wa, &wb);
    if ratio < 800 {
        return Err(format!("{label}: shared prefix ratio {ratio} < 800"));
    }
    if !sc.prefix_unchanged || !sc.prefix_block.is_empty() {
        return Err(format!("{label}: known_prefix_hash short-circuit failed"));
    }
    Ok(ratio)
}

pub(super) fn init_params(name: &str) -> JsonValue {
    json_obj!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": { "name": name, "version": "0.1.0" }
    })
}

pub(super) fn state_args(
    space: &str,
    subject: &str,
    value: &str,
    ev: &str,
    blobs: &[&str],
) -> JsonValue {
    let mut o = json_obj!({
        "space_id": space,
        "kind": "state",
        "subject": subject,
        "slot": "status",
        "value_type": "literal",
        "value": value,
        "witness_kind": "tool_receipt",
        "evidence_ref": ev
    });
    if !blobs.is_empty()
        && let Some(m) = o.as_object_mut()
    {
        let arr: Vec<JsonValue> = blobs
            .iter()
            .map(|s| JsonValue::String((*s).into()))
            .collect();
        m.insert("blob_ids".into(), JsonValue::Array(arr));
    }
    o
}

fn compile_args(space_id: &str, query: &str, known_hash: Option<&str>) -> JsonValue {
    let mut o = json_obj!({
        "space_id": space_id,
        "query": query,
        "max_tokens": 1024u32,
        "prefix_ratio": 0.8f64
    });
    if let Some(h) = known_hash
        && let Some(m) = o.as_object_mut()
    {
        m.insert("known_prefix_hash".into(), JsonValue::String(h.into()));
    }
    o
}

pub(super) fn seed_kv_guards(
    space_id: &str,
    ev: &str,
    mut assert_fn: impl FnMut(JsonValue) -> Result<JsonValue, String>,
) -> Result<(), String> {
    for i in 0..5usize {
        let target = format!("svc:kv_guard_{i}");
        let rule = format!(
            "require_deterministic_frozen_prefix_byte_lock_and_zero_volatile_header_rule_{i}_ok"
        );
        let _ = assert_fn(json_obj!({
            "space_id": space_id,
            "kind": "guard",
            "target": target,
            "polarity": "require",
            "rule": rule,
            "hard_pin": true,
            "witness_kind": "principal_directive",
            "evidence_ref": ev
        }))?;
    }
    Ok(())
}

pub(super) fn run_kv_compile_triple(
    space_id: &str,
    q_a: &str,
    q_b: &str,
    label: &str,
    mut compile_fn: impl FnMut(JsonValue) -> Result<JsonValue, String>,
) -> Result<(JsonValue, u32), String> {
    let c_a = compile_fn(compile_args(space_id, q_a, None))?;
    let c_b = compile_fn(compile_args(space_id, q_b, None))?;
    let ph = str_field(&c_a, "prefix_hash")?;
    let c_sc = compile_fn(compile_args(space_id, q_b, Some(&ph)))?;
    let ratio = verify_kv_wire_invariance(&c_a, &c_b, &c_sc, label)?;
    Ok((c_a, ratio))
}

#[must_use]
pub fn run_g09() -> GateResult {
    execute_gate(
        "G09",
        "Live-Spawned MCP JSON-RPC E2E (stdio & UDS NORM/1-BIN) + Flat-Schema AST + Security Probes",
        || {
            let norma_bin = locate_norma_binary()?;
            let stdio_dir = TempWorkDir::new("g09-stdio")?;
            let uds_dir = TempWorkDir::new("g09-uds")?;

            let (ast_nodes_checked, stdio_stderr_bytes, stdio_kv_ratio) =
                run_stdio_e2e(&norma_bin, stdio_dir.path())?;
            let uds_metrics = run_uds_e2e(&norma_bin, uds_dir.path())?;

            let metrics = json_obj!({
                "norma_binary": (norma_bin.display().to_string()),
                "stdio_all_7_tools_ok": true,
                "stdio_non_jsonrpc_stdout_bytes": 0u64,
                "stdio_debug_stderr_bytes": stdio_stderr_bytes,
                "stdio_kv_shared_prefix_ratio_milli": stdio_kv_ratio,
                "flat_schema_tools_verified": 7u64,
                "flat_schema_ast_nodes_checked": ast_nodes_checked,
                "uds": uds_metrics
            });

            Ok(GateOutcome::pass(
                metrics,
                "live-spawned stdio MCP (0 stray stdout bytes, 7/7 tools + flat-schema AST + KV phase-lock) & UDS NORM/1-BIN daemon (0600 socket, >256KiB 413, secret 422, AssertBatch/Compile/Deref/PrefixHash, KV phase-lock, 8 concurrent clients) passed",
            ))
        },
    )
}
