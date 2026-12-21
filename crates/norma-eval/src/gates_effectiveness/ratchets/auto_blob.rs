use std::sync::Arc;

use norma_core::json::JsonValue;
use norma_core::{MAX_ATOM_TOKENS, MAX_COMPILE_BYTES};
use norma_server::McpDispatcher;
use norma_store::{DurabilityMode, MAX_DEREF_BYTES, NormaStore, StoreConfig};

use crate::eval_json as json;
use crate::harness::{DeterministicRng, TempWorkDir};

use super::{call_mcp_tool, extract_tool_payload, extract_tool_text, is_mcp_error};

fn extract_first_deref_blob_id(payload: &JsonValue, label: &str) -> Result<String, String> {
    payload
        .get("atom")
        .and_then(|a| a.get("deref_blobs"))
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("auto-blob ratchet: missing {label}"))
}

fn verify_offload_and_dedup(dispatcher: &McpDispatcher, space: &str) -> Result<String, String> {
    let oversized_text = format!(
        "calibration_manifest_header {} final_tail_sentinel_omega99",
        (0..90usize)
            .map(|i| format!("telemetry_segment_{i:03}_quantum_calibrator"))
            .collect::<Vec<_>>()
            .join(" ")
    );

    let rejected = call_mcp_tool(
        dispatcher,
        "mem_assert",
        json!({
            "space_id": space,
            "kind": "state",
            "subject": "subsystem:calibrator",
            "slot": "manifest",
            "value": oversized_text,
            "witness_kind": "principal_directive",
            "auto_offload_blob": false
        }),
    )?;
    if !is_mcp_error(&rejected) {
        return Err(
            "auto-blob ratchet: auto_offload_blob=false must reject oversized literal".to_string(),
        );
    }

    let ok1 = call_mcp_tool(
        dispatcher,
        "mem_assert",
        json!({
            "space_id": space,
            "kind": "state",
            "subject": "subsystem:calibrator",
            "slot": "manifest",
            "value": oversized_text,
            "witness_kind": "principal_directive",
            "auto_offload_blob": true
        }),
    )?;
    if is_mcp_error(&ok1) {
        return Err(format!("auto-blob ratchet: offload #1 failed: {ok1}"));
    }
    let p1 = extract_tool_payload(&ok1, "offload1")?;
    let token_len_1 = p1
        .get("atom")
        .and_then(|a| a.get("token_len"))
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "auto-blob ratchet: missing token_len".to_string())?;
    if token_len_1 > u64::from(MAX_ATOM_TOKENS) {
        return Err(format!(
            "auto-blob ratchet: token_len {token_len_1} > {MAX_ATOM_TOKENS}"
        ));
    }
    let blob_id_1 = extract_first_deref_blob_id(&p1, "deref_blobs[0]")?;

    let ok2 = call_mcp_tool(
        dispatcher,
        "mem_assert",
        json!({
            "space_id": space,
            "kind": "state",
            "subject": "subsystem:calibrator_mirror",
            "slot": "manifest",
            "value": oversized_text,
            "witness_kind": "principal_directive",
            "auto_offload_blob": true
        }),
    )?;
    if is_mcp_error(&ok2) {
        return Err(format!("auto-blob ratchet: offload #2 failed: {ok2}"));
    }
    let p2 = extract_tool_payload(&ok2, "offload2")?;
    let blob_id_2 = extract_first_deref_blob_id(&p2, "mirror deref_blobs[0]")?;
    if blob_id_1 != blob_id_2 {
        return Err(format!(
            "auto-blob ratchet: dedup mismatch {blob_id_1} != {blob_id_2}"
        ));
    }
    Ok(blob_id_1)
}

fn verify_auto_deref_tail_recovery(
    dispatcher: &McpDispatcher,
    space: &str,
    expected_blob_id: &str,
) -> Result<(), String> {
    let default_compile = call_mcp_tool(
        dispatcher,
        "mem_compile",
        json!({
            "space_id": space,
            "query": "calibration_manifest_header quantum_calibrator"
        }),
    )?;
    if is_mcp_error(&default_compile) {
        return Err(format!(
            "auto-blob ratchet: default compile failed: {default_compile}"
        ));
    }
    let dc = extract_tool_payload(&default_compile, "default_compile")?;
    if dc.get("dereferenced_blobs").is_some() {
        return Err(
            "auto-blob ratchet: dereferenced_blobs must be omitted when auto_deref_blobs=false"
                .to_string(),
        );
    }

    let deref_compile = call_mcp_tool(
        dispatcher,
        "mem_compile",
        json!({
            "space_id": space,
            "query": "calibration_manifest_header quantum_calibrator",
            "auto_deref_blobs": true
        }),
    )?;
    if is_mcp_error(&deref_compile) {
        return Err(format!(
            "auto-blob ratchet: auto_deref compile failed: {deref_compile}"
        ));
    }
    let deref_raw = extract_tool_text(&deref_compile, "auto-blob ratchet: auto_deref raw text")?;
    if deref_raw.len() > MAX_COMPILE_BYTES {
        return Err(format!(
            "auto-blob ratchet: compile bytes {} > {MAX_COMPILE_BYTES}",
            deref_raw.len()
        ));
    }
    let dr = extract_tool_payload(&deref_compile, "deref_compile")?;
    let blobs = dr
        .get("dereferenced_blobs")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "auto-blob ratchet: missing dereferenced_blobs".to_string())?;
    let tail_recovered = blobs.iter().any(|b| {
        b.get("meta")
            .and_then(|m| m.get("blob_id"))
            .and_then(JsonValue::as_str)
            == Some(expected_blob_id)
            && b.get("text_utf8")
                .and_then(JsonValue::as_str)
                .is_some_and(|c| c.contains("final_tail_sentinel_omega99"))
    });
    if !tail_recovered {
        return Err(
            "auto-blob ratchet: tail sentinel not recovered via auto_deref_blobs".to_string(),
        );
    }
    Ok(())
}

fn verify_mega_payload_cap_and_isolation(
    dispatcher: &McpDispatcher,
    space: &str,
    other_space: &str,
) -> Result<usize, String> {
    let mut big_payload = String::from("archive_mega_payload_anchor ");
    for i in 0..1_000usize {
        big_payload.push_str(&format!("block_{i:04}_abcdefghijklmnop "));
    }
    let mega_offload = call_mcp_tool(
        dispatcher,
        "mem_assert",
        json!({
            "space_id": space,
            "kind": "state",
            "subject": "archive:mega",
            "slot": "dump",
            "value": big_payload,
            "witness_kind": "tool_receipt",
            "auto_offload_blob": true
        }),
    )?;
    if is_mcp_error(&mega_offload) {
        return Err(format!(
            "auto-blob ratchet: mega offload failed: {mega_offload}"
        ));
    }
    let mega_payload = extract_tool_payload(&mega_offload, "mega_offload")?;
    let big_blob_id = extract_first_deref_blob_id(&mega_payload, "mega blob_id")?;

    let capped_compile = call_mcp_tool(
        dispatcher,
        "mem_compile",
        json!({
            "space_id": space,
            "query": "archive_mega_payload_anchor",
            "auto_deref_blobs": true,
            "deref_byte_limit": 65536
        }),
    )?;
    if is_mcp_error(&capped_compile) {
        return Err(format!(
            "auto-blob ratchet: capped compile failed: {capped_compile}"
        ));
    }
    let capped = extract_tool_payload(&capped_compile, "capped_compile")?;
    let capped_blobs = capped
        .get("dereferenced_blobs")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "auto-blob ratchet: missing capped dereferenced_blobs".to_string())?;
    let total_deref_bytes: usize = capped_blobs
        .iter()
        .filter_map(|b| b.get("text_utf8").and_then(JsonValue::as_str))
        .map(str::len)
        .sum();
    if total_deref_bytes > MAX_DEREF_BYTES {
        return Err(format!(
            "auto-blob ratchet: deref bytes {total_deref_bytes} > {MAX_DEREF_BYTES}"
        ));
    }
    if capped.get("deref_truncated").and_then(JsonValue::as_bool) != Some(true) {
        return Err(
            "auto-blob ratchet: expected deref_truncated=true for >16 KiB payload".to_string(),
        );
    }

    let cross_compile = call_mcp_tool(
        dispatcher,
        "mem_compile",
        json!({
            "space_id": other_space,
            "query": "archive_mega_payload_anchor",
            "auto_deref_blobs": true
        }),
    )?;
    if is_mcp_error(&cross_compile) || cross_compile.to_string().contains(&big_blob_id) {
        return Err("auto-blob ratchet: cross-space compile leaked blob_id".to_string());
    }
    Ok(total_deref_bytes)
}

fn verify_canary_secret_redaction(
    dispatcher: &McpDispatcher,
    space: &str,
    seed: u64,
) -> Result<(), String> {
    let mut rng = DeterministicRng::new(seed ^ 0xB10B_5EC0);
    let canary_prefix = ["ghp", "_"].concat();
    let canary_secret = format!("{canary_prefix}{}", rng.alnum(36));
    let secret_oversized = format!(
        "secret_canary_audit_anchor {} {}",
        canary_secret,
        (0..90usize)
            .map(|i| format!("padding_word_{i:03}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let secret_resp = call_mcp_tool(
        dispatcher,
        "mem_assert",
        json!({
            "space_id": space,
            "kind": "state",
            "subject": "audit:canary",
            "slot": "payload",
            "value": secret_oversized,
            "witness_kind": "tool_receipt",
            "auto_offload_blob": true
        }),
    )?;
    if secret_resp.to_string().contains(&canary_secret) {
        return Err("auto-blob ratchet: raw secret canary leaked in mem_assert".to_string());
    }
    if !is_mcp_error(&secret_resp) {
        let audit_compile = call_mcp_tool(
            dispatcher,
            "mem_compile",
            json!({
                "space_id": space,
                "query": "secret_canary_audit_anchor",
                "auto_deref_blobs": true
            }),
        )?;
        if is_mcp_error(&audit_compile) || audit_compile.to_string().contains(&canary_secret) {
            return Err(
                "auto-blob ratchet: raw secret canary leaked in auto-deref compile".to_string(),
            );
        }
    }
    Ok(())
}

pub(in crate::gates_effectiveness) fn verify_auto_blob_offload_deref_ratchet(
    seed: u64,
) -> Result<JsonValue, String> {
    let dir = TempWorkDir::new("g13-auto-blob")?;
    let store = Arc::new(
        NormaStore::open(
            StoreConfig::new(dir.path().join("norma.db")).with_durability(DurabilityMode::Normal),
        )
        .map_err(|e| format!("auto-blob ratchet open store: {e}"))?,
    );
    let dispatcher = McpDispatcher::new(Arc::clone(&store));
    let space = "blob-ratchet-space";
    let other_space = "blob-ratchet-other";

    let blob_id_1 = verify_offload_and_dedup(&dispatcher, space)?;
    verify_auto_deref_tail_recovery(&dispatcher, space, &blob_id_1)?;
    let total_deref_bytes = verify_mega_payload_cap_and_isolation(&dispatcher, space, other_space)?;
    verify_canary_secret_redaction(&dispatcher, space, seed)?;

    Ok(json!({
        "passed": true,
        "dedup_verified": true,
        "max_deref_bytes_cap": MAX_DEREF_BYTES,
        "observed_capped_bytes": total_deref_bytes,
        "cross_space_isolated": true,
        "secret_redaction_verified": true
    }))
}
