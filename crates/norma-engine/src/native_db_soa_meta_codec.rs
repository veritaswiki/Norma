use std::collections::BTreeSet;
use std::fmt::Write as _;

use norma_core::fxhash::FxHashMap;
use norma_core::{
    Atom, AtomKind, AtomValue, QueryTokenScratch, ScopeKey, hash_term_u64, is_cjk_char,
    normalize_entity_alias, normalize_fullwidth_char, tokenize_query_into,
};

use crate::error::{EngineError, EngineResult};
use crate::ledger::atom_codec::{read_scope, write_scope};
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::native_db::soa_meta::{
    SoaAliasEntry, SoaAliasGraph, SoaMetaIndex, SoaTriggerEntry, build_csr_from_map,
};

const MAX_ALIAS_CLOSURE: usize = 12;
const TRIM_CHARS: &str = " \t\r\n\"'`()[]{}<>【】（）「」『』,.;:，。；：";
const BAD_CHARS: &str = "{}[]<>`\"\\;=\n\r\t";
const EQ_SEPS: &[&str] = &[
    " <=> ", " <-> ", " -> ", " = ", " ↔ ", " → ", "↔", "→", " aka ", " AKA ", " alias ", "别名",
    "简称", "亦称",
];
const ALIAS_SLOTS: &[&str] = &[
    "alias",
    "aliases",
    "aka",
    "same_as",
    "canonical",
    "canonical_name",
    "synonym",
    "synonyms",
];
const NS_PREFIXES: &[&str] = &[
    "alias", "entity", "svc", "host", "node", "user", "model", "tool", "op", "skill", "rule",
    "policy", "zh", "mix", "synth",
];
const GENERIC_STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "from",
    "into",
    "that",
    "this",
    "true",
    "false",
    "none",
    "null",
    "default",
    "active",
    "global",
    "local",
    "value",
    "state",
    "status",
    "config",
    "rule",
    "note",
    "summary",
    "detail",
    "spec",
    "runtime",
    "canonical",
    "alias",
];
const TWO_CHAR_STOP: &[&str] = &[
    "am", "an", "as", "at", "be", "by", "do", "go", "he", "if", "in", "is", "it", "me", "my", "no",
    "of", "on", "or", "so", "to", "up", "us", "we",
];

pub(crate) fn encode_meta_index(meta: &SoaMetaIndex) -> EngineResult<Vec<u8>> {
    let mut w = BinaryWriter::with_capacity(512);
    w.write_u8(1);
    let mut flags = 0u8;
    if meta.has_non_global_scope {
        flags |= 1 << 0;
    }
    if meta.has_leases {
        flags |= 1 << 1;
    }
    if meta.has_file_anchors {
        flags |= 1 << 2;
    }
    if meta.has_credit_feedback {
        flags |= 1 << 3;
    }
    if meta.has_potential_exemplars {
        flags |= 1 << 4;
    }
    if meta.is_exemplar_bank {
        flags |= 1 << 5;
    }
    w.write_u8(flags);

    w.write_len(meta.triggers.len())?;
    for t in &meta.triggers {
        w.write_u32(t.doc_id);
        w.write_bool(t.is_operator);
        w.write_str(&t.target_lower)?;
        w.write_str(&t.rule_lower)?;
        w.write_len(t.terms_lower.len())?;
        for tm in &t.terms_lower {
            w.write_str(tm)?;
        }
    }
    write_csr(
        &mut w,
        &meta.trig_tok_keys,
        &meta.trig_tok_ptr,
        &meta.trig_tok_vals,
    )?;
    w.write_len(meta.aliases.entries.len())?;
    for e in &meta.aliases.entries {
        w.write_str(&e.phrase)?;
        w.write_bool(e.ascii_start);
        w.write_bool(e.ascii_end);
        w.write_len(e.targets.len())?;
        for tg in &e.targets {
            w.write_str(tg)?;
        }
    }
    write_csr(
        &mut w,
        &meta.aliases.anchor_keys,
        &meta.aliases.anchor_ptr,
        &meta.aliases.anchor_vals,
    )?;
    write_csr(
        &mut w,
        &meta.redirect_keys,
        &meta.redirect_ptr,
        &meta.redirect_docs,
    )?;

    w.write_len(meta.lease_expiries.len())?;
    for &(d, ts) in &meta.lease_expiries {
        w.write_u32(d);
        w.write_i64(ts);
    }
    w.write_len(meta.credit_deltas.len())?;
    for &(d, cd) in &meta.credit_deltas {
        w.write_u32(d);
        w.write_i64(cd);
    }
    w.write_len(meta.scope_table.len())?;
    for sc in &meta.scope_table {
        write_scope(&mut w, sc)?;
    }
    w.write_len(meta.non_global_scopes.len())?;
    for &(d, sidx) in &meta.non_global_scopes {
        w.write_u32(d);
        w.write_u16_le(sidx);
    }
    write_u32_vec(&mut w, &meta.pref_docs)?;
    write_u32_vec(&mut w, &meta.rule_docs)?;
    write_u32_vec(&mut w, &meta.contested_docs)?;
    write_u32_vec(&mut w, &meta.quarantine_docs)?;
    write_u32_vec(&mut w, &meta.blob_docs)?;
    write_u32_vec(&mut w, &meta.prefix_eligible_docs)?;
    Ok(w.into_bytes())
}

pub(crate) fn decode_meta_index(bytes: &[u8]) -> EngineResult<SoaMetaIndex> {
    let mut r = BinaryReader::new(bytes);
    let ver = r.read_u8()?;
    if ver != 1 {
        return Err(EngineError::UnsupportedVersion(u16::from(ver)));
    }
    let flags = r.read_u8()?;
    let tcnt = r.read_len(4)?;
    let mut triggers = Vec::with_capacity(tcnt);
    for _ in 0..tcnt {
        let doc_id = r.read_u32()?;
        let is_operator = r.read_bool()?;
        let target_lower = r.read_str()?.into_boxed_str();
        let rule_lower = r.read_str()?.into_boxed_str();
        let mc = r.read_len(1)?;
        let mut terms = Vec::with_capacity(mc);
        for _ in 0..mc {
            terms.push(r.read_str()?.into_boxed_str());
        }
        triggers.push(SoaTriggerEntry {
            doc_id,
            is_operator,
            target_lower,
            rule_lower,
            terms_lower: terms.into_boxed_slice(),
        });
    }
    let (trig_tok_keys, trig_tok_ptr, trig_tok_vals) = read_csr(&mut r)?;
    let acnt = r.read_len(4)?;
    let mut alias_entries = Vec::with_capacity(acnt);
    for _ in 0..acnt {
        let phrase = r.read_str()?.into_boxed_str();
        let ascii_start = r.read_bool()?;
        let ascii_end = r.read_bool()?;
        let tc = r.read_len(1)?;
        let mut targets = Vec::with_capacity(tc);
        for _ in 0..tc {
            targets.push(r.read_str()?.into_boxed_str());
        }
        alias_entries.push(SoaAliasEntry {
            phrase,
            ascii_start,
            ascii_end,
            targets: targets.into_boxed_slice(),
        });
    }
    let (anchor_keys, anchor_ptr, anchor_vals) = read_csr(&mut r)?;
    let (redirect_keys, redirect_ptr, redirect_docs) = read_csr(&mut r)?;

    let lcnt = r.read_len(2)?;
    let mut lease_expiries = Vec::with_capacity(lcnt);
    for _ in 0..lcnt {
        lease_expiries.push((r.read_u32()?, r.read_i64()?));
    }
    let ccnt = r.read_len(2)?;
    let mut credit_deltas = Vec::with_capacity(ccnt);
    for _ in 0..ccnt {
        credit_deltas.push((r.read_u32()?, r.read_i64()?));
    }
    let scnt = r.read_len(1)?;
    let mut scope_table: Vec<ScopeKey> = Vec::with_capacity(scnt);
    for _ in 0..scnt {
        scope_table.push(read_scope(&mut r)?);
    }
    let ngs_cnt = r.read_len(3)?;
    let mut non_global_scopes = Vec::with_capacity(ngs_cnt);
    for _ in 0..ngs_cnt {
        non_global_scopes.push((r.read_u32()?, r.read_u16_le()?));
    }
    let pref_docs = read_u32_vec(&mut r)?;
    let rule_docs = read_u32_vec(&mut r)?;
    let contested_docs = read_u32_vec(&mut r)?;
    let quarantine_docs = read_u32_vec(&mut r)?;
    let blob_docs = read_u32_vec(&mut r)?;
    let prefix_eligible_docs = read_u32_vec(&mut r)?;
    r.finish()?;
    Ok(SoaMetaIndex {
        triggers,
        trig_tok_keys,
        trig_tok_ptr,
        trig_tok_vals,
        aliases: SoaAliasGraph {
            entries: alias_entries,
            anchor_keys,
            anchor_ptr,
            anchor_vals,
        },
        redirect_keys,
        redirect_ptr,
        redirect_docs,
        lease_expiries,
        credit_deltas,
        scope_table,
        non_global_scopes,
        pref_docs,
        rule_docs,
        contested_docs,
        quarantine_docs,
        blob_docs,
        prefix_eligible_docs,
        has_non_global_scope: (flags & (1 << 0)) != 0,
        has_leases: (flags & (1 << 1)) != 0,
        has_file_anchors: (flags & (1 << 2)) != 0,
        has_credit_feedback: (flags & (1 << 3)) != 0,
        has_potential_exemplars: (flags & (1 << 4)) != 0,
        is_exemplar_bank: (flags & (1 << 5)) != 0,
        dirty: false,
    })
}

fn write_u32_vec(w: &mut BinaryWriter, v: &[u32]) -> EngineResult<()> {
    w.write_len(v.len())?;
    for &x in v {
        w.write_u32(x);
    }
    Ok(())
}

fn read_u32_vec(r: &mut BinaryReader<'_>) -> EngineResult<Vec<u32>> {
    let n = r.read_len(1)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(r.read_u32()?);
    }
    Ok(out)
}

fn write_csr(w: &mut BinaryWriter, keys: &[u64], ptr: &[u32], vals: &[u32]) -> EngineResult<()> {
    w.write_len(keys.len())?;
    for &k in keys {
        w.write_u64(k);
    }
    write_u32_vec(w, ptr)?;
    write_u32_vec(w, vals)?;
    Ok(())
}

fn read_csr(r: &mut BinaryReader<'_>) -> EngineResult<(Vec<u64>, Vec<u32>, Vec<u32>)> {
    let kc = r.read_len(1)?;
    let mut keys = Vec::with_capacity(kc);
    for _ in 0..kc {
        keys.push(r.read_u64()?);
    }
    let ptr = read_u32_vec(r)?;
    let vals = read_u32_vec(r)?;
    Ok((keys, ptr, vals))
}

#[must_use]
pub fn atom_looks_like_exemplar_core(atom: &Atom) -> bool {
    let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = &atom.kind
    else {
        return false;
    };
    let AtomValue::Literal(text) = value else {
        return false;
    };
    let low_subj = subject.to_ascii_lowercase();
    let low_slot = slot.to_ascii_lowercase();
    low_subj.starts_with("ex:")
        || low_subj.starts_with("exemplar:")
        || low_subj.starts_with("shot:")
        || low_slot.contains("exemplar")
        || low_slot.contains("label")
        || text.contains("->")
        || text.contains("Label:")
        || text.contains("label:")
}

pub fn normalize_alias_phrase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for raw in s.chars() {
        let ch = normalize_fullwidth_char(raw);
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn clean_alias_term(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(|c: char| TRIM_CHARS.contains(c));
    if trimmed.is_empty() || trimmed.len() > 72 || trimmed.chars().any(|c| BAD_CHARS.contains(c)) {
        return String::new();
    }
    normalize_alias_phrase(trimmed)
}

fn strip_ns_prefix(s: &str) -> &str {
    if let Some((pfx, rest)) = s.split_once(':')
        && NS_PREFIXES.contains(&pfx)
        && !rest.is_empty()
    {
        return rest.trim();
    }
    s
}

fn valid_alias_term(s: &str) -> bool {
    let char_cnt = s.chars().count();
    let has_cjk = s.chars().any(is_cjk_char);
    if has_cjk {
        if char_cnt < 2 {
            return false;
        }
    } else if char_cnt < 2 || (char_cnt == 2 && TWO_CHAR_STOP.contains(&s)) {
        return false;
    }
    if s.split_whitespace().count() > 5 || s.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return false;
    }
    !GENERIC_STOPWORDS.contains(&s)
}

pub(crate) fn append_value_text(val: &AtomValue, buf: &mut String) {
    match val {
        AtomValue::Literal(s) | AtomValue::Sym(s) | AtomValue::BlobRef(s) => {
            buf.push(' ');
            buf.push_str(s);
        }
        AtomValue::Int(n) => {
            buf.push(' ');
            let _ = write!(buf, "{n}");
        }
        AtomValue::Bool(b) => buf.push_str(if *b { " true" } else { " false" }),
        AtomValue::Tuple(items) => {
            for it in items {
                append_value_text(it, buf);
            }
        }
    }
}

pub(crate) fn extract_alias_edges_from_atom(atom: &Atom, out: &mut Vec<(String, String)>) {
    let AtomKind::State {
        subject,
        slot,
        value,
        ..
    } = &atom.kind
    else {
        return;
    };
    let subj_clean = clean_alias_term(strip_ns_prefix(&clean_alias_term(subject)));
    let slot_low = slot.to_ascii_lowercase();
    if ALIAS_SLOTS.iter().any(|s| slot_low == *s) {
        let mut vals = Vec::new();
        collect_value_aliases(value, &mut vals);
        for v in vals {
            if valid_alias_term(&subj_clean) && subj_clean != v {
                out.push((subj_clean.clone(), v.clone()));
                out.push((v, subj_clean.clone()));
            }
        }
    }
    if let AtomValue::Literal(txt) = value {
        for line in txt.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            for sep in EQ_SEPS {
                if let Some((lhs, rhs)) = l.split_once(sep) {
                    let a = clean_alias_term(lhs);
                    let b = clean_alias_term(rhs);
                    if valid_alias_term(&a) && valid_alias_term(&b) && a != b {
                        out.push((a.clone(), b.clone()));
                        out.push((b, a));
                    }
                    break;
                }
            }
        }
    }
}

fn collect_value_aliases(val: &AtomValue, out: &mut Vec<String>) {
    match val {
        AtomValue::Literal(s) | AtomValue::Sym(s) => {
            for part in s.split([',', ';', '|', '\n', '、', '，']) {
                let c = clean_alias_term(part);
                if valid_alias_term(&c) {
                    out.push(c);
                }
            }
        }
        AtomValue::Tuple(items) => {
            for it in items {
                collect_value_aliases(it, out);
            }
        }
        AtomValue::Int(_) | AtomValue::Bool(_) | AtomValue::BlobRef(_) => {}
    }
}

pub(crate) fn build_alias_graph(edges: Vec<(String, String)>) -> SoaAliasGraph {
    if edges.is_empty() {
        return SoaAliasGraph::default();
    }
    let mut adj: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    for (a, b) in edges {
        if a != b {
            adj.entry(a.clone()).or_default().insert(b.clone());
            adj.entry(b).or_default().insert(a);
        }
    }
    let mut keys: Vec<String> = adj.keys().cloned().collect();
    keys.sort();
    let mut entries = Vec::with_capacity(keys.len());
    let mut by_anchor_tok: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
    let mut anchor_hashes = BTreeSet::new();
    let mut scratch = QueryTokenScratch::default();

    for key in keys {
        let mut closure: BTreeSet<String> = BTreeSet::new();
        let mut queue: Vec<String> = adj
            .get(&key)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        while let Some(cur) = queue.pop() {
            if cur == key || closure.len() >= MAX_ALIAS_CLOSURE {
                continue;
            }
            if closure.insert(cur.clone())
                && let Some(nexts) = adj.get(&cur)
            {
                for nx in nexts {
                    if nx != &key && !closure.contains(nx) && closure.len() < MAX_ALIAS_CLOSURE {
                        queue.push(nx.clone());
                    }
                }
            }
        }
        if closure.is_empty() {
            continue;
        }
        let targets: Box<[Box<str>]> = closure.iter().map(|s| s.clone().into_boxed_str()).collect();
        let bytes = key.as_bytes();
        let ascii_start = bytes.first().is_some_and(u8::is_ascii_alphanumeric);
        let ascii_end = bytes.last().is_some_and(u8::is_ascii_alphanumeric);
        let idx = entries.len() as u32;
        anchor_hashes.clear();
        tokenize_query_into(&key, &mut scratch);
        for qt in scratch.terms() {
            anchor_hashes.insert(qt.hash);
        }
        if key.chars().any(is_cjk_char) {
            for ch in key.chars().filter(|c| is_cjk_char(*c)) {
                let mut buf = [0u8; 4];
                anchor_hashes.insert(hash_term_u64(ch.encode_utf8(&mut buf)));
            }
        }
        let norm = normalize_entity_alias(&key);
        if !norm.is_empty() {
            anchor_hashes.insert(hash_term_u64(&norm));
        }
        for &h in &anchor_hashes {
            by_anchor_tok.entry(h).or_default().push(idx);
        }
        entries.push(SoaAliasEntry {
            phrase: key.into_boxed_str(),
            ascii_start,
            ascii_end,
            targets,
        });
    }
    let (anchor_keys, anchor_ptr, anchor_vals) = build_csr_from_map(by_anchor_tok);
    SoaAliasGraph {
        entries,
        anchor_keys,
        anchor_ptr,
        anchor_vals,
    }
}

pub(crate) fn build_trigger_entry(doc_id: u32, atom: &Atom) -> Option<SoaTriggerEntry> {
    match &atom.kind {
        AtomKind::Operator {
            domain,
            match_terms,
            ..
        } => Some(SoaTriggerEntry {
            doc_id,
            is_operator: true,
            target_lower: normalize_alias_phrase(domain).into_boxed_str(),
            rule_lower: Box::from(""),
            terms_lower: match_terms
                .iter()
                .map(|m| normalize_alias_phrase(m).into_boxed_str())
                .filter(|m| !m.is_empty())
                .collect(),
        }),
        AtomKind::Guard { target, rule, .. } => Some(SoaTriggerEntry {
            doc_id,
            is_operator: false,
            target_lower: normalize_alias_phrase(target).into_boxed_str(),
            rule_lower: normalize_alias_phrase(rule).into_boxed_str(),
            terms_lower: Box::new([]),
        }),
        AtomKind::State { .. } => None,
    }
}

pub(crate) fn index_trigger_tokens(
    trig_idx: u32,
    entry: &SoaTriggerEntry,
    by_tok: &mut FxHashMap<u64, Vec<u32>>,
    scratch: &mut QueryTokenScratch,
) {
    let mut add_str = |s: &str| {
        if s.is_empty() {
            return;
        }
        tokenize_query_into(s, scratch);
        for qt in scratch.terms() {
            by_tok.entry(qt.hash).or_default().push(trig_idx);
        }
    };
    add_str(&entry.target_lower);
    if !entry.is_operator {
        add_str(&entry.rule_lower);
    }
    for mt in &entry.terms_lower {
        add_str(mt);
    }
}
