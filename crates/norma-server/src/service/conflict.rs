use std::collections::BTreeSet;

use norma_core::{
    Atom, EpistemicPosture, EpistemicProjectionSignal, LifecycleState, MAX_COMPILE_BYTES,
    RecommendedDeref, estimate_tokens,
};
use norma_store::{CompileRequest, CompileResponse, NormaStore};

use crate::blob_bridge::EvidenceSufficiencyReport;
use crate::drilldown_s2::MAX_RECOMMENDED_DEREFS;

const MAX_EXPLICIT_QUERY_TOKENS: usize = 32;
const MAX_FIELD_CANDIDATES: usize = 32;
const MAX_FOLLOWUP_QUERIES: usize = 4;
const MAX_ACTIVE_SYMBOL_SEEDS: usize = 4;
const CONTESTED_DEREF_KIND: &str = "contested_conflict";
const ARBITRATION_FOLLOWUP_QUERY: &str = "arbitrate contested slot via mem_status(list_contested=true) and mem_assert(supersedes_id|read_cut_seq)";

pub(super) struct ContestedSlotMatch {
    pub(super) group_tag: String,
    pub(super) slot_label: String,
    pub(super) total_count: usize,
}

fn clean_field_token(raw: &str) -> &str {
    let trimmed = raw.trim_matches(|c: char| "\"'`()[]{},;!?？，；！。“”‘’<>".contains(c));
    let trimmed = trimmed.trim_end_matches(['.', ':']);
    trimmed
        .strip_suffix("'s")
        .or_else(|| trimmed.strip_suffix("\u{2019}s"))
        .unwrap_or(trimmed)
}

fn is_separator_token(tok: &str) -> bool {
    matches!(tok, ":" | "/" | "->" | "=>" | "." | "=")
}

fn push_candidate(
    out: &mut Vec<(String, String)>,
    seen: &mut BTreeSet<(String, String)>,
    subj: &str,
    slot: &str,
) {
    if out.len() >= MAX_FIELD_CANDIDATES {
        return;
    }
    let s = subj.trim();
    let k = slot.trim();
    if s.is_empty() || k.is_empty() {
        return;
    }
    let key = (s.to_owned(), k.to_owned());
    if seen.insert(key) {
        out.push((s.to_owned(), k.to_owned()));
    }
}

fn push_dotted_splits(
    out: &mut Vec<(String, String)>,
    seen: &mut BTreeSet<(String, String)>,
    tok: &str,
) {
    for (pos, _) in tok.rmatch_indices('.').take(MAX_FIELD_CANDIDATES) {
        if out.len() == MAX_FIELD_CANDIDATES {
            break;
        }
        if let (Some(left), Some(right)) = (tok.get(..pos), tok.get(pos + 1..)) {
            push_candidate(out, seen, left, right);
        }
    }
}

fn extract_explicit_field_candidates(
    query: &str,
    active_symbols: &[String],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    let (clean_q, _) = norma_core::strip_prompt_metadata_wrapper(query);
    let trimmed = clean_q.trim();
    let mut tokens: Vec<&str> = Vec::new();
    if !trimmed.is_empty() {
        for raw in trimmed.split_whitespace() {
            let cleaned = clean_field_token(raw);
            if cleaned.is_empty() || is_separator_token(cleaned) {
                continue;
            }
            tokens.push(cleaned);
            if tokens.len() == MAX_EXPLICIT_QUERY_TOKENS {
                break;
            }
        }
    }

    for &tok in &tokens {
        if tok.contains('.') {
            push_dotted_splits(&mut out, &mut seen, tok);
        }
    }
    for pair in tokens.windows(2) {
        if let [subj, slot] = pair {
            push_candidate(&mut out, &mut seen, subj, slot);
        }
    }

    for raw_sym in active_symbols.iter().take(MAX_ACTIVE_SYMBOL_SEEDS) {
        let sym = clean_field_token(raw_sym);
        if sym.is_empty() {
            continue;
        }
        if trimmed.is_empty() && sym.contains('.') {
            push_dotted_splits(&mut out, &mut seen, sym);
        }
        if let [single_slot] = tokens.as_slice() {
            push_candidate(&mut out, &mut seen, sym, single_slot);
        }
    }

    out
}

fn build_scoped_delta_with_directives(existing_delta: &str, directives: &[String]) -> String {
    let mut lines: Vec<&str> = existing_delta
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "[SCOPED_DELTA]" && *l != "[/SCOPED_DELTA]")
        .collect();
    let mut out = String::from("[SCOPED_DELTA]\n");
    for d in directives {
        out.push_str(d);
        out.push('\n');
    }
    for l in lines.drain(..) {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str("[/SCOPED_DELTA]");
    out
}

fn replace_delta_in_full_text(orig_full: &str, orig_delta: &str, new_delta: &str) -> String {
    if !orig_delta.is_empty() && orig_full.contains(orig_delta) {
        orig_full.replacen(orig_delta, new_delta, 1)
    } else if orig_full.is_empty() {
        new_delta.to_owned()
    } else {
        let mut base = orig_full.to_owned();
        if let Some(pos) = base.find("[SCOPED_DELTA]") {
            base.truncate(pos);
        }
        if !base.is_empty() && !base.ends_with('\n') {
            base.push('\n');
        }
        base.push_str(new_delta);
        base
    }
}

fn atom_group_tag(atom: &Atom) -> String {
    let hex_ok =
        |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(cg) = atom.conflict_group.as_deref()
        && hex_ok(cg)
    {
        return format!("conflict_group:{cg}");
    }
    if let Some(sk) = atom.slot_key.as_deref()
        && hex_ok(sk)
    {
        return format!("slot_key:{}", sk.get(..16).unwrap_or(sk));
    }
    "contested_slot".to_owned()
}

pub(super) fn inject_value_free_conflict_directives(
    store: &NormaStore,
    req: &CompileRequest,
    resp: &mut CompileResponse,
) -> Result<Vec<ContestedSlotMatch>, super::ServiceError> {
    let candidates = extract_explicit_field_candidates(&req.query, &req.active_symbols);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let refs: Vec<(&str, &str)> = candidates
        .iter()
        .map(|(s, k)| (s.as_str(), k.as_str()))
        .collect();
    let raw = store
        .find_contested_single_state_slots_detailed(
            &resp.space_id,
            &req.target_scope,
            &refs,
            req.now_ms,
            &[],
        )
        .map_err(|_| super::ServiceError::Internal("Conflict lookup failed".into()))?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }

    let matches: Vec<ContestedSlotMatch> = raw
        .into_iter()
        .map(
            |(group_tag, slot_label, total_count, _)| ContestedSlotMatch {
                group_tag,
                slot_label,
                total_count,
            },
        )
        .collect();

    let mut directives = Vec::new();
    for m in matches.iter().take(MAX_RECOMMENDED_DEREFS) {
        let marker = format!("[!CONFLICT slot={} status=CONTESTED ", m.slot_label);
        if !resp
            .delta_block
            .lines()
            .any(|line| line.starts_with(&marker))
        {
            directives.push(format!(
                "[!CONFLICT slot={} status=CONTESTED count={} => ARBITRATION_REQUIRED]",
                m.slot_label, m.total_count
            ));
        }
    }
    if !directives.is_empty() && !resp.delta_block.lines().any(|line| line == "[!INCOMPLETE]") {
        let new_delta = build_scoped_delta_with_directives(&resp.delta_block, &directives);
        let new_full = replace_delta_in_full_text(&resp.full_text, &resp.delta_block, &new_delta);
        let used = estimate_tokens(&new_full);
        if new_full.len() > MAX_COMPILE_BYTES || used > resp.tokens_budget {
            return Err(super::ServiceError::BadRequest(
                "[!INCOMPLETE] conflict directives exceed context budget".into(),
            ));
        }
        resp.delta_block = new_delta;
        resp.full_text = new_full;
        resp.tokens_used = used;
    }
    Ok(matches)
}

pub(super) fn apply_contested_matches_to_report(
    matches: &[ContestedSlotMatch],
    exposed_atoms: &[Atom],
    report: &mut EvidenceSufficiencyReport,
) {
    if matches.is_empty() {
        return;
    }

    let mut total_contested = 0usize;
    let mut unexposed_contested = 0usize;
    for m in matches {
        total_contested = total_contested.saturating_add(m.total_count);
        let already_exposed = exposed_atoms
            .iter()
            .filter(|a| a.status == LifecycleState::Contested && atom_group_tag(a) == m.group_tag)
            .count();
        unexposed_contested =
            unexposed_contested.saturating_add(m.total_count.saturating_sub(already_exposed));
    }

    report.sufficient = false;
    match report.epistemic_signal.as_mut() {
        Some(sig) => {
            sig.contested_count = sig.contested_count.saturating_add(unexposed_contested);
            sig.abstention_recommended = false;
        }
        None => {
            report.epistemic_signal = Some(EpistemicProjectionSignal {
                posture: EpistemicPosture::StrictActive,
                active_evidence_count: 0,
                profile_partition_count: 0,
                rule_partition_count: 0,
                contested_count: total_contested,
                abstention_recommended: false,
            });
        }
    }

    let mut prepended = Vec::with_capacity(matches.len().min(MAX_RECOMMENDED_DEREFS));
    for m in matches.iter().take(MAX_RECOMMENDED_DEREFS) {
        let already = report
            .recommended_derefs
            .iter()
            .any(|d| d.kind == CONTESTED_DEREF_KIND && d.target_id == m.group_tag);
        if !already {
            prepended.push(RecommendedDeref {
                kind: CONTESTED_DEREF_KIND.to_owned(),
                target_id: m.group_tag.clone(),
                byte_offset: 0,
                byte_limit: 0,
                neighbor_turn_radius: 0,
                section_id: None,
                score_milli: 1_000,
                reason: format!(
                    "contested_slot_requires_arbitration:atoms={}",
                    m.total_count
                ),
            });
        }
    }
    if !prepended.is_empty() {
        prepended.append(&mut report.recommended_derefs);
        prepended.truncate(MAX_RECOMMENDED_DEREFS);
        report.recommended_derefs = prepended;
    }

    let contested_prefixes: Vec<String> = exposed_atoms
        .iter()
        .filter(|a| a.status == LifecycleState::Contested)
        .map(|a| format!("{}=", a.short_id()))
        .collect();
    if !contested_prefixes.is_empty() {
        report
            .bridge_candidates
            .retain(|c| !contested_prefixes.iter().any(|p| c.contains(p.as_str())));
        report
            .suggested_followup_queries
            .retain(|q| !contested_prefixes.iter().any(|p| q.contains(p.as_str())));
    }

    if !report
        .suggested_followup_queries
        .iter()
        .any(|q| q == ARBITRATION_FOLLOWUP_QUERY)
    {
        report
            .suggested_followup_queries
            .insert(0, ARBITRATION_FOLLOWUP_QUERY.to_owned());
        report
            .suggested_followup_queries
            .truncate(MAX_FOLLOWUP_QUERIES);
    }
}
