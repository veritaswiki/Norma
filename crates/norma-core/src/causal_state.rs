use crate::fxhash::{FxHashMap, FxHashSet};

use crate::compiler::{days_from_civil, parse_iso_date};
use crate::tier0_solver::{SvoFact, norm_key};

pub use crate::causal_chain::{
    CausalChainHop, CausalChainState, ParsedChainQuery, Tier0DirectAnswer,
    collect_causal_chain_atom_ids, is_known_relation_with_pack, parse_compositional_query,
    parse_compositional_query_with_pack, render_causal_neighborhood_lines,
    solve_causal_chain_query, solve_causal_chain_query_with_pack,
};
pub use crate::causal_extract::{
    DeclarativeTriple, RelationPolarity, canonicalize_relation, extract_declarative_triples,
    extract_declarative_triples_with_pack,
};

const MS_PER_DAY: i64 = 86_400_000;

const REPLACE_FROM_TO_PREFIXES: &[&str] = &["switched from ", "moved from ", "changed from "];

const NEGATE_MARKERS: &[&str] = &[
    "no longer",
    "not anymore",
    "stopped ",
    "quit ",
    "cancelled",
    "canceled",
    "moved out of",
    "left ",
    "doesn't ",
    "don't ",
    "never ",
    "不再",
    "取消",
    "辞职",
    "停止",
];

const UPDATE_MARKERS: &[&str] = &[
    "now ",
    "currently ",
    "moved to ",
    "switched to ",
    "changed to ",
    "relocated to ",
    "updated to ",
    "upgraded to ",
    "现在",
    "目前",
    "搬到",
    "最新",
];

const ZH_REPLACE_MARKERS: &[&str] = &["改为", "换成"];
const ZH_OBJECT_PREFIXES: &[&str] = &["把", "将", "从", "由"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CausalOp {
    Assert,
    Update,
    Replace { old_value: String },
    Negate,
}

impl CausalOp {
    #[must_use]
    pub const fn precedence(&self) -> u8 {
        match self {
            Self::Assert => 0,
            Self::Update => 1,
            Self::Replace { .. } => 2,
            Self::Negate => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CausalEvent {
    pub subject: String,
    pub slot: String,
    pub value: String,
    pub op: CausalOp,
    pub effective_day: i64,
    pub anchor_iso: Option<String>,
    pub seq: u64,
    pub source_id: String,
    pub is_set: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CausalEntry {
    pub subject: String,
    pub slot: String,
    pub value: String,
    pub effective_day: i64,
    pub anchor_iso: Option<String>,
    pub seq: u64,
    pub source_id: String,
}

#[must_use]
pub fn parse_effective_day(anchor_iso: Option<&str>, fallback_ms: i64) -> i64 {
    anchor_iso.and_then(parse_iso_date).map_or_else(
        || fallback_ms.div_euclid(MS_PER_DAY),
        |(y, m, d)| days_from_civil(y, m, d),
    )
}

fn is_trim_punct(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | '(' | ')' | '。' | '，' | '；' | '：'
        )
}

fn is_clause_delim(ch: char) -> bool {
    matches!(
        ch,
        '.' | ',' | ';' | '!' | '?' | '\n' | '(' | ')' | '。' | '，' | '；' | '：' | ':'
    )
}

fn clean_extracted(raw: &str) -> String {
    raw.trim_matches(is_trim_punct).to_string()
}

fn slice_aligned<'a>(orig: &'a str, lower: &'a str, start: usize, end: usize) -> &'a str {
    if orig.len() == lower.len()
        && let Some(s) = orig.get(start..end)
    {
        return s;
    }
    lower.get(start..end).unwrap_or("")
}

fn extract_between(orig: &str, lower: &str, prefix: &str, suffix: &str) -> Option<String> {
    let start = lower.find(prefix)?.checked_add(prefix.len())?;
    let rest = lower.get(start..)?;
    let end = start.checked_add(rest.find(suffix)?)?;
    Some(clean_extracted(slice_aligned(orig, lower, start, end)))
}

fn extract_after_until_delim(orig: &str, lower: &str, prefix: &str) -> Option<String> {
    let start = lower.find(prefix)?.checked_add(prefix.len())?;
    let rest = lower.get(start..)?;
    let rel_end = rest.find(is_clause_delim).unwrap_or(rest.len());
    let end = start.checked_add(rel_end)?;
    Some(clean_extracted(slice_aligned(orig, lower, start, end)))
}

fn extract_zh_replace(text: &str) -> Option<String> {
    for &marker in ZH_REPLACE_MARKERS {
        if let Some(pos) = text.find(marker) {
            let before = text.get(..pos).unwrap_or("");
            let clause = before
                .rfind(is_clause_delim)
                .and_then(|i| {
                    let ch_len = before.get(i..)?.chars().next()?.len_utf8();
                    before.get(i.saturating_add(ch_len)..)
                })
                .unwrap_or(before);
            let mut candidate = clause;
            for &pfx in ZH_OBJECT_PREFIXES {
                if let Some(idx) = candidate.rfind(pfx)
                    && let Some(after) = candidate.get(idx.saturating_add(pfx.len())..)
                {
                    candidate = after;
                    break;
                }
            }
            return Some(clean_extracted(candidate));
        }
    }
    None
}

#[must_use]
pub fn classify_causal_op_from_text(text: &str) -> CausalOp {
    let lower = text.to_lowercase();
    for &prefix in REPLACE_FROM_TO_PREFIXES {
        if let Some(old_value) = extract_between(text, &lower, prefix, " to ") {
            return CausalOp::Replace { old_value };
        }
    }
    if let Some(old_value) = extract_between(text, &lower, "replaced ", " with ") {
        return CausalOp::Replace { old_value };
    }
    if let Some(old_value) = extract_after_until_delim(text, &lower, "instead of ") {
        return CausalOp::Replace { old_value };
    }
    if let Some(old_value) = extract_zh_replace(text) {
        return CausalOp::Replace { old_value };
    }
    if NEGATE_MARKERS.iter().any(|m| lower.contains(m)) {
        return CausalOp::Negate;
    }
    if UPDATE_MARKERS.iter().any(|m| lower.contains(m)) {
        return CausalOp::Update;
    }
    CausalOp::Assert
}

#[derive(Clone, Debug, Default)]
struct SlotRecord {
    single_active: Option<CausalEntry>,
    set_active: FxHashMap<String, CausalEntry>,
    superseded: FxHashSet<String>,
    negated: FxHashSet<String>,
}

impl SlotRecord {
    fn set_single_entry(&mut self, entry: CausalEntry, norm_val: &str) {
        if let Some(prev) = self.single_active.replace(entry) {
            let prev_norm = norm_key(&prev.value);
            if !prev_norm.is_empty() && prev_norm != norm_val {
                self.superseded.insert(prev_norm);
            }
        }
        if !norm_val.is_empty() {
            self.negated.remove(norm_val);
        }
    }

    fn apply_single(&mut self, ev: &CausalEvent, entry: CausalEntry, norm_val: &str) {
        match &ev.op {
            CausalOp::Assert | CausalOp::Update => {
                self.set_single_entry(entry, norm_val);
            }
            CausalOp::Replace { old_value } => {
                let old_norm = norm_key(old_value);
                if !old_norm.is_empty() {
                    self.superseded.insert(old_norm);
                }
                if !ev.value.trim().is_empty() {
                    self.set_single_entry(entry, norm_val);
                }
            }
            CausalOp::Negate => {
                let matches_active = self.single_active.as_ref().is_some_and(|cur| {
                    if norm_val.is_empty() {
                        return true;
                    }
                    let cur_norm = norm_key(&cur.value);
                    !cur_norm.is_empty()
                        && (cur_norm == norm_val
                            || cur_norm.contains(norm_val)
                            || norm_val.contains(&cur_norm))
                });
                if matches_active && let Some(prev) = self.single_active.take() {
                    let prev_norm = norm_key(&prev.value);
                    if !prev_norm.is_empty() {
                        self.negated.insert(prev_norm);
                    }
                }
                if !norm_val.is_empty() {
                    self.negated.insert(norm_val.to_string());
                }
            }
        }
    }

    fn apply_set(&mut self, ev: &CausalEvent, entry: CausalEntry, norm_val: &str) {
        match &ev.op {
            CausalOp::Assert | CausalOp::Update => {
                if !norm_val.is_empty() {
                    self.set_active.insert(norm_val.to_string(), entry);
                    self.negated.remove(norm_val);
                }
            }
            CausalOp::Replace { old_value } => {
                let old_norm = norm_key(old_value);
                if !old_norm.is_empty() {
                    self.set_active.remove(&old_norm);
                    self.superseded.insert(old_norm);
                }
                if !norm_val.is_empty() {
                    self.set_active.insert(norm_val.to_string(), entry);
                    self.negated.remove(norm_val);
                }
            }
            CausalOp::Negate => {
                if norm_val.is_empty() {
                    for (k, _) in self.set_active.drain() {
                        self.negated.insert(k);
                    }
                } else {
                    self.set_active.remove(norm_val);
                    self.negated.insert(norm_val.to_string());
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CausalSlotLedger {
    slots: FxHashMap<(String, String), SlotRecord>,
    subjects_index: FxHashMap<String, FxHashSet<String>>,
}

impl CausalSlotLedger {
    #[must_use]
    pub fn from_events(events: &[CausalEvent]) -> Self {
        let mut ordered: Vec<(i64, u64, u8, String, String, usize)> = events
            .iter()
            .enumerate()
            .map(|(idx, ev)| {
                (
                    ev.effective_day,
                    ev.seq,
                    ev.op.precedence(),
                    norm_key(&ev.source_id),
                    norm_key(&ev.value),
                    idx,
                )
            })
            .collect();

        ordered.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| a.4.cmp(&b.4))
        });

        let mut ledger = Self::default();
        for (_, _, _, _, norm_val, idx) in ordered {
            let Some(ev) = events.get(idx) else {
                continue;
            };
            let norm_subject = norm_key(&ev.subject);
            let norm_slot = norm_key(&ev.slot);
            if norm_subject.is_empty() || norm_slot.is_empty() {
                continue;
            }
            let entry = CausalEntry {
                subject: ev.subject.clone(),
                slot: ev.slot.clone(),
                value: ev.value.clone(),
                effective_day: ev.effective_day,
                anchor_iso: ev.anchor_iso.clone(),
                seq: ev.seq,
                source_id: ev.source_id.clone(),
            };
            ledger
                .subjects_index
                .entry(norm_subject.clone())
                .or_default()
                .insert(norm_slot.clone());
            let rec = ledger.slots.entry((norm_subject, norm_slot)).or_default();
            if ev.is_set {
                rec.apply_set(ev, entry, &norm_val);
            } else {
                rec.apply_single(ev, entry, &norm_val);
            }
        }
        ledger
    }

    #[must_use]
    pub fn active_value(&self, subject: &str, slot: &str) -> Option<&CausalEntry> {
        let key = (norm_key(subject), norm_key(slot));
        self.slots
            .get(&key)
            .and_then(|rec| rec.single_active.as_ref())
    }

    #[must_use]
    pub fn active_set(&self, subject: &str, slot: &str) -> Vec<&CausalEntry> {
        let key = (norm_key(subject), norm_key(slot));
        let Some(rec) = self.slots.get(&key) else {
            return Vec::new();
        };
        let mut out: Vec<&CausalEntry> = rec.set_active.values().collect();
        out.sort_by(|a, b| {
            a.effective_day
                .cmp(&b.effective_day)
                .then_with(|| a.seq.cmp(&b.seq))
                .then_with(|| a.value.cmp(&b.value))
        });
        out
    }

    #[must_use]
    pub fn is_negated(&self, subject: &str, slot: &str, value: &str) -> bool {
        let v = norm_key(value);
        if v.is_empty() {
            return false;
        }
        let key = (norm_key(subject), norm_key(slot));
        self.slots
            .get(&key)
            .is_some_and(|rec| rec.negated.contains(&v))
    }

    #[must_use]
    pub fn is_superseded(&self, subject: &str, slot: &str, value: &str) -> bool {
        let v = norm_key(value);
        if v.is_empty() {
            return false;
        }
        let key = (norm_key(subject), norm_key(slot));
        self.slots
            .get(&key)
            .is_some_and(|rec| rec.superseded.contains(&v))
    }

    #[must_use]
    pub fn active_entries_for_subject(&self, subject: &str) -> Vec<&CausalEntry> {
        let norm_subject = norm_key(subject);
        let Some(slot_names) = self.subjects_index.get(&norm_subject) else {
            return Vec::new();
        };
        let mut out: Vec<&CausalEntry> = Vec::new();
        for slot_name in slot_names {
            if let Some(rec) = self.slots.get(&(norm_subject.clone(), slot_name.clone())) {
                if let Some(entry) = rec.single_active.as_ref() {
                    out.push(entry);
                }
                out.extend(rec.set_active.values());
            }
        }
        out.sort_by(|a, b| {
            a.slot
                .cmp(&b.slot)
                .then_with(|| a.effective_day.cmp(&b.effective_day))
                .then_with(|| a.seq.cmp(&b.seq))
                .then_with(|| a.value.cmp(&b.value))
        });
        out
    }

    #[must_use]
    pub fn subjects(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self.subjects_index.keys().map(String::as_str).collect();
        out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        out
    }

    #[must_use]
    pub fn to_active_svo_facts(&self) -> Vec<SvoFact> {
        let mut entries: Vec<&CausalEntry> = Vec::new();
        for rec in self.slots.values() {
            if let Some(entry) = rec.single_active.as_ref() {
                entries.push(entry);
            }
            entries.extend(rec.set_active.values());
        }
        entries.sort_by(|a, b| {
            a.subject
                .cmp(&b.subject)
                .then_with(|| a.slot.cmp(&b.slot))
                .then_with(|| a.effective_day.cmp(&b.effective_day))
                .then_with(|| a.seq.cmp(&b.seq))
                .then_with(|| a.value.cmp(&b.value))
        });
        entries
            .into_iter()
            .map(|entry| SvoFact {
                subject: entry.subject.clone(),
                relation: entry.slot.clone(),
                object: entry.value.clone(),
                timestamp_ms: entry.effective_day.saturating_mul(MS_PER_DAY),
                active: true,
            })
            .collect()
    }
}
