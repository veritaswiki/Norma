use norma_core::fxhash::FxHashSet;
use norma_core::hex::encode as hex_encode;

use super::extract::{extract_entity_signatures, extract_numeric_anchors};
use super::types::{DocNode, DocNodeKind, DocTreeDocument};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitationClaimInput {
    pub claim_text: String,
    pub cited_node_id: u32,
    pub cited_span_hash: Option<String>,
    pub cited_byte_range: Option<(u32, u32)>,
    pub cited_page: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CitationFailureReason {
    DocNotFound,
    NodeNotFound,
    SpanNotDereferenced,
    SpanHashMismatch,
    ByteRangeOutOfBounds,
    PageOutOfRange,
    UnsupportedClaim,
}

impl CitationFailureReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DocNotFound => "DocNotFound",
            Self::NodeNotFound => "NodeNotFound",
            Self::SpanNotDereferenced => "SpanNotDereferenced",
            Self::SpanHashMismatch => "SpanHashMismatch",
            Self::ByteRangeOutOfBounds => "ByteRangeOutOfBounds",
            Self::PageOutOfRange => "PageOutOfRange",
            Self::UnsupportedClaim => "UnsupportedClaim",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitationClaimVerdict {
    pub claim_idx: usize,
    pub cited_node_id: u32,
    pub verified: bool,
    pub failure_reason: Option<CitationFailureReason>,
    pub detail: String,
    pub lexical_overlap_milli: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitationVerifyReport {
    pub doc_id: String,
    pub all_verified: bool,
    pub total_claims: usize,
    pub verified_claims: usize,
    pub rejected_claims: usize,
    pub verdicts: Vec<CitationClaimVerdict>,
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "but"
            | "in"
            | "on"
            | "at"
            | "to"
            | "for"
            | "of"
            | "with"
            | "by"
            | "from"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "have"
            | "has"
            | "had"
            | "do"
            | "does"
            | "did"
            | "this"
            | "that"
            | "these"
            | "those"
            | "it"
            | "its"
            | "as"
            | "can"
            | "will"
            | "may"
            | "must"
            | "into"
            | "about"
            | "than"
            | "under"
            | "over"
            | "per"
    )
}

fn tokenize_grounding_terms(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch.to_ascii_lowercase());
        } else {
            if !cur.is_empty() {
                if cur.len() >= 2 && !is_stopword(&cur) {
                    terms.push(cur.clone());
                }
                cur.clear();
            }
            if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
                terms.push(ch.to_string());
            }
        }
    }
    if !cur.is_empty() && cur.len() >= 2 && !is_stopword(&cur) {
        terms.push(cur);
    }
    terms
}

fn normalize_numeric_str(s: &str) -> String {
    s.trim()
        .trim_start_matches(['$', '€', '£', '¥', 'v', 'V'])
        .replace(',', "")
        .to_ascii_lowercase()
}

fn span_intersects_any(target: (u32, u32), deref_spans: &[(u32, u32)]) -> bool {
    let (ts, te) = target;
    deref_spans.iter().any(|&(ds, de)| {
        if ts == te && ds == de {
            ts == ds
        } else {
            ds < de && ts < te && ts.max(ds) < te.min(de)
        }
    })
}

fn build_node_evidence_text(doc: &DocTreeDocument, node: &DocNode) -> String {
    let mut out = String::with_capacity(node.heading.len() + node.body.len() + 128);
    out.push_str(&node.heading);
    if !node.body.is_empty() {
        out.push('\n');
        out.push_str(&node.body);
    } else {
        for child in &doc.nodes {
            if child.parent_id == Some(node.node_id)
                && matches!(child.kind, DocNodeKind::Paragraph)
                && !child.body.is_empty()
            {
                out.push('\n');
                out.push_str(&child.body);
            }
        }
    }
    if !node.table_headers.is_empty() {
        out.push('\n');
        out.push_str(&node.table_headers.join(" "));
    }
    out
}

fn check_claim_grounding(claim_text: &str, evidence_text: &str) -> (bool, u32, String) {
    let trimmed = claim_text.trim();
    if trimmed.is_empty() {
        return (false, 0, String::from("empty claim text"));
    }

    let claim_terms = tokenize_grounding_terms(trimmed);
    let ev_terms: FxHashSet<String> = tokenize_grounding_terms(evidence_text)
        .into_iter()
        .collect();
    let ev_lower = evidence_text.to_ascii_lowercase().replace(',', "");

    let claim_nums = extract_numeric_anchors(trimmed);
    for num in &claim_nums {
        let norm_full = num.replace(',', "").to_ascii_lowercase();
        let norm_bare = normalize_numeric_str(num);
        if !ev_lower.contains(&norm_full)
            && (norm_bare.is_empty() || !ev_lower.contains(&norm_bare))
        {
            return (
                false,
                0,
                format!("ungrounded numeric anchor '{num}' in claim"),
            );
        }
    }

    let claim_entities = extract_entity_signatures(trimmed);
    for ent in &claim_entities {
        if (ent.contains("::") || ent.contains('_'))
            && !ev_lower.contains(&ent.to_ascii_lowercase())
        {
            return (
                false,
                0,
                format!("ungrounded code/entity identifier '{ent}' in claim"),
            );
        }
    }

    if claim_terms.is_empty() {
        return (
            !claim_nums.is_empty(),
            if claim_nums.is_empty() { 0 } else { 1000 },
            String::from("ok"),
        );
    }
    let matched = claim_terms.iter().filter(|t| ev_terms.contains(*t)).count();
    let overlap_milli = ((matched * 1000) / claim_terms.len()) as u32;
    let grounded = matched >= 1 && overlap_milli >= 350;
    if grounded {
        (true, overlap_milli, String::from("verified"))
    } else {
        (
            false,
            overlap_milli,
            format!(
                "insufficient lexical overlap ({overlap_milli} milli < 350, matched {matched}/{})",
                claim_terms.len()
            ),
        )
    }
}

pub fn verify_citations_missing_doc(
    doc_id: &str,
    claims: &[CitationClaimInput],
) -> CitationVerifyReport {
    let verdicts: Vec<CitationClaimVerdict> = claims
        .iter()
        .enumerate()
        .map(|(idx, c)| CitationClaimVerdict {
            claim_idx: idx,
            cited_node_id: c.cited_node_id,
            verified: false,
            failure_reason: Some(CitationFailureReason::DocNotFound),
            detail: format!("document '{doc_id}' not found"),
            lexical_overlap_milli: 0,
        })
        .collect();
    CitationVerifyReport {
        doc_id: doc_id.to_owned(),
        all_verified: false,
        total_claims: verdicts.len(),
        verified_claims: 0,
        rejected_claims: verdicts.len(),
        verdicts,
    }
}

pub fn verify_citations(
    doc: &DocTreeDocument,
    deref_verified_spans: &[(u32, u32)],
    strict_deref_gate: bool,
    claims: &[CitationClaimInput],
) -> CitationVerifyReport {
    let mut verdicts = Vec::with_capacity(claims.len());
    let mut verified_claims = 0usize;

    for (idx, claim) in claims.iter().enumerate() {
        let Some(node) = doc.nodes.iter().find(|n| n.node_id == claim.cited_node_id) else {
            verdicts.push(CitationClaimVerdict {
                claim_idx: idx,
                cited_node_id: claim.cited_node_id,
                verified: false,
                failure_reason: Some(CitationFailureReason::NodeNotFound),
                detail: format!(
                    "node_id {} not found in doc '{}'",
                    claim.cited_node_id, doc.doc_id
                ),
                lexical_overlap_milli: 0,
            });
            continue;
        };

        if let Some((bs, be)) = claim.cited_byte_range
            && (bs > be || bs < node.span.byte_start || be > node.span.byte_end)
        {
            verdicts.push(CitationClaimVerdict {
                claim_idx: idx,
                cited_node_id: claim.cited_node_id,
                verified: false,
                failure_reason: Some(CitationFailureReason::ByteRangeOutOfBounds),
                detail: format!(
                    "cited byte range [{bs}, {be}) outside node span [{}, {})",
                    node.span.byte_start, node.span.byte_end
                ),
                lexical_overlap_milli: 0,
            });
            continue;
        }

        if let Some(page) = claim.cited_page
            && (node.span.page_start == 0
                || page < node.span.page_start
                || page > node.span.page_end)
        {
            verdicts.push(CitationClaimVerdict {
                claim_idx: idx,
                cited_node_id: claim.cited_node_id,
                verified: false,
                failure_reason: Some(CitationFailureReason::PageOutOfRange),
                detail: format!(
                    "cited page {page} outside node page range {}..={}",
                    node.span.page_start, node.span.page_end
                ),
                lexical_overlap_milli: 0,
            });
            continue;
        }

        if let Some(ref cited_hash) = claim.cited_span_hash {
            let actual_hash = hex_encode(&node.node_hash);
            if !cited_hash.trim().eq_ignore_ascii_case(&actual_hash) {
                verdicts.push(CitationClaimVerdict {
                    claim_idx: idx,
                    cited_node_id: claim.cited_node_id,
                    verified: false,
                    failure_reason: Some(CitationFailureReason::SpanHashMismatch),
                    detail: String::from("cited_span_hash does not match node_hash"),
                    lexical_overlap_milli: 0,
                });
                continue;
            }
        }

        if strict_deref_gate {
            let target_span = claim
                .cited_byte_range
                .unwrap_or((node.span.byte_start, node.span.byte_end));
            if !span_intersects_any(target_span, deref_verified_spans) {
                verdicts.push(CitationClaimVerdict {
                    claim_idx: idx,
                    cited_node_id: claim.cited_node_id,
                    verified: false,
                    failure_reason: Some(CitationFailureReason::SpanNotDereferenced),
                    detail: format!(
                        "span [{}, {}) has not been read via doc_deref in this session",
                        target_span.0, target_span.1
                    ),
                    lexical_overlap_milli: 0,
                });
                continue;
            }
        }

        let evidence = build_node_evidence_text(doc, node);
        let (grounded, overlap_milli, detail) = check_claim_grounding(&claim.claim_text, &evidence);
        if !grounded {
            verdicts.push(CitationClaimVerdict {
                claim_idx: idx,
                cited_node_id: claim.cited_node_id,
                verified: false,
                failure_reason: Some(CitationFailureReason::UnsupportedClaim),
                detail,
                lexical_overlap_milli: overlap_milli,
            });
            continue;
        }

        verified_claims += 1;
        verdicts.push(CitationClaimVerdict {
            claim_idx: idx,
            cited_node_id: claim.cited_node_id,
            verified: true,
            failure_reason: None,
            detail,
            lexical_overlap_milli: overlap_milli,
        });
    }

    let total_claims = verdicts.len();
    let rejected_claims = total_claims.saturating_sub(verified_claims);
    CitationVerifyReport {
        doc_id: doc.doc_id.clone(),
        all_verified: rejected_claims == 0 && total_claims > 0,
        total_claims,
        verified_claims,
        rejected_claims,
        verdicts,
    }
}
