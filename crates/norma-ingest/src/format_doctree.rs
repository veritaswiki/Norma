use norma_core::hex::encode as hex_encode;

use super::extract::{collapse_ws, truncate_chars_boundary};
use super::types::{DocNode, DocNodeKind, DocTreeDocument};

pub fn doctree_doc_key(doc_id: &str) -> String {
    if doc_id.starts_with("doc:") {
        doc_id.to_owned()
    } else {
        format!("doc:{doc_id}")
    }
}

pub fn doctree_node_subject(doc_key: &str, node_id: u32) -> String {
    if node_id == 0 {
        doc_key.to_owned()
    } else {
        format!("{doc_key}#n{node_id}")
    }
}

pub fn doctree_inline(s: &str) -> String {
    collapse_ws(s).replace('"', "'")
}

pub fn format_doctree_span_suffix(node: &DocNode, blob_id: &str) -> String {
    let hash_hex = hex_encode(&node.node_hash);
    let hash16 = hash_hex.get(..16).unwrap_or(&hash_hex);
    let page = if node.span.page_start > 0 {
        format!(" p{}-{}", node.span.page_start, node.span.page_end)
    } else {
        String::new()
    };
    let (bs, be) = (node.span.byte_start, node.span.byte_end);
    format!(
        " span={bs}..{be} L{}-{}{page} h={hash16} @blob:{blob_id}[{bs}..{be}]",
        node.span.line_start, node.span.line_end,
    )
}

pub fn format_doctree_root_summary(doc: &DocTreeDocument, blob_id: &str) -> String {
    let sec_count = doc
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, DocNodeKind::Section | DocNodeKind::SubSection))
        .count();
    format!(
        "[DT:root#0] title=\"{}\" fmt={} nodes={} sections={} pages={} @blob:{blob_id}",
        truncate_chars_boundary(&doctree_inline(&doc.title), 80),
        doc.format.as_str(),
        doc.nodes.len(),
        sec_count,
        doc.page_count,
    )
}

pub fn format_doctree_node_path(doc_title: &str, node: &DocNode) -> String {
    let raw_path = node
        .path
        .strip_prefix(doc_title)
        .and_then(|s| s.strip_prefix(" > "))
        .unwrap_or(&node.path);
    truncate_chars_boundary(&doctree_inline(raw_path), 112).to_owned()
}

pub fn format_doctree_skeleton_parts(
    node: &DocNode,
    path_clean: &str,
    span_suffix: &str,
) -> (String, String, String, String) {
    let pid = node.parent_id.unwrap_or(0);
    let (tag, slot) = if node.kind == DocNodeKind::Section {
        ("sec", format!("dt_sec_{:04}", node.node_id))
    } else {
        ("sub", format!("dt_sub_{:04}", node.node_id))
    };
    let prefix = format!(
        "[DT:{tag}#{} p=#{pid}] path=\"{path_clean}\" syn=\"",
        node.node_id
    );
    let mut meta_tail = String::from("\"");
    if !node.numeric_anchors.is_empty() {
        let nums: Vec<&str> = node
            .numeric_anchors
            .iter()
            .take(6)
            .map(String::as_str)
            .collect();
        meta_tail.push_str(&format!(" num=[{}]", nums.join(",")));
    }
    if !node.table_headers.is_empty() {
        let cols: Vec<&str> = node
            .table_headers
            .iter()
            .take(5)
            .map(String::as_str)
            .collect();
        meta_tail.push_str(&format!(" cols=[{}]", cols.join(",")));
    }
    meta_tail.push_str(span_suffix);
    (slot, prefix, doctree_inline(&node.synopsis), meta_tail)
}
