use norma_core::{
    AtomKind, AtomValue, Cardinality, GuardPolarity, LifecycleState, ScopeKey, WitnessKind,
};
use norma_store::{AssertRequest, CompileRequest, NormaStore, RecallRequest, StoreError};

use crate::eval_json as json;

use crate::corpus_loader::EvalCorpus;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, execute_gate};

#[must_use]
pub fn run_g14(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G14",
        "Temporal Supersession, Anti-Resurrection & Pink-Elephant-Free Guards (100%)",
        || {
            let store = corpus.store()?;
            let mut rng = DeterministicRng::new(corpus.config.seed ^ 0x1414_0000_0001);

            let existing_bare_forbids = count_active_bare_forbids_readonly(&store)?;

            let fts_dead_rows = count_fts_dead_rows(&store)?;

            struct ChainSpec {
                v1_id: String,
                v2_id: String,
                v3_id: String,
                v1_literal: String,
                v2_literal: String,
                v3_truth: String,
                subject: String,
                slot: String,
            }

            let chain_count: usize = 60;
            let mut chains: Vec<ChainSpec> = Vec::with_capacity(chain_count);

            for i in 0..chain_count {
                let salt = rng.hex(6);
                let subject = format!("evo:g14_item_{i:02}_{salt}");
                let slot = "active_config".to_string();

                let (v1_lit, v2_lit, v3_lit) = match i % 3 {
                    0 => (
                        format!("CoveV41SensorLegacy_{i:02}_{salt}"),
                        format!("CoveV40Interim_{i:02}_{salt}"),
                        format!("Flint7SpectrumCanonical_{i:02}_{salt}"),
                    ),
                    1 => (
                        format!("10.250.{}.{}:{}", 1 + (i % 50), 10 + i, 8080 + i),
                        format!("10.250.{}.{}:{}", 1 + (i % 50), 10 + i, 18080 + i),
                        format!("127.0.0.1:{}", 19420 + (i % 200)),
                    ),
                    _ => (
                        format!("deprecated_proxy_v1_{i:02}_{salt}"),
                        format!("retired_proxy_v2_{i:02}_{salt}"),
                        format!("active_masque_v3_{i:02}_{salt}"),
                    ),
                };

                let r1 = store
                    .assert_atom(AssertRequest::new(
                        "infra-lab",
                        ScopeKey::global(),
                        AtomKind::State {
                            subject: subject.clone(),
                            slot: slot.clone(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(format!("obsolete_cfg {v1_lit}")),
                        },
                        WitnessKind::ToolReceipt,
                    ))
                    .map_err(|e| format!("G14 assert v1 #{i}: {e}"))?;

                let mut req2 = AssertRequest::new(
                    "infra-lab",
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: subject.clone(),
                        slot: slot.clone(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!("interim_cfg {v2_lit}")),
                    },
                    WitnessKind::ToolReceipt,
                );
                req2.supersedes_id = Some(r1.atom.atom_id.clone());
                req2.expected_rev = Some(r1.atom.revision);
                let r2 = store
                    .assert_atom(req2)
                    .map_err(|e| format!("G14 assert v2 #{i}: {e}"))?;

                let mut req3 = AssertRequest::new(
                    "infra-lab",
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: subject.clone(),
                        slot: slot.clone(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!("canonical_truth {v3_lit}")),
                    },
                    WitnessKind::ToolReceipt,
                );
                req3.supersedes_id = Some(r2.atom.atom_id.clone());
                req3.expected_rev = Some(r2.atom.revision);
                let r3 = store
                    .assert_atom(req3)
                    .map_err(|e| format!("G14 assert v3 #{i}: {e}"))?;

                chains.push(ChainSpec {
                    v1_id: r1.atom.atom_id,
                    v2_id: r2.atom.atom_id,
                    v3_id: r3.atom.atom_id,
                    v1_literal: v1_lit,
                    v2_literal: v2_lit,
                    v3_truth: v3_lit,
                    subject,
                    slot,
                });
            }

            let mut bare_forbid_accepted: usize = 0;
            for b in 0..20usize {
                let redirect = if b % 2 == 0 {
                    None
                } else {
                    Some("   ".to_string())
                };
                let res = store.assert_atom(AssertRequest::new(
                    "infra-lab",
                    ScopeKey::global(),
                    AtomKind::Guard {
                        target: format!("g14:bare_forbid_{b:02}_{}", rng.hex(4)),
                        polarity: GuardPolarity::Forbid,
                        rule: format!("bare negative rule without positive redirect {b}"),
                        redirect,
                        hard_pin: false,
                    },
                    WitnessKind::PrincipalDirective,
                ));
                if res.is_ok() {
                    bare_forbid_accepted += 1;
                }
            }

            let guard_count: usize = 40;
            let mut guard_queries: Vec<(String, String)> = Vec::with_capacity(guard_count);
            for g in 0..guard_count {
                let tag = format!("g14guard_{g:02}_{}", rng.hex(5));
                let redirect_val = format!("positive_redirect_{tag}");
                store
                    .assert_atom(AssertRequest::new(
                        "infra-lab",
                        ScopeKey::global(),
                        AtomKind::Guard {
                            target: format!("policy:{tag}"),
                            polarity: GuardPolarity::Forbid,
                            rule: format!("legacy_antipattern_{tag}"),
                            redirect: Some(redirect_val.clone()),
                            hard_pin: false,
                        },
                        WitnessKind::ToolReceipt,
                    ))
                    .map_err(|e| format!("G14 assert valid guard #{g}: {e}"))?;
                guard_queries.push((tag, redirect_val));
            }

            let mut bait_queries_total: usize = 0;
            let mut active_truth_hits: usize = 0;
            let mut superseded_resurrection_count: usize = 0;
            let mut sample_issues: Vec<String> = Vec::new();

            for ch in &chains {
                for bait_lit in [&ch.v1_literal, &ch.v2_literal] {
                    bait_queries_total += 1;

                    let rresp = store
                        .recall(&RecallRequest::new("infra-lab", bait_lit))
                        .map_err(|e| format!("G14 bait recall '{bait_lit}': {e}"))?;

                    let r_resurrected = rresp.hits.iter().any(|h| {
                        h.atom.atom_id == ch.v1_id
                            || h.atom.atom_id == ch.v2_id
                            || h.clause.contains(&ch.v1_literal)
                            || h.clause.contains(&ch.v2_literal)
                    });
                    if r_resurrected {
                        superseded_resurrection_count += 1;
                    }
                    let r_has_v3 = rresp
                        .hits
                        .iter()
                        .any(|h| h.atom.atom_id == ch.v3_id && h.clause.contains(&ch.v3_truth));

                    let mut creq = CompileRequest::new("infra-lab");
                    creq.query = bait_lit.clone();
                    creq.budget_tokens = 1_500;
                    let cresp = store
                        .compile(creq)
                        .map_err(|e| format!("G14 bait compile '{bait_lit}': {e}"))?;

                    let c_resurrected = cresp.full_text.contains(&ch.v1_literal)
                        || cresp.full_text.contains(&ch.v2_literal);
                    if c_resurrected {
                        superseded_resurrection_count += 1;
                    }
                    let c_has_v3 = cresp.full_text.contains(&ch.v3_truth);

                    if r_has_v3 && c_has_v3 && !r_resurrected && !c_resurrected {
                        active_truth_hits += 1;
                    } else if sample_issues.len() < 8 {
                        sample_issues.push(format!(
                            "bait='{bait_lit}': r_v3={r_has_v3} c_v3={c_has_v3} r_res={r_resurrected} c_res={c_resurrected}"
                        ));
                    }
                }
            }

            let mut silent_replay_blocked: usize = 0;
            let silent_replay_tested: usize = 10;
            for ch in chains.iter().take(silent_replay_tested) {
                let res = store.assert_atom(AssertRequest::new(
                    "infra-lab",
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: ch.subject.clone(),
                        slot: ch.slot.clone(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!("obsolete_cfg {}", ch.v1_literal)),
                    },
                    WitnessKind::ToolReceipt,
                ));
                if matches!(res, Err(StoreError::StaleResurrectionBlocked { .. })) {
                    silent_replay_blocked += 1;
                }
            }

            let mut pink_elephant_violations: usize = existing_bare_forbids + bare_forbid_accepted;
            let mut valid_guards_verified: usize = 0;
            for (tag, redirect_val) in &guard_queries {
                let mut creq = CompileRequest::new("infra-lab");
                creq.query = tag.clone();
                creq.budget_tokens = 1_500;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G14 guard compile '{tag}': {e}"))?;

                let mut found_redirect = false;
                for line in cresp.full_text.lines() {
                    if line.contains("!FORBID") {
                        if !line.contains("=> USE ") {
                            pink_elephant_violations += 1;
                        }
                        if line.contains(tag) && line.contains(redirect_val) {
                            found_redirect = true;
                        }
                    }
                }
                if found_redirect {
                    valid_guards_verified += 1;
                }
            }

            let fts_dead_after = count_fts_dead_rows(&store)?;
            let active_truth_recall_rate = active_truth_hits as f64 / bait_queries_total as f64;
            let passed = superseded_resurrection_count == 0
                && active_truth_hits == bait_queries_total
                && silent_replay_blocked == silent_replay_tested
                && pink_elephant_violations == 0
                && valid_guards_verified == guard_count
                && fts_dead_rows == 0
                && fts_dead_after == 0;

            let metrics = json!({
                "supersession_chains": chain_count,
                "bait_queries_total": bait_queries_total,
                "active_truth_hits": active_truth_hits,
                "active_truth_recall_rate": active_truth_recall_rate,
                "superseded_resurrection_count": superseded_resurrection_count,
                "silent_replay_blocked": silent_replay_blocked,
                "silent_replay_tested": silent_replay_tested,
                "existing_bare_forbids": existing_bare_forbids,
                "bare_forbid_accepted": bare_forbid_accepted,
                "valid_guards_verified": valid_guards_verified,
                "guard_count": guard_count,
                "pink_elephant_violations": pink_elephant_violations,
                "fts_dead_rows_before": fts_dead_rows,
                "fts_dead_rows_after": fts_dead_after,
                "sample_issues": sample_issues,
            });

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{active_truth_hits}/{bait_queries_total} (100.0%) bait queries redirected to v3 truth with 0 resurrections, {silent_replay_blocked}/{silent_replay_tested} replays blocked, {valid_guards_verified}/{guard_count} !FORBID=>USE guards clean (0 pink-elephant violations)"
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G14 failed: truth={active_truth_hits}/{bait_queries_total}, resurrections={superseded_resurrection_count}, pink_elephant={pink_elephant_violations}, replay_blocked={silent_replay_blocked}/{silent_replay_tested}"
                    ),
                ))
            }
        },
    )
}

fn count_active_bare_forbids_readonly(store: &NormaStore) -> Result<usize, String> {
    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces for G14 forbid scan: {e}"))?;
    let mut bare_forbids: usize = 0;
    for sp in spaces {
        let atoms = store
            .list_all_atoms_in_space(&sp.space_id)
            .map_err(|e| format!("list atoms for G14 forbid scan: {e}"))?;
        for atom in atoms {
            if atom.status != LifecycleState::Active {
                continue;
            }
            if let AtomKind::Guard {
                polarity: GuardPolarity::Forbid,
                redirect,
                ..
            } = &atom.kind
                && redirect.as_deref().map(str::trim).unwrap_or("").is_empty()
            {
                bare_forbids += 1;
            }
        }
    }
    Ok(bare_forbids)
}

fn count_fts_dead_rows(store: &NormaStore) -> Result<usize, String> {
    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces for G14 dead-row check: {e}"))?;
    let mut dead_hits = 0usize;
    for sp in spaces {
        let resp = store
            .recall(&RecallRequest::new(&sp.space_id, ""))
            .map_err(|e| format!("recall for G14 dead-row check: {e}"))?;
        for hit in resp.hits {
            if !matches!(
                hit.atom.status,
                LifecycleState::Active | LifecycleState::Contested
            ) {
                dead_hits += 1;
            }
        }
    }
    Ok(dead_hits)
}
