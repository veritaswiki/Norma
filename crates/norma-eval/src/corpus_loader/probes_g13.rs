use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, CompactStep, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkBlobInput, BulkIngestItem};

use crate::harness::DeterministicRng;

use super::types::MultiHopChain;

pub(super) type MultiHopPrepResult = (Vec<MultiHopChain>, usize, Vec<(String, String, String)>);

pub(super) fn prepare_g13_multihop_chains(
    existing_ops: usize,
    real_blob_samples: Vec<(String, String, String)>,
    items: &mut Vec<BulkIngestItem>,
    rng: &mut DeterministicRng,
) -> Result<MultiHopPrepResult, String> {
    let pad_ops = 75usize.saturating_sub(existing_ops);
    for p in 0..pad_ops {
        let op = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::Operator {
                domain: format!("ov:pad_op_{p:03}"),
                match_terms: vec![format!("pad_trigger_{p:03}"), "ov_pad_playbook".to_string()],
                steps: vec![CompactStep {
                    cmd: format!("check_pad_{p:03}"),
                    expect: Some("ok".to_string()),
                }],
                postcondition: format!("pad_ready_{p:03}"),
            },
            WitnessKind::ToolReceipt,
        );
        items.push(BulkIngestItem::Atom(Box::new(op)));
    }

    let chain_count: usize = 50;
    let mut chains: Vec<MultiHopChain> = Vec::with_capacity(chain_count);

    for i in 0..chain_count {
        let salt = rng.hex(6);
        let anchor_tok = format!("mhchain_{i:02}_{salt}");
        let nmem_lit = format!("10.240.{}.{}:{}", 1 + (i / 25), 10 + (i % 25), 24_000 + i);
        let ov_lit = format!("run_mh_playbook_{i:02}_{salt}");
        let blob_evidence = format!(
            "CORROBORATING_SESSION_RECEIPT_{i:02}_{salt}: exit_code=0 latency_us=42 endpoint={nmem_lit}"
        );
        let nmem_id = format!("g13_nmem_{i:02}_{salt}");
        let ov_id = format!("g13_ov_{i:02}_{salt}");
        let sess_id = format!("g13_sess_{i:02}_{salt}");

        let mut nmem_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("store:policy:{anchor_tok}"),
                slot: "endpoint".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "Nowledge rule for {anchor_tok} requires endpoint {nmem_lit}"
                )),
            },
            WitnessKind::ToolReceipt,
        );
        nmem_atom.custom_atom_id = Some(nmem_id.clone());
        nmem_atom.actor_harness = "importer:demo_store".to_string();
        nmem_atom.evidence_ref = format!("demo_store:chain_{i:02}");
        items.push(BulkIngestItem::Atom(Box::new(nmem_atom)));

        let mut ov_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::Operator {
                domain: format!("ov:skill:{anchor_tok}"),
                match_terms: vec![anchor_tok.clone(), format!("skill_mh_{i:02}")],
                steps: vec![CompactStep {
                    cmd: ov_lit.clone(),
                    expect: Some("exit 0".to_string()),
                }],
                postcondition: format!("verified_{anchor_tok}"),
            },
            WitnessKind::ToolReceipt,
        );
        ov_atom.custom_atom_id = Some(ov_id.clone());
        ov_atom.actor_harness = "importer:playbook".to_string();
        ov_atom.evidence_ref = format!("playbook:skill_{i:02}");
        items.push(BulkIngestItem::Atom(Box::new(ov_atom)));

        let transcript = format!(
            "# Agent Session Transcript for {anchor_tok}\n\
             [user] Diagnose {anchor_tok} health and verify skill playbook.\n\
             [assistant:run_command] Executed diagnostics:\n\
             {blob_evidence}\n\
             [assistant] Confirmed healthy state across all checks.\n"
        );
        let blob_id = format!("b3:{}", blake3::hash(transcript.as_bytes()).to_hex());
        let mut blob_in = BulkBlobInput::text(
            "infra-lab",
            BlobKind::DiagnosticLog,
            format!("session_transcript {anchor_tok} diag_{i:02}"),
            transcript,
        );
        blob_in.actor_harness = "importer:agent_sessions".to_string();

        let mut sess_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("session:trace:{anchor_tok}"),
                slot: "decision".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "Session verified {anchor_tok} triage; inspect @blob for receipt"
                )),
            },
            WitnessKind::Corroboration,
        );
        sess_atom.custom_atom_id = Some(sess_id.clone());
        sess_atom.actor_harness = "importer:agent_sessions".to_string();
        sess_atom.evidence_ref = format!("agent_session:chain_{i:02}");

        items.push(BulkIngestItem::DocumentWithAtoms {
            blob: blob_in,
            atoms: vec![sess_atom],
        });

        chains.push(MultiHopChain {
            chain_idx: i,
            space_id: "infra-lab".to_string(),
            scope: ScopeKey::global(),
            query: anchor_tok,
            nmem_atom_id: nmem_id,
            nmem_expected_lit: nmem_lit,
            ov_operator_id: ov_id,
            ov_expected_lit: ov_lit,
            session_atom_id: sess_id,
            blob_id,
            blob_corroborating_detail: blob_evidence,
        });
    }

    let total_ops = existing_ops
        .saturating_add(pad_ops)
        .saturating_add(chain_count);
    Ok((chains, total_ops, real_blob_samples))
}
