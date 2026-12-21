use std::collections::{BTreeMap, HashSet};

use norma_core::{
    Atom, AtomKind, AtomValue, BlobKind, Cardinality, DocTreeOutlineEntry,
    EpistemicProjectionSignal, JsonValue, LifecycleState, MAX_ATOM_TOKENS, MICRO_ATOM_MAX_TOKENS,
    MICRO_ATOM_MIN_TOKENS, QualifierMismatchReport, RecommendedDeref, SubqueryLegCoverage, ToJson,
    estimate_tokens, extract_subjects, format_atom_clause, ingest_policy, recommend_dynamic_budget,
    slice_text_micro_atoms, to_json_string, verify_query_evidence_alignment,
};
use norma_store::{
    AssertRequest, CompileResponse, MAX_DEREF_BYTES, NormaStore, PutBlobRequest, StoreError,
    derive_epistemic_signal_for_query,
};

use crate::mcp_dispatch::{truncate_utf8_bytes, truncate_utf8_in_place};

const MAX_COVERAGE_GAPS: usize = 12;
const MAX_BRIDGE_CANDIDATES: usize = 12;
const MAX_FOLLOWUP_QUERIES: usize = 4;
const MIN_TERM_CHARS: usize = 3;

const STOP_WORDS: &[&str] = &[
    "about", "after", "all", "also", "and", "any", "are", "been", "before", "between", "both",
    "but", "can", "could", "did", "does", "for", "from", "had", "has", "have", "her", "here",
    "him", "his", "how", "into", "its", "just", "like", "more", "most", "not", "now", "off", "one",
    "only", "other", "our", "out", "over", "same", "she", "should", "some", "such", "than", "that",
    "the", "their", "them", "then", "there", "these", "they", "this", "those", "through", "too",
    "under", "very", "was", "were", "what", "when", "where", "which", "while", "who", "whom",
    "why", "will", "with", "would", "you", "your",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceSufficiencyReport {
    pub sufficient: bool,
    pub effective_budget_tokens: u32,
    pub coverage_gaps: Vec<String>,
    pub unexpanded_blob_handles: Vec<String>,
    pub bridge_candidates: Vec<String>,
    pub suggested_followup_queries: Vec<String>,
    pub epistemic_signal: Option<EpistemicProjectionSignal>,
    pub qualifier_mismatch: Option<QualifierMismatchReport>,
    pub subquery_coverage: Vec<SubqueryLegCoverage>,
    pub doctree_outline: Vec<DocTreeOutlineEntry>,
    pub recommended_derefs: Vec<RecommendedDeref>,
}

impl ToJson for EvidenceSufficiencyReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("sufficient".into(), self.sufficient.to_json());
        m.insert(
            "effective_budget_tokens".into(),
            self.effective_budget_tokens.to_json(),
        );
        m.insert("coverage_gaps".into(), self.coverage_gaps.to_json());
        m.insert(
            "unexpanded_blob_handles".into(),
            self.unexpanded_blob_handles.to_json(),
        );
        m.insert("bridge_candidates".into(), self.bridge_candidates.to_json());
        m.insert(
            "suggested_followup_queries".into(),
            self.suggested_followup_queries.to_json(),
        );
        if let Some(ref sig) = self.epistemic_signal {
            m.insert("epistemic_signal".into(), sig.to_json());
        }
        if let Some(ref qm) = self.qualifier_mismatch {
            m.insert("qualifier_mismatch".into(), qm.to_json());
        }
        m.insert("subquery_coverage".into(), self.subquery_coverage.to_json());
        m.insert("doctree_outline".into(), self.doctree_outline.to_json());
        m.insert(
            "recommended_derefs".into(),
            self.recommended_derefs.to_json(),
        );
        JsonValue::Object(m)
    }
}

pub(crate) fn resolve_effective_budget(
    requested_budget: u32,
    query: &str,
    active_symbols_count: usize,
    candidate_count: usize,
    dynamic_budget: bool,
) -> u32 {
    if !dynamic_budget {
        return requested_budget;
    }
    recommend_dynamic_budget(
        requested_budget,
        query,
        active_symbols_count,
        candidate_count,
    )
}

pub(crate) fn build_evidence_sufficiency_report(
    query: &str,
    resp: &CompileResponse,
    dereferenced_blobs: Option<&[JsonValue]>,
    deref_truncated: bool,
    exposed_atoms: Option<&[Atom]>,
) -> EvidenceSufficiencyReport {
    let mut full_lower = resp.full_text.to_lowercase();
    if let Some(blobs) = dereferenced_blobs {
        for item in blobs {
            if let Some(txt) = item.get("text_utf8").and_then(JsonValue::as_str) {
                full_lower.push(' ');
                full_lower.push_str(&txt.to_lowercase());
            }
        }
    }
    let query_terms = tokenize_terms(query);

    let mut coverage_gaps = Vec::new();
    let mut seen_gaps = HashSet::new();
    let mut query_terms_lower = HashSet::new();

    let mut non_stop_terms = 0usize;
    for term in query_terms {
        query_terms_lower.insert(term.clone());
        if term.chars().count() < MIN_TERM_CHARS || is_stop_word(&term) {
            continue;
        }
        non_stop_terms = non_stop_terms.saturating_add(1);
        if !full_lower.contains(term.as_str())
            && seen_gaps.insert(term.clone())
            && coverage_gaps.len() < MAX_COVERAGE_GAPS
        {
            coverage_gaps.push(term);
        }
    }

    let has_query_terms = !query_terms_lower.is_empty();
    let deref_ids = collect_dereferenced_ids(dereferenced_blobs);
    let mut unexpanded_blob_handles = Vec::new();
    let mut seen_blobs = HashSet::new();

    for blob_ref in &resp.emitted_blobs {
        let raw_id = normalize_blob_id(blob_ref.as_str());
        if raw_id.is_empty() || deref_ids.contains(raw_id) {
            continue;
        }
        if seen_blobs.insert(raw_id.to_string()) {
            unexpanded_blob_handles.push(format!("@blob:{raw_id}"));
        }
    }

    let mut bridge_candidates = Vec::new();
    let mut seen_bridges = HashSet::new();

    for handle in &resp.overflow_handles {
        if bridge_candidates.len() >= MAX_BRIDGE_CANDIDATES {
            break;
        }
        let trimmed = handle.trim();
        if trimmed.is_empty() {
            continue;
        }
        let formatted = if trimmed.starts_with('@') {
            trimmed.to_string()
        } else {
            format!("@atom:{trimmed}")
        };
        if seen_bridges.insert(formatted.to_lowercase()) {
            bridge_candidates.push(formatted);
        }
    }

    if bridge_candidates.len() < MAX_BRIDGE_CANDIDATES && !resp.delta_block.is_empty() {
        let mut excluded_lower = query_terms_lower;
        for term in tokenize_terms(&resp.prefix_block) {
            excluded_lower.insert(term);
        }
        extract_delta_subject_tokens(
            &resp.delta_block,
            &excluded_lower,
            &mut seen_bridges,
            &mut bridge_candidates,
        );
    }

    let suggested_followup_queries = build_followup_queries(
        &coverage_gaps,
        &bridge_candidates,
        &unexpanded_blob_handles,
        deref_truncated,
    );

    let mut epistemic_signal = exposed_atoms.map(|atoms| {
        let refs: Vec<&Atom> = atoms.iter().collect();
        derive_epistemic_signal_for_query(query, &refs)
    });
    let qualifier_mismatch = exposed_atoms.map(|atoms| {
        let refs: Vec<&Atom> = atoms.iter().collect();
        verify_query_evidence_alignment(query, &refs)
    });
    let has_qual_mismatch = qualifier_mismatch.as_ref().is_some_and(|r| r.has_mismatch);
    let no_contested = epistemic_signal
        .as_ref()
        .is_none_or(|s| s.contested_count == 0);
    let has_active_exact_single_state = exposed_atoms.is_some_and(|atoms| {
        let q_idents = extract_query_ident_tokens(query);
        atoms.iter().any(|atom| {
            atom.status == LifecycleState::Active
                && matches!(
                    &atom.kind,
                    AtomKind::State {
                        subject,
                        slot,
                        cardinality: Cardinality::Single,
                        ..
                    } if ident_in_query_tokens(subject, &q_idents)
                        && ident_in_query_tokens(slot, &q_idents)
                )
        })
    });
    let gaps_are_nl_scaffold = has_active_exact_single_state
        && no_contested
        && !has_multi_part_conjunction(query)
        && coverage_gaps
            .iter()
            .all(|g| g.is_ascii() && g.bytes().all(|b| b.is_ascii_alphabetic()));
    let empty_exposed_for_nonempty_query =
        exposed_atoms.is_some_and(<[Atom]>::is_empty) && has_query_terms;
    let blocked = resp
        .delta_block
        .lines()
        .any(|line| line == "[!INCOMPLETE]" || line.starts_with("[!CONFLICT slot="));
    let sufficient = !blocked
        && (coverage_gaps.is_empty() || gaps_are_nl_scaffold)
        && !empty_exposed_for_nonempty_query
        && unexpanded_blob_handles.is_empty()
        && !deref_truncated
        && resp.overflow_handles.is_empty()
        && !has_qual_mismatch;
    if (blocked || (!sufficient && non_stop_terms > 0 && coverage_gaps.len() >= non_stop_terms))
        && let Some(sig) = epistemic_signal.as_mut()
        && sig.contested_count == 0
    {
        sig.abstention_recommended = true;
    }

    EvidenceSufficiencyReport {
        sufficient,
        effective_budget_tokens: resp.tokens_budget,
        coverage_gaps,
        unexpanded_blob_handles,
        bridge_candidates,
        suggested_followup_queries,
        epistemic_signal,
        qualifier_mismatch,
        subquery_coverage: Vec::new(),
        doctree_outline: Vec::new(),
        recommended_derefs: Vec::new(),
    }
}

fn is_stop_word(term: &str) -> bool {
    STOP_WORDS.binary_search(&term).is_ok()
}

fn extract_query_ident_tokens(query: &str) -> Vec<String> {
    let (clean_q, _) = norma_core::strip_prompt_metadata_wrapper(query);
    let mut out = Vec::new();
    for raw in clean_q.split_whitespace() {
        let trimmed = raw
            .trim_matches(|c: char| "\"'`()[]{},;!?？，；！。“”‘’<>".contains(c))
            .trim_end_matches(['.', ':']);
        let trimmed = trimmed
            .strip_suffix("'s")
            .or_else(|| trimmed.strip_suffix("\u{2019}s"))
            .unwrap_or(trimmed);
        let lo = trimmed.to_lowercase();
        if lo.chars().count() < 2 {
            continue;
        }
        if !out.iter().any(|x| x == &lo) {
            out.push(lo.clone());
        }
        if lo.contains('.') {
            for part in lo.split('.') {
                if part.chars().count() >= 2 && !out.iter().any(|x| x == part) {
                    out.push(part.to_owned());
                }
            }
        }
    }
    out
}

fn ident_in_query_tokens(ident: &str, q_idents: &[String]) -> bool {
    let lo = ident.trim().to_lowercase();
    if lo.is_empty() {
        return false;
    }
    if q_idents.iter().any(|t| t == &lo) {
        return true;
    }
    if lo.contains('-') || lo.contains('_') {
        let parts: Vec<&str> = lo.split(['-', '_']).filter(|p| !p.is_empty()).collect();
        return parts.len() >= 2 && parts.iter().all(|p| q_idents.iter().any(|t| t == p));
    }
    false
}

fn has_multi_part_conjunction(query: &str) -> bool {
    let lo = query.to_ascii_lowercase();
    lo.contains(" and ") || lo.contains(',') || lo.contains(';')
}

fn tokenize_terms(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();

    for ch in input.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn normalize_blob_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("@blob:").unwrap_or(trimmed)
}

fn collect_dereferenced_ids(dereferenced_blobs: Option<&[JsonValue]>) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Some(items) = dereferenced_blobs else {
        return ids;
    };
    for item in items {
        let candidate = item
            .get("meta")
            .and_then(|m| m.get("blob_id"))
            .and_then(JsonValue::as_str)
            .or_else(|| item.get("blob_id").and_then(JsonValue::as_str))
            .or_else(|| item.get("id").and_then(JsonValue::as_str))
            .or_else(|| item.get("handle").and_then(JsonValue::as_str));
        if let Some(raw) = candidate {
            let norm = normalize_blob_id(raw);
            if !norm.is_empty() {
                ids.insert(norm.to_string());
            }
        }
    }
    ids
}

fn extract_delta_subject_tokens(
    delta_block: &str,
    excluded_lower: &HashSet<String>,
    seen_bridges: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    for raw_line in delta_block.lines() {
        if out.len() >= MAX_BRIDGE_CANDIDATES {
            break;
        }
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("---")
            || line.starts_with("===")
            || line.starts_with("[!CONFLICT")
            || line == "[!INCOMPLETE]"
            || line.starts_with("[SCOPED_DELTA]")
            || line.starts_with("[/SCOPED_DELTA]")
        {
            continue;
        }
        let body = line
            .find("] ")
            .and_then(|pos| line.get(pos + 2..))
            .unwrap_or(line);

        for part in body.split_whitespace() {
            if out.len() >= MAX_BRIDGE_CANDIDATES {
                break;
            }
            if part.starts_with("@atom:") {
                let cleaned = part.trim_end_matches([',', ';', ':', ')']);
                if seen_bridges.insert(cleaned.to_lowercase()) {
                    out.push(cleaned.to_string());
                }
                continue;
            }
            let raw_subj = part.split('.').next().unwrap_or(part);
            let cleaned = raw_subj
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != ':');
            if cleaned.chars().count() < MIN_TERM_CHARS {
                continue;
            }
            let lower = cleaned.to_lowercase();
            if is_stop_word(&lower) || excluded_lower.contains(&lower) {
                break;
            }
            if seen_bridges.insert(lower) {
                out.push(cleaned.to_string());
            }
            break;
        }
    }
}

fn build_followup_queries(
    coverage_gaps: &[String],
    bridge_candidates: &[String],
    unexpanded_blob_handles: &[String],
    deref_truncated: bool,
) -> Vec<String> {
    let mut queries = Vec::new();
    let mut seen = HashSet::new();

    if !coverage_gaps.is_empty() {
        let q = coverage_gaps
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        push_unique_query(&mut queries, &mut seen, q);
    }

    if !coverage_gaps.is_empty() && !bridge_candidates.is_empty() {
        let mut parts = Vec::new();
        for gap in coverage_gaps.iter().take(2) {
            parts.push(gap.as_str());
        }
        for bridge in bridge_candidates.iter().take(2) {
            parts.push(bridge.as_str());
        }
        push_unique_query(&mut queries, &mut seen, parts.join(" "));
    }

    if !bridge_candidates.is_empty() {
        let q = bridge_candidates
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        push_unique_query(&mut queries, &mut seen, q);
    }

    if !unexpanded_blob_handles.is_empty() {
        let handles = unexpanded_blob_handles
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        push_unique_query(&mut queries, &mut seen, format!("deref {handles}"));
    }

    if deref_truncated && queries.len() < MAX_FOLLOWUP_QUERIES {
        push_unique_query(
            &mut queries,
            &mut seen,
            "deref remaining truncated blobs".to_string(),
        );
    }

    queries
}

fn push_unique_query(queries: &mut Vec<String>, seen: &mut HashSet<String>, candidate: String) {
    if queries.len() >= MAX_FOLLOWUP_QUERIES {
        return;
    }
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = trimmed.to_lowercase();
    if seen.insert(key) {
        queries.push(trimmed.to_string());
    }
}

fn estimate_assert_clause_tokens(req: &AssertRequest) -> u32 {
    let (tier, status, credit) = ingest_policy(req.witness_kind);
    let atom = Atom {
        atom_id: "000000000000000000000000".into(),
        space_id: req.space_id.clone(),
        revision: 1,
        scope: req.scope.clone(),
        kind: req.kind.clone(),
        slot_key: None,
        subjects: extract_subjects(&req.kind),
        body_hash: String::new(),
        tier,
        status,
        origin_seq: 1,
        verified_seq: None,
        superseded_by: None,
        conflict_group: None,
        anchors: req.anchors.clone(),
        credit,
        token_len: 1,
        deref_blobs: req.deref_blobs.clone(),
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    estimate_tokens(&format_atom_clause(&atom)).max(1)
}

fn compact_hint(subject: &str, slot: &str, raw: &str) -> String {
    let mut clean = String::with_capacity(96);
    clean.push_str(subject.trim());
    clean.push('.');
    clean.push_str(slot.trim());
    clean.push_str(": ");
    for ch in raw.chars() {
        if clean.len() >= 92 {
            break;
        }
        clean.push(if ch.is_control() { ' ' } else { ch });
    }
    truncate_utf8_bytes(clean.trim(), 96)
}

pub(crate) fn offload_oversized_assert(
    store: &NormaStore,
    req: &mut AssertRequest,
) -> Result<Option<String>, StoreError> {
    let (subject, slot, raw_owned) = match &req.kind {
        AtomKind::State {
            subject,
            slot,
            value: AtomValue::Literal(raw),
            ..
        } => (subject.clone(), slot.clone(), raw.clone()),
        _ => return Ok(None),
    };
    let hint = compact_hint(&subject, &slot, &raw_owned);
    let meta = store.put_blob(PutBlobRequest {
        space_id: req.space_id.clone(),
        kind: BlobKind::TextUtf8,
        hint,
        data: raw_owned.as_bytes().to_vec(),
        actor_harness: req.actor_harness.clone(),
        actor_agent: req.actor_agent.clone(),
        session_id: req.session_id.clone(),
        now_ms: req.now_ms,
    })?;
    if !req.deref_blobs.iter().any(|b| b == &meta.blob_id) {
        req.deref_blobs.push(meta.blob_id.clone());
    }
    let max_tok = u32::from(MAX_ATOM_TOKENS);
    let mut target_max = MICRO_ATOM_MAX_TOKENS;
    loop {
        let target_min = MICRO_ATOM_MIN_TOKENS.min(target_max.saturating_sub(24).max(16));
        let candidate = slice_text_micro_atoms(&raw_owned, target_min, target_max)
            .into_iter()
            .next()
            .map(|s| s.text);
        if let AtomKind::State { value, .. } = &mut req.kind {
            *value = match candidate {
                Some(seg) if !seg.is_empty() && target_max >= 16 => AtomValue::Literal(seg),
                _ => AtomValue::BlobRef(meta.blob_id.clone()),
            };
        }
        if estimate_assert_clause_tokens(req) <= max_tok || target_max < 16 {
            break;
        }
        target_max = if target_max <= 32 {
            0
        } else {
            target_max.saturating_sub(24)
        };
    }
    Ok(Some(meta.blob_id))
}

pub(crate) fn cap_deref_blobs_json(
    blobs: Vec<JsonValue>,
    max_bytes: usize,
) -> (Vec<JsonValue>, bool) {
    let cap = max_bytes.min(MAX_DEREF_BYTES);
    let mut out = Vec::with_capacity(blobs.len());
    let mut used = 2usize;
    let mut truncated = false;
    for mut item in blobs {
        let est = to_json_string(&item).len() + 1;
        if used.saturating_add(est) <= cap {
            used = used.saturating_add(est);
            out.push(item);
            continue;
        }
        truncated = true;
        if out.is_empty() && cap > 256 {
            let overhead = est.saturating_sub(
                item.get("text_utf8")
                    .or_else(|| item.get("data_hex"))
                    .and_then(JsonValue::as_str)
                    .map_or(0, str::len),
            );
            let allowed = cap.saturating_sub(used.saturating_add(overhead).saturating_add(64));
            for k in ["text_utf8", "data_hex"] {
                if let Some(JsonValue::String(s)) = item.get_mut(k) {
                    truncate_utf8_in_place(s, allowed);
                }
            }
            if let Some(obj) = item.as_object_mut() {
                obj.insert("truncated".into(), JsonValue::from(true));
            }
            if used.saturating_add(to_json_string(&item).len()) <= cap {
                out.push(item);
            }
        }
        break;
    }
    (out, truncated)
}
