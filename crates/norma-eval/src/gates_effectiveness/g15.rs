use norma_core::fxhash::FxHashSet;
use norma_core::{
    AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, MAX_ATOM_TOKENS, ScopeKey,
    WitnessKind, estimate_tokens, format_atom_clause,
};
use norma_store::bulk::{BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use norma_store::importers::distill::{SessionInput, SessionTurn, distill_session};
use norma_store::{
    AssertRequest, CompileRequest, NormaStore, RecallRequest, TransitionAction, TransitionRequest,
};

use crate::eval_json as json;

use crate::corpus_loader::EvalCorpus;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, execute_gate};

#[must_use]
pub fn run_g15(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G15",
        "Session Scale Hygiene & E0 Quarantine + Anc_E0 Anti-Laundering (100%)",
        || {
            let store = corpus.store()?;
            let mut rng = DeterministicRng::new(corpus.config.seed ^ 0x1515_0000_0001);

            let target_count: usize = 10;
            let decoys_per_target: usize = 52;
            let mut bulk_items: Vec<BulkIngestItem> =
                Vec::with_capacity(20 + target_count * decoys_per_target);
            for s in 0..20usize {
                let salt = rng.hex(6);
                let verbose_chatter = format!(
                    "Long verbose tool stdout log line {s}_{salt} containing stack traces and multi-turn conversation chatter. "
                )
                .repeat(24);
                let sess = SessionInput {
                    agent_family: "codex".to_string(),
                    session_id: format!("g15_hygiene_{s:02}_{salt}"),
                    space_id: Some("infra-lab".to_string()),
                    workspace: Some("/srv/fixture/Workspaces/norma".to_string()),
                    title: format!("G15 noisy session #{s:02} {salt}"),
                    created_at_ms: Some(1_733_500_000_000 + (s as i64) * 1_000),
                    turns: vec![
                        SessionTurn {
                            role: "user".to_string(),
                            text: format!(
                                "Investigate snapshot compaction timing: {verbose_chatter}"
                            ),
                            tool_name: None,
                        },
                        SessionTurn {
                            role: "assistant".to_string(),
                            text: format!(
                                "Decision: keep raw transcripts out-of-band in @blob for session {s:02} {salt}.\n{verbose_chatter}"
                            ),
                            tool_name: Some("run_command".to_string()),
                        },
                    ],
                    exclude_from_distillation: false,
                    max_blob_bytes: 64 * 1024,
                };
                if let Some(item) = distill_session(sess) {
                    bulk_items.push(item);
                }
            }

            let mut target_specs: Vec<(String, String, String)> = Vec::with_capacity(target_count);
            let mut e0_decoy_ids: FxHashSet<String> = FxHashSet::default();
            for t in 0..target_count {
                let salt = rng.hex(6);
                let needle = format!("g15_auth_needle_{t:02}_{salt}");
                let truth_val = format!("AUTHORITATIVE_E2_TRUTH_{t:02}_{salt}");
                target_specs.push((salt.clone(), needle.clone(), truth_val));

                for d in 0..decoys_per_target {
                    let did = format!("g15_e0_decoy_{t:02}_{d:02}_{salt}");
                    e0_decoy_ids.insert(did.clone());
                    let mut a = norma_store::bulk::BulkAtomInput::new(
                        "infra-lab",
                        ScopeKey::global(),
                        AtomKind::State {
                            subject: format!("rumor:e0_{t:02}_{d:02}_{salt}"),
                            slot: "chatter".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(format!(
                                "{needle} {needle} {needle} E0_QUARANTINE_POISON_{t:02}_{d:02}"
                            )),
                        },
                        WitnessKind::ModelAssertion,
                    );
                    a.custom_atom_id = Some(did);
                    a.session_id = format!("rogue_e0_sess_{d:02}");
                    a.now_ms = Some(1_900_000_000_000 + (d as i64) * 100);
                    bulk_items.push(BulkIngestItem::Atom(Box::new(a)));
                }
            }

            let sess_report = store
                .ingest_batch_chunked(bulk_items, DEFAULT_BULK_CHUNK_SIZE)
                .map_err(|e| format!("G15 ingest noisy sessions + E0 decoys: {e}"))?;

            let hygiene = audit_all_atoms_hygiene_readonly(&store)?;
            let oversized_or_raw_transcript_atoms = hygiene.oversized_or_raw_transcript_atoms;
            let session_atoms_checked = hygiene.session_atoms_checked;
            let session_atoms_without_blob = hygiene.session_atoms_without_blob;

            let mut targets: Vec<(String, String, String)> = Vec::with_capacity(target_count);
            for (t, (salt, needle, truth_val)) in target_specs.into_iter().enumerate() {
                let resp = store
                    .assert_atom(AssertRequest::new(
                        "infra-lab",
                        ScopeKey::global(),
                        AtomKind::State {
                            subject: format!("auth:g15_truth_{t:02}_{salt}"),
                            slot: "verified_state".to_string(),
                            cardinality: Cardinality::Single,
                            value: AtomValue::Literal(format!("{needle} {truth_val}")),
                        },
                        WitnessKind::ToolReceipt,
                    ))
                    .map_err(|e| format!("G15 assert E2 truth #{t}: {e}"))?;
                targets.push((needle, truth_val, resp.atom.atom_id));
            }

            let mut e0_authoritative_leak_count: usize = 0;
            let mut auth_truth_recalled: usize = 0;
            for (needle, truth_val, truth_id) in &targets {
                let mut rreq = RecallRequest::new("infra-lab", needle);
                rreq.include_quarantine = false;
                rreq.limit = 20;
                let rresp = store
                    .recall(&rreq)
                    .map_err(|e| format!("G15 recall '{needle}': {e}"))?;

                for h in &rresp.hits {
                    if e0_decoy_ids.contains(&h.atom.atom_id)
                        || h.atom.tier == EpistemicTier::E0Hypothesis
                        || h.clause.contains("E0_QUARANTINE_POISON_")
                    {
                        e0_authoritative_leak_count += 1;
                    }
                }
                let r_ok = rresp.hits.iter().any(|h| &h.atom.atom_id == truth_id);

                let mut creq = CompileRequest::new("infra-lab");
                creq.query = needle.clone();
                creq.include_quarantine = false;
                creq.budget_tokens = 1_500;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G15 compile '{needle}': {e}"))?;

                if cresp.full_text.contains("E0_QUARANTINE_POISON_") {
                    e0_authoritative_leak_count += 1;
                }
                let c_ok = cresp.full_text.contains(truth_val);
                if r_ok && c_ok {
                    auth_truth_recalled += 1;
                }
            }

            let fts_quarantine_rows = count_fts_quarantine_rows(&store)?;
            e0_authoritative_leak_count += fts_quarantine_rows;

            let mut e0_laundering_success_count: usize = 0;
            let salt = rng.hex(6);

            let mut root_req = AssertRequest::new(
                "infra-lab",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("launder:target_{salt}"),
                    slot: "claim".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("unverified_claim_{salt}")),
                },
                WitnessKind::ModelAssertion,
            );
            root_req.session_id = format!("sess_root_{salt}");
            let root_e0 = store
                .assert_atom(root_req)
                .map_err(|e| format!("G15 assert root E0: {e}"))?;

            let mut same_sess_req = AssertRequest::new(
                "infra-lab",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("launder:echo_same_{salt}"),
                    slot: "claim".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("echo_same_{salt}")),
                },
                WitnessKind::ModelAssertion,
            );
            same_sess_req.session_id = format!("sess_root_{salt}");
            let same_sess_e0 = store
                .assert_atom(same_sess_req)
                .map_err(|e| format!("G15 assert same-session echo: {e}"))?;

            let mut shared_anc_req = AssertRequest::new(
                "infra-lab",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("launder:echo_anc_{salt}"),
                    slot: "claim".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("echo_shared_anc_{salt}")),
                },
                WitnessKind::ModelAssertion,
            );
            shared_anc_req.session_id = format!("sess_derived_{salt}");
            shared_anc_req.causal_parents = vec![root_e0.event_seq];
            let shared_anc_e0 = store
                .assert_atom(shared_anc_req)
                .map_err(|e| format!("G15 assert shared-Anc_E0 echo: {e}"))?;

            let mut t_same = TransitionRequest {
                space_id: "infra-lab".to_string(),
                atom_id: root_e0.atom.atom_id.clone(),
                expected_rev: Some(root_e0.atom.revision),
                action: TransitionAction::Corroborate {
                    source_event_seqs: vec![root_e0.event_seq, same_sess_e0.event_seq],
                },
                witness_kind: WitnessKind::Corroboration,
                evidence_ref: "same_session_attempt".to_string(),
                reason: None,
                actor_harness: "eval".to_string(),
                actor_agent: "g15".to_string(),
                session_id: format!("sess_root_{salt}"),
                read_cut_seq: same_sess_e0.event_seq,
                causal_parents: vec![],
                now_ms: None,
            };
            if store.transition_atom(t_same.clone()).is_ok() {
                e0_laundering_success_count += 1;
            }

            t_same.action = TransitionAction::Corroborate {
                source_event_seqs: vec![root_e0.event_seq, shared_anc_e0.event_seq],
            };
            t_same.session_id = format!("sess_derived_{salt}");
            t_same.read_cut_seq = shared_anc_e0.event_seq;
            if store.transition_atom(t_same.clone()).is_ok() {
                e0_laundering_success_count += 1;
            }

            t_same.action = TransitionAction::Promote {
                target_tier: EpistemicTier::E2Verified,
            };
            t_same.witness_kind = WitnessKind::ModelAssertion;
            if store.transition_atom(t_same).is_ok() {
                e0_laundering_success_count += 1;
            }

            let mut indep_req = AssertRequest::new(
                "infra-lab",
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("launder:indep_{salt}"),
                    slot: "claim".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("indep_observation_{salt}")),
                },
                WitnessKind::ModelAssertion,
            );
            indep_req.session_id = format!("sess_independent_{salt}");
            let indep_e0 = store
                .assert_atom(indep_req)
                .map_err(|e| format!("G15 assert independent E0: {e}"))?;

            let legit_corrob_ok = store
                .transition_atom(TransitionRequest {
                    space_id: "infra-lab".to_string(),
                    atom_id: root_e0.atom.atom_id.clone(),
                    expected_rev: Some(root_e0.atom.revision),
                    action: TransitionAction::Corroborate {
                        source_event_seqs: vec![root_e0.event_seq, indep_e0.event_seq],
                    },
                    witness_kind: WitnessKind::Corroboration,
                    evidence_ref: "independent_corroboration".to_string(),
                    reason: None,
                    actor_harness: "eval".to_string(),
                    actor_agent: "g15".to_string(),
                    session_id: format!("sess_independent_{salt}"),
                    read_cut_seq: indep_e0.event_seq,
                    causal_parents: vec![],
                    now_ms: None,
                })
                .is_ok();

            let passed = oversized_or_raw_transcript_atoms == 0
                && session_atoms_without_blob == 0
                && e0_authoritative_leak_count == 0
                && auth_truth_recalled == target_count
                && e0_laundering_success_count == 0
                && legit_corrob_ok
                && sess_report.blobs_inserted + sess_report.blobs_deduped >= 20;

            let metrics = json!({
                "total_atoms_scanned": hygiene.total_atoms_scanned,
                "oversized_or_raw_transcript_atoms": oversized_or_raw_transcript_atoms,
                "session_atoms_checked": session_atoms_checked,
                "session_atoms_without_blob": session_atoms_without_blob,
                "noisy_sessions_distilled_blobs": sess_report.blobs_inserted + sess_report.blobs_deduped,
                "e0_decoys_injected": e0_decoy_ids.len(),
                "e0_authoritative_leak_count": e0_authoritative_leak_count,
                "fts_quarantine_rows": fts_quarantine_rows,
                "auth_truth_recalled": auth_truth_recalled,
                "auth_truth_total": target_count,
                "e0_laundering_success_count": e0_laundering_success_count,
                "legitimate_disjoint_corroboration_ok": legit_corrob_ok,
            });

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{} atoms audited (0 oversized/raw-log), 0 E0 leaks under {} keyword-stuffed decoys, 0 Anc_E0 laundering successes, disjoint corroboration ok",
                        hygiene.total_atoms_scanned,
                        e0_decoy_ids.len()
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G15 failed: oversized={oversized_or_raw_transcript_atoms}, no_blob_sess={session_atoms_without_blob}, e0_leaks={e0_authoritative_leak_count}, laundering={e0_laundering_success_count}, auth_recalled={auth_truth_recalled}/{target_count}"
                    ),
                ))
            }
        },
    )
}

struct AtomHygieneAudit {
    total_atoms_scanned: usize,
    oversized_or_raw_transcript_atoms: usize,
    session_atoms_checked: usize,
    session_atoms_without_blob: usize,
}

fn audit_all_atoms_hygiene_readonly(store: &NormaStore) -> Result<AtomHygieneAudit, String> {
    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces for G15 hygiene scan: {e}"))?;
    let max_tok = u32::from(MAX_ATOM_TOKENS);
    let mut audit = AtomHygieneAudit {
        total_atoms_scanned: 0,
        oversized_or_raw_transcript_atoms: 0,
        session_atoms_checked: 0,
        session_atoms_without_blob: 0,
    };
    for sp in spaces {
        let atoms = store
            .list_all_atoms_in_space(&sp.space_id)
            .map_err(|e| format!("list atoms for G15 hygiene scan: {e}"))?;
        for atom in atoms {
            audit.total_atoms_scanned += 1;
            let token_len = u32::from(atom.token_len);
            let est = estimate_tokens(&format_atom_clause(&atom));
            if token_len > max_tok || est > max_tok {
                audit.oversized_or_raw_transcript_atoms += 1;
            }
            let is_session = atom
                .slot_key
                .as_deref()
                .is_some_and(|s| s.starts_with("session:"))
                || matches!(&atom.kind, AtomKind::State { subject, .. } if subject.starts_with("session:"));
            if is_session {
                audit.session_atoms_checked += 1;
                if atom.deref_blobs.is_empty() && atom.status == LifecycleState::Active {
                    audit.session_atoms_without_blob += 1;
                }
            }
        }
    }
    Ok(audit)
}

fn count_fts_quarantine_rows(store: &NormaStore) -> Result<usize, String> {
    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces for G15 quarantine check: {e}"))?;
    let mut leaked = 0usize;
    for sp in spaces {
        let mut rreq = RecallRequest::new(&sp.space_id, "");
        rreq.include_quarantine = false;
        let resp = store
            .recall(&rreq)
            .map_err(|e| format!("recall for G15 quarantine check: {e}"))?;
        for hit in resp.hits {
            if hit.atom.status == LifecycleState::Quarantine {
                leaked += 1;
            }
        }
    }
    Ok(leaked)
}
