use std::collections::HashSet;

use crate::budget::{MAX_COMPILE_BYTES, TokenCounter, estimate_tokens};
use crate::types::{Atom, AtomKind, EpistemicTier, Frame, GuardPolarity, LifecycleState, ScopeKey};

use super::compiler_core_test::build_atom;
use super::{
    CompileInput, DEFAULT_PREFIX_RATIO_MILLI, PrecompiledPrefixRef, PreformattedCompileInput,
    compile_context, compile_context_preformatted,
};

fn make_non_hard_pin_e3(idx: usize, seq: u64, pad_words: usize) -> Atom {
    let mut rule = format!("standard_policy_rule_{idx}");
    for w in 0..pad_words {
        rule.push_str(&format!("_seg{w}"));
    }
    build_atom(
        &format!("0000std_{idx:03}"),
        ScopeKey::global(),
        EpistemicTier::E3Axiom,
        LifecycleState::Active,
        seq,
        AtomKind::Guard {
            target: format!("ops:std_{idx}"),
            polarity: GuardPolarity::Require,
            rule,
            redirect: None,
            hard_pin: false,
        },
    )
}

fn make_hard_pin_guard(
    idx: usize,
    tier: EpistemicTier,
    origin_seq: u64,
    verified_seq: u64,
) -> Atom {
    let mut atom = build_atom(
        &format!("9999pin_{idx:03}"),
        ScopeKey::global(),
        tier,
        LifecycleState::Active,
        origin_seq,
        AtomKind::Guard {
            target: format!("ops:pin_{idx}"),
            polarity: GuardPolarity::Forbid,
            rule: format!("guard_pin_{idx}"),
            redirect: Some(format!("safe_alt_{idx}")),
            hard_pin: true,
        },
    );
    atom.verified_seq = Some(verified_seq);
    atom
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn hard_pin_multi_epoch_promotion_and_tight_budget_invariants() {
    let mut rng_state: u64 = 0x5EED_2026_1206_0001;
    for _case in 0..64usize {
        let n_non_pin = 2 + (splitmix64(&mut rng_state) % 5) as usize;
        let pad_words = 1 + (splitmix64(&mut rng_state) % 5) as usize;
        let n_epochs = 3 + (splitmix64(&mut rng_state) % 3) as usize;
        let budget_tokens = 160 + (splitmix64(&mut rng_state) % 161) as u32;
        let prefix_ratio_milli = 450 + (splitmix64(&mut rng_state) % 301) as u32;
        let promote_to_e3: Vec<bool> = (0..5)
            .map(|_| (splitmix64(&mut rng_state) & 1) == 1)
            .collect();
        let mut head_seq: u64 = 1;
        let mut eligible: Vec<Atom> = Vec::new();
        for i in 0..n_non_pin {
            head_seq += 1;
            eligible.push(make_non_hard_pin_e3(i, head_seq, pad_words));
        }

        // Seed Epoch 1 with only non-hard_pin E3 guards (plus one unpromoted E1 hard_pin).
        let unpromoted_e1 = make_hard_pin_guard(0, EpistemicTier::E1Corroborated, 1, 1);
        eligible.push(unpromoted_e1);

        let mut prev_frame: Option<Frame> = None;
        let mut active_hard_pin_ids: HashSet<String> = HashSet::new();
        let mut rebases_observed = 0usize;
        let mut reuse_observed = 0usize;

        for epoch_step in 0..n_epochs {
            head_seq += 1;
            let promote_tier = if promote_to_e3.get(epoch_step).copied().unwrap_or(false) {
                EpistemicTier::E3Axiom
            } else {
                EpistemicTier::E2Verified
            };

            if epoch_step == 0 {
                // Promote the pre-existing E1 hard_pin (old origin_seq=1) via newer verified_seq.
                if let Some(a) = eligible.iter_mut().find(|a| a.atom_id == "9999pin_000") {
                    a.tier = promote_tier;
                    a.verified_seq = Some(head_seq);
                }
                active_hard_pin_ids.insert("9999pin_000".to_string());
            } else if epoch_step % 2 == 1 {
                // Introduce a brand-new promoted hard_pin guard in a later epoch.
                let new_pin = make_hard_pin_guard(epoch_step, promote_tier, 1, head_seq);
                active_hard_pin_ids.insert(new_pin.atom_id.clone());
                eligible.push(new_pin);
            }

            // Non-vacuity: real active hard_pin atoms exist in `eligible` on every epoch.
            assert!(!active_hard_pin_ids.is_empty());

            let prev_ep = prev_frame.as_ref().map(|f| f.epoch_num);
            let prev_pinned: HashSet<String> = prev_frame
                .as_ref()
                .map(|f| f.pinned_prefix.iter().map(|(id, _)| id.clone()).collect())
                .unwrap_or_default();
            let has_new_unpinned_hp = eligible.iter().any(|a| {
                let eff_seq = a.verified_seq.unwrap_or(a.origin_seq).max(a.origin_seq);
                a.tier >= EpistemicTier::E2Verified
                    && a.is_hard_pin()
                    && prev_frame
                        .as_ref()
                        .is_some_and(|pf| eff_seq > pf.epoch_base_seq)
                    && !prev_pinned.contains(&a.atom_id)
            });

            let out = compile_context(&CompileInput {
                space_id: "infra-lab".to_string(),
                session_id: "prop-sess".to_string(),
                target_scope: ScopeKey::global(),
                head_seq,
                budget_tokens,
                prefix_ratio_milli,
                prev_frame: prev_frame.clone(),
                known_prefix_hash: None,
                include_quarantine: false,
                prefix_eligible: eligible.clone(),
                candidates: Vec::new(),
                referenced_blobs: Vec::new(),
            })
            .expect("proptest compile must succeed");

            // 1. Hard budget & byte invariants.
            assert_eq!(estimate_tokens(&out.full_text), out.tokens_used);
            assert!(out.tokens_used <= budget_tokens);
            assert!(out.full_text.len() <= MAX_COMPILE_BYTES);

            // 2. Prefix hash integrity when full prefix is emitted.
            if !out.prefix_unchanged {
                let expected_hash =
                    format!("b3:{}", blake3::hash(out.prefix_block.as_bytes()).to_hex());
                assert_eq!(&out.prefix_hash, &expected_hash);
            }

            // 3. Sound Rebase vs Epoch Reuse verification.
            if let Some(pe) = prev_ep {
                if has_new_unpinned_hp {
                    assert_eq!(
                        out.epoch_num,
                        pe + 1,
                        "newly promoted hard_pin guard must trigger Sound Rebase"
                    );
                    rebases_observed += 1;
                } else {
                    assert_eq!(
                        out.epoch_num, pe,
                        "stable epoch without new hard_pin must reuse existing epoch"
                    );
                    reuse_observed += 1;
                }
            }

            // 4. Hard-pin priority & contiguous head-anchoring in `[FROZEN_PREFIX]`.
            let mut saw_non_pin = false;
            let mut pinned_hp_count = 0usize;
            for (aid, _) in &out.pinned_prefix {
                let is_hp = active_hard_pin_ids.contains(aid);
                if is_hp {
                    assert!(
                        !saw_non_pin,
                        "hard_pin atom {aid} appeared after non-hard_pin atom in pinned_prefix: {:?}",
                        out.pinned_prefix
                    );
                    pinned_hp_count += 1;
                } else {
                    saw_non_pin = true;
                }
            }
            // Non-vacuity: at least one hard_pin guard MUST reside in `[FROZEN_PREFIX]`.
            assert!(
                pinned_hp_count >= 1,
                "at least one hard_pin guard must anchor in FROZEN_PREFIX under budget={budget_tokens}; pinned={:?}",
                out.pinned_prefix
            );
            assert!(out.prefix_block.contains("[FROZEN_PREFIX]"));
            assert!(out.prefix_block.contains("ops:pin_"));

            // Pinned hard_pin atoms must not duplicate into `SCOPED_DELTA`.
            let delta_ids: HashSet<&str> = out
                .delta_exposed
                .iter()
                .map(|(id, _)| id.as_str())
                .collect();
            for (aid, _) in &out.pinned_prefix {
                assert!(
                    !delta_ids.contains(aid.as_str()),
                    "pinned atom {aid} must not appear in delta_exposed"
                );
            }

            // Verify `known_prefix_hash` wire short-circuit preserves `pinned_prefix` & `epoch_num`.
            let sc = compile_context(&CompileInput {
                space_id: "infra-lab".to_string(),
                session_id: "prop-sess".to_string(),
                target_scope: ScopeKey::global(),
                head_seq,
                budget_tokens,
                prefix_ratio_milli,
                prev_frame: prev_frame.clone(),
                known_prefix_hash: Some(out.prefix_hash.clone()),
                include_quarantine: false,
                prefix_eligible: eligible.clone(),
                candidates: Vec::new(),
                referenced_blobs: Vec::new(),
            })
            .expect("short-circuit compile");
            assert!(sc.prefix_unchanged);
            assert!(sc.prefix_block.is_empty());
            assert_eq!(&sc.prefix_hash, &out.prefix_hash);
            assert_eq!(&sc.pinned_prefix, &out.pinned_prefix);

            prev_frame = Some(out.to_frame(
                format!("frame-{epoch_step}"),
                "prop-sess".to_string(),
                ScopeKey::global(),
                (epoch_step as i64 + 1) * 1_000,
                1_700_000_060_000,
            ));
        }

        // Non-vacuity across epochs: both Sound Rebase and Epoch Reuse paths were exercised.
        assert!(rebases_observed >= 1);
        assert!(reuse_observed >= 1);
    }
}

#[test]
fn step6_prefix_trim_recomputes_prefix_hash_and_header_consistently() {
    let oversized_block = "[FROZEN_PREFIX]\n!FORBID ops:pin_0 rule=keep_head => USE safe_0\n!REQUIRE ops:std_1 rule=long_tail_line_alpha_beta_gamma_delta_epsilon_zeta_eta_theta_iota_kappa_lambda_mu_nu\n[/FROZEN_PREFIX]";
    let raw_hash = format!("b3:{}", blake3::hash(oversized_block.as_bytes()).to_hex());
    let pinned = vec![
        ("9999pin_000".to_string(), 1_u64),
        ("0000std_001".to_string(), 1_u64),
    ];

    let scope = ScopeKey::global();
    let out = compile_context_preformatted(&PreformattedCompileInput {
        space_id: "infra-lab",
        session_id: "trim-sess",
        target_scope: &scope,
        head_seq: 42,
        budget_tokens: 64,
        prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: &[],
        precompiled_prefix: Some(PrecompiledPrefixRef {
            prefix_block: oversized_block,
            prefix_counter: TokenCounter::of(oversized_block),
            prefix_hash: &raw_hash,
            pinned_prefix: &pinned,
            blob_ids: &[],
            single_states: &[],
        }),
        candidates: &[],
        referenced_blobs: &[],
    })
    .expect("compile under 64-token floor must succeed via Step-6 trim");

    assert!(out.tokens_used <= 64);
    assert_eq!(estimate_tokens(&out.full_text), out.tokens_used);
    assert_ne!(
        out.prefix_block, oversized_block,
        "oversized precompiled prefix must be trimmed under 64-token floor"
    );

    let expected_hash = format!("b3:{}", blake3::hash(out.prefix_block.as_bytes()).to_hex());
    assert_eq!(
        out.prefix_hash, expected_hash,
        "Step-6 trimmed prefix_hash must match the actual emitted prefix_block"
    );
    let expected_short = expected_hash.get(..19).expect("19-char prefix hash");
    assert!(
        out.full_text.contains(expected_short),
        "wire header must carry the recomputed prefix_hash {expected_short}"
    );
}
