use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use blake3::hash;

use crate::canonical::{detect_concept_facets, normalize_entity_alias};
use crate::types::{Atom, LifecycleState};

use super::{atom_literal_text, atom_subject_and_slot};

type IdSet = BTreeSet<String>;
type TermMap = BTreeMap<String, IdSet>;
type PairMap = BTreeMap<(String, String), IdSet>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BootstrapEvidenceKind {
    ExplicitRename,
    SharedSubjectCooccurrence,
    SlotSynonym,
    ConceptFacetCooccurrence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShadowStatus {
    Staged,
    Promoted,
    RolledBack,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowAliasCandidate {
    pub candidate_id: String,
    pub space_id: String,
    pub trigger: String,
    pub target: String,
    pub evidence_kind: BootstrapEvidenceKind,
    pub support_count: u32,
    pub pmi_milli: i32,
    pub weight_milli: u16,
    pub provenance_atom_ids: Vec<String>,
    pub status: ShadowStatus,
    pub created_seq: u64,
    pub promoted_seq: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowBootstrapConfig {
    pub min_support_count: u32,
    pub min_pmi_milli: i32,
    pub max_candidates_per_space: usize,
    pub max_expansion_terms_per_trigger: usize,
}

impl Default for ShadowBootstrapConfig {
    fn default() -> Self {
        Self {
            min_support_count: 2,
            min_pmi_milli: 300,
            max_candidates_per_space: 128,
            max_expansion_terms_per_trigger: 4,
        }
    }
}

#[must_use]
pub fn compute_pmi_milli(co_count: u32, count_a: u32, count_b: u32, total_docs: u32) -> i32 {
    if co_count == 0 || count_a == 0 || count_b == 0 || total_docs == 0 {
        return 0;
    }
    let num = u128::from(co_count).saturating_mul(u128::from(total_docs));
    let den = u128::from(count_a).saturating_mul(u128::from(count_b));
    if num == 0 || den == 0 || num == den {
        return 0;
    }
    let (negative, hi, mut lo) = if num > den {
        (false, num, den)
    } else {
        (true, den, num)
    };
    let mut int_part: i32 = 0;
    while int_part < 10 {
        match lo.checked_mul(2) {
            Some(doubled) if doubled <= hi => {
                lo = doubled;
                int_part += 1;
            }
            _ => break,
        }
    }
    let (scale, two_scale): (u128, u128) = (1 << 20, 2 << 20);
    let mut x = hi.saturating_mul(scale) / lo;
    let mut frac_bits: u32 = 0;
    for bit in 0..12u32 {
        x = (x.saturating_mul(x)) >> 20;
        if x >= two_scale {
            frac_bits |= 1 << (11 - bit);
            x >>= 1;
        }
    }
    let frac_milli = ((u64::from(frac_bits) * 1_000) >> 12) as i32;
    let magnitude = int_part.saturating_mul(1_000).saturating_add(frac_milli);
    (if negative { -magnitude } else { magnitude }).clamp(-5_000, 5_000)
}

const RENAME_CUES: &[&str] = &[
    "also known as",
    "renamed from",
    "renamed to",
    "formerly",
    "alias:",
    "a.k.a.",
    "aka",
];

const RENAME_SLOTS: &[&str] = &[
    "alias",
    "aliases",
    "aka",
    "renamed_to",
    "renamed_from",
    "formerly",
    "previous_name",
    "codename",
];

fn clean_alias_phrase(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '"' | '\'' | ',' | '.' | ';' | ':'
            )
    });
    normalize_entity_alias(trimmed)
}

fn is_valid_pair(a: &str, b: &str) -> bool {
    a.len() >= 2 && b.len() >= 2 && a != b
}

struct CandidateAcc {
    kind: BootstrapEvidenceKind,
    support: u32,
    pmi: i32,
    weight: u16,
    prov: IdSet,
}

#[derive(Default)]
struct ShadowIndex {
    table: BTreeMap<(String, String), CandidateAcc>,
    subj_map: TermMap,
    val_map: TermMap,
    slot_map: TermMap,
    facet_map: TermMap,
    subj_val: PairMap,
    facet_subj: PairMap,
    val_slots: BTreeMap<String, TermMap>,
}

impl ShadowIndex {
    fn record(&mut self, pair: (String, String), next: CandidateAcc) {
        if !is_valid_pair(&pair.0, &pair.1) || next.prov.is_empty() {
            return;
        }
        self.table
            .entry(pair)
            .and_modify(|acc| {
                acc.prov.extend(next.prov.iter().cloned());
                acc.support = acc.support.max(next.support);
                acc.pmi = acc.pmi.max(next.pmi);
                if next.weight > acc.weight {
                    acc.weight = next.weight;
                    acc.kind = next.kind;
                }
            })
            .or_insert(next);
    }

    fn record_bidir_rename(&mut self, a: &str, b: &str, aid: &str) {
        if !is_valid_pair(a, b) {
            return;
        }
        for pair in [
            (a.to_string(), b.to_string()),
            (b.to_string(), a.to_string()),
        ] {
            self.record(
                pair,
                CandidateAcc {
                    kind: BootstrapEvidenceKind::ExplicitRename,
                    support: 1,
                    pmi: 1_000,
                    weight: 900,
                    prov: IdSet::from([aid.to_string()]),
                },
            );
        }
    }

    fn ingest_atom(&mut self, atom: &Atom) {
        let (raw_subj, raw_slot) = atom_subject_and_slot(atom);
        let subj = normalize_entity_alias(raw_subj);
        let slot = raw_slot.trim().to_ascii_lowercase();
        let aid = atom.atom_id.as_str();

        if subj.len() >= 2 {
            self.subj_map
                .entry(subj.clone())
                .or_default()
                .insert(aid.to_string());
        }
        if slot.len() >= 2 {
            self.slot_map
                .entry(slot.clone())
                .or_default()
                .insert(aid.to_string());
        }
        let Some(literal) = atom_literal_text(atom) else {
            return;
        };
        if RENAME_SLOTS.iter().any(|s| slot.eq_ignore_ascii_case(s)) {
            self.record_bidir_rename(&subj, &clean_alias_phrase(literal), aid);
        }
        let lower = literal.to_ascii_lowercase();
        if let Some((lhs_raw, rhs_raw)) = RENAME_CUES.iter().find_map(|cue| lower.split_once(cue)) {
            let lhs_clean =
                clean_alias_phrase(lhs_raw.rsplit([';', '\n', '(']).next().unwrap_or(lhs_raw));
            let rhs_clean = clean_alias_phrase(
                rhs_raw
                    .split([';', '\n', ')', '.'])
                    .next()
                    .unwrap_or(rhs_raw),
            );
            let lhs = if lhs_clean.is_empty() {
                subj.as_str()
            } else {
                lhs_clean.as_str()
            };
            self.record_bidir_rename(lhs, &rhs_clean, aid);
        }
        let val_norm = clean_alias_phrase(literal);
        if val_norm.len() >= 2 {
            self.val_map
                .entry(val_norm.clone())
                .or_default()
                .insert(aid.to_string());
            if is_valid_pair(&subj, &val_norm) {
                self.subj_val
                    .entry((subj.clone(), val_norm.clone()))
                    .or_default()
                    .insert(aid.to_string());
            }
            if slot.len() >= 2 {
                self.val_slots
                    .entry(val_norm)
                    .or_default()
                    .entry(slot)
                    .or_default()
                    .insert(aid.to_string());
            }
        }
        if subj.len() >= 2 {
            for facet in detect_concept_facets(literal) {
                let fname = format!("{facet:?}").to_ascii_lowercase();
                if is_valid_pair(&fname, &subj) {
                    self.facet_map
                        .entry(fname.clone())
                        .or_default()
                        .insert(aid.to_string());
                    self.facet_subj
                        .entry((fname, subj.clone()))
                        .or_default()
                        .insert(aid.to_string());
                }
            }
        }
    }

    fn stage_all(&mut self, total_docs: u32, cfg: &ShadowBootstrapConfig) {
        let mut slot_pairs = PairMap::new();
        for slots in self.val_slots.values() {
            for (idx, (s1, ids1)) in slots.iter().enumerate() {
                for (s2, ids2) in slots.iter().skip(idx + 1) {
                    let entry = slot_pairs.entry((s1.clone(), s2.clone())).or_default();
                    entry.extend(ids1.iter().cloned());
                    entry.extend(ids2.iter().cloned());
                }
            }
        }
        let batches = [
            (
                &self.subj_val,
                &self.subj_map,
                &self.val_map,
                BootstrapEvidenceKind::SharedSubjectCooccurrence,
            ),
            (
                &slot_pairs,
                &self.slot_map,
                &self.slot_map,
                BootstrapEvidenceKind::SlotSynonym,
            ),
            (
                &self.facet_subj,
                &self.facet_map,
                &self.subj_map,
                BootstrapEvidenceKind::ConceptFacetCooccurrence,
            ),
        ];
        let mut staged = Vec::new();
        for (pairs, lhs_c, rhs_c, kind) in batches {
            for ((lhs, rhs), prov) in pairs {
                let co = prov.len().min(u32::MAX as usize) as u32;
                if co < cfg.min_support_count {
                    continue;
                }
                let lc = lhs_c
                    .get(lhs)
                    .map_or(0, |s| s.len().min(u32::MAX as usize) as u32);
                let rc = rhs_c
                    .get(rhs)
                    .map_or(0, |s| s.len().min(u32::MAX as usize) as u32);
                let pmi = compute_pmi_milli(co, lc, rc, total_docs);
                if pmi >= cfg.min_pmi_milli {
                    let bonus = u16::try_from((pmi.max(0) as u32 / 10).min(400)).unwrap_or(400);
                    let weight = 600u16.saturating_add(bonus).min(1_000);
                    staged.push((
                        (lhs.clone(), rhs.clone()),
                        CandidateAcc {
                            kind,
                            support: co,
                            pmi,
                            weight,
                            prov: prov.clone(),
                        },
                    ));
                }
            }
        }
        for (pair, acc) in staged {
            self.record(pair, acc);
        }
    }
}

#[must_use]
pub fn discover_shadow_candidates(
    space_id: &str,
    atoms: &[Atom],
    cfg: &ShadowBootstrapConfig,
    head_seq: u64,
) -> Vec<ShadowAliasCandidate> {
    if cfg.max_candidates_per_space == 0 || cfg.max_expansion_terms_per_trigger == 0 {
        return Vec::new();
    }
    let mut index = ShadowIndex::default();
    let mut active_count: usize = 0;
    for atom in atoms {
        if atom.space_id == space_id && atom.status == LifecycleState::Active {
            active_count += 1;
            index.ingest_atom(atom);
        }
    }
    if active_count == 0 {
        return Vec::new();
    }

    index.stage_all(active_count.min(u32::MAX as usize) as u32, cfg);

    let mut candidates: Vec<ShadowAliasCandidate> = index
        .table
        .into_iter()
        .filter(|(_, acc)| !acc.prov.is_empty())
        .map(|((trigger, target), acc)| {
            let hex = hash(format!("{space_id}\0{trigger}\0{target}").as_bytes()).to_hex();
            ShadowAliasCandidate {
                candidate_id: format!("cand_{}", hex.as_str().get(..16).unwrap_or(hex.as_str())),
                space_id: space_id.to_string(),
                trigger,
                target,
                evidence_kind: acc.kind,
                support_count: acc.support,
                pmi_milli: acc.pmi,
                weight_milli: acc.weight,
                provenance_atom_ids: acc.prov.into_iter().collect(),
                status: ShadowStatus::Staged,
                created_seq: head_seq,
                promoted_seq: None,
            }
        })
        .collect();

    candidates.sort_by(|a, b| {
        (
            Reverse(a.weight_milli),
            Reverse(a.support_count),
            Reverse(a.pmi_milli),
            &a.trigger,
            &a.target,
            &a.candidate_id,
        )
            .cmp(&(
                Reverse(b.weight_milli),
                Reverse(b.support_count),
                Reverse(b.pmi_milli),
                &b.trigger,
                &b.target,
                &b.candidate_id,
            ))
    });

    let mut per_trigger: BTreeMap<String, usize> = BTreeMap::new();
    let mut bounded = Vec::new();
    for cand in candidates {
        if bounded.len() >= cfg.max_candidates_per_space {
            break;
        }
        let count = per_trigger.entry(cand.trigger.clone()).or_insert(0);
        if *count < cfg.max_expansion_terms_per_trigger {
            *count += 1;
            bounded.push(cand);
        }
    }
    bounded
}
