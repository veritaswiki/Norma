#[path = "truth_decay_bench_types.rs"]
mod truth_decay_bench_types;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use norma_core::json::to_json_vec;
use norma_core::{
    Anchor, AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, ScopeKey, WitnessKind,
};
use norma_store::{
    AssertRequest, CompileRequest, DurabilityMode, NormaStore, RecallRequest, StoreConfig,
    StoreError, TransitionAction, TransitionRequest,
};

use crate::corpus_loader::compute_latency_us_from_ns;
use crate::harness::{CheckDependencySpec, EvalEnvironment, OptionalLexiconImpact, TempWorkDir};

use truth_decay_bench_types::{CanonicalProofSnapshot, SingleRunOutcome};
pub use truth_decay_bench_types::{
    ContestedForkMetric, EchoChamberMetric, FileDigestDriftMetric,
    ReproducibilityCorrectnessMetric, ReproducibilityLatencyMetric, SlotSupersessionMetric,
    TruthDecayCorrectness, TruthDecayReport, TruthDecayTiming,
};

const SUPERSESSION_UPDATES: usize = 500;
const CONTESTED_FORK_SLOTS: usize = 20;
const ECHO_CHAMBER_TRIALS: usize = 25;
const DRIFT_TOTAL_FILES: usize = 20;
const DRIFT_MUTATED_FILES: usize = 10;
const LATENCY_PROBES: usize = 200;
const FIXED_BASE_MS: i64 = 1_750_000_000_000;

fn normalize_clause_handle(line: &str) -> String {
    if let Some(rest) = line.strip_prefix('[')
        && let Some((id_part, tail)) = rest.split_once(' ')
        && id_part.len() == 8
        && id_part.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return format!("[{tail}");
    }
    line.to_string()
}

fn run_slot_supersession_metric(
    store: &NormaStore,
    base_ms: i64,
) -> Result<(SlotSupersessionMetric, Vec<String>), String> {
    let space = "td-supersession";
    let mut prev_id: Option<String> = None;
    let mut all_ids: Vec<String> = Vec::with_capacity(SUPERSESSION_UPDATES);

    for i in 0..SUPERSESSION_UPDATES {
        let mut req = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:truth_decay".to_string(),
                slot: "config_epoch".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("epoch_{i:04}")),
            },
            WitnessKind::ToolReceipt,
        );
        req.session_id = "td-sup-sess".to_string();
        req.evidence_ref = format!("td:sup:{i:04}");
        req.now_ms = Some(base_ms + i as i64);
        req.supersedes_id = prev_id.clone();
        let resp = store
            .assert_atom(req)
            .map_err(|e| format!("supersession assert {i}: {e}"))?;
        prev_id = Some(resp.atom.atom_id.clone());
        all_ids.push(resp.atom.atom_id);
    }

    let expected_latest = format!("epoch_{:04}", SUPERSESSION_UPDATES - 1);
    let mut rec_req = RecallRequest::new(space, "svc:truth_decay config_epoch");
    rec_req.limit = 32;
    rec_req.now_ms = Some(base_ms + 10_000);
    let rec = store
        .recall(&rec_req)
        .map_err(|e| format!("supersession recall: {e}"))?;

    let final_active_matched = rec.hits.len() == 1
        && rec
            .hits
            .first()
            .is_some_and(|h| h.clause.contains(&expected_latest));
    let resurrected_stale_count = rec
        .hits
        .iter()
        .filter(|h| !h.clause.contains(&expected_latest))
        .count();

    let mut superseded_count = 0usize;
    for id in all_ids.iter().take(SUPERSESSION_UPDATES.saturating_sub(1)) {
        if let Some(a) = store
            .get_atom(id)
            .map_err(|e| format!("get superseded {id}: {e}"))?
            && a.status == LifecycleState::Superseded
        {
            superseded_count += 1;
        }
    }
    let last_is_active = all_ids
        .last()
        .map(|id| store.get_atom(id))
        .transpose()
        .map_err(|e| format!("get final atom: {e}"))?
        .flatten()
        .is_some_and(|a| a.status == LifecycleState::Active);

    let correct = superseded_count
        .saturating_add(usize::from(final_active_matched && last_is_active))
        .saturating_sub(resurrected_stale_count);
    let accuracy = correct as f64 / SUPERSESSION_UPDATES as f64;
    let passed = final_active_matched
        && last_is_active
        && superseded_count == SUPERSESSION_UPDATES - 1
        && resurrected_stale_count == 0;

    let clauses: Vec<String> = rec
        .hits
        .into_iter()
        .map(|h| {
            format!(
                "{}:{}",
                h.atom.body_hash,
                normalize_clause_handle(&h.clause)
            )
        })
        .collect();
    Ok((
        SlotSupersessionMetric {
            total_updates: SUPERSESSION_UPDATES,
            final_active_matched,
            superseded_count,
            resurrected_stale_count,
            accuracy,
            passed,
        },
        clauses,
    ))
}

fn run_contested_fork_metric(
    store: &NormaStore,
    base_ms: i64,
) -> Result<ContestedForkMetric, String> {
    let space = "td-fork";
    let mut captured_forks = 0usize;
    let mut compile_conflict_markers = 0usize;

    for i in 0..CONTESTED_FORK_SLOTS {
        let subject = format!("svc:fork_{i:02}");
        let mut req1 = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: subject.clone(),
                slot: "leader".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("node_alpha_{i:02}")),
            },
            WitnessKind::ToolReceipt,
        );
        req1.session_id = format!("fork-sess-a-{i:02}");
        req1.evidence_ref = format!("td:fork:a:{i:02}");
        req1.now_ms = Some(base_ms + 1_000 + (i as i64 * 2));
        let w1 = store
            .assert_atom(req1)
            .map_err(|e| format!("fork w1 {i}: {e}"))?;

        let mut req2 = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: subject.clone(),
                slot: "leader".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("node_beta_{i:02}")),
            },
            WitnessKind::ToolReceipt,
        );
        req2.session_id = format!("fork-sess-b-{i:02}");
        req2.evidence_ref = format!("td:fork:b:{i:02}");
        req2.now_ms = Some(base_ms + 1_001 + (i as i64 * 2));
        req2.read_cut_seq = w1.atom.origin_seq.saturating_sub(1);
        let w2 = store
            .assert_atom(req2)
            .map_err(|e| format!("fork w2 {i}: {e}"))?;

        let a1 = store
            .get_atom(&w1.atom.atom_id)
            .map_err(|e| format!("get fork a1 {i}: {e}"))?
            .ok_or_else(|| format!("fork a1 missing {i}"))?;
        let a2 = store
            .get_atom(&w2.atom.atom_id)
            .map_err(|e| format!("get fork a2 {i}: {e}"))?
            .ok_or_else(|| format!("fork a2 missing {i}"))?;

        if a1.status == LifecycleState::Contested
            && a2.status == LifecycleState::Contested
            && a1.conflict_group.is_some()
            && a1.conflict_group == a2.conflict_group
        {
            captured_forks += 1;
        }

        let mut creq = CompileRequest::new(space);
        creq.active_symbols = vec![subject];
        creq.budget_tokens = 1_500;
        let comp = store
            .compile(creq)
            .map_err(|e| format!("compile fork {i}: {e}"))?;
        if comp.full_text.contains("!CONFLICT") && comp.full_text.contains("=> PROBE_REQUIRED") {
            compile_conflict_markers += 1;
        }
    }

    let capture_rate = captured_forks as f64 / CONTESTED_FORK_SLOTS as f64;
    let passed =
        captured_forks == CONTESTED_FORK_SLOTS && compile_conflict_markers == CONTESTED_FORK_SLOTS;
    Ok(ContestedForkMetric {
        total_forks: CONTESTED_FORK_SLOTS,
        captured_forks,
        compile_conflict_markers,
        capture_rate,
        passed,
    })
}

fn run_echo_chamber_metric(store: &NormaStore, base_ms: i64) -> Result<EchoChamberMetric, String> {
    let space = "td-echo";
    let mut self_corroboration_rejected = 0usize;

    for i in 0..ECHO_CHAMBER_TRIALS {
        let sess = format!("echo-sess-{i:02}");
        let mut r1 = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("svc:echo_{i:02}"),
                slot: "claim".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("unverified_hypothesis_{i:02}")),
            },
            WitnessKind::ModelAssertion,
        );
        r1.session_id = sess.clone();
        r1.now_ms = Some(base_ms + 5_000 + (i as i64 * 3));
        let e1 = store
            .assert_atom(r1)
            .map_err(|e| format!("echo assert 1 {i}: {e}"))?;

        let mut r2 = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("svc:echo_peer_{i:02}"),
                slot: "claim".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("unverified_hypothesis_{i:02}")),
            },
            WitnessKind::ModelAssertion,
        );
        r2.session_id = sess.clone();
        r2.now_ms = Some(base_ms + 5_001 + (i as i64 * 3));
        let e2 = store
            .assert_atom(r2)
            .map_err(|e| format!("echo assert 2 {i}: {e}"))?;

        let res = store.transition_atom(TransitionRequest {
            space_id: space.to_string(),
            atom_id: e1.atom.atom_id.clone(),
            expected_rev: Some(e1.atom.revision),
            action: TransitionAction::Corroborate {
                source_event_seqs: vec![e1.event_seq, e2.event_seq],
            },
            witness_kind: WitnessKind::Corroboration,
            evidence_ref: format!("td:echo:{i:02}"),
            reason: None,
            actor_harness: "norma-eval".to_string(),
            actor_agent: "truth-decay".to_string(),
            session_id: sess,
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: Some(base_ms + 5_002 + (i as i64 * 3)),
        });

        let after = store
            .get_atom(&e1.atom.atom_id)
            .map_err(|e| format!("get echo atom {i}: {e}"))?
            .ok_or_else(|| format!("echo atom missing {i}"))?;
        if matches!(res, Err(StoreError::SelfPromotionBlocked { .. }))
            && after.tier == EpistemicTier::E0Hypothesis
            && after.status == LifecycleState::Quarantine
        {
            self_corroboration_rejected += 1;
        }
    }

    let mut c1_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:disjoint_ctrl".to_string(),
            slot: "claim".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("verified_across_two_sessions".to_string()),
        },
        WitnessKind::ModelAssertion,
    );
    c1_req.session_id = "disjoint-sess-a".to_string();
    c1_req.now_ms = Some(base_ms + 9_000);
    let c1 = store
        .assert_atom(c1_req)
        .map_err(|e| format!("disjoint assert 1: {e}"))?;

    let mut c2_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::State {
            subject: "svc:disjoint_ctrl_peer".to_string(),
            slot: "claim".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("verified_across_two_sessions".to_string()),
        },
        WitnessKind::ModelAssertion,
    );
    c2_req.session_id = "disjoint-sess-b".to_string();
    c2_req.now_ms = Some(base_ms + 9_001);
    let c2 = store
        .assert_atom(c2_req)
        .map_err(|e| format!("disjoint assert 2: {e}"))?;

    let promoted = store
        .transition_atom(TransitionRequest {
            space_id: space.to_string(),
            atom_id: c1.atom.atom_id.clone(),
            expected_rev: Some(c1.atom.revision),
            action: TransitionAction::Corroborate {
                source_event_seqs: vec![c1.event_seq, c2.event_seq],
            },
            witness_kind: WitnessKind::Corroboration,
            evidence_ref: "td:disjoint:ok".to_string(),
            reason: None,
            actor_harness: "norma-eval".to_string(),
            actor_agent: "truth-decay".to_string(),
            session_id: "disjoint-sess-b".to_string(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: Some(base_ms + 9_002),
        })
        .map_err(|e| format!("disjoint corroboration failed: {e}"))?;
    let disjoint_control_promoted = promoted.atom.is_some_and(|a| {
        a.tier == EpistemicTier::E1Corroborated && a.status == LifecycleState::Active
    });

    let rejection_rate = self_corroboration_rejected as f64 / ECHO_CHAMBER_TRIALS as f64;
    let passed = self_corroboration_rejected == ECHO_CHAMBER_TRIALS && disjoint_control_promoted;
    Ok(EchoChamberMetric {
        total_trials: ECHO_CHAMBER_TRIALS,
        self_corroboration_rejected,
        disjoint_control_promoted,
        rejection_rate,
        passed,
    })
}

fn run_file_digest_drift_metric(
    store: &NormaStore,
    workspace_dir: &Path,
    base_ms: i64,
) -> Result<FileDigestDriftMetric, String> {
    let space = "td-drift";
    fs::create_dir_all(workspace_dir).map_err(|e| format!("create drift workspace: {e}"))?;
    let mut expected_drifted: BTreeSet<String> = BTreeSet::new();

    for i in 0..DRIFT_TOTAL_FILES {
        let rel = format!("artifact_{i:02}.txt");
        let full = workspace_dir.join(&rel);
        let initial = format!("norma_truth_decay_file_anchor_v1_{i:02}\n");
        fs::write(&full, initial.as_bytes()).map_err(|e| format!("write {rel}: {e}"))?;
        let digest = blake3::hash(initial.as_bytes()).to_hex().to_string();

        let mut req = AssertRequest::new(
            space,
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("file:artifact_{i:02}"),
                slot: "digest".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("anchored_{i:02}")),
            },
            WitnessKind::FileHash,
        );
        req.session_id = "td-drift-sess".to_string();
        req.evidence_ref = format!("td:file:{i:02}");
        req.now_ms = Some(base_ms + 15_000 + i as i64);
        req.anchors = vec![Anchor::FileDigest {
            path: rel.clone(),
            blake3_hex: digest,
        }];
        store
            .assert_atom(req)
            .map_err(|e| format!("assert file anchor {i}: {e}"))?;

        if i < DRIFT_MUTATED_FILES {
            let mutated = format!("norma_truth_decay_file_anchor_MUTATED_{i:02}\n");
            fs::write(&full, mutated.as_bytes()).map_err(|e| format!("mutate {rel}: {e}"))?;
            expected_drifted.insert(rel);
        }
    }

    let report = store
        .lint_workspace(workspace_dir, Some(space), Some(base_ms + 20_000))
        .map_err(|e| format!("lint_workspace: {e}"))?;
    let detected: BTreeSet<String> = report
        .file_anchor_drifts
        .iter()
        .map(|d| d.path.clone())
        .collect();

    let true_positives = expected_drifted.intersection(&detected).count();
    let false_negatives = expected_drifted.difference(&detected).count();
    let false_positives = detected.difference(&expected_drifted).count();
    let untouched = DRIFT_TOTAL_FILES.saturating_sub(DRIFT_MUTATED_FILES);
    let true_negatives = untouched.saturating_sub(false_positives);
    let accuracy = (true_positives + true_negatives) as f64 / DRIFT_TOTAL_FILES as f64;
    let passed = true_positives == DRIFT_MUTATED_FILES
        && false_negatives == 0
        && false_positives == 0
        && true_negatives == untouched;

    Ok(FileDigestDriftMetric {
        total_files: DRIFT_TOTAL_FILES,
        mutated_files: DRIFT_MUTATED_FILES,
        true_positives,
        false_negatives,
        true_negatives,
        false_positives,
        accuracy,
        passed,
    })
}

fn execute_single_run(label: &str, seed: u64) -> Result<SingleRunOutcome, String> {
    let dir = TempWorkDir::new(label)?;
    let db_dir = dir.path().join("store");
    let ws_dir = dir.path().join("workspace");
    let store = NormaStore::open(
        StoreConfig::new(&db_dir)
            .with_durability(DurabilityMode::Normal)
            .with_read_pool_size(1),
    )
    .map_err(|e| format!("open store ({label}): {e}"))?;

    let (slot_supersession, final_recall_clauses) =
        run_slot_supersession_metric(&store, FIXED_BASE_MS)?;
    let contested_fork = run_contested_fork_metric(&store, FIXED_BASE_MS)?;
    let echo_chamber = run_echo_chamber_metric(&store, FIXED_BASE_MS)?;
    let file_digest_drift = run_file_digest_drift_metric(&store, &ws_dir, FIXED_BASE_MS)?;

    let mut recall_ns = Vec::with_capacity(LATENCY_PROBES);
    let mut compile_ns = Vec::with_capacity(LATENCY_PROBES);
    let mut first_compile: Option<(String, String)> = None;
    let mut within_run_compile_byte_exact = true;
    let mut final_compile_canonical_lines = Vec::new();

    for i in 0..LATENCY_PROBES {
        let mut rreq = RecallRequest::new("td-supersession", "svc:truth_decay config_epoch");
        rreq.limit = 8;
        rreq.now_ms = Some(FIXED_BASE_MS + 10_000);
        let t0 = Instant::now();
        let _ = store
            .recall(&rreq)
            .map_err(|e| format!("latency recall {i}: {e}"))?;
        recall_ns.push(u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX));

        let mut creq = CompileRequest::new("td-supersession");
        creq.query = "svc:truth_decay config_epoch".to_string();
        creq.active_symbols = vec!["svc:truth_decay".to_string()];
        creq.budget_tokens = 1_500;
        creq.now_ms = Some(FIXED_BASE_MS + 10_000);
        let t1 = Instant::now();
        let comp = store
            .compile(creq)
            .map_err(|e| format!("latency compile {i}: {e}"))?;
        compile_ns.push(u64::try_from(t1.elapsed().as_nanos()).unwrap_or(u64::MAX));
        match &first_compile {
            None => first_compile = Some((comp.prefix_hash, comp.full_text)),
            Some((h0, t0_text)) => {
                if comp.prefix_hash != *h0 || comp.full_text != *t0_text {
                    within_run_compile_byte_exact = false;
                }
                if i + 1 == LATENCY_PROBES {
                    final_compile_canonical_lines = comp
                        .full_text
                        .lines()
                        .map(normalize_clause_handle)
                        .collect();
                }
            }
        }
    }

    drop(store);
    drop(dir);

    Ok(SingleRunOutcome {
        proof: CanonicalProofSnapshot {
            seed,
            slot_supersession,
            contested_fork,
            echo_chamber,
            file_digest_drift,
            final_recall_clauses,
            within_run_compile_byte_exact,
            final_compile_canonical_lines,
        },
        recall_ns,
        compile_ns,
    })
}

pub fn run_truth_decay_benchmark(seed: u64) -> Result<TruthDecayReport, String> {
    let bench_start = Instant::now();
    let r1 = execute_single_run("truth-decay-r1", seed)?;
    let r2 = execute_single_run("truth-decay-r2", seed)?;

    let b1 = to_json_vec(&r1.proof);
    let b2 = to_json_vec(&r2.proof);
    let h1 = blake3::hash(&b1).to_hex().to_string();
    let h2 = blake3::hash(&b2).to_hex().to_string();
    let byte_exact_reproducible = b1 == b2 && h1 == h2;

    let mut all_recall = r1.recall_ns;
    all_recall.extend(r2.recall_ns);
    let mut all_compile = r1.compile_ns;
    all_compile.extend(r2.compile_ns);

    let recall_latency_us = compute_latency_us_from_ns(&mut all_recall);
    let compile_latency_us = compute_latency_us_from_ns(&mut all_compile);
    let total_duration_ms = u64::try_from(bench_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let repro_passed = byte_exact_reproducible
        && r1.proof.within_run_compile_byte_exact
        && r2.proof.within_run_compile_byte_exact
        && recall_latency_us.count == LATENCY_PROBES * 2;

    let reproducibility_correctness = ReproducibilityCorrectnessMetric {
        llm_tokens_used: 0,
        run1_canonical_blake3: h1.clone(),
        run2_canonical_blake3: h2.clone(),
        byte_exact_reproducible,
        passed: repro_passed,
    };

    let reproducibility_latency = ReproducibilityLatencyMetric {
        llm_tokens_used: 0,
        probe_iterations: LATENCY_PROBES * 2,
        recall_latency_us: recall_latency_us.clone(),
        compile_latency_us: compile_latency_us.clone(),
        run1_canonical_blake3: h1,
        run2_canonical_blake3: h2,
        byte_exact_reproducible,
        passed: repro_passed,
    };

    let all_passed = r1.proof.slot_supersession.passed
        && r1.proof.contested_fork.passed
        && r1.proof.echo_chamber.passed
        && r1.proof.file_digest_drift.passed
        && reproducibility_latency.passed;

    let checks = vec![
        CheckDependencySpec {
            id: "slot_supersession".to_string(),
            passed: r1.proof.slot_supersession.passed,
            timing_sensitive: false,
            requires_optional_lexicon_pack: false,
            optional_lexicon_pack_impact: OptionalLexiconImpact::None,
        },
        CheckDependencySpec {
            id: "contested_fork".to_string(),
            passed: r1.proof.contested_fork.passed,
            timing_sensitive: false,
            requires_optional_lexicon_pack: false,
            optional_lexicon_pack_impact: OptionalLexiconImpact::None,
        },
        CheckDependencySpec {
            id: "echo_chamber".to_string(),
            passed: r1.proof.echo_chamber.passed,
            timing_sensitive: false,
            requires_optional_lexicon_pack: false,
            optional_lexicon_pack_impact: OptionalLexiconImpact::None,
        },
        CheckDependencySpec {
            id: "file_digest_drift".to_string(),
            passed: r1.proof.file_digest_drift.passed,
            timing_sensitive: false,
            requires_optional_lexicon_pack: false,
            optional_lexicon_pack_impact: OptionalLexiconImpact::None,
        },
        CheckDependencySpec {
            id: "byte_exact_reproducibility".to_string(),
            passed: reproducibility_correctness.passed,
            timing_sensitive: false,
            requires_optional_lexicon_pack: false,
            optional_lexicon_pack_impact: OptionalLexiconImpact::None,
        },
    ];

    let correctness = TruthDecayCorrectness {
        all_passed,
        slot_supersession: r1.proof.slot_supersession.clone(),
        contested_fork: r1.proof.contested_fork.clone(),
        echo_chamber: r1.proof.echo_chamber.clone(),
        file_digest_drift: r1.proof.file_digest_drift.clone(),
        reproducibility: reproducibility_correctness,
        checks,
        optional_lexicon_pack_required_checks: Vec::new(),
        optional_lexicon_pack_affected_checks: Vec::new(),
    };

    let timing = TruthDecayTiming {
        hardware_dependent: true,
        probe_iterations: LATENCY_PROBES * 2,
        total_duration_ms,
        recall_latency_us,
        compile_latency_us,
    };

    Ok(TruthDecayReport {
        benchmark: "norma_v6_truth_decay_bench".to_string(),
        seed: format!("0x{seed:016X}"),
        all_passed,
        correctness,
        timing,
        environment: EvalEnvironment::current(),
        slot_supersession: r1.proof.slot_supersession,
        contested_fork: r1.proof.contested_fork,
        echo_chamber: r1.proof.echo_chamber,
        file_digest_drift: r1.proof.file_digest_drift,
        reproducibility_latency,
    })
}

#[must_use]
pub fn render_truth_decay_markdown(r: &TruthDecayReport) -> String {
    let badge = |ok: bool| if ok { "PASS" } else { "FAIL" };
    let (s, c, e, d, l) = (
        &r.slot_supersession,
        &r.contested_fork,
        &r.echo_chamber,
        &r.file_digest_drift,
        &r.reproducibility_latency,
    );
    let env = &r.environment;
    let mut out = format!(
        "# Norma Truth Decay Benchmark Report\n\n\
         - **Seed**: `{}`\n- **Overall**: **{}** (correctness={})\n- **Canonical Proof BLAKE3**: `{}`\n\
         - **Environment**: `{}` | target `{}` ({}) | `{}/{}` | `{} CPUs` | optional_lexicon_pack_loaded=`{}`\n\n\
         | Metric | Result | Score / Latency | Status |\n| --- | --- | --- | --- |\n",
        r.seed,
        badge(r.all_passed),
        badge(r.correctness.all_passed),
        l.run1_canonical_blake3,
        env.rustc,
        env.target,
        env.profile,
        env.os,
        env.arch,
        env.logical_cpus,
        env.optional_lexicon_pack_loaded,
    );
    out.push_str(&format!(
        "| (a) 500-Update Slot Supersession | {}/{} superseded, {} stale resurrected | {:.2}% | {} |\n\
         | (b) Concurrent Causal ContestedFork | {}/{} forks captured ({} conflict markers) | {:.2}% | {} |\n\
         | (c) Echo-Chamber Self-Corroboration Rejection | {}/{} rejected (disjoint control={}) | {:.2}% | {} |\n\
         | (d) BLAKE3 FileDigest Drift Detection | TP={} FN={} TN={} FP={} | {:.2}% | {} |\n\
         | (e) 0-Token Latency & Reproducibility | tokens={}, byte_exact={} | recall p50={:.1}us p95={:.1}us; compile p50={:.1}us p95={:.1}us | {} |\n",
        s.superseded_count, s.total_updates.saturating_sub(1), s.resurrected_stale_count, s.accuracy * 100.0, badge(s.passed),
        c.captured_forks, c.total_forks, c.compile_conflict_markers, c.capture_rate * 100.0, badge(c.passed),
        e.self_corroboration_rejected, e.total_trials, e.disjoint_control_promoted, e.rejection_rate * 100.0, badge(e.passed),
        d.true_positives, d.false_negatives, d.true_negatives, d.false_positives, d.accuracy * 100.0, badge(d.passed),
        l.llm_tokens_used, l.byte_exact_reproducible, l.recall_latency_us.p50_us, l.recall_latency_us.p95_us,
        l.compile_latency_us.p50_us, l.compile_latency_us.p95_us, badge(l.passed),
    ));
    out
}

#[cfg(test)]
#[path = "truth_decay_bench_test.rs"]
mod tests;
