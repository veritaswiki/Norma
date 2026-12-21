#![forbid(unsafe_code)]

pub mod extract;
pub mod format_doctree;
pub mod parse_code;
pub mod parse_code_py;
pub(crate) mod parse_heading;
pub mod parse_markup;
pub mod parse_text;
pub mod pdf;
pub mod pdf_cmap;
pub mod pdf_obj;
pub mod pdf_xref;
pub mod pdf_zlib;
pub mod session_pipeline;
pub mod types;
pub mod verify;

#[cfg(test)]
mod doctree_test;

pub use pdf_zlib::{adler32, decode_zlib_bounded};
pub use session_pipeline::{
    CanonicalizedTurn, RawSessionTurn, SessionFormat, canonicalize_session_turns, parse_sessions,
};
pub use types::{
    DocFormat, DocNode, DocNodeKind, DocParseError, DocSpan, DocTreeDocument, MAX_DOC_INPUT_BYTES,
    MAX_LEAF_BODY_CHARS, MAX_PDF_FILTER_CHAIN, MAX_PDF_OBJ_DEPTH, MAX_PDF_PAGES,
    MAX_PDF_STREAM_RAW_BYTES, MAX_PDF_TOTAL_DECOMPRESSED_BYTES, MAX_PDF_XREF_HOPS, MAX_TREE_DEPTH,
    MAX_TREE_NODES, build_node_path, compute_node_hash, compute_subtree_hash,
    finalize_doctree_nodes, is_valid_doc_id, validate_or_mint_doc_id,
};
pub use verify::{
    CitationClaimInput, CitationClaimVerdict, CitationFailureReason, CitationVerifyReport,
    verify_citations, verify_citations_missing_doc,
};

pub fn detect_doc_format(title: &str, bytes: &[u8]) -> DocFormat {
    let head = bytes.get(..bytes.len().min(1024)).unwrap_or(&[]);
    if head.windows(5).any(|w| w == b"%PDF-") {
        return DocFormat::Pdf;
    }
    let lower_title = title.trim().to_ascii_lowercase();
    if lower_title.ends_with(".md") || lower_title.ends_with(".markdown") {
        return DocFormat::Markdown;
    }
    if lower_title.ends_with(".html") || lower_title.ends_with(".htm") {
        return DocFormat::Html;
    }
    if lower_title.ends_with(".tex") || lower_title.ends_with(".latex") {
        return DocFormat::Latex;
    }
    if lower_title.ends_with(".rs") {
        return DocFormat::CodeRust;
    }
    if lower_title.ends_with(".py") {
        return DocFormat::CodePython;
    }
    if lower_title.ends_with(".ts")
        || lower_title.ends_with(".tsx")
        || lower_title.ends_with(".js")
        || lower_title.ends_with(".jsx")
    {
        return DocFormat::CodeTypeScript;
    }
    if lower_title.ends_with(".pdf") {
        return DocFormat::Pdf;
    }
    if let Ok(text) = std::str::from_utf8(head) {
        let lower = text.to_ascii_lowercase();
        if lower.contains("<!doctype html") || lower.contains("<html") {
            return DocFormat::Html;
        }
        if text.contains("\\documentclass")
            || text.contains("\\begin{document}")
            || text.contains("\\section{")
        {
            return DocFormat::Latex;
        }
        if text.lines().any(|l| {
            let t = l.trim_start();
            t.starts_with("# ") || t.starts_with("## ") || t.starts_with("### ")
        }) {
            return DocFormat::Markdown;
        }
        if text.contains("pub fn ") || text.contains("fn main(") {
            return DocFormat::CodeRust;
        }
        if text.contains("def ") && text.contains(':') {
            return DocFormat::CodePython;
        }
        if text.contains("export function ") || text.contains("export interface ") {
            return DocFormat::CodeTypeScript;
        }
    }
    DocFormat::PlainText
}

pub fn parse_document(
    doc_id: Option<&str>,
    title: &str,
    format: DocFormat,
    bytes: &[u8],
) -> Result<DocTreeDocument, DocParseError> {
    if bytes.is_empty() {
        return Err(DocParseError::EmptyInput);
    }
    if bytes.len() > MAX_DOC_INPUT_BYTES {
        return Err(DocParseError::InputTooLarge {
            bytes: bytes.len(),
            max: MAX_DOC_INPUT_BYTES,
        });
    }
    let _checked_id = validate_or_mint_doc_id(doc_id, format, title, bytes)?;

    if matches!(format, DocFormat::Pdf) {
        return pdf::parse_pdf(doc_id, title, bytes);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| DocParseError::InvalidUtf8)?;
    if text.trim().is_empty() {
        return Err(DocParseError::EmptyInput);
    }
    match format {
        DocFormat::Markdown => parse_text::parse_markdown(doc_id, title, bytes, text),
        DocFormat::Html => parse_markup::parse_html(doc_id, title, bytes, text),
        DocFormat::Latex => parse_markup::parse_latex(doc_id, title, bytes, text),
        DocFormat::CodeRust => parse_code::parse_rust(doc_id, title, bytes, text),
        DocFormat::CodePython => parse_code_py::parse_python(doc_id, title, bytes, text),
        DocFormat::CodeTypeScript => parse_code::parse_typescript(doc_id, title, bytes, text),
        DocFormat::PlainText => parse_text::parse_plain_text(doc_id, title, bytes, text),
        DocFormat::Pdf => unreachable!(),
    }
}
