use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use norma_core::ScopeKey;
use norma_core::json::JsonValue;

use crate::NormaStore;
use crate::error::StoreError;
use crate::importers::distill::{
    DocKind, DocLifecycle, DocumentInput, SessionInput, SessionTurn, distill_document,
    distill_session,
};
use crate::importers::{BatchFlusher, ImportDeduper, SourceImportStats};

mod io_util;
mod sessions;

pub(super) use io_util::{
    MAX_AGENT_IMPORT_FILE_BYTES, dir_paths, lossy_bounded_lines, open_regular_file_checked,
    read_jsonl_values, read_regular_file_to_string_bounded,
};
pub(crate) use io_util::{
    collect_files_with_ext, file_name_str, file_stem_str, jarr, jbool, jopt, js, jstr, jtrim, jts,
};

pub(crate) type Res<T> = Result<T, StoreError>;

const TAR_PFX: &str = "backup-copilot-opencode-|backup-hermes-config-|backup-openclaw-config-";

#[derive(Clone, Debug, Default)]
pub struct AgentsSourceConfig {
    pub t3_state_db: Option<PathBuf>,
    pub t3_antigravity_root: Option<PathBuf>,
    pub codex_root: Option<PathBuf>,
    pub claude_projects_dir: Option<PathBuf>,
    pub pi_sessions_dir: Option<PathBuf>,
    pub billion_context_dir: Option<PathBuf>,
    pub orca_dir: Option<PathBuf>,
    pub alma_dir: Option<PathBuf>,
    pub dsh_dir: Option<PathBuf>,
    pub gemini_antigravity_dirs: Vec<PathBuf>,
    pub ops_console_dir: Option<PathBuf>,
    pub rtk_dir: Option<PathBuf>,
    pub legacy_tarballs: Vec<PathBuf>,
}

impl AgentsSourceConfig {
    #[must_use]
    pub fn host_defaults() -> Self {
        let Some(home) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        else {
            return Self::empty();
        };
        let mut tars: Vec<PathBuf> = dir_paths(&home)
            .filter(|p| {
                let n = file_name_str(p);
                n.ends_with(".tar.gz") && TAR_PFX.split('|').any(|k| n.starts_with(k))
            })
            .collect();
        tars.sort();
        let h = |r: &str| Some(home.join(r));
        Self {
            t3_state_db: None,
            t3_antigravity_root: h(".t3/userdata/providers/antigravity"),
            codex_root: h(".codex"),
            claude_projects_dir: h(".claude/projects"),
            pi_sessions_dir: h(".pi/agent/sessions"),
            billion_context_dir: h(".local/share/billion-context/sessions"),
            orca_dir: h(".config/orca"),
            alma_dir: h(".config/alma"),
            dsh_dir: h(".dsh"),
            gemini_antigravity_dirs: vec![
                home.join(".gemini/antigravity"),
                home.join(".gemini/antigravity-cli"),
            ],
            ops_console_dir: h(".local/share/ops-console"),
            rtk_dir: h(".local/share/rtk"),
            legacy_tarballs: tars,
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }
}

pub(crate) fn import_agents_with_deduper(
    store: &NormaStore,
    c: &AgentsSourceConfig,
    deduper: &mut ImportDeduper,
    chunk: usize,
    max_blob: usize,
) -> Res<Vec<SourceImportStats>> {
    use sessions::*;
    type OneFn = fn(&Path, &mut EmitCtx<'_, '_>) -> Res<()>;
    type ManyFn = fn(&[PathBuf], &mut EmitCtx<'_, '_>) -> Res<()>;
    let mut out = Vec::new();
    let singles: [(&Option<PathBuf>, bool, &str, OneFn); 6] = [
        (
            &c.t3_antigravity_root,
            false,
            "t3_antigravity_acp",
            import_t3_antigravity_acp,
        ),
        (&c.codex_root, false, "codex", import_codex),
        (
            &c.claude_projects_dir,
            false,
            "claude_code",
            import_claude_code,
        ),
        (
            &c.pi_sessions_dir,
            false,
            "pi_coding_agent",
            import_pi_sessions,
        ),
        (&c.dsh_dir, false, "deepseek_harness_dsh", import_dsh),
        (&c.ops_console_dir, false, "ops_console", import_ops_console),
    ];
    for (opt, is_file, name, handler) in singles {
        if let Some(p) = opt
            && if is_file { p.is_file() } else { p.is_dir() }
        {
            out.push(run_source(store, name, deduper, chunk, max_blob, |x| {
                handler(p, x)
            })?);
        }
    }
    let multis: [(&[PathBuf], bool, &str, ManyFn); 1] = [(
        &c.gemini_antigravity_dirs,
        false,
        "gemini_antigravity",
        import_gemini_antigravity,
    )];
    for (paths, is_file, name, handler) in multis {
        let keep: Vec<PathBuf> = paths
            .iter()
            .filter(|p| if is_file { p.is_file() } else { p.is_dir() })
            .cloned()
            .collect();
        if !keep.is_empty() {
            out.push(run_source(store, name, deduper, chunk, max_blob, |x| {
                handler(&keep, x)
            })?);
        }
    }
    Ok(out)
}

pub(crate) fn run_source(
    store: &NormaStore,
    name: &str,
    deduper: &mut ImportDeduper,
    chunk: usize,
    max_blob_bytes: usize,
    f: impl FnOnce(&mut EmitCtx<'_, '_>) -> Res<()>,
) -> Res<SourceImportStats> {
    let start = Instant::now();
    let mut flusher = BatchFlusher::new(store, name, chunk);
    f(&mut EmitCtx {
        flusher: &mut flusher,
        deduper,
        max_blob_bytes,
    })?;
    flusher.finish(start)
}

#[derive(Default)]
pub(crate) struct SessionMeta {
    pub(crate) family: Option<String>,
    pub(crate) space_id: Option<String>,
    pub(crate) workspace: Option<String>,
    pub(crate) title: String,
    pub(crate) created_at_ms: Option<i64>,
    pub(crate) lifecycle: DocLifecycle,
    pub(crate) exclude: bool,
    pub(crate) tags: Vec<String>,
}

impl SessionMeta {
    pub(crate) fn new(
        title: String,
        workspace: Option<String>,
        created_at_ms: Option<i64>,
    ) -> Self {
        Self {
            title,
            workspace,
            created_at_ms,
            ..Self::default()
        }
    }

    pub(crate) fn doc(
        title: String,
        space_id: Option<String>,
        created_at_ms: Option<i64>,
        lifecycle: DocLifecycle,
        tags: Vec<String>,
    ) -> Self {
        Self {
            title,
            space_id,
            created_at_ms,
            lifecycle,
            tags,
            ..Self::default()
        }
    }
}

pub(crate) fn turn(
    role: impl Into<String>,
    text: String,
    tool_name: Option<String>,
) -> SessionTurn {
    SessionTurn {
        role: role.into(),
        text,
        tool_name,
    }
}

pub(super) struct TurnAcc(pub(super) Vec<SessionTurn>, usize, usize);
impl TurnAcc {
    pub(super) fn new(max_blob: usize) -> Self {
        Self(Vec::new(), 0, max_blob.saturating_mul(2))
    }
    pub(super) fn push(
        &mut self,
        role: impl Into<String>,
        text: String,
        tool: Option<String>,
    ) -> bool {
        if !text.trim().is_empty() && self.1 < self.2 {
            self.1 = self.1.saturating_add(text.len());
            self.0.push(turn(role, text, tool));
        }
        self.1 < self.2
    }
}

pub(crate) struct EmitCtx<'a, 'b> {
    pub(crate) flusher: &'a mut BatchFlusher<'b>,
    pub(crate) deduper: &'a mut ImportDeduper,
    pub(crate) max_blob_bytes: usize,
}

impl EmitCtx<'_, '_> {
    pub(crate) fn sess(
        &mut self,
        fam: &str,
        sid: String,
        m: SessionMeta,
        turns: Vec<SessionTurn>,
        dedup: bool,
    ) -> Res<()> {
        if dedup && (turns.is_empty() || !self.deduper.mark_session(&sid)) {
            self.flusher.stats.skipped_deduped += u64::from(!turns.is_empty());
            return Ok(());
        }
        let inp = SessionInput {
            agent_family: m.family.unwrap_or_else(|| fam.into()),
            session_id: sid,
            space_id: m.space_id,
            workspace: m.workspace,
            title: m.title,
            created_at_ms: m.created_at_ms,
            turns,
            exclude_from_distillation: m.exclude,
            max_blob_bytes: self.max_blob_bytes,
        };
        if let Some(item) = distill_session(inp) {
            self.flusher.stats.sessions_processed += 1;
            self.flusher.push(item)?;
        }
        Ok(())
    }

    pub(crate) fn doc(
        &mut self,
        fam: &str,
        kind: DocKind,
        sid: String,
        m: SessionMeta,
        content: String,
    ) -> Res<()> {
        if content.trim().is_empty() && m.title.trim().is_empty() {
            return Ok(());
        }
        if !self.deduper.mark_doc_content(&m.title, &content) {
            self.flusher.stats.skipped_deduped += 1;
            return Ok(());
        }
        let doc = DocumentInput {
            source_family: fam.into(),
            doc_kind: kind,
            source_id: sid,
            space_id: m.space_id,
            scope: ScopeKey {
                workspace: m.workspace,
                ..ScopeKey::global()
            },
            title: m.title,
            content,
            tags: m.tags,
            created_at_ms: m.created_at_ms,
            lifecycle: m.lifecycle,
            witness_override: None,
            max_blob_bytes: self.max_blob_bytes,
        };
        if let Some(item) = distill_document(doc) {
            self.flusher.stats.docs_processed += 1;
            self.flusher.push(item)?;
        }
        Ok(())
    }

    pub(crate) fn md_docs(
        &mut self,
        paths: Vec<PathBuf>,
        fam: &str,
        kind: DocKind,
        count_err: bool,
        mut f: impl FnMut(&Path) -> (String, SessionMeta),
    ) -> Res<()> {
        for p in paths {
            let Some(body) = read_regular_file_to_string_bounded(&p, MAX_AGENT_IMPORT_FILE_BYTES)
            else {
                self.flusher.stats.nonfatal_errors += u64::from(count_err);
                continue;
            };
            let (sid, m) = f(&p);
            self.doc(fam, kind, sid, m, body)?;
        }
        Ok(())
    }

    pub(super) fn jsonl_sessions(
        &mut self,
        dir: &Path,
        fam: &str,
        mut on_val: impl FnMut(&JsonValue, &mut String, &mut SessionMeta, &mut TurnAcc) -> bool,
        mut on_end: impl FnMut(&Path, &mut String, &mut SessionMeta),
    ) -> Res<()> {
        for p in collect_files_with_ext(dir, "jsonl", &mut self.flusher.stats) {
            let Some(f) = open_regular_file_checked(&p, MAX_AGENT_IMPORT_FILE_BYTES) else {
                self.flusher.stats.nonfatal_errors += 1;
                continue;
            };
            let (mut sid, mut m, mut acc) = (
                file_stem_str(&p),
                SessionMeta::default(),
                TurnAcc::new(self.max_blob_bytes),
            );
            read_jsonl_values(BufReader::new(f.take(MAX_AGENT_IMPORT_FILE_BYTES)), |v| {
                on_val(v, &mut sid, &mut m, &mut acc)
            });
            on_end(&p, &mut sid, &mut m);
            self.sess(fam, sid, m, acc.0, true)?;
        }
        Ok(())
    }
}
