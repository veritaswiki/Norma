use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::lemmatize_english_token;
use norma_engine::SpaceRecallView;

use crate::derived_cache_types::{DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED, clause_body_slice};

const RM3_SEED_DOCS: usize = 6;
const RM3_LAMBDA_PCT: u64 = 30;
const RM3_NEAR_WINDOW: usize = 8;
const RM3_MAX_TOKENS_PER_DOC: usize = 160;

fn strip_meta_prefix(s: &str) -> &str {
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

fn is_rm3_stopword(w: &str) -> bool {
    const STOPS: &str = " about actually after again also always another around because been before being between both bring came come could currently definite definitely didn doesn doing done dont down during each either else enough even ever every everyone everything feel feeling felt find first found from getting give going good great guess happy have having heard help here hers herself high himself hope however idea ideas into just keep kind know known last later least less like likely little live long look looking looks made make making many maybe mean might mind more most much must myself need never next nice nothing notice noticed number often okay only other others ours ourselves over part people perhaps place plan planning play please point pretty probably question quite rather really recent recently right said same seem seems seen self several should show since some somebody someone something sometimes soon sort start started still stop stuff such sure take taken taking talk talking tell than thank thanks that their theirs them themselves then there these they thing things think thinking this those though thought three through time times today together told tonight took toward tried trying turn turned under until upon used using usually very want wanted wanting week weeks well went were what whatever when where whether which while whole whom whose will with within without wonder wondering work working world would yeah year years your yours yourself ";
    w.len() < 4
        || w.bytes().all(|b| b.is_ascii_digit())
        || STOPS.split_ascii_whitespace().any(|s| s == w)
}

#[inline]
fn log2_q8(val: u32) -> u32 {
    if val <= 1 {
        return 64;
    }
    let msb = 31u32.saturating_sub(val.leading_zeros());
    let frac = if msb >= 1 {
        ((val >> (msb.saturating_sub(1))) & 1) * 128
    } else {
        0
    };
    msb.saturating_mul(256).saturating_add(frac).max(64)
}

use super::multihop_legs::doc_session_hash;

fn select_diverse_seeds(
    view: &SpaceRecallView<'_>,
    seed_docs: &[(DocId, u32)],
) -> Vec<(DocId, u32)> {
    let mut chosen: Vec<(DocId, u32)> = Vec::with_capacity(RM3_SEED_DOCS);
    let mut seen_sessions: FxHashSet<u64> = FxHashSet::default();
    let mut overflow: Vec<(DocId, u32)> = Vec::new();
    for &(doc_id, sc) in seed_docs.iter().take(24) {
        let f = view.soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let sid = doc_session_hash(view.soa, view.ep, doc_id);
        if seen_sessions.insert(sid) {
            chosen.push((doc_id, sc.max(1)));
            if chosen.len() >= RM3_SEED_DOCS {
                return chosen;
            }
        } else {
            overflow.push((doc_id, sc.max(1)));
        }
    }
    for item in overflow {
        if chosen.len() >= RM3_SEED_DOCS {
            break;
        }
        chosen.push(item);
    }
    chosen
}

#[derive(Default)]
struct TermAccum {
    rm3_mass: u64,
    seed_hits: u16,
    near_hits: u16,
    has_cap: bool,
}

pub(super) fn compute_rm3_npmi_feedback_terms(
    view: &SpaceRecallView<'_>,
    seed_docs: &[(DocId, u32)],
    query_terms_lower: &[String],
    negated_terms: &[String],
    max_terms: usize,
) -> Vec<(String, u16)> {
    if seed_docs.is_empty() || max_terms == 0 {
        return Vec::new();
    }
    let seeds = select_diverse_seeds(view, seed_docs);
    if seeds.is_empty() {
        return Vec::new();
    }
    let total_docs = view.doc_count().max(1) as u32;
    let total_seed_score: u64 = seeds
        .iter()
        .map(|&(_, sc)| u64::from(sc.max(1)))
        .sum::<u64>()
        .max(1);

    let mut q_set: FxHashSet<String> = FxHashSet::default();
    for qt in query_terms_lower {
        let low = qt.to_ascii_lowercase();
        let lem = lemmatize_english_token(&low);
        q_set.insert(low);
        if lem.len() >= 3 {
            q_set.insert(lem);
        }
    }
    let mut neg_set: FxHashSet<String> = FxHashSet::default();
    for nt in negated_terms {
        let low = nt.to_ascii_lowercase();
        let lem = lemmatize_english_token(&low);
        neg_set.insert(low);
        if lem.len() >= 3 {
            neg_set.insert(lem);
        }
    }

    let mut stats: FxHashMap<String, TermAccum> = FxHashMap::default();
    let mut toks: Vec<(String, bool, bool)> = Vec::with_capacity(RM3_MAX_TOKENS_PER_DOC);
    let mut doc_tf: FxHashMap<String, (u32, bool, bool)> = FxHashMap::default();

    for &(doc_id, sc) in &seeds {
        let body = strip_meta_prefix(clause_body_slice(view.soa.clause_str(doc_id)));
        toks.clear();
        for raw in body.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
            if toks.len() >= RM3_MAX_TOKENS_PER_DOC {
                break;
            }
            let cleaned = raw.trim_matches(['-', '_']);
            if cleaned.len() < 3 || !cleaned.is_ascii() {
                continue;
            }
            let low = cleaned.to_ascii_lowercase();
            let lem = lemmatize_english_token(&low);
            let is_q = q_set.contains(&low) || q_set.contains(&lem);
            let is_cap = cleaned
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_uppercase())
                && cleaned.bytes().any(|b| b.is_ascii_lowercase());
            toks.push((low, is_q, is_cap));
        }
        if toks.is_empty() {
            continue;
        }
        let doc_len = (toks.len() as u64).max(8);
        let p_d_q10 = ((u64::from(sc.max(1)) * 1_024) / total_seed_score).max(32);

        doc_tf.clear();
        for (idx, (low, is_q, is_cap)) in toks.iter().enumerate() {
            if *is_q || is_rm3_stopword(low) {
                continue;
            }
            let lem = lemmatize_english_token(low);
            if neg_set.contains(low) || neg_set.contains(&lem) {
                continue;
            }
            let lo = idx.saturating_sub(RM3_NEAR_WINDOW);
            let hi = idx.saturating_add(RM3_NEAR_WINDOW + 1).min(toks.len());
            let near_q = toks
                .get(lo..hi)
                .is_some_and(|win| win.iter().any(|(_, q, _)| *q));
            let entry = doc_tf.entry(low.clone()).or_insert((0, false, false));
            entry.0 = entry.0.saturating_add(1);
            entry.1 |= near_q;
            entry.2 |= *is_cap;
        }

        for (term, (tf, near_q, is_cap)) in doc_tf.drain() {
            let mass = (p_d_q10
                .saturating_mul(u64::from(tf.min(6)))
                .saturating_mul(256))
                / doc_len;
            let acc = stats.entry(term).or_default();
            acc.rm3_mass = acc.rm3_mass.saturating_add(mass);
            acc.seed_hits = acc.seed_hits.saturating_add(1);
            if near_q {
                acc.near_hits = acc.near_hits.saturating_add(1);
            }
            acc.has_cap |= is_cap;
        }
    }

    let max_df = if total_docs >= 16 {
        (total_docs / 3).max(4)
    } else {
        total_docs
    };
    let mut ranked: Vec<(u64, String)> = Vec::with_capacity(stats.len());
    for (term, acc) in stats {
        let df_raw = view.term_df(&term);
        let df = if df_raw > 0 {
            df_raw
        } else if view.has_term(&term) {
            1
        } else {
            continue;
        };
        if df > max_df {
            continue;
        }
        let idf_q8 = u64::from(log2_q8(1 + total_docs / df.max(1)));
        let mut npmi_q8: u64 = 256;
        if acc.seed_hits >= 2 {
            npmi_q8 = npmi_q8.saturating_add(96);
        }
        if acc.seed_hits >= 3 {
            npmi_q8 = npmi_q8.saturating_add(64);
        }
        if acc.near_hits >= 1 {
            npmi_q8 = npmi_q8.saturating_add(88);
        }
        if acc.has_cap {
            npmi_q8 = npmi_q8.saturating_add(48);
        }
        let score = (acc
            .rm3_mass
            .saturating_mul(idf_q8)
            .saturating_mul(npmi_q8)
            .saturating_mul(RM3_LAMBDA_PCT))
            / 100;
        if score > 0 {
            ranked.push((score, term));
        }
    }

    ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let top_sc = ranked.first().map_or(1, |&(s, _)| s).max(1);
    let mut out: Vec<(String, u16)> = Vec::with_capacity(max_terms);
    let mut seen_lem: FxHashSet<String> = FxHashSet::default();
    for (sc, term) in ranked {
        let lem = lemmatize_english_token(&term);
        let key = if lem.len() >= 3 { lem } else { term.clone() };
        if !seen_lem.insert(key) {
            continue;
        }
        let w = ((sc.saturating_mul(216)) / top_sc).clamp(128, 216) as u16;
        out.push((term, w));
        if out.len() >= max_terms {
            break;
        }
    }
    out
}
