use std::fmt;

use norma_core::CoreError;
use norma_core::blake3;
use norma_core::hex::encode as hex_encode;

pub const MAX_DOC_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_TREE_NODES: usize = 32_768;
pub const MAX_TREE_DEPTH: usize = 32;
pub const MAX_LEAF_BODY_CHARS: usize = 2_400;

pub const MAX_PDF_STREAM_RAW_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PDF_TOTAL_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_PDF_PAGES: usize = 4_096;
pub const MAX_PDF_OBJ_DEPTH: usize = 64;
pub const MAX_PDF_XREF_HOPS: usize = 16;
pub const MAX_PDF_FILTER_CHAIN: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DocFormat {
    Markdown = 0,
    Html = 1,
    Latex = 2,
    CodeRust = 3,
    CodePython = 4,
    CodeTypeScript = 5,
    Pdf = 6,
    PlainText = 7,
}

impl DocFormat {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Markdown),
            1 => Some(Self::Html),
            2 => Some(Self::Latex),
            3 => Some(Self::CodeRust),
            4 => Some(Self::CodePython),
            5 => Some(Self::CodeTypeScript),
            6 => Some(Self::Pdf),
            7 => Some(Self::PlainText),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Latex => "latex",
            Self::CodeRust => "rust",
            Self::CodePython => "python",
            Self::CodeTypeScript => "typescript",
            Self::Pdf => "pdf",
            Self::PlainText => "text",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Some(Self::Markdown),
            "html" | "htm" => Some(Self::Html),
            "latex" | "tex" => Some(Self::Latex),
            "rust" | "rs" | "code_rust" => Some(Self::CodeRust),
            "python" | "py" | "code_python" => Some(Self::CodePython),
            "typescript" | "ts" | "tsx" | "javascript" | "js" | "code_typescript" => {
                Some(Self::CodeTypeScript)
            }
            "pdf" => Some(Self::Pdf),
            "text" | "plain" | "plaintext" | "plain_text" | "txt" => Some(Self::PlainText),
            _ => None,
        }
    }
}

impl fmt::Display for DocFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DocNodeKind {
    Root = 0,
    Section = 1,
    SubSection = 2,
    Symbol = 3,
    Paragraph = 4,
    CodeBlock = 5,
    Page = 6,
}

impl DocNodeKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Root),
            1 => Some(Self::Section),
            2 => Some(Self::SubSection),
            3 => Some(Self::Symbol),
            4 => Some(Self::Paragraph),
            5 => Some(Self::CodeBlock),
            6 => Some(Self::Page),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Section => "section",
            Self::SubSection => "subsection",
            Self::Symbol => "symbol",
            Self::Paragraph => "paragraph",
            Self::CodeBlock => "code_block",
            Self::Page => "page",
        }
    }
}

impl fmt::Display for DocNodeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocSpan {
    pub byte_start: u32,
    pub byte_end: u32,
    pub line_start: u32,
    pub line_end: u32,
    pub page_start: u16,
    pub page_end: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocNode {
    pub node_id: u32,
    pub parent_id: Option<u32>,
    pub depth: u8,
    pub order_idx: u32,
    pub kind: DocNodeKind,
    pub heading: String,
    pub path: String,
    pub synopsis: String,
    pub body: String,
    pub table_headers: Vec<String>,
    pub numeric_anchors: Vec<String>,
    pub entity_signatures: Vec<String>,
    pub span: DocSpan,
    pub node_hash: [u8; 32],
    pub subtree_hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTreeDocument {
    pub doc_id: String,
    pub title: String,
    pub format: DocFormat,
    pub source_hash: [u8; 32],
    pub nodes: Vec<DocNode>,
    pub page_count: u16,
    pub scan_requires_external_ocr: bool,
    pub scanned_pages: Vec<u16>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocParseError {
    EmptyInput,
    InputTooLarge { bytes: usize, max: usize },
    InvalidDocId(String),
    EncryptedPdf,
    MalformedPdf(String),
    DecompressLimitExceeded { max: usize },
    PageLimitExceeded { pages: usize, max: usize },
    NodeLimitExceeded { nodes: usize, max: usize },
    InvalidUtf8,
    Codec(CoreError),
}

impl From<CoreError> for DocParseError {
    fn from(err: CoreError) -> Self {
        Self::Codec(err)
    }
}

impl fmt::Display for DocParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => f.write_str("empty document input"),
            Self::InputTooLarge { bytes, max } => {
                write!(f, "document input too large: {bytes} bytes > {max} limit")
            }
            Self::InvalidDocId(id) => write!(f, "invalid doc_id: {id}"),
            Self::EncryptedPdf => f.write_str("encrypted PDF is rejected fail-closed"),
            Self::MalformedPdf(msg) => write!(f, "malformed PDF: {msg}"),
            Self::DecompressLimitExceeded { max } => {
                write!(f, "decompressed stream exceeds limit of {max} bytes")
            }
            Self::PageLimitExceeded { pages, max } => {
                write!(f, "PDF page count {pages} exceeds limit {max}")
            }
            Self::NodeLimitExceeded { nodes, max } => {
                write!(f, "document tree node count {nodes} exceeds limit {max}")
            }
            Self::InvalidUtf8 => f.write_str("document bytes are not valid UTF-8"),
            Self::Codec(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for DocParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Codec(err) => Some(err),
            _ => None,
        }
    }
}

pub fn is_valid_doc_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-'))
}

pub fn validate_or_mint_doc_id(
    supplied: Option<&str>,
    format: DocFormat,
    title: &str,
    content: &[u8],
) -> Result<String, DocParseError> {
    if let Some(id) = supplied {
        if !is_valid_doc_id(id) {
            return Err(DocParseError::InvalidDocId(id.to_owned()));
        }
        return Ok(id.to_owned());
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(format.as_str().as_bytes());
    hasher.update(&[0u8]);
    hasher.update(title.as_bytes());
    hasher.update(&[0u8]);
    hasher.update(content);
    let digest = hasher.finalize();
    let prefix = digest.as_bytes().get(..6).unwrap_or(&[]);
    Ok(format!("doc:{}", hex_encode(prefix)))
}

pub fn compute_node_hash(kind: DocNodeKind, heading: &str, body: &str) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"DOCTREE_NODE_V1");
    hasher.update(&[kind.as_u8()]);
    hasher.update(&(heading.len() as u64).to_le_bytes());
    hasher.update(heading.as_bytes());
    hasher.update(&(body.len() as u64).to_le_bytes());
    hasher.update(body.as_bytes());
    *hasher.finalize().as_bytes()
}

pub fn compute_subtree_hash(node_hash: &[u8; 32], child_subtree_hashes: &[[u8; 32]]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"DOCTREE_SUB_V1");
    hasher.update(node_hash);
    hasher.update(&(child_subtree_hashes.len() as u64).to_le_bytes());
    for h in child_subtree_hashes {
        hasher.update(h);
    }
    *hasher.finalize().as_bytes()
}

pub fn finalize_doctree_nodes(nodes: &mut [DocNode]) -> Result<(), DocParseError> {
    if nodes.len() > MAX_TREE_NODES {
        return Err(DocParseError::NodeLimitExceeded {
            nodes: nodes.len(),
            max: MAX_TREE_NODES,
        });
    }
    for i in 0..nodes.len() {
        let Some(node) = nodes.get(i) else {
            continue;
        };
        if usize::from(node.depth) > MAX_TREE_DEPTH {
            return Err(DocParseError::NodeLimitExceeded {
                nodes: nodes.len(),
                max: MAX_TREE_NODES,
            });
        }
        let hash = compute_node_hash(node.kind, &node.heading, &node.body);
        if let Some(mut_node) = nodes.get_mut(i) {
            mut_node.node_hash = hash;
        }
    }
    let mut children_map: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(pid) = node.parent_id
            && let Some(pidx) = nodes.iter().position(|n| n.node_id == pid)
            && let Some(list) = children_map.get_mut(pidx)
        {
            list.push(idx);
        }
    }
    for idx in (0..nodes.len()).rev() {
        let child_hashes: Vec<[u8; 32]> = children_map
            .get(idx)
            .map(|list| {
                list.iter()
                    .filter_map(|&cidx| nodes.get(cidx).map(|c| c.subtree_hash))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(node) = nodes.get_mut(idx) {
            node.subtree_hash = compute_subtree_hash(&node.node_hash, &child_hashes);
        }
    }
    Ok(())
}

pub fn build_node_path(nodes: &[DocNode], idx: usize) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut cur = Some(idx);
    let mut guard = 0usize;
    while let Some(i) = cur {
        guard += 1;
        if guard > MAX_TREE_DEPTH + 4 {
            break;
        }
        let Some(n) = nodes.get(i) else {
            break;
        };
        let label = n.heading.trim();
        if !label.is_empty() {
            parts.push(label);
        }
        cur = n
            .parent_id
            .and_then(|pid| nodes.iter().position(|x| x.node_id == pid));
    }
    parts.reverse();
    if parts.is_empty() {
        String::from("root")
    } else {
        parts.join(" > ")
    }
}
