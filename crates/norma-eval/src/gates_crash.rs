use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use norma_core::json::JsonValue;
use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, NormaStore};

use crate::eval_json as json;

use crate::harness::{
    ChildGuard, GateOutcome, GateResult, TempWorkDir, execute_gate, locate_norma_binary,
};

struct IntegritySnapshot {
    ok: bool,
    event_count: u64,
    healthy: bool,
    chain_valid: bool,
    parity_ok: bool,
    live_hash: String,
    issues: JsonValue,
    first_mismatch: JsonValue,
}

fn inspect_store_integrity(dir: &Path, label: &str) -> Result<IntegritySnapshot, String> {
    let store = NormaStore::open_dir(dir).map_err(|e| format!("reopen {label}: {e}"))?;
    let doc = store.doctor().map_err(|e| format!("doctor {label}: {e}"))?;
    let chain = store
        .verify_event_chain()
        .map_err(|e| format!("chain {label}: {e}"))?;
    let parity = store
        .rebuild_projection_and_verify()
        .map_err(|e| format!("parity {label}: {e}"))?;
    Ok(IntegritySnapshot {
        ok: doc.healthy && chain.valid && parity.parity_ok,
        event_count: chain.event_count,
        healthy: doc.healthy,
        chain_valid: chain.valid,
        parity_ok: parity.parity_ok,
        live_hash: parity.live_projection_hash,
        issues: json!(doc.issues),
        first_mismatch: json!(parity.first_mismatch),
    })
}

fn seed_baseline(dir: &Path, space: &str) -> Result<(), String> {
    let store = NormaStore::open_dir(dir).map_err(|e| format!("open baseline: {e}"))?;
    for i in 0..10usize {
        let kind = AtomKind::State {
            subject: format!("svc:base_{i:02}"),
            slot: "ver".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(i64::try_from(i).unwrap_or(0)),
        };
        store
            .assert_atom(AssertRequest::new(
                space,
                ScopeKey::global(),
                kind,
                WitnessKind::ToolReceipt,
            ))
            .map_err(|e| format!("seed baseline {i}: {e}"))?;
    }
    Ok(())
}

fn truncate_half(raw: &[u8]) -> &[u8] {
    raw.get(..raw.len() / 2).unwrap_or(&[])
}

fn tamper_jsonl_payload(raw: &[u8]) -> Vec<u8> {
    let mut tampered = raw.to_vec();
    if let Some(byte) = tampered.iter_mut().find(|b| **b == b'b') {
        *byte = b'B';
    } else if let Some(byte) = tampered.iter_mut().find(|b| **b != b'\n' && **b != b'\r') {
        *byte ^= 0x01;
    }
    tampered
}

fn run_sigkill_burst(
    norma_bin: &Path,
    dir: &Path,
    space: &str,
    iter: usize,
) -> Result<Result<(usize, bool), GateOutcome>, String> {
    let mut child = Command::new(norma_bin)
        .arg("--data-dir")
        .arg(dir)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn norma mcp crash iter {iter}: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "missing child stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing child stdout".to_string())?;
    let mut guard = ChildGuard::new(child);

    let init_line = json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": { "protocolVersion": "2025-03-26", "clientInfo": { "name": "g07-crash-driver", "version": "0.1.0" } }
    });
    writeln!(stdin, "{init_line}").map_err(|e| format!("write init iter {iter}: {e}"))?;
    stdin
        .flush()
        .map_err(|e| format!("flush init iter {iter}: {e}"))?;

    let mut reader = BufReader::new(stdout);
    let mut init_resp = String::new();
    reader
        .read_line(&mut init_resp)
        .map_err(|e| format!("read init resp iter {iter}: {e}"))?;
    if !init_resp.contains("\"protocolVersion\"") {
        return Ok(Err(GateOutcome::fail(
            json!({ "iter": iter, "init_resp": init_resp }),
            "norma mcp did not answer initialize before crash burst",
        )));
    }

    let space_owned = space.to_string();
    let feeder = thread::spawn(move || {
        for k in 1..=200usize {
            let req = json!({
                "jsonrpc": "2.0", "id": k, "method": "tools/call",
                "params": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": space_owned, "kind": "state", "slot": "tick",
                        "subject": format!("svc:burst_{iter}_{k:03}"), "value_type": "int",
                        "value": k.to_string(), "witness_kind": "tool_receipt",
                        "evidence_ref": format!("burst:{iter}:{k}")
                    }
                }
            });
            if writeln!(stdin, "{req}").is_err() || stdin.flush().is_err() {
                break;
            }
        }
    });

    let target_acks = 6 + iter * 5;
    let (mut acks_seen, mut line_buf) = (0usize, String::new());
    while acks_seen < target_acks {
        line_buf.clear();
        if !matches!(reader.read_line(&mut line_buf), Ok(n) if n > 0) {
            break;
        }
        acks_seen += 1;
    }
    let kill_status = guard.sigkill_and_wait()?;
    let _ = feeder.join();
    Ok(Ok((acks_seen, !kill_status.success())))
}

#[must_use]
pub fn run_g07() -> GateResult {
    execute_gate(
        "G07",
        "Crash (SIGKILL), Rollback & Event-to-Projection Parity",
        || {
            let norma_bin = locate_norma_binary()?;
            let dir = TempWorkDir::new("g07")?;
            let space = "g07-crash";
            seed_baseline(dir.path(), space)?;

            let mut prev_events: u64 = 10;
            let mut iteration_reports = Vec::new();
            for iter in 0..4usize {
                let (acks_seen, killed_non_zero) =
                    match run_sigkill_burst(&norma_bin, dir.path(), space, iter)? {
                        Ok(v) => v,
                        Err(fail) => return Ok(fail),
                    };
                let st = inspect_store_integrity(dir.path(), &format!("iter {iter}"))?;
                let monotonic_ok = st.event_count >= prev_events.saturating_add(acks_seen as u64);
                prev_events = st.event_count;
                iteration_reports.push(json!({
                "iter": iter, "acks_before_sigkill": acks_seen, "killed_non_zero": killed_non_zero,
                "events_after_recovery": st.event_count, "doctor_healthy": st.healthy,
                "chain_valid": st.chain_valid,
                "projection_parity_ok": st.parity_ok,
            }));
                if !st.ok || !monotonic_ok {
                    return Ok(GateOutcome::fail(
                        json!({ "iterations": iteration_reports, "doctor_issues": st.issues, "first_mismatch": st.first_mismatch }),
                        format!(
                            "post-SIGKILL recovery failed at iter {iter}: doctor={}, chain={}, parity={}, monotonic={monotonic_ok}",
                            st.healthy, st.chain_valid, st.parity_ok
                        ),
                    ));
                }
            }

            let store =
                NormaStore::open_dir(dir.path()).map_err(|e| format!("reopen pre-import: {e}"))?;
            let baseline_hash = store
                .rebuild_projection_and_verify()
                .map_err(|e| format!("baseline parity: {e}"))?
                .live_projection_hash;
            let valid_jsonl = dir.path().join("valid.jsonl");
            store
                .export_jsonl(&valid_jsonl, None)
                .map_err(|e| format!("export valid jsonl: {e}"))?;
            let raw_jsonl = fs::read(&valid_jsonl).map_err(|e| format!("read valid jsonl: {e}"))?;

            for (file, bytes, key, msg) in [
                (
                    "truncated.jsonl",
                    truncate_half(&raw_jsonl).to_vec(),
                    "truncated_import_accepted",
                    "truncated JSONL import was unexpectedly accepted",
                ),
                (
                    "tampered.jsonl",
                    tamper_jsonl_payload(&raw_jsonl),
                    "tampered_import_accepted",
                    "tampered JSONL import was unexpectedly accepted",
                ),
            ] {
                let path = dir.path().join(file);
                fs::write(&path, bytes).map_err(|e| format!("write {file}: {e}"))?;
                if store.import_jsonl(&path, false).is_ok() {
                    return Ok(GateOutcome::fail(json!({ key: true }), msg));
                }
            }
            drop(store);

            let killed_bak = dir.path().join("killed_backup.seg");
            let bak_child = Command::new(&norma_bin)
                .arg("--data-dir")
                .arg(dir.path())
                .args(["export", "--format", "nmg1-backup", "--out"])
                .arg(&killed_bak)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("spawn norma export nmg1-backup: {e}"))?;
            let mut bak_guard = ChildGuard::new(bak_child);
            thread::sleep(Duration::from_millis(2));
            let _ = bak_guard.sigkill_and_wait();

            let fin = inspect_store_integrity(dir.path(), "final")?;
            let live_untouched = fin.live_hash == baseline_hash;
            let metrics = json!({
                "sigkill_iterations": iteration_reports.len(), "iterations": iteration_reports,
                "truncated_import_rejected": true, "tampered_import_rejected": true,
                "interrupted_backup_live_db_untouched": live_untouched,
                "final_event_count": fin.event_count, "final_doctor_healthy": fin.healthy,
                "final_projection_parity_ok": fin.parity_ok,
                "final_projection_hash": fin.live_hash,
            });
            if fin.ok && live_untouched {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "4 mid-burst SIGKILL crashes + interrupted backup/import survived cleanly ({} events, doctor=healthy, projection rebuild bit-exact)",
                        fin.event_count
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G07 final integrity check failed: healthy={}, chain={}, parity={}, live_untouched={live_untouched}",
                        fin.healthy, fin.chain_valid, fin.parity_ok
                    ),
                ))
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tamper_jsonl_payload_flips_b_fallback_and_empty() {
        assert_eq!(
            tamper_jsonl_payload(b"{\"body\":\"ok\"}\n"),
            b"{\"Body\":\"ok\"}\n"
        );
        let no_b = b"\n{\"k\":\"v\"}\n";
        let tampered = tamper_jsonl_payload(no_b);
        assert_eq!(tampered.len(), no_b.len());
        assert_ne!(tampered.as_slice(), no_b.as_slice());
        assert_eq!(tampered.first(), Some(&b'\n'));
        assert_eq!(tampered.last(), Some(&b'\n'));
        assert!(tamper_jsonl_payload(&[]).is_empty());
    }

    #[test]
    fn truncate_half_handles_even_odd_and_short_inputs() {
        assert_eq!(truncate_half(b"abcdef"), b"abc");
        assert_eq!(truncate_half(b"abcde"), b"ab");
        assert_eq!(truncate_half(b"a"), b"");
        assert_eq!(truncate_half(b""), b"");
    }

    #[test]
    fn seed_baseline_and_corrupt_import_rejection_preserve_projection_hash() -> Result<(), String> {
        let dir = TempWorkDir::new("g07-unit-corrupt")?;
        seed_baseline(dir.path(), "g07-unit")?;

        let before = inspect_store_integrity(dir.path(), "before")?;
        assert_eq!(before.event_count, 10);
        assert!(before.ok);
        assert!(!before.live_hash.is_empty());

        let store = NormaStore::open_dir(dir.path()).map_err(|e| format!("open: {e}"))?;
        let valid_path = dir.path().join("valid.jsonl");
        store
            .export_jsonl(&valid_path, None)
            .map_err(|e| format!("export: {e}"))?;
        let valid_bytes = fs::read(&valid_path).map_err(|e| format!("read: {e}"))?;
        assert!(!valid_bytes.is_empty());

        let trunc_path = dir.path().join("truncated.jsonl");
        fs::write(&trunc_path, truncate_half(&valid_bytes)).map_err(|e| format!("write: {e}"))?;
        assert!(store.import_jsonl(&trunc_path, false).is_err());

        let tamp_path = dir.path().join("tampered.jsonl");
        fs::write(&tamp_path, tamper_jsonl_payload(&valid_bytes))
            .map_err(|e| format!("write: {e}"))?;
        assert!(store.import_jsonl(&tamp_path, false).is_err());
        drop(store);

        let after = inspect_store_integrity(dir.path(), "after")?;
        assert_eq!(after.live_hash, before.live_hash);
        assert!(after.ok);
        Ok(())
    }
}
