use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::query_planner::{looks_like_code_or_legal_text, strip_quoted_segments};
use norma_core::{Atom, AtomKind, AtomValue, hash_term_u64, lemmatize_english_token};
use norma_engine::epistemic::EpistemicState;
use norma_engine::native_db::soa::SpaceSoaArena;
use norma_lexicon::{LexemeSynRef, Nlx1Lexicon, RelKind, SynsetEdge};

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, clause_body_slice};

#[path = "entity_state_cues.rs"]
mod cues;

use self::cues::{has_first_person_profile_cue, has_strong_preference_cue};
use super::turn_role::{TurnRole, resolve_atom_role};

const MAX_PROFILE_ENTRIES: usize = 512;
const MAX_ENTRY_TERMS: usize = 40;
const MAX_ENTRY_SYN0: usize = 32;
const MAX_ENTRY_SYN1: usize = 72;
const MAX_QUERY_WORDS: usize = 16;
const MAX_HYPONYMS_PER_SYN: usize = 12;
const MAX_HUB_SYN_DEGREE: usize = 96;

#[derive(Clone, Debug)]
pub(crate) struct EntityProfileEntry {
    pub(crate) doc_id: DocId,
    pub(crate) terms: Box<[u64]>,
    pub(crate) syn_0: Box<[u32]>,
    pub(crate) syn_1: Box<[u32]>,
    pub(crate) has_strong_pref_cue: bool,
    pub(crate) origin_seq: u64,
}

#[derive(Clone, Debug, Default)]
pub struct EntityStateTable {
    pub(crate) head_seq: u64,
    pub(crate) user_self: Box<[EntityProfileEntry]>,
    pub(crate) syn_df: FxHashMap<u32, u16>,
}

impl EntityStateTable {
    #[must_use]
    pub const fn head_seq(&self) -> u64 {
        self.head_seq
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.user_self.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.user_self.is_empty()
    }

    #[must_use]
    pub(crate) fn entry_meta(&self, doc_id: DocId) -> Option<(bool, u64)> {
        self.user_self
            .iter()
            .find(|e| e.doc_id == doc_id)
            .map(|e| (e.has_strong_pref_cue, e.origin_seq))
    }
}

fn strip_leading_meta(s: &str) -> &str {
    let mut cur = s.trim_start();
    while cur.starts_with('[') {
        let Some(end) = cur.find(']') else {
            break;
        };
        if end > 96 {
            break;
        }
        let Some(rest) = cur.get(end + 1..) else {
            break;
        };
        cur = rest.trim_start();
    }
    cur
}

fn is_profile_stopword(low: &str) -> bool {
    const STOPS: &str = " about activities activity advice after also always and any are area around been before being best better between both but can could curious currently decide did different does doing done during each every extra favorite feel feeling for from get getting give going good great had happening has have having help her here him his how idea ideas improve interesting into its just keep kind know last like likely little local look looking made make making many may maybe might more most much must myself need never new next not noticed now only option options other our out over own part people perhaps performing plan planning please pretty probably question really reason recent recently recommend recommendation recommendations right said same seem should since some something sometimes soon start stay still such suggest suggestion suggestions sure take taking talk talking tell than thank thanks that the their them then there these they thing things think thinking this those through time tips today tonight try trying very wait want wanted was ways week weekend well went were what when where whether which while who why will with wonder wondering would you your ";
    low.len() < 3
        || low.bytes().all(|b| b.is_ascii_digit())
        || STOPS.split_ascii_whitespace().any(|w| w == low)
}

fn has_explicit_profile_slot(atom: &Atom) -> bool {
    match &atom.kind {
        AtomKind::State { subject, slot, .. } => {
            let s_low = slot.to_ascii_lowercase();
            let sub_low = subject.to_ascii_lowercase();
            s_low.contains("pref")
                || s_low.contains("profile")
                || s_low.contains("habit")
                || s_low.contains("constraint")
                || sub_low == "user"
                || sub_low.starts_with("user:")
        }
        _ => false,
    }
}

fn extract_content_words(lower: &str, max_words: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(max_words.min(24));
    for raw in lower.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
        let tok = raw.trim_matches(['-', '_']);
        if tok.is_ascii() {
            if tok.len() < 3 || is_profile_stopword(tok) {
                continue;
            }
            if !out.iter().any(|w| w == tok) {
                out.push(tok.to_owned());
                if out.len() >= max_words {
                    break;
                }
            }
        } else {
            let chars: Vec<char> = tok.chars().collect();
            if chars.len() < 2 {
                continue;
            }
            for win in chars.windows(2) {
                let mut bg = String::with_capacity(8);
                if let (Some(&c0), Some(&c1)) = (win.first(), win.get(1)) {
                    bg.push(c0);
                    bg.push(c1);
                }
                if !bg.is_empty() && !out.iter().any(|w| w == &bg) {
                    out.push(bg);
                    if out.len() >= max_words {
                        return out;
                    }
                }
            }
        }
    }
    out
}

fn extract_hashed_terms(words: &[String], max_terms: usize) -> Vec<u64> {
    let mut out = Vec::with_capacity(max_terms.min(32));
    for tok in words {
        let h = hash_term_u64(tok);
        if !out.contains(&h) {
            out.push(h);
            if out.len() >= max_terms {
                break;
            }
        }
        let lem = lemmatize_english_token(tok);
        if lem.len() >= 3 && lem != *tok {
            let lh = hash_term_u64(&lem);
            if !out.contains(&lh) && out.len() < max_terms {
                out.push(lh);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn is_non_hub_synset(lex: &Nlx1Lexicon, syn_id: u32, probe_buf: &mut Vec<SynsetEdge>) -> bool {
    lex.synset_edges(syn_id, probe_buf);
    probe_buf.len() <= MAX_HUB_SYN_DEGREE
}

fn collect_synsets_0_and_1(
    lex: &Nlx1Lexicon,
    words: &[String],
    max_syn0: usize,
    max_syn1: usize,
) -> (Vec<u32>, Vec<u32>) {
    let mut syn0: Vec<u32> = Vec::with_capacity(max_syn0.min(24));
    let mut syn_buf: Vec<LexemeSynRef> = Vec::with_capacity(8);
    for w in words {
        let mut try_word = |cand: &str| {
            let Some(lk) = lex.lookup_surface(cand) else {
                return false;
            };
            lex.lexeme_synsets(lk.lex_id, &mut syn_buf);
            for sr in syn_buf.iter().take(2) {
                if !syn0.contains(&sr.syn_id) {
                    syn0.push(sr.syn_id);
                    if syn0.len() >= max_syn0 {
                        return true;
                    }
                }
            }
            !syn_buf.is_empty()
        };
        if !try_word(w) {
            let lem = lemmatize_english_token(w);
            if lem.len() >= 3 && lem != *w {
                let _ = try_word(&lem);
            }
        }
        if syn0.len() >= max_syn0 {
            break;
        }
    }
    syn0.sort_unstable();
    syn0.dedup();

    let mut syn1: Vec<u32> = Vec::with_capacity(max_syn1.min(48));
    let mut edge_buf: Vec<SynsetEdge> = Vec::with_capacity(24);
    let mut probe_buf: Vec<SynsetEdge> = Vec::with_capacity(24);
    for &s0 in &syn0 {
        lex.synset_edges(s0, &mut edge_buf);
        let mut hypo_cnt = 0usize;
        for e in &edge_buf {
            let is_hypo = e.rel_kind == RelKind::Hyponym as u8;
            if is_hypo {
                if hypo_cnt >= MAX_HYPONYMS_PER_SYN {
                    continue;
                }
                hypo_cnt += 1;
            }
            let allowed = matches!(
                RelKind::from_u8(e.rel_kind),
                Some(
                    RelKind::Hypernym
                        | RelKind::Hyponym
                        | RelKind::Holonym
                        | RelKind::Meronym
                        | RelKind::Derivation
                        | RelKind::Entailment
                        | RelKind::DomainTopic
                        | RelKind::Similar
                )
            );
            if !allowed || syn0.binary_search(&e.target_syn).is_ok() {
                continue;
            }
            if !is_non_hub_synset(lex, e.target_syn, &mut probe_buf) {
                continue;
            }
            if !syn1.contains(&e.target_syn) {
                syn1.push(e.target_syn);
                if syn1.len() >= max_syn1 {
                    break;
                }
            }
        }
        if syn1.len() >= max_syn1 {
            break;
        }
    }
    syn1.sort_unstable();
    syn1.dedup();
    (syn0, syn1)
}

pub(super) fn expand_nlx1_consultation_terms(
    clean_lower: &str,
    focus_words: &[String],
    max_terms: usize,
) -> Vec<String> {
    if max_terms == 0 {
        return Vec::new();
    }
    let Some(lex) = norma_lexicon::default_lexicon() else {
        return Vec::new();
    };
    expand_nlx1_consultation_terms_with_lexicon(lex, clean_lower, focus_words, max_terms)
}

pub(crate) fn expand_nlx1_consultation_terms_with_lexicon(
    lex: &Nlx1Lexicon,
    clean_lower: &str,
    focus_words: &[String],
    max_terms: usize,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: FxHashSet<String> = FxHashSet::default();
    for fw in focus_words {
        seen.insert(fw.clone());
    }
    let refs: Vec<&str> = focus_words.iter().map(String::as_str).collect();
    for exp in lex.expand_query_sense_gated(clean_lower, &refs) {
        if exp.weight_q8 >= 136
            && exp.term.len() >= 3
            && !is_profile_stopword(&exp.term)
            && seen.insert(exp.term.clone())
        {
            out.push(exp.term);
            if out.len() >= max_terms {
                return out;
            }
        }
    }
    let (syn0, syn1) = collect_synsets_0_and_1(lex, focus_words, 12, 32);
    let mut head_buf: Vec<u32> = Vec::with_capacity(8);
    for syn_id in syn0.into_iter().chain(syn1) {
        lex.synset_head_lexemes(syn_id, &mut head_buf);
        for &hl in head_buf.iter().take(2) {
            if let Some(s) = lex.canonical_str(hl)
                && !s.contains(' ')
                && s.len() >= 3
                && !is_profile_stopword(s)
                && seen.insert(s.to_owned())
            {
                out.push(s.to_owned());
                if out.len() >= max_terms {
                    return out;
                }
            }
        }
    }
    out
}

pub(crate) fn build_entity_state_table(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    head_seq: u64,
) -> EntityStateTable {
    build_entity_state_table_with_lexicon(soa, ep, head_seq, norma_lexicon::default_lexicon())
}

pub(crate) fn build_entity_state_table_with_lexicon(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    head_seq: u64,
    lex: Option<&Nlx1Lexicon>,
) -> EntityStateTable {
    let mut entries: Vec<EntityProfileEntry> = Vec::new();
    let flags = soa.flags_slice();
    for (idx, &f) in flags.iter().enumerate() {
        if (f & SOA_FLAG_ACTIVE) == 0 {
            continue;
        }
        let doc_id = idx as DocId;
        let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) else {
            continue;
        };
        let role = resolve_atom_role(soa, ep, atom);
        if matches!(role, TurnRole::Assistant) {
            continue;
        }
        let body = match &atom.kind {
            AtomKind::State {
                value: AtomValue::Literal(s) | AtomValue::Sym(s),
                ..
            } => strip_leading_meta(s.as_str()),
            _ => strip_leading_meta(clause_body_slice(soa.clause_str(doc_id))),
        };
        let min_len = if body.is_ascii() { 20 } else { 12 };
        if body.len() < min_len || looks_like_code_or_legal_text(body) {
            continue;
        }
        let unquoted = strip_quoted_segments(body);
        let unquoted_trim = unquoted.trim();
        let lower = unquoted_trim.to_ascii_lowercase();
        let explicit_slot = has_explicit_profile_slot(atom);
        let fp_cue = has_first_person_profile_cue(&lower, unquoted_trim);
        if !explicit_slot && !fp_cue {
            continue;
        }
        let words = extract_content_words(&body.to_ascii_lowercase(), MAX_ENTRY_TERMS);
        let terms = extract_hashed_terms(&words, MAX_ENTRY_TERMS);
        if terms.is_empty() {
            continue;
        }
        let (syn_0, syn_1) = if let Some(lx) = lex {
            collect_synsets_0_and_1(lx, &words, MAX_ENTRY_SYN0, MAX_ENTRY_SYN1)
        } else {
            (Vec::new(), Vec::new())
        };
        entries.push(EntityProfileEntry {
            doc_id,
            terms: terms.into_boxed_slice(),
            syn_0: syn_0.into_boxed_slice(),
            syn_1: syn_1.into_boxed_slice(),
            has_strong_pref_cue: explicit_slot || has_strong_preference_cue(&lower, unquoted_trim),
            origin_seq: soa.origin_seq(idx),
        });
    }
    if entries.len() > MAX_PROFILE_ENTRIES {
        entries.sort_unstable_by(|a, b| {
            b.has_strong_pref_cue
                .cmp(&a.has_strong_pref_cue)
                .then_with(|| b.origin_seq.cmp(&a.origin_seq))
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        entries.truncate(MAX_PROFILE_ENTRIES);
    }
    let mut syn_df: FxHashMap<u32, u16> = FxHashMap::default();
    for entry in &entries {
        for &s in entry.syn_0.iter().chain(entry.syn_1.iter()) {
            let cnt = syn_df.entry(s).or_insert(0);
            *cnt = cnt.saturating_add(1);
        }
    }
    EntityStateTable {
        head_seq,
        user_self: entries.into_boxed_slice(),
        syn_df,
    }
}

fn count_sorted_overlap_with_df(
    a: &[u32],
    b: &[u32],
    syn_df: &FxHashMap<u32, u16>,
    max_df: u16,
    cap: u32,
) -> u32 {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let mut hits = 0u32;
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            i += 1;
        } else if a[i] > b[j] {
            j += 1;
        } else {
            let df = syn_df.get(&a[i]).copied().unwrap_or(1);
            if df <= max_df {
                hits = hits.saturating_add(1);
                if hits >= cap {
                    break;
                }
            }
            i += 1;
            j += 1;
        }
    }
    hits
}

pub(crate) fn query_entity_state_table(
    table: &EntityStateTable,
    clean_query: &str,
    max_hits: usize,
) -> Vec<(DocId, u32)> {
    query_entity_state_table_with_lexicon(
        table,
        clean_query,
        max_hits,
        norma_lexicon::default_lexicon(),
    )
}

pub(crate) fn query_entity_state_table_with_lexicon(
    table: &EntityStateTable,
    clean_query: &str,
    max_hits: usize,
    lex: Option<&Nlx1Lexicon>,
) -> Vec<(DocId, u32)> {
    if table.user_self.is_empty() || clean_query.trim().is_empty() || max_hits == 0 {
        return Vec::new();
    }
    let lower = clean_query.to_ascii_lowercase();
    let q_words = extract_content_words(&lower, MAX_QUERY_WORDS);
    let direct_hashes = extract_hashed_terms(&q_words, MAX_QUERY_WORDS);
    if direct_hashes.is_empty() {
        return Vec::new();
    }

    let mut expanded_hashes: FxHashSet<u64> = FxHashSet::default();
    let (q_syn0, q_syn1) = if let Some(lx) = lex {
        let refs: Vec<&str> = q_words.iter().map(String::as_str).collect();
        for exp in lx.expand_query_sense_gated(&lower, &refs) {
            if exp.weight_q8 >= 140 {
                expanded_hashes.insert(hash_term_u64(&exp.term));
            }
        }
        collect_synsets_0_and_1(lx, &q_words, 20, 56)
    } else {
        (Vec::new(), Vec::new())
    };

    let n_entries = table.user_self.len();
    let max_df_hop1 = ((n_entries / 4).max(6)).min(u16::MAX as usize) as u16;
    let max_df_hop2 = ((n_entries / 5).max(5)).min(u16::MAX as usize) as u16;

    let mut scored: Vec<(u32, u64, DocId)> = Vec::new();
    for entry in table.user_self.iter() {
        let mut direct_hits = 0u32;
        for &h in &direct_hashes {
            if entry.terms.binary_search(&h).is_ok() {
                direct_hits = direct_hits.saturating_add(1);
            }
        }
        let mut exp_hits = 0u32;
        if !expanded_hashes.is_empty() {
            for &th in entry.terms.iter() {
                if expanded_hashes.contains(&th) && direct_hashes.binary_search(&th).is_err() {
                    exp_hits = exp_hits.saturating_add(1);
                    if exp_hits >= 4 {
                        break;
                    }
                }
            }
        }
        let hop0_hits =
            count_sorted_overlap_with_df(&q_syn0, &entry.syn_0, &table.syn_df, max_df_hop1, 3);
        let hop1_a =
            count_sorted_overlap_with_df(&q_syn0, &entry.syn_1, &table.syn_df, max_df_hop1, 3);
        let hop1_b =
            count_sorted_overlap_with_df(&q_syn1, &entry.syn_0, &table.syn_df, max_df_hop1, 3);
        let hop1_hits = hop1_a.saturating_add(hop1_b).min(4);
        let hop2_hits =
            count_sorted_overlap_with_df(&q_syn1, &entry.syn_1, &table.syn_df, max_df_hop2, 4);

        if direct_hits == 0 && exp_hits == 0 && hop0_hits == 0 && hop1_hits == 0 && hop2_hits == 0 {
            continue;
        }
        let mut sc = direct_hits
            .min(4)
            .saturating_mul(720)
            .saturating_add(hop0_hits.saturating_mul(560))
            .saturating_add(hop1_hits.saturating_mul(440))
            .saturating_add(hop2_hits.saturating_mul(320))
            .saturating_add(exp_hits.saturating_mul(320));
        if entry.has_strong_pref_cue {
            sc = sc.saturating_add(240);
        }
        if direct_hits > 0 && (hop0_hits > 0 || hop1_hits > 0) {
            sc = sc.saturating_add(280);
        }
        if sc >= 540 {
            scored.push((sc.min(3_200), entry.origin_seq, entry.doc_id));
        }
    }
    scored.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored
        .into_iter()
        .take(max_hits)
        .map(|(sc, _, d)| (d, sc))
        .collect()
}

pub(crate) fn top_recent_profile_entries(
    table: &EntityStateTable,
    max_hits: usize,
) -> Vec<(DocId, bool, u64)> {
    if table.user_self.is_empty() || max_hits == 0 {
        return Vec::new();
    }
    let mut ranked: Vec<(bool, u64, DocId)> = table
        .user_self
        .iter()
        .map(|e| (e.has_strong_pref_cue, e.origin_seq, e.doc_id))
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    ranked
        .into_iter()
        .take(max_hits)
        .map(|(strong, seq, doc_id)| (doc_id, strong, seq))
        .collect()
}

pub(crate) fn compute_source_span_key(soa: &SpaceSoaArena, doc_id: DocId, atom: &Atom) -> u64 {
    let body = strip_leading_meta(clause_body_slice(soa.clause_str(doc_id))).trim();
    if body.len() < 40 {
        return 0;
    }
    let sess = soa.session_str(doc_id);
    let mut norm = String::with_capacity(128);
    norm.push_str(sess);
    norm.push('|');
    if let AtomKind::State { subject, .. } = &atom.kind
        && sess.is_empty()
    {
        norm.push_str(subject);
        norm.push('|');
    }
    let mut emitted = 0usize;
    let mut prev_ws = false;
    for ch in body.chars() {
        if emitted >= 112 {
            break;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                norm.push(' ');
                emitted += 1;
                prev_ws = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                norm.push(lc);
            }
            emitted += 1;
            prev_ws = false;
        }
    }
    let h = hash_term_u64(&norm);
    if h == 0 { 1 } else { h }
}
