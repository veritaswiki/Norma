use norma_core::json::JsonValue;
use norma_core::{
    AtomKind, AtomValue, Cardinality, EpistemicTier, LifecycleState, ScopeKey,
    WitnessKind::{self, ModelAssertion, PrincipalDirective, ToolReceipt},
};
use norma_store::{
    AssertRequest, DurabilityMode, NormaStore, RecallRequest, StoreConfig, TransitionAction,
    TransitionRequest,
};

use crate::eval_json as json;

use crate::harness::TempWorkDir;

type NodeSpec<'a> = (&'a str, &'a str, &'a str, &'a [&'a str], WitnessKind);

fn assert_state_with_subjects(
    store: &NormaStore,
    space: &str,
    subject: &str,
    slot: &str,
    value: &str,
    related: &[&str],
    witness: WitnessKind,
) -> Result<String, String> {
    let lit = AtomValue::Literal(value.to_string());
    let final_value = if related.is_empty() {
        lit
    } else {
        let mut items = Vec::with_capacity(1 + related.len());
        items.push(lit);
        items.extend(related.iter().map(|s| AtomValue::Sym((*s).to_string())));
        AtomValue::Tuple(items)
    };
    let kind = AtomKind::State {
        subject: subject.to_string(),
        slot: slot.to_string(),
        cardinality: Cardinality::Single,
        value: final_value,
    };
    store
        .assert_atom(AssertRequest::new(space, ScopeKey::global(), kind, witness))
        .map(|r| r.atom.atom_id)
        .map_err(|e| format!("csr ratchet assert {subject}/{slot}: {e}"))
}

fn seed_chain<const N: usize>(
    store: &NormaStore,
    space: &str,
    specs: [NodeSpec<'_>; N],
) -> Result<[String; N], String> {
    let mut ids = Vec::with_capacity(N);
    for (subject, slot, value, related, witness) in specs {
        ids.push(assert_state_with_subjects(
            store, space, subject, slot, value, related, witness,
        )?);
    }
    ids.try_into()
        .map_err(|_| "csr ratchet seed_chain length mismatch".to_string())
}

fn transition_state(
    store: &NormaStore,
    space: &str,
    atom_id: &str,
    action: TransitionAction,
    reason: &str,
) -> Result<(), String> {
    store
        .transition_atom(TransitionRequest {
            space_id: space.to_string(),
            atom_id: atom_id.to_string(),
            expected_rev: None,
            action,
            witness_kind: PrincipalDirective,
            evidence_ref: String::new(),
            reason: Some(reason.to_string()),
            actor_harness: "norma-eval".to_string(),
            actor_agent: "g13-csr".to_string(),
            session_id: "g13-csr-sess".to_string(),
            read_cut_seq: 0,
            causal_parents: Vec::new(),
            now_ms: None,
        })
        .map(|_| ())
        .map_err(|e| format!("{reason}: {e}"))
}

fn verify_recall_contract(
    store: &NormaStore,
    space: &str,
    query: &str,
    phase: &str,
    required: &[(&str, &str)],
    forbidden: &[(&str, &str)],
    strict_live: bool,
) -> Result<(), String> {
    let mut req = RecallRequest::new(space, query);
    req.limit = 20;
    let resp = store
        .recall(&req)
        .map_err(|e| format!("csr ratchet recall [{phase}] ({space}): {e}"))?;
    let hit_ids: Vec<&str> = resp.hits.iter().map(|h| h.atom.atom_id.as_str()).collect();
    for &(label, id) in required {
        if !hit_ids.contains(&id) {
            return Err(format!(
                "csr ratchet [{phase}] ({space}) missing {label} ({id})"
            ));
        }
    }
    for &(label, id) in forbidden {
        if hit_ids.contains(&id) {
            return Err(format!(
                "csr ratchet [{phase}] ({space}) leaked {label} ({id})"
            ));
        }
    }
    if strict_live {
        for h in &resp.hits {
            if h.atom.space_id != space {
                return Err(format!("csr ratchet [{phase}] cross-space hit leak"));
            }
            if h.atom.tier == EpistemicTier::E0Hypothesis {
                return Err(format!("csr ratchet [{phase}] E0 tier hit leak"));
            }
            if !matches!(
                h.atom.status,
                LifecycleState::Active | LifecycleState::Contested
            ) {
                return Err(format!("csr ratchet [{phase}] non-live status leak"));
            }
        }
    }
    Ok(())
}

pub(super) fn verify_three_hop_csr_bridge_ratchet() -> Result<JsonValue, String> {
    let dir = TempWorkDir::new("g13-csr-3hop")?;
    let store = NormaStore::open(
        StoreConfig::new(dir.path().join("norma.db")).with_durability(DurabilityMode::Normal),
    )
    .map_err(|e| format!("csr ratchet open store: {e}"))?;

    let (main_space, other_space, cap_space) = ("mab-cr-main", "mab-cr-other", "mab-cr-hop4-cap");

    let [h0, h1, h2, h3, e0, quar, tomb] = seed_chain(
        &store,
        main_space,
        [
            (
                "entity:charles_darwin",
                "dossier",
                "charles darwin expedition archive report",
                &["entity:amala_paul"],
                PrincipalDirective,
            ),
            (
                "entity:amala_paul",
                "bridge",
                "curator_handover_record_alpha",
                &["entity:belgium_archive"],
                ToolReceipt,
            ),
            (
                "entity:belgium_archive",
                "bridge",
                "sealed_transfer_manifest_beta",
                &["entity:brussels_vault"],
                ToolReceipt,
            ),
            (
                "entity:brussels_vault",
                "vault_fact",
                "final_specimen_deposit_gamma",
                &["entity:charles_darwin"],
                PrincipalDirective,
            ),
            (
                "entity:amala_paul",
                "unverified_rumor",
                "e0_poison_bridge_payload",
                &["entity:e0_only_target"],
                ModelAssertion,
            ),
            (
                "entity:belgium_archive",
                "quarantined_entry",
                "quarantined_bridge_payload",
                &[],
                ToolReceipt,
            ),
            (
                "entity:belgium_archive",
                "retracted_entry",
                "tombstoned_bridge_payload",
                &[],
                ToolReceipt,
            ),
        ],
    )?;
    transition_state(
        &store,
        main_space,
        &quar,
        TransitionAction::Quarantine,
        "csr ratchet quarantine",
    )?;
    transition_state(
        &store,
        main_space,
        &tomb,
        TransitionAction::Retract,
        "csr ratchet retract",
    )?;

    let xspace = assert_state_with_subjects(
        &store,
        other_space,
        "entity:brussels_vault",
        "vault_fact",
        "cross_space_secret_payload",
        &["entity:charles_darwin", "entity:amala_paul"],
        PrincipalDirective,
    )?;

    let distractor_count: usize = 300;
    for i in 0..distractor_count {
        let _ = assert_state_with_subjects(
            &store,
            main_space,
            &format!("distractor:doc_{i:04}"),
            "note",
            &format!("expedition archive report filler_{i:04}"),
            &["distractor:shared_hub"],
            ToolReceipt,
        )?;
    }

    let [t0, t1, t2, t3, t4] = seed_chain(
        &store,
        cap_space,
        [
            (
                "chain:t0",
                "seed",
                "meridianprobe telemetryanchor baseline",
                &["chain:t1"],
                PrincipalDirective,
            ),
            (
                "chain:t1",
                "step",
                "relay_node_one",
                &["chain:t2"],
                ToolReceipt,
            ),
            (
                "chain:t2",
                "step",
                "relay_node_two",
                &["chain:t3"],
                ToolReceipt,
            ),
            (
                "chain:t3",
                "step",
                "relay_node_three",
                &["chain:t4"],
                ToolReceipt,
            ),
            (
                "chain:t4",
                "beyond_cap",
                "relay_node_four_beyond_cap",
                &[],
                PrincipalDirective,
            ),
        ],
    )?;

    let check_phase = |phase: &str| -> Result<(), String> {
        verify_recall_contract(
            &store,
            main_space,
            "charles darwin expedition archive report",
            phase,
            &[("hop0", &h0), ("hop1", &h1), ("hop2", &h2), ("hop3", &h3)],
            &[
                ("e0_poison", &e0),
                ("quarantine", &quar),
                ("tombstone", &tomb),
                ("cross_space", &xspace),
            ],
            true,
        )?;
        verify_recall_contract(
            &store,
            cap_space,
            "meridianprobe telemetryanchor baseline",
            phase,
            &[("t0", &t0), ("t1", &t1), ("t2", &t2), ("t3", &t3)],
            &[("hop4_beyond_cap", &t4)],
            false,
        )
    };

    check_phase("delta")?;
    store
        .refresh_snapshot()
        .map_err(|e| format!("csr ratchet refresh_snapshot: {e}"))?;
    check_phase("base")?;

    Ok(json!({
        "passed": true,
        "phases_verified": ["delta", "base"],
        "distractors": distractor_count,
        "hop4_strict_cap_enforced": true
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_temp_store(tag: &str) -> Result<(TempWorkDir, NormaStore), String> {
        let dir = TempWorkDir::new(tag)?;
        let store = NormaStore::open(
            StoreConfig::new(dir.path().join("norma.db")).with_durability(DurabilityMode::Normal),
        )
        .map_err(|e| format!("open temp store: {e}"))?;
        Ok((dir, store))
    }

    #[test]
    fn assert_state_with_subjects_encodes_scalar_and_tuple_values() -> Result<(), String> {
        let (_dir, store) = open_temp_store("csr-unit-encode")?;
        let scalar_id = assert_state_with_subjects(
            &store,
            "sp",
            "entity:scalar",
            "fact",
            "unique_scalar_marker",
            &[],
            PrincipalDirective,
        )?;
        let tuple_id = assert_state_with_subjects(
            &store,
            "sp",
            "entity:tuple",
            "fact",
            "unique_tuple_marker",
            &["entity:rel_a", "entity:rel_b"],
            ToolReceipt,
        )?;

        let s_resp = store
            .recall(&RecallRequest::new("sp", "unique_scalar_marker"))
            .map_err(|e| format!("recall scalar: {e}"))?;
        let Some(s_hit) = s_resp.hits.iter().find(|h| h.atom.atom_id == scalar_id) else {
            return Err("missing scalar hit".to_string());
        };
        assert!(matches!(
            &s_hit.atom.kind,
            AtomKind::State { value: AtomValue::Literal(v), .. } if v == "unique_scalar_marker"
        ));

        let t_resp = store
            .recall(&RecallRequest::new("sp", "unique_tuple_marker"))
            .map_err(|e| format!("recall tuple: {e}"))?;
        let Some(t_hit) = t_resp.hits.iter().find(|h| h.atom.atom_id == tuple_id) else {
            return Err("missing tuple hit".to_string());
        };
        assert!(matches!(
            &t_hit.atom.kind,
            AtomKind::State { value: AtomValue::Tuple(items), .. }
                if items.len() == 3
                    && items.contains(&AtomValue::Sym("entity:rel_a".to_string()))
                    && items.contains(&AtomValue::Sym("entity:rel_b".to_string()))
        ));
        Ok(())
    }

    #[test]
    fn verify_recall_contract_rejects_missing_required_and_leaked_forbidden() -> Result<(), String>
    {
        let (_dir, store) = open_temp_store("csr-unit-contract")?;
        let present_id = assert_state_with_subjects(
            &store,
            "sp",
            "entity:anchor",
            "note",
            "anchor_contract_token",
            &[],
            PrincipalDirective,
        )?;

        let missing_err = match verify_recall_contract(
            &store,
            "sp",
            "anchor_contract_token",
            "delta",
            &[
                ("present", present_id.as_str()),
                ("absent", "atom_absent_99"),
            ],
            &[],
            true,
        ) {
            Ok(()) => return Err("expected missing required error".to_string()),
            Err(e) => e,
        };
        assert!(missing_err.contains("missing absent"));

        let leak_err = match verify_recall_contract(
            &store,
            "sp",
            "anchor_contract_token",
            "delta",
            &[],
            &[("leaked_target", present_id.as_str())],
            true,
        ) {
            Ok(()) => return Err("expected leaked forbidden error".to_string()),
            Err(e) => e,
        };
        assert!(leak_err.contains("leaked leaked_target"));
        Ok(())
    }

    #[test]
    fn transition_state_quarantines_retracts_and_rejects_missing_atom() -> Result<(), String> {
        let (_dir, store) = open_temp_store("csr-unit-trans")?;
        let q_id = assert_state_with_subjects(
            &store,
            "sp",
            "entity:q",
            "note",
            "quarantine_unit_token",
            &[],
            ToolReceipt,
        )?;
        let r_id = assert_state_with_subjects(
            &store,
            "sp",
            "entity:r",
            "note",
            "retract_unit_token",
            &[],
            ToolReceipt,
        )?;

        transition_state(&store, "sp", &q_id, TransitionAction::Quarantine, "unit q")?;
        transition_state(&store, "sp", &r_id, TransitionAction::Retract, "unit r")?;

        verify_recall_contract(
            &store,
            "sp",
            "quarantine_unit_token retract_unit_token",
            "delta",
            &[],
            &[("q", q_id.as_str()), ("r", r_id.as_str())],
            true,
        )?;

        assert!(
            transition_state(
                &store,
                "sp",
                "atom_nonexistent_ffffffff",
                TransitionAction::Quarantine,
                "missing"
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn verify_three_hop_csr_bridge_ratchet_returns_expected_schema() -> Result<(), String> {
        let report = verify_three_hop_csr_bridge_ratchet()?;
        assert_eq!(report.get("passed"), Some(&json!(true)));
        assert_eq!(
            report.get("phases_verified"),
            Some(&json!(["delta", "base"]))
        );
        assert_eq!(report.get("distractors"), Some(&json!(300)));
        assert_eq!(report.get("hop4_strict_cap_enforced"), Some(&json!(true)));
        Ok(())
    }
}
