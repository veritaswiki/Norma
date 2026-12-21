use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, NormaStore, StatusRequest, StoreError,
    TransitionAction, TransitionRequest,
};

use crate::eval_json as json;

use crate::harness::{GateOutcome, GateResult, TempWorkDir, execute_gate};

#[must_use]
pub fn run_g03() -> GateResult {
    execute_gate(
        "G03",
        "Stale-State Non-Resurrection & Supersession DAG Acyclicity",
        || {
            let dir = TempWorkDir::new("g03")?;
            let store = NormaStore::open_dir(dir.path()).map_err(|e| format!("open store: {e}"))?;
            let space = "g03-stale";
            let scope = ScopeKey {
                workspace: Some("ops".to_string()),
                repo: Some("norma".to_string()),
                task: None,
                session: None,
            };

            let sentinel_a = "SENTINEL_OBSOLETE_ALPHA_91827";
            let sentinel_b = "SENTINEL_OBSOLETE_BETA_63541";
            let sentinel_c = "SENTINEL_CURRENT_GAMMA_50294";

            let kind_a = AtomKind::State {
                subject: "svc:deploy".to_string(),
                slot: "strategy".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(sentinel_a.to_string()),
            };
            let kind_b = AtomKind::State {
                subject: "svc:deploy".to_string(),
                slot: "strategy".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(sentinel_b.to_string()),
            };
            let kind_c = AtomKind::State {
                subject: "svc:deploy".to_string(),
                slot: "strategy".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(sentinel_c.to_string()),
            };

            let resp_a = store
                .assert_atom(AssertRequest::new(
                    space,
                    scope.clone(),
                    kind_a.clone(),
                    WitnessKind::ToolReceipt,
                ))
                .map_err(|e| format!("assert A: {e}"))?;

            let mut req_b = AssertRequest::new(
                space,
                scope.clone(),
                kind_b.clone(),
                WitnessKind::ToolReceipt,
            );
            req_b.supersedes_id = Some(resp_a.atom.atom_id.clone());
            let resp_b = store
                .assert_atom(req_b)
                .map_err(|e| format!("assert B superseding A: {e}"))?;

            let mut req_c =
                AssertRequest::new(space, scope.clone(), kind_c, WitnessKind::ToolReceipt);
            req_c.supersedes_id = Some(resp_b.atom.atom_id.clone());
            let resp_c = store
                .assert_atom(req_c)
                .map_err(|e| format!("assert C superseding B: {e}"))?;

            let short_a = resp_a.atom.short_id().to_string();
            let short_b = resp_b.atom.short_id().to_string();
            let id_a = resp_a.atom.atom_id;
            let id_b = resp_b.atom.atom_id;
            let id_c = resp_c.atom.atom_id;

            let queries = [sentinel_a, sentinel_b, sentinel_c, "svc:deploy strategy"];
            let mut saw_c_in_compile = false;
            for q in queries {
                let mut creq = CompileRequest::new(space);
                creq.target_scope = scope.clone();
                creq.query = q.to_string();
                creq.active_symbols = vec!["svc:deploy".to_string()];
                creq.budget_tokens = 1_500;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("compile query '{q}': {e}"))?;

                let leaked = cresp.full_text.contains(sentinel_a)
                    || cresp.full_text.contains(sentinel_b)
                    || cresp.full_text.contains(&short_a)
                    || cresp.full_text.contains(&short_b)
                    || cresp
                        .delta_exposed
                        .iter()
                        .any(|(id, _)| id == &id_a || id == &id_b)
                    || cresp
                        .pinned_prefix
                        .iter()
                        .any(|(id, _)| id == &id_a || id == &id_b)
                    || cresp
                        .overflow_handles
                        .iter()
                        .any(|id| id == &id_a || id == &id_b);

                if leaked {
                    return Ok(GateOutcome::fail(
                        json!({ "query": q, "full_text": cresp.full_text }),
                        format!("stale atom A or B leaked into compile output for query '{q}'"),
                    ));
                }
                if cresp.full_text.contains(sentinel_c) {
                    saw_c_in_compile = true;
                }
            }

            if !saw_c_in_compile {
                return Ok(GateOutcome::fail(
                    json!({ "active_id": id_c }),
                    "active head C was not returned by compile",
                ));
            }

            let doc_before = store.doctor().map_err(|e| format!("doctor before: {e}"))?;
            let snap_before = store
                .snapshot_stats()
                .map_err(|e| format!("snapshot before: {e}"))?;
            if !doc_before.healthy || snap_before.total_active_atoms != 1 {
                return Ok(GateOutcome::fail(
                    json!({
                        "doctor_healthy": doc_before.healthy,
                        "total_active_atoms": snap_before.total_active_atoms,
                    }),
                    "active snapshot does not exclusively hold active atom C",
                ));
            }

            let deref_stale = store
                .deref(DerefRequest {
                    space_id: Some(space.to_string()),
                    atom_ids: vec![id_a.clone(), id_b.clone()],
                    ..DerefRequest::default()
                })
                .map_err(|e| format!("deref stale: {e}"))?;
            if !deref_stale.atoms.is_empty() || deref_stale.excluded_ids.len() != 2 {
                return Ok(GateOutcome::fail(
                    json!({
                        "returned": deref_stale.atoms.len(),
                        "excluded": deref_stale.excluded_ids,
                    }),
                    "default deref failed to exclude superseded atoms A and B",
                ));
            }

            let resur_a = store.assert_atom(AssertRequest::new(
                space,
                scope.clone(),
                kind_a.clone(),
                WitnessKind::ToolReceipt,
            ));
            let resur_a_ok = matches!(
                &resur_a,
                Err(StoreError::StaleResurrectionBlocked { tombstone_id, .. })
                    if tombstone_id == &id_a
            );
            if !resur_a_ok {
                return Ok(GateOutcome::fail(
                    json!({ "result": format!("{resur_a:?}") }),
                    "re-asserting A did not return StoreError::StaleResurrectionBlocked",
                ));
            }

            let mut e0_override =
                AssertRequest::new(space, scope.clone(), kind_a, WitnessKind::ModelAssertion);
            e0_override.override_supersession = true;
            let resur_e0 = store.assert_atom(e0_override);
            if !matches!(resur_e0, Err(StoreError::StaleResurrectionBlocked { .. })) {
                return Ok(GateOutcome::fail(
                    json!({ "result": format!("{resur_e0:?}") }),
                    "E0 override_supersession unexpectedly bypassed StaleResurrectionBlocked",
                ));
            }

            let resur_b = store.assert_atom(AssertRequest::new(
                space,
                scope,
                kind_b,
                WitnessKind::ToolReceipt,
            ));
            if !matches!(resur_b, Err(StoreError::StaleResurrectionBlocked { .. })) {
                return Ok(GateOutcome::fail(
                    json!({ "result": format!("{resur_b:?}") }),
                    "re-asserting B did not return StoreError::StaleResurrectionBlocked",
                ));
            }

            let status_before = store
                .status(StatusRequest {
                    space_id: Some(space.to_string()),
                    ..StatusRequest::default()
                })
                .map_err(|e| format!("status before cycle: {e}"))?;
            let atom_c_before = store
                .get_atom(&id_c)
                .map_err(|e| format!("get C before: {e}"))?
                .ok_or_else(|| "atom C missing".to_string())?;
            let parity_before = store
                .rebuild_projection_and_verify()
                .map_err(|e| format!("parity before cycle: {e}"))?;

            let cycle_ca = store.transition_atom(TransitionRequest {
                space_id: space.to_string(),
                atom_id: id_c.clone(),
                expected_rev: Some(atom_c_before.revision),
                action: TransitionAction::Supersede {
                    new_atom_id: id_a.clone(),
                },
                witness_kind: WitnessKind::ToolReceipt,
                evidence_ref: "g03:cycle_ca".to_string(),
                reason: Some("adversarial cycle test".to_string()),
                actor_harness: "eval".to_string(),
                actor_agent: "g03".to_string(),
                session_id: "g03".to_string(),
                read_cut_seq: 0,
                causal_parents: Vec::new(),
                now_ms: None,
            });
            if !matches!(cycle_ca, Err(StoreError::SupersessionCycle { .. })) {
                return Ok(GateOutcome::fail(
                    json!({ "result": format!("{cycle_ca:?}") }),
                    "cycle C -> A did not return StoreError::SupersessionCycle",
                ));
            }

            let cycle_cc = store.transition_atom(TransitionRequest {
                space_id: space.to_string(),
                atom_id: id_c.clone(),
                expected_rev: Some(atom_c_before.revision),
                action: TransitionAction::Supersede {
                    new_atom_id: id_c.clone(),
                },
                witness_kind: WitnessKind::ToolReceipt,
                evidence_ref: "g03:cycle_cc".to_string(),
                reason: None,
                actor_harness: "eval".to_string(),
                actor_agent: "g03".to_string(),
                session_id: "g03".to_string(),
                read_cut_seq: 0,
                causal_parents: Vec::new(),
                now_ms: None,
            });
            if !matches!(cycle_cc, Err(StoreError::SupersessionCycle { .. })) {
                return Ok(GateOutcome::fail(
                    json!({ "result": format!("{cycle_cc:?}") }),
                    "self-cycle C -> C did not return StoreError::SupersessionCycle",
                ));
            }

            let status_after = store
                .status(StatusRequest {
                    space_id: Some(space.to_string()),
                    ..StatusRequest::default()
                })
                .map_err(|e| format!("status after cycle: {e}"))?;
            let atom_c_after = store
                .get_atom(&id_c)
                .map_err(|e| format!("get C after: {e}"))?
                .ok_or_else(|| "atom C missing after cycle".to_string())?;
            let parity_after = store
                .rebuild_projection_and_verify()
                .map_err(|e| format!("parity after cycle: {e}"))?;
            let doc_after = store.doctor().map_err(|e| format!("doctor after: {e}"))?;

            if status_after.head_seq != status_before.head_seq
                || status_after.total_events != status_before.total_events
                || atom_c_after != atom_c_before
                || parity_after.live_projection_hash != parity_before.live_projection_hash
                || !parity_after.parity_ok
                || !doc_after.healthy
            {
                return Ok(GateOutcome::fail(
                    json!({
                        "head_seq_before": status_before.head_seq,
                        "head_seq_after": status_after.head_seq,
                        "parity_ok": parity_after.parity_ok,
                        "doctor_healthy": doc_after.healthy,
                    }),
                    "DB state mutated or became inconsistent after rejected supersession cycle",
                ));
            }

            let snap_after = store
                .snapshot_stats()
                .map_err(|e| format!("snapshot after: {e}"))?;
            let metrics = json!({
                "chain_ids": [id_a, id_b, id_c],
                "stale_compile_leaks": 0,
                "active_indexed_count": snap_after.total_active_atoms,
                "stale_resurrection_blocked": true,
                "cycle_ca_blocked": true,
                "cycle_cc_blocked": true,
                "db_unchanged_after_cycle": true,
                "projection_hash": parity_after.live_projection_hash,
            });

            Ok(GateOutcome::pass(
                metrics,
                "A->B->C stale non-resurrection, FTS5 physical exclusion, and DAG acyclicity (C->A, C->C) verified with unchanged DB state",
            ))
        },
    )
}
