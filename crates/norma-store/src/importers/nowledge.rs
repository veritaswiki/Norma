use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use norma_core::json::JsonValue;

use crate::NormaStore;
use crate::importers::agents::{
    EmitCtx, Res, SessionMeta, collect_files_with_ext, jarr, jbool, jopt, js, jstr, jtrim, jts,
    run_source,
};
use crate::importers::distill::{DocKind, DocLifecycle};
use crate::importers::{ImportDeduper, SourceImportStats};

#[path = "nowledge_http.rs"]
mod http;

pub(crate) use http::loopback_http_get_json;
use http::{WIKI_ACCEPT, extract_wiki_page_markdown, loopback_http_get_raw, url_encode_query_val};

const MAX_API_PAGES: usize = 1_000;

#[derive(Clone, Debug)]
pub struct NowledgeSourceConfig {
    pub content_db_path: Option<PathBuf>,
    pub working_memory_dir: Option<PathBuf>,
    pub api_base_url: Option<String>,
    pub spaces: Vec<String>,
    pub http_timeout_ms: u64,
    pub include_threads: bool,
    pub include_chunks: bool,
    pub include_api: bool,
}

impl Default for NowledgeSourceConfig {
    fn default() -> Self {
        Self::host_defaults()
    }
}

impl NowledgeSourceConfig {
    #[must_use]
    pub fn host_defaults() -> Self {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            content_db_path: None,
            working_memory_dir: home.map(|h| h.join("ai-now")),
            api_base_url: Some("http://127.0.0.1:14242".into()),
            spaces: vec!["default".into()],
            http_timeout_ms: 5_000,
            include_threads: true,
            include_chunks: true,
            include_api: true,
        }
    }

    #[must_use]
    pub fn offline_db_only(content_db_path: PathBuf) -> Self {
        Self {
            content_db_path: Some(content_db_path),
            working_memory_dir: None,
            api_base_url: None,
            spaces: vec!["default".into()],
            http_timeout_ms: 3_000,
            include_api: false,
            ..Self::host_defaults()
        }
    }
}

fn ndoc(
    ctx: &mut EmitCtx<'_, '_>,
    k: DocKind,
    sid: String,
    m: SessionMeta,
    body: String,
) -> Res<()> {
    ctx.doc("nowledge", k, sid, m, body)
}

fn jmeta(
    v: &JsonValue,
    tk: &str,
    sk: &str,
    tsk: &str,
    lc: DocLifecycle,
    tags: Vec<String>,
) -> SessionMeta {
    SessionMeta::doc(
        jopt(v, tk).unwrap_or_default(),
        jopt(v, sk),
        jts(v, tsk),
        lc,
        tags,
    )
}

pub(crate) fn import_nowledge_with_deduper(
    store: &NormaStore,
    cfg: &NowledgeSourceConfig,
    deduper: &mut ImportDeduper,
    chunk: usize,
    max_blob: usize,
) -> Res<SourceImportStats> {
    run_source(store, "nowledge_mem", deduper, chunk, max_blob, |ctx| {
        if cfg.include_api
            && let Some(ref base) = cfg.api_base_url
            && !base.trim().is_empty()
        {
            Api(base, Duration::from_millis(cfg.http_timeout_ms.max(500)))
                .import(&cfg.spaces, ctx)?;
        }
        if let Some(ref wm) = cfg.working_memory_dir
            && wm.is_dir()
        {
            let files = collect_files_with_ext(wm, "md", &mut ctx.flusher.stats);
            ctx.md_docs(files, "nowledge", DocKind::WorkingMemory, true, |p| {
                let rel = p
                    .strip_prefix(wm)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .into_owned();
                let lc = if rel.contains("archive") {
                    DocLifecycle::Archived
                } else {
                    DocLifecycle::Active
                };
                let tags = vec!["working_memory".into()];
                (
                    format!("wmfile:{rel}"),
                    SessionMeta::doc(rel, None, None, lc, tags),
                )
            })?;
        }
        Ok(())
    })
}

struct Api<'a>(&'a str, Duration);

impl Api<'_> {
    fn arr(&self, p: &str, k: &str) -> Vec<JsonValue> {
        loopback_http_get_json(self.0, p, self.1)
            .ok()
            .and_then(|v| v.get(k)?.as_array().cloned())
            .unwrap_or_default()
    }

    fn pages(
        &self,
        key: &str,
        count_err: bool,
        ctx: &mut EmitCtx<'_, '_>,
        path_fn: impl Fn(usize) -> String,
        mut f: impl FnMut(&mut EmitCtx<'_, '_>, usize, &JsonValue) -> Res<()>,
    ) -> Res<()> {
        let mut off = 0_usize;
        for _ in 0..MAX_API_PAGES {
            let Ok(v) = loopback_http_get_json(self.0, &path_fn(off), self.1) else {
                ctx.flusher.stats.nonfatal_errors += u64::from(count_err);
                break;
            };
            let items = jarr(&v, key);
            if items.is_empty() {
                break;
            }
            for (idx, item) in items.iter().enumerate() {
                f(ctx, off.saturating_add(idx), item)?;
            }
            off = off.saturating_add(items.len());
            let more = v
                .pointer("/pagination/has_more")
                .and_then(JsonValue::as_bool)
                .unwrap_or_else(|| {
                    v.get("total")
                        .and_then(JsonValue::as_u64)
                        .is_some_and(|t| u64::try_from(off).is_ok_and(|o| o < t))
                });
            if !more {
                break;
            }
        }
        Ok(())
    }

    fn import(&self, cfg_spaces: &[String], ctx: &mut EmitCtx<'_, '_>) -> Res<()> {
        let mut spaces: BTreeSet<String> = cfg_spaces
            .iter()
            .map(|s| s.trim().into())
            .filter(|s: &String| !s.is_empty())
            .collect();
        if spaces.is_empty() {
            spaces.insert("default".into());
        }
        for sp in &self.arr("/spaces", "spaces") {
            spaces.extend(jopt(sp, "id|key"));
        }
        for sp in &spaces {
            let enc = url_encode_query_val(sp);
            let mp = |o| format!("/memories?space_id={enc}&state=all&limit=100&offset={o}");
            self.pages("memories", true, ctx, mp, |ctx, off, m| {
                let ut = jtrim(m, "unit_type").to_ascii_lowercase();
                let kind = match (jbool(m, "is_crystal"), ut.as_str()) {
                    (true, _) => DocKind::Crystal,
                    (_, "procedure") => DocKind::Skill,
                    (_, "preference") => DocKind::Preference,
                    (_, "event") => DocKind::Event,
                    _ => DocKind::Memory,
                };
                let sid = jstr(m, "id")
                    .map_or_else(|| format!("mem:{sp}:{off}"), |id| format!("mem:{id}"));
                let lc = parse_lifecycle(m, "lifecycle_state", DocLifecycle::Active);
                let mut meta = jmeta(m, "title", "space_id", "created_at|time", lc, vec![ut]);
                meta.space_id = meta.space_id.or_else(|| Some(sp.clone()));
                ndoc(ctx, kind, sid, meta, jtrim(m, "content"))
            })?;
            let wp = format!("/agent/working-memory?space_id={enc}");
            if let Ok(v) = loopback_http_get_json(self.0, &wp, self.1)
                && jbool(&v, "exists")
                && let Some(body) = jstr(&v, "content")
            {
                let d = js(&v, "date").trim();
                let title = format!("working_memory:{sp}:{d}");
                let tags = vec!["working_memory".into()];
                let m = SessionMeta::doc(
                    title,
                    Some(sp.clone()),
                    jts(&v, "updated_at"),
                    DocLifecycle::Active,
                    tags,
                );
                ndoc(ctx, DocKind::WorkingMemory, format!("wm:{sp}:{d}"), m, body)?;
            }
        }
        for r in &self.arr("/settings/rules", "rules") {
            let lc = parse_lifecycle(r, "status", DocLifecycle::Draft);
            let m = jmeta(
                r,
                "title",
                "spaceId|space_id",
                "updatedAt|createdAt",
                lc,
                jvec(r, "tags"),
            );
            ndoc(
                ctx,
                DocKind::Rule,
                format!("rule:{}", jtrim(r, "id")),
                m,
                jtrim(r, "body"),
            )?;
        }
        for sk in &self.arr("/skills", "skills") {
            let body: Vec<String> = "headline|description|pitch|rationale|verification"
                .split('|')
                .filter_map(|f| jstr(sk, f).map(|s| format!("## {f}\n{s}")))
                .collect();
            let lc = if matches!(
                jtrim(sk, "stage").to_ascii_lowercase().as_str(),
                "archived" | "deprecated"
            ) {
                DocLifecycle::Archived
            } else {
                DocLifecycle::Active
            };
            let m = jmeta(
                sk,
                "title|name",
                "space_id",
                "updated_at",
                lc,
                jvec(sk, "triggers"),
            );
            ndoc(
                ctx,
                DocKind::Skill,
                format!("skill:{}", jtrim(sk, "id")),
                m,
                body.join("\n\n"),
            )?;
        }
        let sp = |o| format!("/sources?limit=100&offset={o}");
        self.pages("sources", false, ctx, sp, |ctx, _, s| {
            let (sum, fp) = (js(s, "summary").trim(), js(s, "file_path").trim());
            let body = match (sum.is_empty(), fp.is_empty()) {
                (false, false) => format!("path: {fp}\n{sum}"),
                (false, true) => sum.into(),
                (true, false) => format!("source file: {fp}"),
                (true, true) => return Ok(()),
            };
            let lc = parse_lifecycle(s, "lifecycle_state", DocLifecycle::Active);
            let m = jmeta(
                s,
                "original_name",
                "space_id",
                "updated_at",
                lc,
                vec!["source".into()],
            );
            ndoc(
                ctx,
                DocKind::Resource,
                format!("srcmeta:{}", jtrim(s, "id")),
                m,
                body,
            )
        })?;
        for c in &self.arr("/library/wiki-index", "communities") {
            let (cid, name, mut body) = (
                json_id_str(c, "community_id"),
                jtrim(c, "name"),
                jtrim(c, "summary"),
            );
            let wp = format!("/library/wiki-page/topic/{}", url_encode_query_val(&cid));
            if !cid.is_empty()
                && let Ok((ct, raw)) = loopback_http_get_raw(self.0, &wp, WIKI_ACCEPT, self.1)
                && let Some(md) = extract_wiki_page_markdown(&ct, &raw)
            {
                body = md;
            }
            if !body.trim().is_empty() {
                let sid = format!("wiki:{}", if cid.is_empty() { &name } else { &cid });
                let m = SessionMeta::doc(
                    name,
                    None,
                    jts(c, "updated_at"),
                    DocLifecycle::Active,
                    vec!["wiki".into()],
                );
                ndoc(ctx, DocKind::Wiki, sid, m, body)?;
            }
        }
        Ok(())
    }
}

fn jvec(v: &JsonValue, key: &str) -> Vec<String> {
    jarr(v, key)
        .iter()
        .filter_map(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_lifecycle(v: &JsonValue, key: &str, default_lc: DocLifecycle) -> DocLifecycle {
    let rep = v
        .get("metadata")
        .and_then(|m| jstr(m, "superseded_by"))
        .or_else(|| jstr(v, "superseded_by"));
    match jtrim(v, key).to_ascii_lowercase().as_str() {
        "active" => DocLifecycle::Active,
        "deprecated" => DocLifecycle::Deprecated,
        "archived" => DocLifecycle::Archived,
        "superseded" => DocLifecycle::Superseded { replaced_by: rep },
        "draft" => DocLifecycle::Draft,
        _ if v.get("is_latest").and_then(JsonValue::as_bool) == Some(false) => {
            DocLifecycle::Superseded { replaced_by: rep }
        }
        _ => default_lc,
    }
}

fn json_id_str(v: &JsonValue, key: &str) -> String {
    match v.get(key) {
        Some(JsonValue::String(s)) => s.trim().into(),
        Some(JsonValue::Number(n)) => n
            .as_u64()
            .map(|u| u.to_string())
            .or_else(|| n.as_i64().map(|i| i.to_string()))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "nowledge_test.rs"]
mod tests;
