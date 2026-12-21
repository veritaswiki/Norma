use norma_store::{CompileRequest, DerefRequest, RecallRequest};

use crate::eval_json as json;

use crate::corpus_loader::EvalCorpus;
use crate::harness::{GateOutcome, GateResult, execute_gate};

#[must_use]
pub fn run_g13(corpus: &EvalCorpus) -> GateResult {
    execute_gate(
        "G13",
        "Multi-Hop Cross-Source Synthesis + @blob Deref (100%, 0 Cap Drops)",
        || {
            let store = corpus.store()?;
            let total_chains = corpus.g13_chains.len();
            if total_chains < 50 {
                return Ok(GateOutcome::fail(
                    json!({ "total_chains": total_chains }),
                    format!("insufficient G13 multi-hop chains: {total_chains} < 50"),
                ));
            }
            if corpus.g13_total_operators_in_space <= 64 {
                return Ok(GateOutcome::fail(
                    json!({ "operators_in_space": corpus.g13_total_operators_in_space }),
                    format!(
                        "operators_in_space ({}) must exceed legacy 64 cap",
                        corpus.g13_total_operators_in_space
                    ),
                ));
            }

            let mut completed_chains: usize = 0;
            let mut channel_truncation_drops: usize = 0;
            let mut nmem_hits: usize = 0;
            let mut ov_hits: usize = 0;
            let mut blob_deref_hits: usize = 0;
            let mut sample_failures: Vec<String> = Vec::new();

            for chain in &corpus.g13_chains {
                let mut rreq = RecallRequest::new(&chain.space_id, &chain.query);
                rreq.target_scope = chain.scope.clone();
                rreq.limit = 20;
                let rresp = store
                    .recall(&rreq)
                    .map_err(|e| format!("G13 recall chain #{}: {e}", chain.chain_idx))?;

                let r_has_nmem = rresp
                    .hits
                    .iter()
                    .any(|h| h.atom.atom_id == chain.nmem_atom_id);
                let r_has_ov = rresp
                    .hits
                    .iter()
                    .any(|h| h.atom.atom_id == chain.ov_operator_id);
                let r_has_sess = rresp
                    .hits
                    .iter()
                    .any(|h| h.atom.atom_id == chain.session_atom_id);

                if !r_has_ov {
                    channel_truncation_drops += 1;
                }

                let mut creq = CompileRequest::new(&chain.space_id);
                creq.target_scope = chain.scope.clone();
                creq.query = chain.query.clone();
                creq.budget_tokens = 2_048;
                let cresp = store
                    .compile(creq)
                    .map_err(|e| format!("G13 compile chain #{}: {e}", chain.chain_idx))?;

                let c_has_nmem = cresp.full_text.contains(&chain.nmem_expected_lit);
                let c_has_ov = cresp.full_text.contains(&chain.ov_expected_lit);
                let c_has_blob = cresp.emitted_blobs.iter().any(|b| b == &chain.blob_id)
                    && cresp.handles_block.contains("@blob:");

                let mut deref_ok = false;
                if c_has_blob {
                    let dresp = store
                        .deref(DerefRequest {
                            space_id: Some(chain.space_id.clone()),
                            atom_ids: Vec::new(),
                            blob_ids: vec![chain.blob_id.clone()],
                            byte_offset: 0,
                            byte_limit: 4_096,
                            include_quarantined: false,
                            include_superseded: false,
                            include_provenance: false,
                            ..DerefRequest::default()
                        })
                        .map_err(|e| format!("G13 deref chain #{}: {e}", chain.chain_idx))?;
                    deref_ok = dresp.blobs.iter().any(|sl| {
                        sl.text_utf8
                            .as_deref()
                            .is_some_and(|t| t.contains(&chain.blob_corroborating_detail))
                    });
                }

                if r_has_nmem && c_has_nmem {
                    nmem_hits += 1;
                }
                if r_has_ov && c_has_ov {
                    ov_hits += 1;
                }
                if r_has_sess && c_has_blob && deref_ok {
                    blob_deref_hits += 1;
                }

                if r_has_nmem
                    && r_has_ov
                    && r_has_sess
                    && c_has_nmem
                    && c_has_ov
                    && c_has_blob
                    && deref_ok
                {
                    completed_chains += 1;
                } else if sample_failures.len() < 8 {
                    sample_failures.push(format!(
                        "chain#{}: r(nmem={},ov={},sess={}) c(nmem={},ov={},blob={}) deref={}",
                        chain.chain_idx,
                        r_has_nmem,
                        r_has_ov,
                        r_has_sess,
                        c_has_nmem,
                        c_has_ov,
                        c_has_blob,
                        deref_ok
                    ));
                }
            }

            let mut real_blob_checked: usize = 0;
            let mut real_blob_errors: usize = 0;
            for (sp, _aid, bid) in &corpus.g13_real_blob_samples {
                real_blob_checked += 1;
                match store.deref(DerefRequest {
                    space_id: Some(sp.clone()),
                    atom_ids: Vec::new(),
                    blob_ids: vec![bid.clone()],
                    byte_offset: 0,
                    byte_limit: 2_048,
                    include_quarantined: false,
                    include_superseded: false,
                    include_provenance: false,
                    ..DerefRequest::default()
                }) {
                    Ok(resp) if !resp.blobs.is_empty() && resp.not_found_ids.is_empty() => {}
                    _ => {
                        real_blob_errors += 1;
                    }
                }
            }

            let csr_ratchet = super::ratchets::verify_three_hop_csr_bridge_ratchet()?;
            let blob_ratchet =
                super::ratchets::verify_auto_blob_offload_deref_ratchet(corpus.config.seed)?;

            let completion_rate = completed_chains as f64 / total_chains as f64;
            let passed = completed_chains == total_chains
                && channel_truncation_drops == 0
                && real_blob_errors == 0;

            let metrics = json!({
                "total_chains": total_chains,
                "completed_chains": completed_chains,
                "multi_hop_chain_completion_rate": completion_rate,
                "nmem_hits": nmem_hits,
                "skill_operator_hits": ov_hits,
                "session_blob_deref_hits": blob_deref_hits,
                "operators_in_space": corpus.g13_total_operators_in_space,
                "channel_truncation_drops": channel_truncation_drops,
                "real_blob_samples_checked": real_blob_checked,
                "real_blob_deref_errors": real_blob_errors,
                "csr_3hop_bridge_ratchet": csr_ratchet,
                "auto_blob_offload_deref_ratchet": blob_ratchet,
                "sample_failures": sample_failures,
            });

            if passed {
                Ok(GateOutcome::pass(
                    metrics,
                    format!(
                        "{completed_chains}/{total_chains} (100.0%) 3-source chains + @blob deref complete across {} operators (0 cap drops, {real_blob_checked} real blobs verified)",
                        corpus.g13_total_operators_in_space
                    ),
                ))
            } else {
                Ok(GateOutcome::fail(
                    metrics,
                    format!(
                        "G13 failed: {completed_chains}/{total_chains} chains, cap_drops={channel_truncation_drops}, real_blob_errors={real_blob_errors}"
                    ),
                ))
            }
        },
    )
}
