use std::fs::{self, File};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use norma_core::json::{JsonValue, parse_json};

use crate::importers::distill::parse_timestamp_ms;
use crate::importers::{SourceImportStats, is_excluded_path};

pub(in crate::importers) const MAX_JSONL_LINE_BYTES: usize = 2 * 1024 * 1024;
pub(in crate::importers) const MAX_AGENT_IMPORT_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub(in crate::importers) fn open_regular_file_checked(path: &Path, max_bytes: u64) -> Option<File> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = File::open(path).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.file_type().is_file() || fmeta.len() > max_bytes {
        return None;
    }
    Some(file)
}

pub(in crate::importers) fn read_regular_file_to_string_bounded(
    path: &Path,
    max_bytes: u64,
) -> Option<String> {
    let file = open_regular_file_checked(path, max_bytes)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if u64::try_from(buf.len()).ok().is_none_or(|n| n > max_bytes) {
        return None;
    }
    String::from_utf8(buf).ok()
}

pub(in crate::importers) struct LossyBoundedLines<R>(R, Vec<u8>);

pub(in crate::importers) fn lossy_bounded_lines<R: BufRead>(r: R) -> LossyBoundedLines<R> {
    LossyBoundedLines(r, Vec::with_capacity(4096))
}

impl<R: BufRead> Iterator for LossyBoundedLines<R> {
    type Item = String;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.1.clear();
            let (mut over, mut saw) = (false, false);
            loop {
                let avail = match self.0.fill_buf() {
                    Ok(s) if !s.is_empty() => s,
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                };
                saw = true;
                let (part, n, done) = match avail.iter().position(|&b| b == b'\n') {
                    Some(i) => (avail.get(..i).unwrap_or(&[]), i + 1, true),
                    None => (avail, avail.len(), false),
                };
                if !over && self.1.len().saturating_add(part.len()) <= MAX_JSONL_LINE_BYTES {
                    self.1.extend_from_slice(part);
                } else {
                    over = true;
                    self.1.clear();
                }
                self.0.consume(n);
                if done {
                    break;
                }
            }
            if !saw {
                return None;
            }
            if !over {
                if self.1.last() == Some(&b'\r') {
                    self.1.pop();
                }
                return Some(String::from_utf8_lossy(&self.1).into_owned());
            }
        }
    }
}

pub(in crate::importers) fn dir_paths(dir: impl AsRef<Path>) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}

pub(crate) fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.into())
}

pub(crate) fn js<'a>(v: &'a JsonValue, k: &str) -> &'a str {
    v.get(k).and_then(JsonValue::as_str).unwrap_or("")
}

pub(crate) fn jtrim(v: &JsonValue, k: &str) -> String {
    js(v, k).trim().into()
}

pub(crate) fn jarr<'a>(v: &'a JsonValue, k: &str) -> &'a [JsonValue] {
    v.get(k)
        .and_then(JsonValue::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn jbool(v: &JsonValue, k: &str) -> bool {
    v.get(k).and_then(JsonValue::as_bool).unwrap_or(false)
}

pub(crate) fn jopt(v: &JsonValue, keys: &str) -> Option<String> {
    keys.split('|').find_map(|k| non_empty(js(v, k)))
}

pub(crate) fn jstr(v: &JsonValue, k: &str) -> Option<String> {
    non_empty(js(v, k))
}

pub(crate) fn jts(v: &JsonValue, keys: &str) -> Option<i64> {
    keys.split('|').find_map(|k| parse_timestamp_ms(js(v, k)))
}

pub(crate) fn file_stem_str(p: &Path) -> String {
    p.file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

pub(crate) fn file_name_str(p: &Path) -> String {
    p.file_name()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

pub(crate) fn collect_files_with_ext(
    root: &Path,
    ext: &str,
    stats: &mut SourceImportStats,
) -> Vec<PathBuf> {
    let (mut out, mut stack) = (Vec::new(), vec![root.to_path_buf()]);
    while let Some(dir) = stack.pop() {
        let mut kids: Vec<PathBuf> = dir_paths(&dir).collect();
        kids.sort();
        for p in kids {
            if is_excluded_path(&p) {
                stats.skipped_excluded += 1;
                continue;
            }
            let Ok(m) = fs::symlink_metadata(&p) else {
                continue;
            };
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            {
                out.push(p);
            }
        }
    }
    out
}

pub(in crate::importers) fn read_jsonl_values<R: BufRead>(
    reader: R,
    mut on_val: impl FnMut(&JsonValue) -> bool,
) {
    for line in lossy_bounded_lines(reader) {
        let t = line.trim();
        if !t.is_empty()
            && let Ok(v) = parse_json(t)
            && !on_val(&v)
        {
            break;
        }
    }
}
