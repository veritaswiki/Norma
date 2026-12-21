use std::collections::BTreeMap;

use crate::redact::Redactor;
use crate::types::truncate_utf8_chars;

const LEDGER_ANCHOR_MAX_CHARS: usize = 960;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JevLifecycleOp {
    ActiveAdd,
    RetractCancel,
    SupersedeSingle,
    CounterfactualOverride,
    EpisodicHistory,
}

impl JevLifecycleOp {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActiveAdd => "active_add",
            Self::RetractCancel => "retract_cancel",
            Self::SupersedeSingle => "supersede_single",
            Self::CounterfactualOverride => "counterfactual_override",
            Self::EpisodicHistory => "episodic_history",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevEntityEvent {
    pub event_seq: u64,
    pub timestamp_iso: String,
    pub entity_key: String,
    pub slot: String,
    pub value: String,
    pub op: JevLifecycleOp,
    pub confidence_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevLedgerEntry {
    pub entity_key: String,
    pub slot: String,
    pub value: String,
    pub last_event_seq: u64,
    pub last_timestamp_iso: String,
    pub op: JevLifecycleOp,
    pub confidence_milli: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevRetiredEntry {
    pub entity_key: String,
    pub slot: String,
    pub value: String,
    pub retired_by_seq: u64,
    pub retired_timestamp_iso: String,
    pub reason: JevLifecycleOp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JevVerifiedLedger {
    pub domain_label: String,
    pub active_entries: Vec<JevLedgerEntry>,
    pub active_count: usize,
    pub retired_entries: Vec<JevRetiredEntry>,
    pub episodic_entries: Vec<JevLedgerEntry>,
    pub counterfactual_overrides: Vec<JevLedgerEntry>,
    pub anchor_line: String,
}

fn redact_owned(input: &str) -> String {
    Redactor::global().redact_cow(input).into_owned()
}

fn normalize_ledger_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn format_ledger_anchor(
    domain_label: &str,
    active_entries: &[JevLedgerEntry],
    retired_entries: &[JevRetiredEntry],
    overrides: &[JevLedgerEntry],
) -> String {
    let mut line = format!(
        "[!JEV_VERIFIED_LEDGER domain={} active_count={}",
        redact_owned(domain_label.trim()),
        active_entries.len()
    );
    if !active_entries.is_empty() {
        line.push_str(" active=[");
        for (idx, item) in active_entries.iter().enumerate() {
            if idx > 0 {
                line.push_str("; ");
            }
            line.push_str(&item.entity_key);
            if !item.value.is_empty() && !item.value.eq_ignore_ascii_case(&item.entity_key) {
                line.push('=');
                line.push_str(&item.value);
            }
        }
        line.push(']');
    }
    if !retired_entries.is_empty() {
        line.push_str(" retired=[");
        for (idx, item) in retired_entries.iter().enumerate() {
            if idx > 0 {
                line.push_str("; ");
            }
            line.push_str(&item.entity_key);
            line.push(':');
            line.push_str(item.reason.as_str());
        }
        line.push(']');
    }
    if !overrides.is_empty() {
        line.push_str(" overrides=[");
        for (idx, item) in overrides.iter().enumerate() {
            if idx > 0 {
                line.push_str("; ");
            }
            line.push_str(&item.slot);
            line.push('=');
            line.push_str(&item.value);
        }
        line.push(']');
    }
    line.push(']');
    let redacted = redact_owned(&line);
    if redacted.chars().count() <= LEDGER_ANCHOR_MAX_CHARS {
        redacted
    } else {
        let mut clipped = truncate_utf8_chars(&redacted, LEDGER_ANCHOR_MAX_CHARS - 2).to_string();
        clipped.push_str("…]");
        clipped
    }
}

#[must_use]
pub fn fold_verified_entity_ledger(
    domain_label: &str,
    events: &[JevEntityEvent],
    min_confidence_milli: u16,
) -> JevVerifiedLedger {
    let mut indices: Vec<usize> = (0..events.len()).collect();
    indices.sort_by(|&a, &b| {
        let ea = &events[a];
        let eb = &events[b];
        ea.timestamp_iso
            .cmp(&eb.timestamp_iso)
            .then_with(|| ea.event_seq.cmp(&eb.event_seq))
            .then_with(|| a.cmp(&b))
    });

    let mut active_map: BTreeMap<(String, String), JevLedgerEntry> = BTreeMap::new();
    let mut retired_entries: Vec<JevRetiredEntry> = Vec::new();
    let mut episodic_entries: Vec<JevLedgerEntry> = Vec::new();
    let mut overrides_map: BTreeMap<(String, String), JevLedgerEntry> = BTreeMap::new();

    for idx in indices {
        let Some(ev) = events.get(idx) else {
            continue;
        };
        if ev.confidence_milli < min_confidence_milli {
            continue;
        }
        let slot_norm = normalize_ledger_key(&ev.slot);
        let entity_norm = normalize_ledger_key(&ev.entity_key);
        if entity_norm.is_empty() && slot_norm.is_empty() {
            continue;
        }
        let key = (slot_norm.clone(), entity_norm.clone());
        let entry = JevLedgerEntry {
            entity_key: redact_owned(ev.entity_key.trim()),
            slot: redact_owned(ev.slot.trim()),
            value: redact_owned(ev.value.trim()),
            last_event_seq: ev.event_seq,
            last_timestamp_iso: redact_owned(ev.timestamp_iso.trim()),
            op: ev.op,
            confidence_milli: ev.confidence_milli,
        };
        match ev.op {
            JevLifecycleOp::ActiveAdd => {
                active_map.insert(key, entry);
            }
            JevLifecycleOp::RetractCancel => {
                if let Some(prev) = active_map.remove(&key) {
                    retired_entries.push(JevRetiredEntry {
                        entity_key: prev.entity_key,
                        slot: prev.slot,
                        value: prev.value,
                        retired_by_seq: ev.event_seq,
                        retired_timestamp_iso: entry.last_timestamp_iso,
                        reason: JevLifecycleOp::RetractCancel,
                    });
                } else {
                    retired_entries.push(JevRetiredEntry {
                        entity_key: entry.entity_key,
                        slot: entry.slot,
                        value: entry.value,
                        retired_by_seq: ev.event_seq,
                        retired_timestamp_iso: entry.last_timestamp_iso,
                        reason: JevLifecycleOp::RetractCancel,
                    });
                }
                overrides_map.remove(&key);
            }
            JevLifecycleOp::SupersedeSingle | JevLifecycleOp::CounterfactualOverride => {
                let victims: Vec<(String, String)> = active_map
                    .keys()
                    .filter(|(s, e)| {
                        if !slot_norm.is_empty() {
                            s == &slot_norm
                        } else {
                            e == &entity_norm
                        }
                    })
                    .cloned()
                    .collect();
                for victim_key in victims {
                    if let Some(prev) = active_map.remove(&victim_key) {
                        retired_entries.push(JevRetiredEntry {
                            entity_key: prev.entity_key,
                            slot: prev.slot,
                            value: prev.value,
                            retired_by_seq: ev.event_seq,
                            retired_timestamp_iso: entry.last_timestamp_iso.clone(),
                            reason: ev.op,
                        });
                    }
                    if ev.op == JevLifecycleOp::CounterfactualOverride {
                        overrides_map.remove(&victim_key);
                    }
                }
                if ev.op == JevLifecycleOp::CounterfactualOverride {
                    overrides_map.insert(key.clone(), entry.clone());
                }
                active_map.insert(key, entry);
            }
            JevLifecycleOp::EpisodicHistory => {
                episodic_entries.push(entry);
            }
        }
    }

    let active_entries: Vec<JevLedgerEntry> = active_map.into_values().collect();
    let counterfactual_overrides: Vec<JevLedgerEntry> = overrides_map.into_values().collect();
    let active_count = active_entries.len();
    let anchor_line = format_ledger_anchor(
        domain_label,
        &active_entries,
        &retired_entries,
        &counterfactual_overrides,
    );

    JevVerifiedLedger {
        domain_label: redact_owned(domain_label.trim()),
        active_entries,
        active_count,
        retired_entries,
        episodic_entries,
        counterfactual_overrides,
        anchor_line,
    }
}
