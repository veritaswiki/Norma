#[path = "bitemporal_codec.rs"]
mod codec;

use norma_core::ScopeKey;
use norma_core::compiler::TemporalOrdinal;
use norma_core::eav_extract::SupersededSourceSpan;
use norma_core::fxhash::FxHashMap;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitemporalBounds {
    pub valid_from_day: i32,
    pub valid_until_day: i32,
    pub event_end_day: i32,
    pub max_subtree_end: i32,
    pub doc_id: u32,
    pub tx_created_seq: u64,
    pub tx_superseded_seq: u64,
}

impl BitemporalBounds {
    #[must_use]
    pub const fn active(doc_id: u32, valid_from_day: i32, tx_created_seq: u64) -> Self {
        let event_end_day = valid_from_day.saturating_add(1);
        Self {
            valid_from_day,
            valid_until_day: i32::MAX,
            event_end_day,
            max_subtree_end: event_end_day,
            doc_id,
            tx_created_seq,
            tx_superseded_seq: u64::MAX,
        }
    }

    #[must_use]
    pub const fn event(
        doc_id: u32,
        event_start_day: i32,
        event_end_day: i32,
        tx_created_seq: u64,
    ) -> Self {
        let min_end = event_start_day.saturating_add(1);
        let eff_end = if event_end_day > min_end {
            event_end_day
        } else {
            min_end
        };
        Self {
            valid_from_day: event_start_day,
            valid_until_day: i32::MAX,
            event_end_day: eff_end,
            max_subtree_end: eff_end,
            doc_id,
            tx_created_seq,
            tx_superseded_seq: u64::MAX,
        }
    }

    #[must_use]
    pub const fn bounded(
        doc_id: u32,
        valid_from_day: i32,
        valid_until_day: i32,
        tx_created_seq: u64,
    ) -> Self {
        Self {
            valid_from_day,
            valid_until_day,
            event_end_day: valid_until_day,
            max_subtree_end: valid_until_day,
            doc_id,
            tx_created_seq,
            tx_superseded_seq: u64::MAX,
        }
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.tx_superseded_seq == u64::MAX && self.valid_until_day == i32::MAX
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EavAssertionInput {
    pub canonical_subject: String,
    pub canonical_slot: String,
    pub scope: ScopeKey,
    pub value: String,
    pub source_turn_doc_id: u32,
    pub byte_start: u16,
    pub byte_end: u16,
    pub full_turn_span: bool,
    pub valid_from_day: i32,
    pub tx_seq: u64,
    pub is_user_background: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupersededSlotEntry {
    pub canonical_subject: String,
    pub canonical_slot: String,
    pub scope: ScopeKey,
    pub current_value: String,
    pub current_doc_id: u32,
    pub current_byte_start: u16,
    pub current_byte_end: u16,
    pub current_full_turn: bool,
    pub rev: u32,
    pub superseded_spans: Vec<SupersededSourceSpan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityStateEntry {
    pub slot: String,
    pub value: String,
    pub valid_from_day: i32,
    pub doc_id: u32,
    pub scope: ScopeKey,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BitemporalIntervalTree {
    pub(super) nodes: Vec<BitemporalBounds>,
    pub(super) doc_to_pos: FxHashMap<u32, usize>,
    pub(super) dirty: bool,
    pub(super) has_explicit_intervals: bool,
    pub(super) superseded_doc_count: usize,
    pub(super) superseded_slot_count: usize,
    pub(super) superseded_slots: FxHashMap<(String, String, ScopeKey), SupersededSlotEntry>,
    pub(super) entity_state_table: FxHashMap<String, Vec<EntityStateEntry>>,
}

impl BitemporalIntervalTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn insert_or_update(&mut self, mut bounds: BitemporalBounds) {
        if bounds.event_end_day < i32::MAX {
            self.has_explicit_intervals = true;
        }
        bounds.max_subtree_end = bounds.event_end_day;
        if let Some(&pos) = self.doc_to_pos.get(&bounds.doc_id)
            && let Some(slot) = self.nodes.get_mut(pos)
        {
            let was_superseded = slot.tx_superseded_seq != u64::MAX;
            let now_superseded = bounds.tx_superseded_seq != u64::MAX;
            if was_superseded && !now_superseded {
                self.superseded_doc_count = self.superseded_doc_count.saturating_sub(1);
            } else if !was_superseded && now_superseded {
                self.superseded_doc_count = self.superseded_doc_count.saturating_add(1);
            }
            *slot = bounds;
            self.dirty = true;
            return;
        }
        if bounds.tx_superseded_seq != u64::MAX {
            self.superseded_doc_count = self.superseded_doc_count.saturating_add(1);
        }
        let pos = self.nodes.len();
        self.nodes.push(bounds);
        self.doc_to_pos.insert(bounds.doc_id, pos);
        self.dirty = true;
    }

    pub fn supersede_doc(&mut self, doc_id: u32, valid_until_day: i32, tx_superseded_seq: u64) {
        if let Some(&pos) = self.doc_to_pos.get(&doc_id)
            && let Some(slot) = self.nodes.get_mut(pos)
        {
            if slot.tx_superseded_seq == u64::MAX {
                self.superseded_doc_count = self.superseded_doc_count.saturating_add(1);
            }
            slot.valid_until_day = valid_until_day.max(slot.valid_from_day);
            slot.tx_superseded_seq = tx_superseded_seq;
            self.dirty = true;
        }
    }

    pub fn record_eav_assertion(&mut self, input: EavAssertionInput) {
        if input.is_user_background {
            let entries = self
                .entity_state_table
                .entry(input.canonical_subject.clone())
                .or_default();
            if let Some(existing) = entries
                .iter_mut()
                .find(|e| e.slot == input.canonical_slot && e.scope == input.scope)
            {
                existing.value = input.value.clone();
                existing.valid_from_day = input.valid_from_day;
                existing.doc_id = input.source_turn_doc_id;
            } else {
                entries.push(EntityStateEntry {
                    slot: input.canonical_slot.clone(),
                    value: input.value.clone(),
                    valid_from_day: input.valid_from_day,
                    doc_id: input.source_turn_doc_id,
                    scope: input.scope.clone(),
                });
            }
        }

        let key = (
            input.canonical_subject.clone(),
            input.canonical_slot.clone(),
            input.scope.clone(),
        );
        let mut supersede_turn: Option<(u32, i32, u64)> = None;
        if let Some(entry) = self.superseded_slots.get_mut(&key) {
            let prev_doc = entry.current_doc_id;
            let prev_start = entry.current_byte_start;
            let prev_end = entry.current_byte_end;
            let prev_full = entry.current_full_turn;
            if !entry.current_value.eq_ignore_ascii_case(&input.value) {
                if prev_doc != input.source_turn_doc_id {
                    let prev_span = SupersededSourceSpan {
                        turn_doc_id: prev_doc,
                        byte_start: prev_start,
                        byte_end: prev_end,
                    };
                    if let Some(existing) = entry
                        .superseded_spans
                        .iter_mut()
                        .find(|s| s.turn_doc_id == prev_doc)
                    {
                        existing.byte_start = prev_start;
                        existing.byte_end = prev_end;
                    } else {
                        entry.superseded_spans.push(prev_span);
                    }
                    if prev_full {
                        supersede_turn = Some((prev_doc, input.valid_from_day, input.tx_seq));
                    }
                }
                entry.current_value = input.value;
                entry.current_doc_id = input.source_turn_doc_id;
                entry.current_byte_start = input.byte_start;
                entry.current_byte_end = input.byte_end;
                entry.current_full_turn = input.full_turn_span;
                if entry.rev == 1 {
                    self.superseded_slot_count = self.superseded_slot_count.saturating_add(1);
                }
                entry.rev = entry.rev.saturating_add(1);
            } else if prev_doc != input.source_turn_doc_id {
                let prev_span = SupersededSourceSpan {
                    turn_doc_id: prev_doc,
                    byte_start: prev_start,
                    byte_end: prev_end,
                };
                if !entry
                    .superseded_spans
                    .iter()
                    .any(|s| s.turn_doc_id == prev_doc)
                {
                    entry.superseded_spans.push(prev_span);
                }
                entry.current_doc_id = input.source_turn_doc_id;
                entry.current_byte_start = input.byte_start;
                entry.current_byte_end = input.byte_end;
                entry.current_full_turn = input.full_turn_span;
            }
        } else {
            self.superseded_slots.insert(
                key,
                SupersededSlotEntry {
                    canonical_subject: input.canonical_subject,
                    canonical_slot: input.canonical_slot,
                    scope: input.scope,
                    current_value: input.value,
                    current_doc_id: input.source_turn_doc_id,
                    current_byte_start: input.byte_start,
                    current_byte_end: input.byte_end,
                    current_full_turn: input.full_turn_span,
                    rev: 1,
                    superseded_spans: Vec::new(),
                },
            );
        }
        if let Some((doc_id, day, seq)) = supersede_turn {
            self.supersede_doc(doc_id, day, seq);
        }
    }

    pub fn record_superseded_span(
        &mut self,
        canonical_subject: &str,
        canonical_slot: &str,
        scope: &ScopeKey,
        span: SupersededSourceSpan,
    ) {
        let key = (
            canonical_subject.to_owned(),
            canonical_slot.to_owned(),
            scope.clone(),
        );
        if let Some(entry) = self.superseded_slots.get_mut(&key)
            && !entry.superseded_spans.contains(&span)
        {
            entry.superseded_spans.push(span);
        }
    }

    #[must_use]
    pub fn superseded_slot(
        &self,
        canonical_subject: &str,
        canonical_slot: &str,
    ) -> Option<&SupersededSlotEntry> {
        self.superseded_slot_in_scope(canonical_subject, canonical_slot, &ScopeKey::default())
    }

    #[must_use]
    pub fn superseded_slot_in_scope(
        &self,
        canonical_subject: &str,
        canonical_slot: &str,
        scope: &ScopeKey,
    ) -> Option<&SupersededSlotEntry> {
        self.superseded_slots.get(&(
            canonical_subject.to_owned(),
            canonical_slot.to_owned(),
            scope.clone(),
        ))
    }

    pub fn all_superseded_slots(&self) -> impl Iterator<Item = &SupersededSlotEntry> {
        self.superseded_slots.values().filter(|e| e.rev > 1)
    }

    #[must_use]
    pub const fn has_superseded_slots(&self) -> bool {
        self.superseded_slot_count > 0
    }

    #[must_use]
    pub const fn has_superseded_docs(&self) -> bool {
        self.superseded_doc_count > 0
    }

    #[must_use]
    pub const fn has_explicit_intervals(&self) -> bool {
        self.has_explicit_intervals
    }

    #[must_use]
    pub fn has_entity_states(&self) -> bool {
        !self.entity_state_table.is_empty()
    }

    #[must_use]
    pub fn entity_states(&self, canonical_subject: &str) -> &[EntityStateEntry] {
        self.entity_state_table
            .get(canonical_subject)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn finalize(&mut self) {
        if !self.dirty {
            return;
        }
        self.nodes
            .sort_unstable_by_key(|n| (n.valid_from_day, n.doc_id));
        self.doc_to_pos.clear();
        for (i, n) in self.nodes.iter().enumerate() {
            self.doc_to_pos.insert(n.doc_id, i);
        }
        if !self.nodes.is_empty() {
            let len = self.nodes.len();
            build_subtree_max(&mut self.nodes, 0, len);
        }
        self.dirty = false;
    }

    #[must_use]
    pub fn bounds_of(&self, doc_id: u32) -> Option<BitemporalBounds> {
        self.doc_to_pos
            .get(&doc_id)
            .and_then(|&p| self.nodes.get(p).copied())
    }

    #[must_use]
    pub fn query_current_active(&self) -> Vec<u32> {
        self.nodes
            .iter()
            .filter(|n| n.is_active())
            .map(|n| n.doc_id)
            .collect()
    }

    #[must_use]
    pub fn query_as_of(&self, target_day: i32) -> Vec<u32> {
        self.nodes
            .iter()
            .filter(|n| n.valid_from_day <= target_day && target_day < n.valid_until_day)
            .map(|n| n.doc_id)
            .collect()
    }

    #[must_use]
    pub fn query_interval_overlap(&self, q_start: i32, q_end: i32) -> Vec<u32> {
        if q_start >= q_end || self.nodes.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.dirty {
            for n in &self.nodes {
                if n.valid_from_day < q_end && q_start < n.event_end_day {
                    out.push(n.doc_id);
                }
            }
            return out;
        }
        query_overlap_rec(&self.nodes, 0, self.nodes.len(), q_start, q_end, &mut out);
        out
    }

    #[must_use]
    pub fn query_ordinal_chain(
        &self,
        doc_ids: &[u32],
        ordinal: TemporalOrdinal,
    ) -> Vec<(u32, i32)> {
        let mut dated: Vec<(u32, i32)> = doc_ids
            .iter()
            .filter_map(|&d| {
                let b = self.bounds_of(d)?;
                (b.valid_from_day > i32::MIN + 1).then_some((d, b.valid_from_day))
            })
            .collect();
        dated.sort_unstable_by_key(|&(d, day)| (day, d));
        dated.dedup_by_key(|x| x.0);
        match ordinal {
            TemporalOrdinal::First => dated.into_iter().take(2).collect(),
            TemporalOrdinal::Last => dated.into_iter().rev().take(2).collect(),
            TemporalOrdinal::Nth(n) => {
                let idx = usize::try_from(n.saturating_sub(1)).unwrap_or(0);
                let start = idx.saturating_sub(1);
                let end = (idx + 2).min(dated.len());
                dated.get(start..end).unwrap_or(&[]).to_vec()
            }
            TemporalOrdinal::DurationWeeks | TemporalOrdinal::DurationDays => dated,
        }
    }
}

fn build_subtree_max(nodes: &mut [BitemporalBounds], lo: usize, hi: usize) -> i32 {
    if lo >= hi {
        return i32::MIN;
    }
    let mid = lo + (hi - lo) / 2;
    let left_max = build_subtree_max(nodes, lo, mid);
    let right_max = build_subtree_max(nodes, mid + 1, hi);
    let Some(node) = nodes.get_mut(mid) else {
        return i32::MIN;
    };
    let best = node.event_end_day.max(left_max).max(right_max);
    node.max_subtree_end = best;
    best
}

fn query_overlap_rec(
    nodes: &[BitemporalBounds],
    lo: usize,
    hi: usize,
    q_start: i32,
    q_end: i32,
    out: &mut Vec<u32>,
) {
    if lo >= hi {
        return;
    }
    let mid = lo + (hi - lo) / 2;
    let Some(node) = nodes.get(mid) else {
        return;
    };
    if node.max_subtree_end <= q_start {
        return;
    }
    if lo < mid {
        let lmid = lo + (mid - lo) / 2;
        if nodes
            .get(lmid)
            .is_some_and(|ln| ln.max_subtree_end > q_start)
        {
            query_overlap_rec(nodes, lo, mid, q_start, q_end, out);
        }
    }
    if node.valid_from_day < q_end && q_start < node.event_end_day {
        out.push(node.doc_id);
    }
    if mid + 1 < hi && node.valid_from_day < q_end {
        query_overlap_rec(nodes, mid + 1, hi, q_start, q_end, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_tree_overlap_as_of_active_and_codec_roundtrip() {
        let mut tree = BitemporalIntervalTree::new();
        tree.insert_or_update(BitemporalBounds::event(1, 19400, 19401, 1));
        tree.insert_or_update(BitemporalBounds::event(2, 19410, 19411, 2));
        tree.insert_or_update(BitemporalBounds::bounded(3, 19425, 19426, 3));
        tree.insert_or_update(BitemporalBounds::active(4, 19430, 4));
        tree.supersede_doc(1, 19410, 2);
        tree.finalize();

        let overlap = tree.query_interval_overlap(19405, 19420);
        assert_eq!(overlap, vec![2]);

        let active = tree.query_current_active();
        assert_eq!(active, vec![2, 4]);

        let as_of_early = tree.query_as_of(19405);
        assert_eq!(as_of_early, vec![1]);
        let as_of_mid = tree.query_as_of(19415);
        assert_eq!(as_of_mid, vec![2]);

        let first = tree.query_ordinal_chain(&[3, 1, 2], TemporalOrdinal::First);
        assert_eq!(first.first().copied(), Some((1, 19400)));

        let encoded = tree.encode().expect("encode");
        let decoded = BitemporalIntervalTree::decode(&encoded).expect("decode");
        assert_eq!(decoded, tree);
        assert_eq!(decoded.query_current_active(), vec![2, 4]);
        assert_eq!(decoded.query_as_of(19415), vec![2]);
    }

    #[test]
    fn superseded_slot_preserves_exact_spans_across_three_revisions_and_isolates_scopes() {
        let mut tree = BitemporalIntervalTree::new();
        let scope_pub = ScopeKey {
            repo: Some("public-repo".into()),
            ..ScopeKey::default()
        };
        let scope_sec = ScopeKey {
            repo: Some("secret-repo".into()),
            ..ScopeKey::default()
        };
        tree.record_eav_assertion(EavAssertionInput {
            canonical_subject: "marlo quenby".to_owned(),
            canonical_slot: "famous_for".to_owned(),
            scope: scope_pub.clone(),
            value: "Bronze Lighthouse".to_owned(),
            source_turn_doc_id: 10,
            byte_start: 0,
            byte_end: 47,
            full_turn_span: true,
            valid_from_day: 19400,
            tx_seq: 1,
            is_user_background: false,
        });
        tree.record_eav_assertion(EavAssertionInput {
            canonical_subject: "marlo quenby".to_owned(),
            canonical_slot: "famous_for".to_owned(),
            scope: scope_pub.clone(),
            value: "Dragon Ball".to_owned(),
            source_turn_doc_id: 20,
            byte_start: 16,
            byte_end: 59,
            full_turn_span: false,
            valid_from_day: 19410,
            tx_seq: 2,
            is_user_background: false,
        });
        tree.record_eav_assertion(EavAssertionInput {
            canonical_subject: "marlo quenby".to_owned(),
            canonical_slot: "famous_for".to_owned(),
            scope: scope_pub.clone(),
            value: "The Ivory Sundial".to_owned(),
            source_turn_doc_id: 30,
            byte_start: 0,
            byte_end: 53,
            full_turn_span: true,
            valid_from_day: 19420,
            tx_seq: 3,
            is_user_background: false,
        });
        tree.record_eav_assertion(EavAssertionInput {
            canonical_subject: "marlo quenby".to_owned(),
            canonical_slot: "famous_for".to_owned(),
            scope: scope_sec.clone(),
            value: "SecretProjectX".to_owned(),
            source_turn_doc_id: 40,
            byte_start: 0,
            byte_end: 45,
            full_turn_span: true,
            valid_from_day: 19425,
            tx_seq: 4,
            is_user_background: false,
        });

        let entry = tree
            .superseded_slot_in_scope("marlo quenby", "famous_for", &scope_pub)
            .expect("public entry");
        assert_eq!(entry.rev, 3);
        assert_eq!(entry.current_value, "The Ivory Sundial");
        assert_eq!(entry.current_doc_id, 30);
        let span20 = entry
            .superseded_spans
            .iter()
            .find(|s| s.turn_doc_id == 20)
            .expect("span 20");
        assert_eq!(span20.byte_start, 16);
        assert_eq!(span20.byte_end, 59);

        let sec_entry = tree
            .superseded_slot_in_scope("marlo quenby", "famous_for", &scope_sec)
            .expect("secret entry");
        assert_eq!(sec_entry.rev, 1);
        assert_eq!(sec_entry.current_value, "SecretProjectX");

        let encoded = tree.encode().expect("encode");
        let decoded = BitemporalIntervalTree::decode(&encoded).expect("decode");
        assert_eq!(decoded, tree);
    }
}
