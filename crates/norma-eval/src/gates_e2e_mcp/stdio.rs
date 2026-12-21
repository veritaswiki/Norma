use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::thread;

use norma_core::{JsonValue, json_obj, parse_json, to_json_string};
use norma_server::MCP_PROTOCOL_VERSION;

use super::{
    init_params, parse_tool_call_json, run_kv_compile_triple, seed_kv_guards, state_args,
    str_field, validate_flat_schema_ast,
};
use crate::harness::ChildGuard;

struct StdioMcpClient {
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    next_id: i64,
}

impl StdioMcpClient {
    fn send_raw(&mut self, payload: &JsonValue) -> Result<(), String> {
        let w = self
            .stdin
            .as_mut()
            .ok_or_else(|| "stdin closed".to_string())?;
        let line = to_json_string(payload);
        writeln!(w, "{line}").map_err(|e| format!("stdio write: {e}"))?;
        w.flush().map_err(|e| format!("stdio flush: {e}"))
    }

    fn call_rpc(&mut self, method: &str, params: JsonValue) -> Result<(i64, JsonValue), String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json_obj!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send_raw(&req)?;
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            return Err(format!("stdio EOF waiting for {method}"));
        }
        let val =
            parse_json(line.trim_end()).map_err(|e| format!("non-JSON-RPC at {method}: {e}"))?;
        if val.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0")
            || val.get("id").and_then(JsonValue::as_i64) != Some(id)
        {
            return Err(format!("{method} bad jsonrpc/id: {val}"));
        }
        Ok((id, val))
    }

    fn call_tool(&mut self, name: &str, args: JsonValue) -> Result<JsonValue, String> {
        let (id, resp) =
            self.call_rpc("tools/call", json_obj!({ "name": name, "arguments": args }))?;
        parse_tool_call_json(&resp, id, name)
    }

    fn finish_and_check_trailing(mut self) -> Result<(), String> {
        self.stdin.take();
        let mut trailing = Vec::new();
        self.reader
            .read_to_end(&mut trailing)
            .map_err(|e| format!("trailing stdout: {e}"))?;
        if !trailing.is_empty() {
            return Err(format!("{} stray bytes on stdout", trailing.len()));
        }
        Ok(())
    }
}

pub(super) fn run_stdio_e2e(
    norma_bin: &Path,
    data_dir: &Path,
) -> Result<(usize, usize, u32), String> {
    let mut child = Command::new(norma_bin)
        .args(["--data-dir"])
        .arg(data_dir)
        .arg("mcp")
        .env("RUST_LOG", "debug")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn mcp: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "missing stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "missing stderr".to_string())?;
    let guard = ChildGuard::new(child);

    let stderr_drainer = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = BufReader::new(stderr).read_to_end(&mut buf);
        buf.len()
    });

    let mut cli = StdioMcpClient {
        stdin: Some(stdin),
        reader: BufReader::new(stdout),
        next_id: 1,
    };
    let (_, init_resp) = cli.call_rpc("initialize", init_params("norma-eval-stdio"))?;
    if init_resp
        .pointer("/result/protocolVersion")
        .and_then(JsonValue::as_str)
        != Some(MCP_PROTOCOL_VERSION)
    {
        return Err(format!("unexpected protocolVersion: {init_resp}"));
    }
    cli.send_raw(&json_obj!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;

    let (_, list_resp) = cli.call_rpc("tools/list", json_obj!({}))?;
    let tools = list_resp
        .pointer("/result/tools")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "tools/list missing result.tools".to_string())?;
    let ast_nodes = validate_flat_schema_ast(tools)?;

    let blob_val = cli.call_tool(
        "mem_blob_put",
        json_obj!({
            "space_id": "g09-stdio",
            "kind": "text_utf8",
            "hint": "stdio_e2e_blob",
            "content": "hello from g09 stdio e2e test artifact"
        }),
    )?;
    let blob_id = str_field(&blob_val, "blob_id")?;
    let assert_val = cli.call_tool(
        "mem_assert",
        state_args(
            "g09-stdio",
            "svc:stdio_e2e",
            "verified_over_stdio",
            "g09:stdio",
            &[&blob_id],
        ),
    )?;
    let atom_id = assert_val
        .pointer("/atom/atom_id")
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing atom.atom_id: {assert_val}"))?;
    seed_kv_guards("g09-stdio", "g09:stdio_kv", |a| {
        cli.call_tool("mem_assert", a)
    })?;
    let _ = cli.call_tool(
        "mem_assert",
        state_args(
            "g09-stdio",
            "svc:stdio_tail_b",
            "tail_b_val",
            "g09:stdio_kv",
            &[],
        ),
    )?;

    let (c_a, stdio_kv_ratio) = run_kv_compile_triple(
        "g09-stdio",
        "svc:stdio_e2e verified_over_stdio",
        "svc:stdio_tail_b tail_b_val",
        "stdio mem_compile",
        |a| cli.call_tool("mem_compile", a),
    )?;
    let frame_id = str_field(&c_a, "frame_id")?;
    let full_text = c_a
        .get("full_text")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if !full_text.contains("verified_over_stdio") || !full_text.contains("@blob:") {
        return Err(format!("mem_compile missing atom or blob: {full_text}"));
    }

    let dv = cli.call_tool(
        "mem_deref",
        json_obj!({
            "space_id": "g09-stdio",
            "atom_ids": [(atom_id.clone())],
            "blob_ids": [blob_id],
            "include_provenance": true
        }),
    )?;
    if dv
        .get("atoms")
        .and_then(JsonValue::as_array)
        .map_or(0, Vec::len)
        != 1
        || dv
            .get("blobs")
            .and_then(JsonValue::as_array)
            .map_or(0, Vec::len)
            != 1
    {
        return Err(format!("mem_deref mismatch: {dv}"));
    }
    let tv = cli.call_tool(
        "mem_transition",
        json_obj!({
            "space_id": "g09-stdio",
            "atom_id": (atom_id.clone()),
            "expected_rev": 1u64,
            "action": "promote",
            "target_tier": "e3_axiom",
            "witness_kind": "principal_directive",
            "evidence_ref": "g09:promote"
        }),
    )?;
    if tv.pointer("/atom/tier").and_then(JsonValue::as_str) != Some("e3_axiom") {
        return Err(format!("promote failed: {tv}"));
    }
    let fv = cli.call_tool(
        "mem_feedback",
        json_obj!({
            "frame_id": frame_id,
            "cited_atoms": [(atom_id.clone())],
            "verdict": "verified_success",
            "evidence_ref": "g09:fb"
        }),
    )?;
    if !fv
        .get("cited_updated")
        .and_then(JsonValue::as_array)
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(atom_id.as_str())))
    {
        return Err(format!("mem_feedback missed atom: {fv}"));
    }
    let sv = cli.call_tool(
        "mem_status",
        json_obj!({ "space_id": "g09-stdio", "list_quarantined": true, "limit": 10u64 }),
    )?;
    if sv
        .get("total_atoms")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0)
        < 1
    {
        return Err(format!("total_atoms < 1: {sv}"));
    }

    cli.finish_and_check_trailing()?;
    let status = guard.wait()?;
    let stderr_bytes = stderr_drainer.join().unwrap_or(0);
    if !status.success() {
        return Err(format!("norma mcp non-zero exit: {status}"));
    }
    Ok((ast_nodes, stderr_bytes, stdio_kv_ratio))
}
