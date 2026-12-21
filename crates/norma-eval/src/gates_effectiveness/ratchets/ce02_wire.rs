use norma_core::json::JsonValue;
use norma_store::{CompileRequest, CompileResponse, NormaStore};

use crate::eval_json as json;

pub(in crate::gates_effectiveness) fn verify_ce02_wire_kv_prefix_ratchet(
    store: &NormaStore,
    space_id: &str,
) -> Result<JsonValue, String> {
    let mut req_a = CompileRequest::new(space_id);
    req_a.query = "ce02 wire prefix invariance probe alpha".to_string();
    req_a.budget_tokens = 1_500;
    req_a.prefix_ratio_milli = 800;
    let a = store
        .compile(req_a)
        .map_err(|e| format!("ce02 wire ratchet compile A: {e}"))?;

    let mut req_b = CompileRequest::new(space_id);
    req_b.query = "ce02 wire prefix invariance probe beta".to_string();
    req_b.budget_tokens = 1_500;
    req_b.prefix_ratio_milli = 800;
    let b = store
        .compile(req_b)
        .map_err(|e| format!("ce02 wire ratchet compile B: {e}"))?;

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
        return Err("ce02 wire ratchet: kv_wire_split prefix invariance failed".to_string());
    }

    let (wa, wb) = (a.kv_wire_prompt(), b.kv_wire_prompt());
    if !wa.starts_with("[FROZEN_PREFIX]") || !wb.starts_with("[FROZEN_PREFIX]") {
        return Err("ce02 wire ratchet: kv_wire_prompt missing [FROZEN_PREFIX]".to_string());
    }
    let ratio = CompileResponse::shared_wire_prefix_ratio_milli(&wa, &wb);
    if ratio < 500 {
        return Err(format!(
            "ce02 wire ratchet: shared wire prefix ratio {ratio} < 500"
        ));
    }

    let mut req_sc = CompileRequest::new(space_id);
    req_sc.query = "ce02 wire prefix invariance probe beta".to_string();
    req_sc.budget_tokens = 1_500;
    req_sc.prefix_ratio_milli = 800;
    req_sc.known_prefix_hash = Some(a.prefix_hash.clone());
    let sc = store
        .compile(req_sc)
        .map_err(|e| format!("ce02 wire ratchet compile short-circuit: {e}"))?;
    if !sc.prefix_unchanged || !sc.prefix_block.is_empty() {
        return Err("ce02 wire ratchet: known_prefix_hash short-circuit failed".to_string());
    }

    Ok(json!({
        "passed": true,
        "shared_wire_prefix_ratio_milli": ratio,
        "prefix_bytes": pa.len(),
        "short_circuit_ok": true
    }))
}
