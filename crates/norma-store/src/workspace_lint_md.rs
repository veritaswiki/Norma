use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use norma_core::{RedactMode, Redactor};

use crate::error::StoreError;

use super::{BrokenWikilinkIssue, FrontmatterCollisionIssue, SecretPatternIssue};

const MAX_LINT_FILES: usize = 4_096;
const MAX_LINT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const SKIP_DIR_NAMES: &[&str] = &[".git", "target", "node_modules", ".norma", "dist", "build"];

pub(super) fn collect_markdown_files(root: &Path) -> Result<Vec<(String, PathBuf)>, StoreError> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= MAX_LINT_FILES {
            break;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if out.len() >= MAX_LINT_FILES {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.file_type().is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| SKIP_DIR_NAMES.contains(&name));
                if !skip {
                    stack.push(path);
                }
            } else if meta.file_type().is_file()
                && meta.len() <= MAX_LINT_FILE_BYTES
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                && let Ok(rel) = path.strip_prefix(root)
            {
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel_str, path));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub(super) fn build_wikilink_targets(files: &[(String, PathBuf)]) -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    for (rel, _) in files {
        let lower = rel.to_ascii_lowercase();
        targets.insert(lower.clone());
        if let Some(no_ext) = lower.strip_suffix(".md") {
            targets.insert(no_ext.to_string());
            if let Some(stem) = no_ext.rsplit('/').next()
                && !stem.is_empty()
            {
                targets.insert(stem.to_string());
            }
        }
    }
    targets
}

fn is_valid_yaml_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(super) fn lint_frontmatter_collisions(
    file: &str,
    content: &str,
    out: &mut Vec<FrontmatterCollisionIssue>,
) {
    let mut lines = content.lines().enumerate();
    let Some((_, first_raw)) = lines.next() else {
        return;
    };
    if first_raw.trim_end_matches('\r') != "---" {
        return;
    }

    let mut seen: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut closed = false;
    for (idx, raw) in lines {
        let line = raw.trim_end_matches('\r');
        if line == "---" || line == "..." {
            closed = true;
            break;
        }
        if line.is_empty() || line.starts_with([' ', '\t', '#']) {
            continue;
        }
        if let Some((key_raw, _)) = line.split_once(':') {
            let key = key_raw.trim();
            if is_valid_yaml_key(key) {
                seen.entry(key.to_string())
                    .or_default()
                    .push(idx.saturating_add(1));
            }
        }
    }
    if !closed {
        return;
    }
    for (key, line_nums) in seen {
        if line_nums.len() >= 2 {
            out.push(FrontmatterCollisionIssue {
                file: file.to_string(),
                key,
                lines: line_nums,
            });
        }
    }
}

fn detect_fence_marker(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

fn extract_wikilinks_from_line(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_inline_code = false;
    let mut code_tick_len = 0usize;
    let mut links = Vec::new();

    while i < bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'`' {
            let start = i;
            while bytes.get(i).copied() == Some(b'`') {
                i += 1;
            }
            let tick_len = i - start;
            if !in_inline_code {
                in_inline_code = true;
                code_tick_len = tick_len;
            } else if tick_len == code_tick_len {
                in_inline_code = false;
                code_tick_len = 0;
            }
            continue;
        }
        if !in_inline_code && b == b'[' && bytes.get(i + 1).copied() == Some(b'[') {
            let content_start = i + 2;
            let mut j = content_start;
            let mut found_end = None;
            while j + 1 < bytes.len() {
                if bytes.get(j).copied() == Some(b']') && bytes.get(j + 1).copied() == Some(b']') {
                    found_end = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found_end {
                if let Some(inner) = line.get(content_start..end) {
                    links.push(inner.to_string());
                }
                i = end + 2;
                continue;
            }
        }
        i += 1;
    }
    links
}

pub(super) fn lint_wikilinks(
    file: &str,
    content: &str,
    valid_targets: &BTreeSet<String>,
    out: &mut Vec<BrokenWikilinkIssue>,
) {
    let mut active_fence: Option<(char, usize)> = None;
    for (idx, raw) in content.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = active_fence {
            if let Some((ch, len)) = detect_fence_marker(trimmed)
                && ch == fence_ch
                && len >= fence_len
            {
                active_fence = None;
            }
            continue;
        }
        if let Some(marker) = detect_fence_marker(trimmed) {
            active_fence = Some(marker);
            continue;
        }
        for raw_link in extract_wikilinks_from_line(line) {
            let before_alias = raw_link
                .split_once('|')
                .map_or(raw_link.as_str(), |(t, _)| t);
            let before_heading = before_alias
                .split_once('#')
                .map_or(before_alias, |(t, _)| t);
            let target = before_heading.trim();
            if target.is_empty() {
                continue;
            }
            let normalized = target
                .replace('\\', "/")
                .trim_start_matches("./")
                .trim_start_matches('/')
                .to_ascii_lowercase();
            let without_ext = normalized.strip_suffix(".md").unwrap_or(&normalized);
            if !valid_targets.contains(&normalized) && !valid_targets.contains(without_ext) {
                out.push(BrokenWikilinkIssue {
                    file: file.to_string(),
                    line: idx.saturating_add(1),
                    raw_link: format!("[[{raw_link}]]"),
                    target: target.to_string(),
                });
            }
        }
    }
}

pub(super) fn lint_secrets(file: &str, content: &str, out: &mut Vec<SecretPatternIssue>) {
    if let Ok(outcome) = Redactor::global().scan_and_redact(file, content, RedactMode::Redact)
        && !outcome.hits.is_empty()
    {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for hit in outcome.hits {
            *counts.entry(hit.rule_id).or_insert(0) += 1;
        }
        for (rule_id, hit_count) in counts {
            out.push(SecretPatternIssue {
                file: file.to_string(),
                rule_id,
                hit_count,
            });
        }
    }
}
