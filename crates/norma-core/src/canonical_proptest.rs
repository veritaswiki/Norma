use super::*;
use crate::types::{
    Atom, AtomKind, AtomValue, Cardinality, CompactStep, CreditStats, EpistemicTier, GuardPolarity,
    LifecycleState, ScopeKey,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn gen_ident(&mut self, prefix: &str, max_suffix: usize) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_-";
        let len = 1 + self.gen_range(max_suffix.max(1));
        let mut out = String::with_capacity(prefix.len() + len);
        out.push_str(prefix);
        for _ in 0..len {
            let idx = self.gen_range(ALPHABET.len());
            out.push(ALPHABET[idx] as char);
        }
        out
    }

    fn gen_bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push((self.next_u64() & 0xff) as u8);
        }
        out
    }
}

fn is_lower_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn gen_scope(rng: &mut SplitMix64) -> ScopeKey {
    ScopeKey {
        workspace: rng.gen_bool().then(|| rng.gen_ident("ws_", 8)),
        repo: rng.gen_bool().then(|| rng.gen_ident("repo_", 8)),
        task: rng.gen_bool().then(|| rng.gen_ident("task_", 8)),
        session: rng.gen_bool().then(|| rng.gen_ident("sess_", 8)),
    }
}

fn gen_atom_value(rng: &mut SplitMix64, depth: usize) -> AtomValue {
    let tag = if depth < 2 {
        rng.gen_range(6)
    } else {
        rng.gen_range(5)
    };
    match tag {
        0 => AtomValue::Int(rng.next_u64() as i64),
        1 => AtomValue::Bool(rng.gen_bool()),
        2 => AtomValue::Sym(rng.gen_ident("sym:", 10)),
        3 => AtomValue::Literal(rng.gen_ident("lit ", 12)),
        4 => AtomValue::BlobRef(format!("b3:{:016x}{:016x}", rng.next_u64(), rng.next_u64())),
        _ => {
            let count = rng.gen_range(4);
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(gen_atom_value(rng, depth + 1));
            }
            AtomValue::Tuple(items)
        }
    }
}

fn mutate_atom_value(val: &AtomValue) -> AtomValue {
    match val {
        AtomValue::Int(n) => AtomValue::Int(n.wrapping_add(1)),
        AtomValue::Bool(b) => AtomValue::Bool(!b),
        AtomValue::Sym(s) => AtomValue::Sym(format!("{s}_m")),
        AtomValue::Literal(s) => AtomValue::Literal(format!("{s}_m")),
        AtomValue::BlobRef(b) => AtomValue::BlobRef(format!("{b}0")),
        AtomValue::Tuple(items) => {
            let mut next = items.clone();
            if let Some(first) = next.first_mut() {
                *first = mutate_atom_value(first);
            } else {
                next.push(AtomValue::Int(1));
            }
            AtomValue::Tuple(next)
        }
    }
}

fn gen_atom_kind(rng: &mut SplitMix64, variant: usize) -> AtomKind {
    match variant % 4 {
        0 => AtomKind::State {
            subject: rng.gen_ident("svc:", 8),
            slot: rng.gen_ident("slot_", 8),
            cardinality: Cardinality::Single,
            value: gen_atom_value(rng, 0),
        },
        1 => AtomKind::State {
            subject: rng.gen_ident("svc:", 8),
            slot: rng.gen_ident("set_", 8),
            cardinality: Cardinality::Set,
            value: gen_atom_value(rng, 0),
        },
        2 => {
            let polarity = if rng.gen_bool() {
                GuardPolarity::Forbid
            } else {
                GuardPolarity::Require
            };
            let redirect = match polarity {
                GuardPolarity::Forbid => Some(rng.gen_ident("alt_", 10)),
                GuardPolarity::Require => rng.gen_bool().then(|| rng.gen_ident("hint_", 10)),
            };
            AtomKind::Guard {
                target: rng.gen_ident("tgt:", 8),
                polarity,
                rule: rng.gen_ident("rule_", 10),
                redirect,
                hard_pin: rng.gen_bool(),
            }
        }
        _ => {
            let term_count = 1 + rng.gen_range(3);
            let mut match_terms = Vec::with_capacity(term_count);
            for _ in 0..term_count {
                match_terms.push(rng.gen_ident("term_", 6));
            }
            let step_count = 1 + rng.gen_range(4);
            let mut steps = Vec::with_capacity(step_count);
            for _ in 0..step_count {
                steps.push(CompactStep {
                    cmd: rng.gen_ident("cmd_", 8),
                    expect: rng.gen_bool().then(|| rng.gen_ident("ok_", 6)),
                });
            }
            AtomKind::Operator {
                domain: rng.gen_ident("dom:", 8),
                match_terms,
                steps,
                postcondition: rng.gen_ident("post_", 8),
            }
        }
    }
}

fn mutate_atom_kind(kind: &AtomKind) -> AtomKind {
    match kind {
        AtomKind::State {
            subject,
            slot,
            cardinality,
            value,
        } => AtomKind::State {
            subject: subject.clone(),
            slot: slot.clone(),
            cardinality: *cardinality,
            value: mutate_atom_value(value),
        },
        AtomKind::Guard {
            target,
            polarity,
            rule,
            redirect,
            hard_pin,
        } => AtomKind::Guard {
            target: target.clone(),
            polarity: *polarity,
            rule: format!("{rule}_mut"),
            redirect: redirect.clone(),
            hard_pin: !hard_pin,
        },
        AtomKind::Operator {
            domain,
            match_terms,
            steps,
            postcondition,
        } => AtomKind::Operator {
            domain: domain.clone(),
            match_terms: match_terms.clone(),
            steps: steps.clone(),
            postcondition: format!("{postcondition}_mut"),
        },
    }
}

fn make_atom(rng: &mut SplitMix64, space_id: &str, scope: ScopeKey, kind: AtomKind) -> Atom {
    let tiers = [
        EpistemicTier::E0Hypothesis,
        EpistemicTier::E1Corroborated,
        EpistemicTier::E2Verified,
        EpistemicTier::E3Axiom,
    ];
    let states = [
        LifecycleState::Quarantine,
        LifecycleState::Active,
        LifecycleState::Drifted,
        LifecycleState::Contested,
    ];
    let tier = tiers[rng.gen_range(tiers.len())];
    let status = states[rng.gen_range(states.len())];
    let atom_id = format!("{:016x}{:08x}", rng.next_u64(), rng.next_u64() as u32);
    let slot_key = compute_slot_key(space_id, &scope, &kind);
    let body_hash = compute_body_hash(&kind);
    let origin_seq = 1 + (rng.next_u64() % 32);
    Atom {
        atom_id,
        space_id: space_id.to_string(),
        revision: 1,
        scope,
        kind,
        slot_key,
        subjects: vec![rng.gen_ident("sub:", 6)],
        body_hash,
        tier,
        status,
        origin_seq,
        verified_seq: Some(origin_seq),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::new(2_000, 1_000),
        token_len: 16,
        deref_blobs: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn prop_canonical_blake3_determinism_and_slot_key_invariants() {
    let mut rng = SplitMix64::new(0xC0DE_CAFE_0001_0200);
    for case in 0..200usize {
        let space_id = rng.gen_ident("sp_", 8);
        let scope = gen_scope(&mut rng);
        let kind = gen_atom_kind(&mut rng, case);
        let mutated_kind = mutate_atom_kind(&kind);

        let body_h1 = compute_body_hash(&kind);
        let body_h2 = compute_body_hash(&kind);
        assert_eq!(body_h1, body_h2);
        assert!(is_lower_hex(&body_h1, 64));
        assert_ne!(compute_body_hash(&mutated_kind), body_h1);

        let slot = compute_slot_key(&space_id, &scope, &kind);
        match &kind {
            AtomKind::State {
                cardinality: Cardinality::Single,
                ..
            }
            | AtomKind::Guard { .. } => {
                let sk = slot.expect("single state and guard must have slot_key");
                assert!(is_lower_hex(&sk, 64));
                assert_eq!(
                    compute_slot_key(&space_id, &scope, &kind).as_deref(),
                    Some(sk.as_str())
                );

                if matches!(kind, AtomKind::State { .. }) {
                    assert_eq!(
                        compute_slot_key(&space_id, &scope, &mutated_kind).as_deref(),
                        Some(sk.as_str())
                    );
                }

                let other_space = format!("{space_id}_other");
                assert_ne!(
                    compute_slot_key(&other_space, &scope, &kind).as_deref(),
                    Some(sk.as_str())
                );

                let mut other_scope = scope.clone();
                other_scope.workspace = match &scope.workspace {
                    Some(w) => Some(format!("{w}_other")),
                    None => Some("ws_other".to_string()),
                };
                assert_ne!(
                    compute_slot_key(&space_id, &other_scope, &kind).as_deref(),
                    Some(sk.as_str())
                );
            }
            AtomKind::State {
                cardinality: Cardinality::Set,
                ..
            }
            | AtomKind::Operator { .. } => {
                assert!(slot.is_none());
            }
        }

        let slot_str = rng.gen_ident("slot_", 12);
        let id_a = rng.gen_ident("atom_", 12);
        let id_b = rng.gen_ident("atom_", 12);
        let cg_ab = compute_conflict_group(&slot_str, &id_a, &id_b);
        let cg_ba = compute_conflict_group(&slot_str, &id_b, &id_a);
        assert_eq!(cg_ab, cg_ba);
        assert!(is_lower_hex(&cg_ab, 16));

        let mut prev = [0u8; 32];
        for chunk in prev.as_chunks_mut::<8>().0 {
            chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
        }
        let seq = rng.next_u64();
        let ev_atom = rng.gen_ident("a_", 10);
        let ev_kind = rng.gen_ident("ev_", 6);
        let payload = rng.gen_ident("pay_", 16);
        let eh1 = compute_event_hash(&prev, seq, &space_id, &ev_atom, &ev_kind, &payload);
        let eh2 = compute_event_hash(&prev, seq, &space_id, &ev_atom, &ev_kind, &payload);
        assert_eq!(eh1, eh2);
        let eh_seq = compute_event_hash(
            &prev,
            seq.wrapping_add(1),
            &space_id,
            &ev_atom,
            &ev_kind,
            &payload,
        );
        assert_ne!(eh1, eh_seq);
    }
}

#[test]
fn prop_constant_time_eq_and_conflict_clause_order_invariance() {
    let mut rng = SplitMix64::new(0x5EED_B175_0002_0200);
    for case in 0..200usize {
        let len = if case == 0 { 0 } else { 1 + rng.gen_range(64) };
        let a = rng.gen_bytes(len);
        let b = a.clone();
        assert!(constant_time_eq(&a, &a));
        assert!(constant_time_eq(&a, &b));
        assert!(constant_time_eq(&b, &a));

        if !a.is_empty() {
            let mut flipped = a.clone();
            let byte_idx = rng.gen_range(flipped.len());
            let bit_idx = rng.gen_range(8);
            flipped[byte_idx] ^= 1u8 << bit_idx;
            assert!(!constant_time_eq(&a, &flipped));
            assert!(!constant_time_eq(&flipped, &a));
        }

        let mut extended = a.clone();
        extended.push((rng.next_u64() & 0xff) as u8);
        assert!(!constant_time_eq(&a, &extended));
        assert!(!constant_time_eq(&extended, &a));

        let space_id = rng.gen_ident("sp_", 6);
        let scope = gen_scope(&mut rng);
        let count = 2 + rng.gen_range(5);
        let mut atoms = Vec::with_capacity(count);
        for idx in 0..count {
            let kind = gen_atom_kind(&mut rng, case.wrapping_add(idx));
            atoms.push(make_atom(&mut rng, &space_id, scope.clone(), kind));
        }
        let slot_label = rng.gen_ident("svc.slot_", 6);
        let refs: Vec<&Atom> = atoms.iter().collect();
        let baseline = format_conflict_clause(&slot_label, &refs);

        let mut reversed = refs.clone();
        reversed.reverse();
        assert_eq!(format_conflict_clause(&slot_label, &reversed), baseline);

        let mut shuffled = refs;
        for i in (1..shuffled.len()).rev() {
            let j = rng.gen_range(i + 1);
            shuffled.swap(i, j);
        }
        assert_eq!(format_conflict_clause(&slot_label, &shuffled), baseline);
    }
}
