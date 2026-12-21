use std::collections::BTreeSet;

use super::*;
use crate::types::{
    Atom, AtomKind, AtomValue, Cardinality, CoreError, CreditStats, EpistemicTier, LifecycleState,
    OutcomeVerdict, ScopeKey, WitnessKind,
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
}

fn oracle_corroboration_valid(sources: &[CorroborationSource]) -> bool {
    if sources.len() < 2 {
        return false;
    }
    let mut sessions = BTreeSet::new();
    let mut seen_e0 = BTreeSet::new();
    for src in sources {
        let trimmed = src.session_id.trim();
        if trimmed.is_empty() || !sessions.insert(trimmed) {
            return false;
        }
        let unique_ancestors: BTreeSet<u64> = src.e0_ancestors.iter().copied().collect();
        for seq in unique_ancestors {
            if !seen_e0.insert(seq) {
                return false;
            }
        }
    }
    true
}

fn make_slot_atom(
    atom_id: String,
    tier: EpistemicTier,
    origin_seq: u64,
    body_hash: String,
    slot_key: String,
) -> Atom {
    Atom {
        atom_id,
        space_id: "norma".to_string(),
        revision: 1,
        scope: ScopeKey::global(),
        kind: AtomKind::State {
            subject: "svc:prop".to_string(),
            slot: "state".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Int(origin_seq as i64),
        },
        slot_key: Some(slot_key),
        subjects: vec!["svc:prop".to_string()],
        body_hash,
        tier,
        status: LifecycleState::Active,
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
fn prop_anc_e0_corroboration_anti_laundering() {
    let mut rng = SplitMix64::new(0xE0E0_A171_0001_0200);
    for _case in 0..200usize {
        let count = 1 + rng.gen_range(6);
        let mut sources = Vec::with_capacity(count);
        for _ in 0..count {
            let sid_roll = rng.gen_range(12);
            let session_id = match sid_roll {
                0 => String::new(),
                1 => "   \t ".to_string(),
                n => {
                    let base = format!("sess_{}", n % 6);
                    if rng.gen_bool() {
                        format!(" {base} ")
                    } else {
                        base
                    }
                }
            };
            let anc_len = rng.gen_range(5);
            let mut e0_ancestors = Vec::with_capacity(anc_len);
            for _ in 0..anc_len {
                e0_ancestors.push(1 + (rng.next_u64() % 20));
            }
            sources.push(CorroborationSource {
                session_id,
                e0_ancestors,
            });
        }

        let expected_ok = oracle_corroboration_valid(&sources);
        let result = validate_corroboration(&sources);
        assert_eq!(result.is_ok(), expected_ok);
        if !expected_ok {
            assert!(matches!(
                result,
                Err(CoreError::SelfPromotionBlocked { .. })
            ));
        }
    }
}

#[test]
fn prop_slot_collision_algebra_truth_table() {
    let tiers = [
        EpistemicTier::E0Hypothesis,
        EpistemicTier::E1Corroborated,
        EpistemicTier::E2Verified,
        EpistemicTier::E3Axiom,
    ];
    let mut rng = SplitMix64::new(0x5107_C011_0002_0200);
    for case in 0..200usize {
        let existing_tier = tiers[rng.gen_range(tiers.len())];
        let incoming_tier = tiers[rng.gen_range(tiers.len())];
        let origin_seq = 1 + (rng.next_u64() % 500);
        let read_cut_seq = match rng.gen_range(3) {
            0 => origin_seq.saturating_sub(1 + (rng.next_u64() % 20)),
            1 => origin_seq,
            _ => origin_seq.saturating_add(1 + (rng.next_u64() % 20)),
        };
        let explicit_supersedes = rng.gen_bool();
        let same_hash = rng.gen_range(5) == 0;
        let existing_hash = format!("h_{:016x}", rng.next_u64());
        let incoming_hash = if same_hash {
            existing_hash.clone()
        } else {
            format!("h_{:016x}_alt", rng.next_u64())
        };
        let slot_key = format!("slot_{case}_{:08x}", rng.next_u64() as u32);
        let existing_id = format!("ex_{case}_{:08x}", rng.next_u64() as u32);
        let incoming_id = format!("in_{case}_{:08x}", rng.next_u64() as u32);

        let existing = make_slot_atom(
            existing_id.clone(),
            existing_tier,
            origin_seq,
            existing_hash.clone(),
            slot_key.clone(),
        );
        let res = resolve_slot_collision(
            &existing,
            incoming_tier,
            &incoming_hash,
            read_cut_seq,
            explicit_supersedes,
            &incoming_id,
        );

        if existing.body_hash == incoming_hash {
            assert_eq!(res, SlotCollisionResolution::IdempotentMerge);
        } else if incoming_tier > existing.tier {
            assert_eq!(res, SlotCollisionResolution::SupersedeExisting);
        } else if incoming_tier == EpistemicTier::E0Hypothesis {
            assert_eq!(
                res,
                SlotCollisionResolution::QuarantineIncoming { conflict: false }
            );
        } else if incoming_tier < existing.tier {
            if existing.tier == EpistemicTier::E3Axiom && incoming_tier == EpistemicTier::E2Verified
            {
                assert_eq!(
                    res,
                    SlotCollisionResolution::QuarantineIncoming { conflict: true }
                );
            } else {
                assert_eq!(res, SlotCollisionResolution::RejectSlotOccupied);
            }
        } else if explicit_supersedes || existing.origin_seq <= read_cut_seq {
            assert_eq!(res, SlotCollisionResolution::SupersedeExisting);
        } else {
            let SlotCollisionResolution::ContestedFork { conflict_group } = res else {
                panic!("expected ContestedFork, got {res:?}");
            };
            let swapped_existing = make_slot_atom(
                incoming_id,
                incoming_tier,
                origin_seq,
                incoming_hash,
                slot_key,
            );
            let swapped_res = resolve_slot_collision(
                &swapped_existing,
                existing_tier,
                &existing_hash,
                read_cut_seq,
                false,
                &existing_id,
            );
            assert_eq!(
                swapped_res,
                SlotCollisionResolution::ContestedFork { conflict_group }
            );
        }
    }
}

#[test]
fn prop_absorbing_lifecycle_and_credit_bounds() {
    let all_states = [
        LifecycleState::Quarantine,
        LifecycleState::Active,
        LifecycleState::Drifted,
        LifecycleState::Contested,
        LifecycleState::Superseded,
        LifecycleState::Tombstone,
    ];
    let witnesses = [
        WitnessKind::ModelAssertion,
        WitnessKind::Corroboration,
        WitnessKind::ToolReceipt,
        WitnessKind::PrincipalDirective,
    ];
    let verdicts = [
        OutcomeVerdict::VerifiedSuccess,
        OutcomeVerdict::VerifiedFailure,
        OutcomeVerdict::Contradicted,
    ];
    let mut rng = SplitMix64::new(0xAB50_0B1E_0003_0100);
    for case in 0..100usize {
        for &target in &all_states {
            let tomb_res = validate_lifecycle_transition(LifecycleState::Tombstone, target);
            if target == LifecycleState::Tombstone {
                assert!(tomb_res.is_ok());
            } else {
                assert!(matches!(tomb_res, Err(CoreError::InvalidTransition { .. })));
            }

            let sup_res = validate_lifecycle_transition(LifecycleState::Superseded, target);
            if matches!(
                target,
                LifecycleState::Superseded | LifecycleState::Tombstone
            ) {
                assert!(sup_res.is_ok());
            } else {
                assert!(matches!(sup_res, Err(CoreError::InvalidTransition { .. })));
            }
        }

        let witness = witnesses[case % witnesses.len()];
        let (tier, _, mut credit) = ingest_policy(witness);
        let steps = 1 + rng.gen_range(30);
        for step in 0..steps {
            if rng.gen_bool() {
                let verdict = verdicts[rng.gen_range(verdicts.len())];
                let seq = (case as u64) * 100 + (step as u64) + 1;
                let auto_quarantine = apply_cited_feedback(&mut credit, tier, verdict, seq);
                if tier == EpistemicTier::E3Axiom {
                    assert!(!auto_quarantine);
                }
            } else {
                let hard_pin = tier == EpistemicTier::E3Axiom && rng.gen_bool();
                apply_attention_rent(&mut credit, hard_pin);
            }

            assert!(beta_mean_milli(&credit) <= 1_000);
            assert!(recall_authority_milli(&credit, tier) <= 60_000);
            let mult = credit_quality_mult_milli(&credit, tier);
            assert!((700..=1_150).contains(&mult));
        }
    }
}
