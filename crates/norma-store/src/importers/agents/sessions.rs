use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use norma_core::json::{JsonValue, parse_json};

use super::{
    EmitCtx, MAX_AGENT_IMPORT_FILE_BYTES, Res, SessionMeta, TurnAcc, collect_files_with_ext,
    file_stem_str, jopt, js, jstr, jts, lossy_bounded_lines, open_regular_file_checked,
    read_jsonl_values, turn,
};

#[path = "sessions_antigravity.rs"]
mod sessions_antigravity;
#[path = "sessions_json.rs"]
mod sessions_json;

pub(super) use sessions_antigravity::{import_gemini_antigravity, import_t3_antigravity_acp};
pub(super) use sessions_json::extract_json_text;

pub(super) fn import_codex(root: &Path, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    for sub in ["sessions", "archived_sessions"] {
        let dir = root.join(sub);
        if !dir.is_dir() {
            continue;
        }
        ctx.jsonl_sessions(
            &dir,
            "codex",
            |v, sid, meta, acc| {
                meta.created_at_ms = meta.created_at_ms.or_else(|| jts(v, "timestamp"));
                let (rt, p) = (js(v, "type"), v.get("payload").unwrap_or(&JsonValue::Null));
                if rt == "session_meta" {
                    if let Some(id) = jstr(p, "id") {
                        *sid = id;
                    }
                    meta.workspace = jstr(p, "cwd").or(meta.workspace.take());
                    true
                } else if rt == "response_item" || rt == "event_msg" {
                    let role = jopt(p, "role|type").unwrap_or_else(|| "event".into());
                    acc.push(role, extract_json_text(p), jstr(p, "name"))
                } else {
                    true
                }
            },
            |path, sid, _meta| {
                if sid.trim().is_empty() {
                    *sid = path.to_string_lossy().into_owned();
                }
            },
        )?;
    }
    Ok(())
}

pub(super) fn import_claude_code(dir: &Path, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    ctx.jsonl_sessions(
        dir,
        "claude_code",
        |v, sid, meta, acc| {
            let rt = js(v, "type");
            if matches!(
                rt,
                "api-request" | "api-request-blob" | "api-request-shape" | "cost-state"
            ) {
                return true;
            }
            if let Some(s) = jstr(v, "sessionId") {
                *sid = s;
            }
            meta.workspace = meta.workspace.take().or_else(|| jstr(v, "cwd"));
            meta.created_at_ms = meta.created_at_ms.or_else(|| jts(v, "timestamp"));
            if rt == "ai-title" {
                if let Some(t) = jstr(v, "title") {
                    meta.title = t;
                }
                true
            } else if matches!(rt, "user" | "assistant" | "system") {
                let msg = v.get("message").unwrap_or(v);
                let role = jstr(msg, "role").unwrap_or_else(|| rt.into());
                acc.push(role, extract_json_text(msg), None)
            } else {
                true
            }
        },
        |p, sid, _| {
            if p.parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
                == Some("subagents")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            {
                *sid = format!("{sid}__{stem}");
            }
        },
    )
}

pub(super) fn import_pi_sessions(dir: &Path, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    ctx.jsonl_sessions(
        dir,
        "pi",
        |v, sid, meta, acc| {
            meta.created_at_ms = meta.created_at_ms.or_else(|| jts(v, "timestamp"));
            match js(v, "type") {
                "session" | "session_info" => {
                    if let Some(id) = jstr(v, "id") {
                        *sid = id;
                    }
                    meta.workspace = jstr(v, "cwd").or(meta.workspace.take());
                    if let Some(n) = jstr(v, "name") {
                        meta.title = n;
                    }
                    true
                }
                "message" | "custom_message" => {
                    let msg = v.get("message").unwrap_or(v);
                    let role = jstr(msg, "role").unwrap_or_else(|| "assistant".into());
                    acc.push(role, extract_json_text(msg), None)
                }
                _ => true,
            }
        },
        |_, _, _| {},
    )
}

pub(super) fn import_dsh(dir: &Path, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    let sess = dir.join("sessions");
    if !sess.is_dir() {
        return Ok(());
    }
    for zf in collect_files_with_ext(&sess, "zstd", &mut ctx.flusher.stats) {
        let mut cmd = Command::new("zstd");
        cmd.args(["-dc", "--"])
            .arg(&zf)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(mut ch) = cmd.spawn() {
            if let Some(out) = ch.stdout.take() {
                parse_dsh_stream(BufReader::new(out), &zf, ctx)?;
            }
            let _ = ch.wait();
        } else {
            ctx.flusher.stats.nonfatal_errors += 1;
        }
    }
    for pf in collect_files_with_ext(&sess, "jsonl", &mut ctx.flusher.stats) {
        if let Some(file) = open_regular_file_checked(&pf, MAX_AGENT_IMPORT_FILE_BYTES) {
            parse_dsh_stream(BufReader::new(file), &pf, ctx)?;
        }
    }
    Ok(())
}

fn parse_dsh_stream<R: BufRead>(reader: R, src: &Path, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    let mut sid = src
        .parent()
        .and_then(|p| p.file_name())
        .or_else(|| src.file_stem())
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let (mut meta, mut acc) = (SessionMeta::default(), TurnAcc::new(ctx.max_blob_bytes));
    read_jsonl_values(reader, |v| {
        meta.created_at_ms = meta.created_at_ms.or_else(|| jts(v, "time|createdAt"));
        let ev = js(v, "type");
        match ev {
            "session" => {
                if let Some(id) = jstr(v, "id") {
                    sid = id;
                }
                meta.workspace = jstr(v, "cwd").or(meta.workspace.take());
                true
            }
            "session/title" => {
                if let Some(t) = v
                    .get("data")
                    .and_then(|d| d.get("title").or(Some(d)))
                    .and_then(JsonValue::as_str)
                {
                    meta.title = t.trim().into();
                }
                true
            }
            "user/message" | "assistant/message" | "tool/call" | "tool/result" => {
                let d = v.get("data").unwrap_or(v);
                let role = ev.split('/').next().unwrap_or("event");
                acc.push(role, extract_json_text(d), jopt(d, "name|tool"))
            }
            _ => true,
        }
    });
    ctx.sess("dsh", sid, meta, acc.0, true)
}

pub(super) fn import_ops_console(dir: &Path, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    let a2a = dir.join("a2a-sessions");
    if a2a.is_dir() {
        for jf in collect_files_with_ext(&a2a, "jsonl", &mut ctx.flusher.stats) {
            let sid = file_stem_str(&jf);
            let Some(file) = open_regular_file_checked(&jf, MAX_AGENT_IMPORT_FILE_BYTES) else {
                continue;
            };
            if sid.is_empty() || !ctx.deduper.mark_session(&sid) {
                continue;
            }
            let turns = lossy_bounded_lines(BufReader::new(file))
                .filter_map(|line| {
                    let t = line.trim();
                    let v = parse_json(t).ok()?;
                    let role = jopt(&v, "role|sender|type").unwrap_or_else(|| "a2a".into());
                    let text = extract_json_text(&v);
                    Some(turn(
                        role,
                        if text.is_empty() { t.into() } else { text },
                        None,
                    ))
                })
                .collect();
            let mut m = SessionMeta::new(String::new(), Some("ops-console".into()), None);
            m.space_id = Some("infra-lab".into());
            ctx.sess("ops_console_a2a", sid, m, turns, false)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "sessions_test.rs"]
mod tests;
