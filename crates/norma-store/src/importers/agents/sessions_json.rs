use norma_core::json::JsonValue;

use super::super::{jarr, js, jstr};

pub(in crate::importers::agents) fn extract_json_text(val: &JsonValue) -> String {
    if let Some(s) = val.as_str() {
        return s.into();
    }
    for key in "text|content|output|input|message".split('|') {
        let Some(f) = val.get(key) else { continue };
        if let Some(s) = f.as_str().filter(|s| !s.trim().is_empty()) {
            return s.into();
        }
        if let Some(arr) = f.as_array() {
            let mut parts = Vec::new();
            for it in arr {
                if let Some(s) = it.as_str().filter(|s| !s.trim().is_empty()) {
                    parts.push(s.into());
                } else if it.is_object() {
                    let ks = "text|content|output|input_text|output_text";
                    parts.extend(ks.split('|').filter_map(|k| jstr(it, k)));
                    if js(it, "type") == "tool_use"
                        && let Some(n) = jstr(it, "name")
                    {
                        parts.push(format!("[tool_use:{n}]"));
                    }
                }
            }
            if !parts.is_empty() {
                return parts.join("\n");
            }
        }
    }
    jarr(val, "parts")
        .iter()
        .map(extract_json_text)
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
