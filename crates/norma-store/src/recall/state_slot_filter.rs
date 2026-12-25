use std::cell::RefCell;

use norma_core::fxhash::FxHashSet;
use norma_core::{
    Atom, AtomKind, AtomValue, Cardinality, LifecycleState, QueryIntent, ScopeKey,
    compiler::single_state_key, compute_slot_key,
};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{DocId, SOA_FLAG_CONTESTED};

use super::compile_prefix::atom_min_lease_ms;
use super::score_table::CandScore;
use super::types::{CH_ALIAS, CH_EXACT, CH_SYMBOL, CH_TRIGGER, CompileRequest};

const FILTER_STOP_WORDS: &[&str] = &[
    "about", "all", "an", "and", "any", "are", "at", "be", "been", "being", "but", "by", "can",
    "could", "did", "do", "does", "for", "from", "had", "has", "have", "how", "in", "is", "it",
    "its", "may", "me", "might", "not", "of", "on", "or", "please", "shall", "should", "tell",
    "that", "the", "these", "this", "those", "to", "us", "was", "were", "what", "when", "where",
    "which", "who", "whom", "whose", "why", "will", "with", "would",
];

fn clean_token(raw: &str) -> &str {
    let trimmed = raw.trim_matches(|c: char| "\"'`()[]{},;!?？，；！。“”‘’<>".contains(c));
    let trimmed = trimmed.trim_end_matches(['.', ':']);
    trimmed
        .strip_suffix("'s")
        .or_else(|| trimmed.strip_suffix("\u{2019}s"))
        .unwrap_or(trimmed)
}

fn is_stop_word(tok: &str) -> bool {
    FILTER_STOP_WORDS.binary_search(&tok).is_ok()
}

fn push_query_tok(out: &mut Vec<String>, raw: &str) {
    let cleaned = clean_token(raw);
    if cleaned.is_empty() {
        return;
    }
    let lo = cleaned.to_lowercase();
    if lo.chars().count() < 2 || is_stop_word(&lo) {
        return;
    }
    if !out.iter().any(|x| x == &lo) {
        out.push(lo.clone());
    }
    if lo.contains('.') {
        for part in lo.split('.') {
            if part.chars().count() >= 2 && !is_stop_word(part) && !out.iter().any(|x| x == part) {
                out.push(part.to_owned());
            }
        }
    }
}

fn extract_query_tokens_into(query: &str, active_symbols: &[String], out: &mut Vec<String>) {
    out.clear();
    let (clean_q, _) = norma_core::strip_prompt_metadata_wrapper(query);
    for raw in clean_q.split_whitespace() {
        push_query_tok(out, raw);
    }
    for sym in active_symbols {
        push_query_tok(out, sym);
    }
}

thread_local! {
    static SLOT_FILTER_QTOK: RefCell<Vec<String>> = RefCell::new(Vec::with_capacity(16));
}

#[inline]
fn eq_ascii_icase(raw: &str, lower_tok: &str) -> bool {
    raw.len() == lower_tok.len() && raw.eq_ignore_ascii_case(lower_tok)
}

#[inline]
fn dl_le_1_ascii_icase(raw: &[u8], lower: &[u8]) -> bool {
    let (al, bl) = (raw.len(), lower.len());
    if al.abs_diff(bl) > 1 {
        return false;
    }
    let mut i = 0usize;
    let min_l = al.min(bl);
    while i < min_l && raw[i].to_ascii_lowercase() == lower[i] {
        i += 1;
    }
    if i == al && i == bl {
        return true;
    }
    let eq_tail = |a: Option<&[u8]>, b: Option<&[u8]>| matches!((a, b), (Some(x), Some(y)) if x.eq_ignore_ascii_case(y));
    if al == bl {
        if eq_tail(raw.get(i + 1..), lower.get(i + 1..)) {
            return true;
        }
        return i + 1 < al
            && raw[i].to_ascii_lowercase() == lower[i + 1]
            && raw[i + 1].to_ascii_lowercase() == lower[i]
            && eq_tail(raw.get(i + 2..), lower.get(i + 2..));
    }
    if al > bl {
        eq_tail(raw.get(i + 1..), lower.get(i..))
    } else {
        eq_tail(raw.get(i..), lower.get(i + 1..))
    }
}

fn ident_matches_query(ident: &str, q_tokens: &[String]) -> bool {
    let trimmed = ident.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.is_ascii() {
        if q_tokens.iter().any(|t| eq_ascii_icase(trimmed, t)) {
            return true;
        }
        if trimmed.contains('-') || trimmed.contains('_') {
            let mut count = 0usize;
            for part in trimmed.split(['-', '_']).filter(|p| !p.is_empty()) {
                count += 1;
                if !q_tokens.iter().any(|t| eq_ascii_icase(part, t)) {
                    return false;
                }
            }
            return count >= 2;
        }
        if trimmed.len() >= 5 {
            let tb = trimmed.as_bytes();
            return q_tokens.iter().any(|t| {
                !t.contains('-')
                    && !t.contains('_')
                    && t.len() >= 5
                    && t.is_ascii()
                    && dl_le_1_ascii_icase(tb, t.as_bytes())
            });
        }
        return false;
    }
    let id_lo = trimmed.to_lowercase();
    if q_tokens.iter().any(|t| t == &id_lo) {
        return true;
    }
    if id_lo.contains('-') || id_lo.contains('_') {
        let mut count = 0usize;
        for part in id_lo.split(['-', '_']).filter(|p| !p.is_empty()) {
            count += 1;
            if !q_tokens.iter().any(|t| t == part) {
                return false;
            }
        }
        return count >= 2;
    }
    false
}

fn value_matches_query(value: &AtomValue, q_tokens: &[String]) -> bool {
    match value {
        AtomValue::Literal(s) | AtomValue::Sym(s) => s
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
            .any(|raw| {
                if raw.is_ascii() {
                    raw.len() >= 3 && q_tokens.iter().any(|t| eq_ascii_icase(raw, t))
                } else {
                    let lo = raw.to_lowercase();
                    lo.chars().count() >= 3 && q_tokens.iter().any(|t| t == &lo)
                }
            }),
        AtomValue::Int(n) => {
            let mut buf = [0u8; 24];
            let s = format_i64_stack(*n, &mut buf);
            q_tokens.iter().any(|t| t == s)
        }
        AtomValue::Bool(_) | AtomValue::BlobRef(_) | AtomValue::Tuple(_) => false,
    }
}

fn format_i64_stack(n: i64, buf: &mut [u8; 24]) -> &str {
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }
    buf.get(pos..)
        .and_then(|s| std::str::from_utf8(s).ok())
        .unwrap_or("")
}

fn is_scalar_state_value(value: &AtomValue) -> bool {
    match value {
        AtomValue::Int(_) | AtomValue::Bool(_) | AtomValue::Sym(_) => true,
        AtomValue::Literal(s) => s.len() <= 48 && s.split_whitespace().count() <= 3,
        AtomValue::BlobRef(_) | AtomValue::Tuple(_) => false,
    }
}

fn structured_single_state(atom: &Atom) -> Option<(&str, &str, &AtomValue)> {
    if !atom.deref_blobs.is_empty() {
        return None;
    }
    let AtomKind::State {
        subject,
        slot,
        cardinality: Cardinality::Single,
        value,
    } = &atom.kind
    else {
        return None;
    };
    if subject.contains(':')
        || slot.starts_with("dt_")
        || slot == "doctree_root"
        || slot.starts_with("turn_")
    {
        return None;
    }
    Some((subject.as_str(), slot.as_str(), value))
}

pub(super) fn is_contested_slot_shadowed(
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    now_ms: i64,
    atom: &Atom,
) -> bool {
    if target_scope.specificity() == 0 || single_state_key(&atom.kind).is_none() {
        return false;
    }
    for m in (0u8..16).rev() {
        if ((m & 1) != 0 && target_scope.workspace.is_none())
            || ((m & 2) != 0 && target_scope.repo.is_none())
            || ((m & 4) != 0 && target_scope.task.is_none())
            || ((m & 8) != 0 && target_scope.session.is_none())
        {
            continue;
        }
        let scope = ScopeKey {
            workspace: ((m & 1) != 0)
                .then(|| target_scope.workspace.clone())
                .flatten(),
            repo: ((m & 2) != 0).then(|| target_scope.repo.clone()).flatten(),
            task: ((m & 4) != 0).then(|| target_scope.task.clone()).flatten(),
            session: ((m & 8) != 0)
                .then(|| target_scope.session.clone())
                .flatten(),
        };
        if scope == atom.scope || !atom.scope.subsumes(&scope) {
            continue;
        }
        let Some(key) = compute_slot_key(&atom.space_id, &scope, &atom.kind) else {
            continue;
        };
        if let Some(active) = ep.active_in_slot(&atom.space_id, &key)
            && active.status == LifecycleState::Active
            && active.tier >= atom.tier
            && !active.anchors.iter().any(|a| a.is_lease_expired(now_ms))
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_contested_peers(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    target_scope: &ScopeKey,
    query: &str,
    active_symbols: &[String],
    now_ms: i64,
    seen: &mut FxHashSet<DocId>,
    scored: &mut Vec<(DocId, CandScore)>,
) {
    scored.retain(|&(doc_id, _)| {
        (soa.flag(doc_id as usize) & SOA_FLAG_CONTESTED) == 0
            || soa
                .atom_id_at(doc_id)
                .and_then(|aid| ep.get_atom(aid))
                .is_some_and(|a| !is_contested_slot_shadowed(ep, target_scope, now_ms, a))
    });
    let mut groups: FxHashSet<&str> = FxHashSet::default();
    for &(doc_id, _) in scored.iter() {
        if (soa.flag(doc_id as usize) & SOA_FLAG_CONTESTED) != 0
            && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let Some(g) = atom.conflict_group.as_deref().or(atom.slot_key.as_deref())
        {
            groups.insert(g);
        }
    }
    let mut tokens = Vec::new();
    extract_query_tokens_into(query, active_symbols, &mut tokens);
    let named = |key: &str| tokens.iter().any(|t| t.eq_ignore_ascii_case(key));
    let visible = |f, atom: &Atom| {
        atom.scope.subsumes(target_scope)
            && atom_min_lease_ms(f, atom).is_none_or(|m| m > now_ms)
            && !is_contested_slot_shadowed(ep, target_scope, now_ms, atom)
    };
    let mut subjects = scored
        .iter()
        .map(|&(id, _)| id)
        .chain(soa.meta.contested_docs.iter().copied())
        .filter_map(|id| {
            let atom = ep.get_atom(soa.atom_id_at(id)?)?;
            let (subject, _) = single_state_key(&atom.kind)?;
            (named(subject) && visible(soa.flag(id as usize), atom)).then_some(subject)
        });
    let multi_subject = subjects
        .next()
        .is_some_and(|first| subjects.any(|s| s != first));
    for &doc_id in &soa.meta.contested_docs {
        let f = soa.flag(doc_id as usize);
        if !seen.contains(&doc_id)
            && (f & SOA_FLAG_CONTESTED) != 0
            && let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid))
            && let Some(g) = atom.conflict_group.as_deref().or(atom.slot_key.as_deref())
            && (groups.contains(g)
                || single_state_key(&atom.kind).is_some_and(|(subject, slot)| {
                    named(subject) && (multi_subject || named(slot))
                }))
            && visible(f, atom)
        {
            seen.insert(doc_id);
            scored.push((
                doc_id,
                CandScore {
                    struct_milli: 1_500,
                    ..CandScore::default()
                },
            ));
        }
    }
}

pub(super) fn filter_single_state_slot_precision(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    req: &CompileRequest,
    query: &str,
    intent: QueryIntent,
    now_ms: i64,
    scored_docs: &mut Vec<(DocId, CandScore)>,
) {
    if scored_docs.is_empty()
        || query.trim().is_empty()
        || !req.external_semantic_seeds.is_empty()
        || matches!(
            intent,
            QueryIntent::MultiHopRelational
                | QueryIntent::MultiSessionEnumeration
                | QueryIntent::TemporalReasoning
                | QueryIntent::InContextClassification
                | QueryIntent::LongDocumentSummary
        )
    {
        return;
    }
    let any_structured = scored_docs.iter().any(|&(doc_id, _)| {
        soa.atom_id_at(doc_id)
            .and_then(|aid| ep.get_atom(aid))
            .is_some_and(|atom| structured_single_state(atom).is_some())
    });
    if !any_structured {
        return;
    }

    SLOT_FILTER_QTOK.with(|cell| {
        let mut q_tokens = cell.borrow_mut();
        extract_query_tokens_into(query, &req.active_symbols, &mut q_tokens);
        if q_tokens.is_empty() {
            return;
        }

        let has_active_full_slot_match = scored_docs.iter().any(|&(doc_id, _)| {
            let f = soa.flag(doc_id as usize);
            let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
                return false;
            };
            if atom.status != LifecycleState::Active
                || !atom.scope.subsumes(&req.target_scope)
                || atom_min_lease_ms(f, atom).is_some_and(|m| m <= now_ms)
            {
                return false;
            }
            let Some((subject, slot, _)) = structured_single_state(atom) else {
                return false;
            };
            ident_matches_query(subject, &q_tokens) && ident_matches_query(slot, &q_tokens)
        });

        let multi_token_query = q_tokens.len() >= 2 && req.active_symbols.is_empty();
        if !has_active_full_slot_match && !multi_token_query {
            return;
        }

        const DIRECT_KEEP_MASK: u16 = CH_ALIAS | CH_TRIGGER | CH_SYMBOL | CH_EXACT;
        scored_docs.retain(|&(doc_id, sc)| {
            let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
                return true;
            };
            let Some((subject, slot, value)) = structured_single_state(atom) else {
                return true;
            };
            let subj_hit = ident_matches_query(subject, &q_tokens);
            let slot_hit = ident_matches_query(slot, &q_tokens);
            if subj_hit && slot_hit {
                return true;
            }
            if value_matches_query(value, &q_tokens) {
                return true;
            }
            if (sc.channels & DIRECT_KEEP_MASK) != 0 {
                return true;
            }
            if has_active_full_slot_match {
                return false;
            }
            if multi_token_query && is_scalar_state_value(value) {
                return false;
            }
            true
        });
    });
}
