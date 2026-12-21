use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use norma_store::NormaStore;
use norma_store::importers::{AgentsSourceConfig, import_agent_sessions};

const OVERSIZED_BYTES: u64 = 16 * 1024 * 1024 + 4096;

fn read_all_blobs(store: &NormaStore) -> Vec<String> {
    let mut out = Vec::new();
    for bid in store.list_blob_ids() {
        if let Ok(sl) = store.get_blob_slice(&bid, 0, 512 * 1024) {
            out.push(String::from_utf8_lossy(&sl.data).into_owned());
        }
    }
    out
}

fn write_oversized_file(path: &Path, prefix: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    let mut file = File::create(path).expect("create oversized file");
    file.write_all(prefix).expect("write oversized prefix");
    file.set_len(OVERSIZED_BYTES)
        .expect("set oversized sparse length");
}

fn write_file(path: &Path, body: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, body).expect("write fixture file");
}

#[cfg(unix)]
#[test]
fn symlinked_agent_files_are_skipped_and_never_ingested() {
    use std::os::unix::fs::symlink;

    let fix = norma_store::TempDirGuard::new("norma-store-test").expect("fixture dir");
    let outside = norma_store::TempDirGuard::new("norma-store-test").expect("outside dir");
    let store_dir = norma_store::TempDirGuard::new("norma-store-test").expect("store dir");
    let store = NormaStore::open_dir(store_dir.path()).expect("open store");

    let sym_codex = format!("SYM_CANARY_{}", "codex_9101");
    let sym_claude = format!("SYM_CANARY_{}", "claude_9102");
    let sym_pi = format!("SYM_CANARY_{}", "pi_9103");
    let sym_t3_jsonl = format!("SYM_CANARY_{}", "t3_jsonl_9104");
    let sym_t3_md = format!("SYM_CANARY_{}", "t3_md_9105");
    let sym_bc = format!("SYM_CANARY_{}", "bc_json_9106");

    let out_codex = outside.path().join("outside_codex.jsonl");
    write_file(
        &out_codex,
        format!(
            "{{\"type\":\"session_meta\",\"timestamp\":\"2026-12-05T01:00:00Z\",\"payload\":{{\"id\":\"sym-codex-1\"}}}}\n\
             {{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":\"{sym_codex}\"}}}}\n"
        )
        .as_bytes(),
    );

    let out_claude = outside.path().join("outside_claude.jsonl");
    write_file(
        &out_claude,
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"sym-claude-1\",\"timestamp\":\"2026-12-05T02:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"{sym_claude}\"}}}}\n"
        )
        .as_bytes(),
    );

    let out_pi = outside.path().join("outside_pi.jsonl");
    write_file(
        &out_pi,
        format!(
            "{{\"type\":\"session\",\"id\":\"sym-pi-1\",\"timestamp\":\"2026-12-05T03:00:00Z\"}}\n\
             {{\"type\":\"message\",\"message\":{{\"role\":\"assistant\",\"content\":\"{sym_pi}\"}}}}\n"
        )
        .as_bytes(),
    );

    let out_t3_jsonl = outside.path().join("outside_t3.jsonl");
    write_file(
        &out_t3_jsonl,
        format!(
            "{{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-05T04:00:00Z\",\"content\":\"{sym_t3_jsonl}\"}}\n"
        )
        .as_bytes(),
    );

    let out_t3_md = outside.path().join("outside_t3.md");
    write_file(&out_t3_md, format!("# Leak\n{sym_t3_md}\n").as_bytes());

    let out_bc = outside.path().join("outside_bc.json");
    write_file(
        &out_bc,
        format!(
            "{{\"id\":\"sym-bc-1\",\"payload\":{{\"id\":\"sym-bc-1\",\"meta\":{{\"title\":\"Sym\"}},\"messages\":[{{\"role\":\"user\",\"text\":\"{sym_bc}\"}}]}}}}"
        )
        .as_bytes(),
    );

    let fp = fix.path();

    write_file(
        &fp.join("codex/sessions/valid.jsonl"),
        b"{\"type\":\"session_meta\",\"timestamp\":\"2026-12-05T01:00:00Z\",\"payload\":{\"id\":\"ok-codex-1\"}}\n\
          {\"type\":\"response_item\",\"payload\":{\"role\":\"user\",\"content\":\"VALID_CODEX_TURN\"}}\n",
    );
    symlink(&out_codex, fp.join("codex/sessions/symlinked.jsonl")).expect("symlink codex");

    write_file(
        &fp.join("claude_projects/proj/valid.jsonl"),
        b"{\"type\":\"user\",\"sessionId\":\"ok-claude-1\",\"timestamp\":\"2026-12-05T02:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"VALID_CLAUDE_TURN\"}}\n",
    );
    symlink(&out_claude, fp.join("claude_projects/proj/symlinked.jsonl")).expect("symlink claude");

    write_file(
        &fp.join("pi_sessions/valid.jsonl"),
        b"{\"type\":\"session\",\"id\":\"ok-pi-1\",\"timestamp\":\"2026-12-05T03:00:00Z\"}\n\
          {\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":\"VALID_PI_TURN\"}}\n",
    );
    symlink(&out_pi, fp.join("pi_sessions/symlinked.jsonl")).expect("symlink pi");

    write_file(
        &fp.join("t3_ag/hash1/antigravity-acp/brain/conv-ok/.system_generated/logs/transcript_full.jsonl"),
        b"{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-05T04:00:00Z\",\"content\":\"VALID_T3_TURN\"}\n",
    );
    let sym_t3_logs = fp.join("t3_ag/hash1/antigravity-acp/brain/conv-sym/.system_generated/logs");
    fs::create_dir_all(&sym_t3_logs).expect("mkdir sym t3 logs");
    symlink(&out_t3_jsonl, sym_t3_logs.join("transcript_full.jsonl")).expect("symlink t3 jsonl");
    symlink(
        &out_t3_md,
        fp.join("t3_ag/hash1/antigravity-acp/brain/conv-sym/artifact_sym.md"),
    )
    .expect("symlink t3 md");

    write_file(
        &fp.join("billion_context/anthropic/valid.json"),
        br#"{"id":"ok-bc-1","payload":{"id":"ok-bc-1","meta":{"title":"Valid BC"},"messages":[{"role":"user","text":"VALID_BC_TURN"}]}}"#,
    );
    symlink(&out_bc, fp.join("billion_context/anthropic/symlinked.json")).expect("symlink bc");

    let cfg = AgentsSourceConfig {
        codex_root: Some(fp.join("codex")),
        claude_projects_dir: Some(fp.join("claude_projects")),
        pi_sessions_dir: Some(fp.join("pi_sessions")),
        t3_antigravity_root: Some(fp.join("t3_ag")),
        ..AgentsSourceConfig::empty()
    };

    let stats = import_agent_sessions(&store, &cfg).expect("import_agent_sessions");
    assert_eq!(stats.len(), 4, "expected 4 agent sources: {stats:?}");

    let blobs = read_all_blobs(&store);
    let joined = blobs.join("\n");
    for expected in [
        "VALID_CODEX_TURN",
        "VALID_CLAUDE_TURN",
        "VALID_PI_TURN",
        "VALID_T3_TURN",
    ] {
        assert!(
            joined.contains(expected),
            "legitimate fixture missing from blobs: {expected}"
        );
    }

    let db_bytes = fs::read(store.db_path()).expect("read db");
    let wal_bytes = fs::read(norma_store::sidecar_wal_path(store.db_path())).unwrap_or_default();
    for forbidden in [
        &sym_codex,
        &sym_claude,
        &sym_pi,
        &sym_t3_jsonl,
        &sym_t3_md,
        &sym_bc,
    ] {
        assert!(
            !joined.contains(forbidden.as_str()),
            "symlinked content leaked into blobs: {forbidden}"
        );
        assert!(
            !db_bytes
                .windows(forbidden.len())
                .any(|w| w == forbidden.as_bytes()),
            "symlinked content leaked into db bytes: {forbidden}"
        );
        assert!(
            !wal_bytes
                .windows(forbidden.len())
                .any(|w| w == forbidden.as_bytes()),
            "symlinked content leaked into wal bytes: {forbidden}"
        );
    }

    assert!(store.doctor().expect("doctor").healthy);
}

#[test]
fn oversized_agent_files_are_skipped_while_legitimate_files_import() {
    let fix = norma_store::TempDirGuard::new("norma-store-test").expect("fixture dir");
    let store_dir = norma_store::TempDirGuard::new("norma-store-test").expect("store dir");
    let store = NormaStore::open_dir(store_dir.path()).expect("open store");
    let fp = fix.path();

    let big_codex = format!("OVERSIZED_CANARY_{}", "codex_8201");
    let big_claude = format!("OVERSIZED_CANARY_{}", "claude_8202");
    let big_pi = format!("OVERSIZED_CANARY_{}", "pi_8203");
    let big_t3_jsonl = format!("OVERSIZED_CANARY_{}", "t3_jsonl_8204");
    let big_t3_md = format!("OVERSIZED_CANARY_{}", "t3_md_8205");
    let big_bc = format!("OVERSIZED_CANARY_{}", "bc_json_8206");

    write_file(
        &fp.join("codex/sessions/small.jsonl"),
        b"{\"type\":\"session_meta\",\"timestamp\":\"2026-12-05T01:00:00Z\",\"payload\":{\"id\":\"small-codex-1\"}}\n\
          {\"type\":\"response_item\",\"payload\":{\"role\":\"user\",\"content\":\"SMALL_CODEX_OK\"}}\n",
    );
    write_oversized_file(
        &fp.join("codex/sessions/huge.jsonl"),
        format!(
            "{{\"type\":\"session_meta\",\"timestamp\":\"2026-12-05T01:00:00Z\",\"payload\":{{\"id\":\"huge-codex-1\"}}}}\n\
             {{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":\"{big_codex}\"}}}}\n"
        )
        .as_bytes(),
    );

    write_file(
        &fp.join("claude_projects/proj/small.jsonl"),
        b"{\"type\":\"user\",\"sessionId\":\"small-claude-1\",\"timestamp\":\"2026-12-05T02:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"SMALL_CLAUDE_OK\"}}\n",
    );
    write_oversized_file(
        &fp.join("claude_projects/proj/huge.jsonl"),
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"huge-claude-1\",\"timestamp\":\"2026-12-05T02:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"{big_claude}\"}}}}\n"
        )
        .as_bytes(),
    );

    write_file(
        &fp.join("pi_sessions/small.jsonl"),
        b"{\"type\":\"session\",\"id\":\"small-pi-1\",\"timestamp\":\"2026-12-05T03:00:00Z\"}\n\
          {\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":\"SMALL_PI_OK\"}}\n",
    );
    write_oversized_file(
        &fp.join("pi_sessions/huge.jsonl"),
        format!(
            "{{\"type\":\"session\",\"id\":\"huge-pi-1\",\"timestamp\":\"2026-12-05T03:00:00Z\"}}\n\
             {{\"type\":\"message\",\"message\":{{\"role\":\"assistant\",\"content\":\"{big_pi}\"}}}}\n"
        )
        .as_bytes(),
    );

    write_file(
        &fp.join("t3_ag/hash1/antigravity-acp/brain/conv-small/.system_generated/logs/transcript_full.jsonl"),
        b"{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-05T04:00:00Z\",\"content\":\"SMALL_T3_OK\"}\n",
    );
    write_oversized_file(
        &fp.join("t3_ag/hash1/antigravity-acp/brain/conv-huge/.system_generated/logs/transcript_full.jsonl"),
        format!(
            "{{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-05T04:00:00Z\",\"content\":\"{big_t3_jsonl}\"}}\n"
        )
        .as_bytes(),
    );
    write_oversized_file(
        &fp.join("t3_ag/hash1/antigravity-acp/brain/conv-small/huge_artifact.md"),
        format!("# Huge\n{big_t3_md}\n").as_bytes(),
    );

    write_file(
        &fp.join("billion_context/anthropic/small.json"),
        br#"{"id":"small-bc-1","payload":{"id":"small-bc-1","meta":{"title":"Small BC"},"messages":[{"role":"user","text":"SMALL_BC_OK"}]}}"#,
    );
    write_oversized_file(
        &fp.join("billion_context/anthropic/huge.json"),
        format!(
            "{{\"id\":\"huge-bc-1\",\"payload\":{{\"id\":\"huge-bc-1\",\"meta\":{{\"title\":\"Huge\"}},\"messages\":[{{\"role\":\"user\",\"text\":\"{big_bc}\"}}]}}}}"
        )
        .as_bytes(),
    );

    let cfg = AgentsSourceConfig {
        codex_root: Some(fp.join("codex")),
        claude_projects_dir: Some(fp.join("claude_projects")),
        pi_sessions_dir: Some(fp.join("pi_sessions")),
        t3_antigravity_root: Some(fp.join("t3_ag")),
        ..AgentsSourceConfig::empty()
    };

    let stats = import_agent_sessions(&store, &cfg).expect("import_agent_sessions");
    assert_eq!(stats.len(), 4, "expected 4 agent sources: {stats:?}");
    for st in &stats {
        assert!(
            st.nonfatal_errors >= 1,
            "expected oversized file skip to record nonfatal_error for {}: {st:?}",
            st.source_name
        );
    }

    let blobs = read_all_blobs(&store);
    let joined = blobs.join("\n");
    for expected in [
        "SMALL_CODEX_OK",
        "SMALL_CLAUDE_OK",
        "SMALL_PI_OK",
        "SMALL_T3_OK",
    ] {
        assert!(
            joined.contains(expected),
            "legitimate small fixture missing from blobs: {expected}"
        );
    }
    for forbidden in [
        &big_codex,
        &big_claude,
        &big_pi,
        &big_t3_jsonl,
        &big_t3_md,
        &big_bc,
    ] {
        assert!(
            !joined.contains(forbidden.as_str()),
            "oversized file content leaked into blobs: {forbidden}"
        );
    }

    assert!(store.doctor().expect("doctor").healthy);
}

fn assert_config_empty(cfg: &AgentsSourceConfig) {
    assert!(cfg.t3_state_db.is_none());
    assert!(cfg.t3_antigravity_root.is_none());
    assert!(cfg.codex_root.is_none());
    assert!(cfg.claude_projects_dir.is_none());
    assert!(cfg.pi_sessions_dir.is_none());
    assert!(cfg.billion_context_dir.is_none());
    assert!(cfg.orca_dir.is_none());
    assert!(cfg.alma_dir.is_none());
    assert!(cfg.dsh_dir.is_none());
    assert!(cfg.gemini_antigravity_dirs.is_empty());
    assert!(cfg.ops_console_dir.is_none());
    assert!(cfg.rtk_dir.is_none());
    assert!(cfg.legacy_tarballs.is_empty());
}

fn assert_config_matches_home(cfg: &AgentsSourceConfig, home: &Path) {
    assert!(cfg.t3_state_db.is_none());
    assert_eq!(
        cfg.t3_antigravity_root.as_deref(),
        Some(home.join(".t3/userdata/providers/antigravity").as_path())
    );
    assert_eq!(
        cfg.codex_root.as_deref(),
        Some(home.join(".codex").as_path())
    );
    assert_eq!(
        cfg.claude_projects_dir.as_deref(),
        Some(home.join(".claude/projects").as_path())
    );
    assert_eq!(
        cfg.pi_sessions_dir.as_deref(),
        Some(home.join(".pi/agent/sessions").as_path())
    );
    assert_eq!(
        cfg.billion_context_dir.as_deref(),
        Some(home.join(".local/share/billion-context/sessions").as_path())
    );
    assert_eq!(
        cfg.orca_dir.as_deref(),
        Some(home.join(".config/orca").as_path())
    );
    assert_eq!(
        cfg.alma_dir.as_deref(),
        Some(home.join(".config/alma").as_path())
    );
    assert_eq!(cfg.dsh_dir.as_deref(), Some(home.join(".dsh").as_path()));
    assert_eq!(
        cfg.gemini_antigravity_dirs,
        vec![
            home.join(".gemini/antigravity"),
            home.join(".gemini/antigravity-cli"),
        ]
    );
    assert_eq!(
        cfg.ops_console_dir.as_deref(),
        Some(home.join(".local/share/ops-console").as_path())
    );
    assert_eq!(
        cfg.rtk_dir.as_deref(),
        Some(home.join(".local/share/rtk").as_path())
    );
}

#[test]
fn host_defaults_derives_from_home_env_without_hardcoded_user() {
    match std::env::var("NORMA_TEST_HOST_DEFAULTS_MODE")
        .ok()
        .as_deref()
    {
        Some("custom") => {
            let expected_home = PathBuf::from(std::env::var_os("HOME").expect("custom HOME"));
            let cfg = AgentsSourceConfig::host_defaults();
            assert_config_matches_home(&cfg, &expected_home);
            assert_eq!(
                cfg.legacy_tarballs,
                vec![expected_home.join("backup-copilot-opencode-sample.tar.gz")]
            );
            return;
        }
        Some("unset") | Some("empty") => {
            let cfg = AgentsSourceConfig::host_defaults();
            assert_config_empty(&cfg);
            return;
        }
        _ => {}
    }

    let current = AgentsSourceConfig::host_defaults();
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        assert_config_matches_home(&current, &home);
    } else {
        assert_config_empty(&current);
    }

    let exe = std::env::current_exe().expect("current test binary");
    let custom_home = norma_store::TempDirGuard::new("norma-store-test").expect("custom home dir");
    write_file(
        &custom_home
            .path()
            .join("backup-copilot-opencode-sample.tar.gz"),
        b"",
    );

    let out_custom = Command::new(&exe)
        .args([
            "--exact",
            "host_defaults_derives_from_home_env_without_hardcoded_user",
        ])
        .env("NORMA_TEST_HOST_DEFAULTS_MODE", "custom")
        .env("HOME", custom_home.path())
        .output()
        .expect("run custom HOME child");
    assert!(
        out_custom.status.success(),
        "custom HOME child failed: {}",
        String::from_utf8_lossy(&out_custom.stderr)
    );

    let out_unset = Command::new(&exe)
        .args([
            "--exact",
            "host_defaults_derives_from_home_env_without_hardcoded_user",
        ])
        .env("NORMA_TEST_HOST_DEFAULTS_MODE", "unset")
        .env_remove("HOME")
        .output()
        .expect("run unset HOME child");
    assert!(
        out_unset.status.success(),
        "unset HOME child failed: {}",
        String::from_utf8_lossy(&out_unset.stderr)
    );

    let out_empty = Command::new(&exe)
        .args([
            "--exact",
            "host_defaults_derives_from_home_env_without_hardcoded_user",
        ])
        .env("NORMA_TEST_HOST_DEFAULTS_MODE", "empty")
        .env("HOME", "")
        .output()
        .expect("run empty HOME child");
    assert!(
        out_empty.status.success(),
        "empty HOME child failed: {}",
        String::from_utf8_lossy(&out_empty.stderr)
    );
}
