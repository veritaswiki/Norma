use std::path::{Component, Path};

const BLOCKED_DIRS: &str = "secrets|ca|calls-v15|chrome-profile|.ovgit|co.nowledge.mem.desktop";
const BLOCKED_FILES: &str = "secrets.json|service.env|.env|auth.json|.credentials.yaml|.credentials.json|credentials.json|root.key|user.key|ov.conf|ovcli.conf|.claude.json|models.json|cloud-sync.json|native-local-storage.json|singletoncookie|logs_2.sqlite";
const BLOCKED_PREFIXES: &str = ".env.|auth_|ov.conf.bak|settings.json|mcp.json|mcp_config.json";
const BLOCKED_SUFFIXES: &str = ".pem|.key|.gob|.pass|-auth.json";
const BLOCKED_SUBSTRS: &str = "/.nowledge-mem/config.json|/.codex/config.toml";

#[must_use]
pub fn is_excluded_path(path: &Path) -> bool {
    let dir_hit = path.components().any(|c| match c {
        Component::ParentDir => true,
        Component::Normal(os) => {
            let s = os.to_string_lossy().to_ascii_lowercase();
            BLOCKED_DIRS.split('|').any(|d| d == s) || s.starts_with("auth_")
        }
        _ => false,
    });
    let name = path
        .file_name()
        .map_or_else(String::new, |f| f.to_string_lossy().to_ascii_lowercase());
    let full = path.to_string_lossy().to_ascii_lowercase();
    dir_hit
        || BLOCKED_FILES.split('|').any(|f| f == name)
        || BLOCKED_PREFIXES.split('|').any(|p| name.starts_with(p))
        || BLOCKED_SUFFIXES.split('|').any(|s| name.ends_with(s))
        || BLOCKED_SUBSTRS.split('|').any(|s| full.contains(s))
        || (name.starts_with('.') && name.contains("-key"))
        || full
            .split(".config/")
            .skip(1)
            .any(|tail| !tail.starts_with("orca/") && !tail.starts_with("alma/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_private_config_but_keeps_supported_session_sources() {
        for name in [
            ".tool-key.bak",
            "tool-auth.json",
            "cache.pass",
            ".config/tool/history.json",
        ] {
            assert!(is_excluded_path(Path::new(name)), "{name}");
        }
        for name in [
            ".config/orca/sessions.jsonl",
            ".config/alma/transcript.json",
            "project/keynote.md",
        ] {
            assert!(!is_excluded_path(Path::new(name)), "{name}");
        }
    }
}
