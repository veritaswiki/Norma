use std::io::BufReader;
use std::path::{Path, PathBuf};

use crate::importers::distill::{DocKind, DocLifecycle};
use crate::importers::is_excluded_path;

use super::super::{
    EmitCtx, MAX_AGENT_IMPORT_FILE_BYTES, Res, SessionMeta, TurnAcc, dir_paths, file_name_str,
    jarr, js, jstr, jts, open_regular_file_checked, read_jsonl_values,
};

pub(in crate::importers::agents) fn import_t3_antigravity_acp(
    root: &Path,
    ctx: &mut EmitCtx<'_, '_>,
) -> Res<()> {
    let roots: Vec<PathBuf> = if root.join("brain").is_dir() {
        vec![root.to_path_buf()]
    } else {
        dir_paths(root)
            .map(|p| p.join("antigravity-acp"))
            .filter(|p| p.is_dir())
            .collect()
    };
    for r in roots {
        ingest_antigravity_root(&r, "antigravity_acp", ctx)?;
    }
    Ok(())
}

pub(in crate::importers::agents) fn import_gemini_antigravity(
    dirs: &[PathBuf],
    ctx: &mut EmitCtx<'_, '_>,
) -> Res<()> {
    for root in dirs {
        if is_excluded_path(root) || !root.is_dir() {
            continue;
        }
        ingest_antigravity_root(root, "gemini_antigravity", ctx)?;
    }
    Ok(())
}

fn ingest_antigravity_root(root: &Path, fam: &str, ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
    let mut dirs: Vec<PathBuf> = dir_paths(root.join("brain")).collect();
    dirs.sort();
    for cdir in dirs {
        let cid = file_name_str(&cdir);
        if is_excluded_path(&cdir) || !cdir.is_dir() || cid.is_empty() || cid.starts_with('.') {
            continue;
        }
        let logs = cdir.join(".system_generated").join("logs");
        let chosen = [
            logs.join("transcript_full.jsonl"),
            logs.join("transcript.jsonl"),
            cdir.join("transcript.jsonl"),
        ]
        .into_iter()
        .find(|p| p.is_file());
        if let Some(jp) = chosen
            && !is_excluded_path(&jp)
            && ctx.deduper.mark_session(&cid)
        {
            if let Some(file) = open_regular_file_checked(&jp, MAX_AGENT_IMPORT_FILE_BYTES) {
                let (mut acc, mut ts) = (TurnAcc::new(ctx.max_blob_bytes), None);
                read_jsonl_values(BufReader::new(file), |v| {
                    ts = ts.or_else(|| jts(v, "created_at"));
                    let role = match js(v, "type") {
                        "USER_INPUT" => "user",
                        "PLANNER_RESPONSE" => "assistant",
                        "SYSTEM_MESSAGE" => "system",
                        "ERROR_MESSAGE" => "error",
                        _ => match js(v, "source") {
                            "" => "event",
                            s => s,
                        },
                    };
                    let mut parts: Vec<String> = jstr(v, "content").into_iter().collect();
                    if let Some(e) = jstr(v, "error") {
                        parts.push(format!("error: {e}"));
                    }
                    let tcs = jarr(v, "tool_calls")
                        .iter()
                        .take(8)
                        .filter_map(|tc| jstr(tc, "name"));
                    parts.extend(tcs.map(|n| format!("tool:{n}")));
                    acc.push(role, parts.join("\n"), None)
                });
                ctx.sess(
                    fam,
                    cid.clone(),
                    SessionMeta::new(String::new(), None, ts),
                    acc.0,
                    false,
                )?;
            } else {
                ctx.flusher.stats.nonfatal_errors += 1;
            }
        }
        let mds: Vec<PathBuf> = dir_paths(&cdir)
            .filter(|p| {
                p.is_file()
                    && !is_excluded_path(p)
                    && p.extension().and_then(|e| e.to_str()) == Some("md")
            })
            .collect();
        ctx.md_docs(mds, fam, DocKind::Memory, false, |p| {
            let f = file_name_str(p);
            let tags = vec![fam.into(), "artifact".into()];
            (
                format!("artifact:{cid}:{f}"),
                SessionMeta::doc(f, None, None, DocLifecycle::Active, tags),
            )
        })?;
    }
    Ok(())
}
