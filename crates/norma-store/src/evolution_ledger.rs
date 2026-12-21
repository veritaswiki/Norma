use norma_core::json::{ToJson, from_json_str, to_json_string};
use norma_core::{
    Atom, AtomKind, AtomValue, BlobKind, Cardinality, EVOLUTION_LEDGER_SPACE_PREFIX,
    EvolutionReceipt, LifecycleState, ScopeKey, WitnessKind, is_isolated_evolution_space,
    serialize_evolution_ledger,
};

use crate::ops::{AssertRequest, AssertResponse, PutBlobRequest};
use crate::{MAX_DEREF_BYTES, NormaStore, StoreError};

use super::{collect_active_space_atoms, invalid_input, validate_space_id};

const RECEIPT_SUBJECT_PREFIX: &str = "evolution:";
const RECEIPT_SLOT_PREFIX: &str = "receipt:";
const BLOB_LITERAL_PREFIX: &str = "@blob:";
const EVOLUTION_ACTOR_HARNESS: &str = "norma-evolution";
const EVOLUTION_ACTOR_AGENT: &str = "evolution-ledger";
const EVOLUTION_SESSION_ID: &str = "evolution-ledger";

fn approx_tokens(text: &str) -> usize {
    let by_chars = text.chars().count().div_ceil(4);
    let by_words = text.split_whitespace().count();
    by_chars.max(by_words)
}

fn require_evolution_space(space_id: &str) -> Result<(), StoreError> {
    if !is_isolated_evolution_space(space_id) {
        return Err(invalid_input(format!(
            "evolution_space_id '{space_id}' must start with '{EVOLUTION_LEDGER_SPACE_PREFIX}'"
        )));
    }
    Ok(())
}

fn find_active_receipt_atom_id(
    store: &NormaStore,
    evolution_space_id: &str,
    receipt_id: &str,
) -> Result<Option<String>, StoreError> {
    let target_slot = format!("{RECEIPT_SLOT_PREFIX}{receipt_id}");
    let (atoms, _) = collect_active_space_atoms(store, evolution_space_id)?;
    Ok(atoms.into_iter().find_map(|atom| {
        if let AtomKind::State { slot, .. } = &atom.kind
            && slot == &target_slot
        {
            Some(atom.atom_id)
        } else {
            None
        }
    }))
}

fn decode_receipt_from_atom(
    store: &NormaStore,
    atom: &Atom,
) -> Result<Option<EvolutionReceipt>, StoreError> {
    let AtomKind::State {
        subject,
        slot,
        value: AtomValue::Literal(raw),
        ..
    } = &atom.kind
    else {
        return Ok(None);
    };
    if !subject.starts_with(RECEIPT_SUBJECT_PREFIX) || !slot.starts_with(RECEIPT_SLOT_PREFIX) {
        return Ok(None);
    }
    let json_text = if raw.starts_with(BLOB_LITERAL_PREFIX) {
        let Some(blob_id) = atom.deref_blobs.first() else {
            return Err(invalid_input(format!(
                "evolution receipt atom '{}' missing deref blob id",
                atom.atom_id
            )));
        };
        let slice = store.get_blob_slice(blob_id, 0, MAX_DEREF_BYTES)?;
        match slice.text_utf8 {
            Some(text) => text,
            None => String::from_utf8(slice.data).map_err(|err| {
                invalid_input(format!("evolution receipt blob is not valid utf-8: {err}"))
            })?,
        }
    } else {
        raw.clone()
    };
    let receipt = from_json_str::<EvolutionReceipt>(&json_text).map_err(|err| {
        invalid_input(format!(
            "failed to parse evolution receipt from atom '{}': {err}",
            atom.atom_id
        ))
    })?;
    Ok(Some(receipt))
}

impl NormaStore {
    pub fn record_evolution_receipt(
        &self,
        receipt: EvolutionReceipt,
    ) -> Result<AssertResponse, StoreError> {
        require_evolution_space(&receipt.evolution_space_id)?;
        if receipt.receipt_id.trim().is_empty() {
            return Err(invalid_input("receipt_id must be non-empty"));
        }
        if receipt.target_space_id.trim().is_empty() {
            return Err(invalid_input("target_space_id must be non-empty"));
        }

        let prior_atom_id = match receipt.supersedes_receipt_id.as_deref() {
            Some(old_id) if !old_id.trim().is_empty() => {
                find_active_receipt_atom_id(self, &receipt.evolution_space_id, old_id.trim())?
            }
            _ => None,
        };

        let subject = format!("{RECEIPT_SUBJECT_PREFIX}{}", receipt.target_space_id);
        let slot = format!("{RECEIPT_SLOT_PREFIX}{}", receipt.receipt_id);
        let json = to_json_string(&receipt.to_json());
        let rendered_probe = format!("State({subject}, {slot}, {json})");

        let (value, deref_blobs, evidence_ref) =
            if json.len() <= 160 && approx_tokens(&rendered_probe) <= 48 {
                (
                    AtomValue::Literal(json),
                    Vec::new(),
                    format!("evolution_receipt:{}", receipt.receipt_id),
                )
            } else {
                let blob = self.put_blob(PutBlobRequest {
                    space_id: receipt.evolution_space_id.clone(),
                    kind: BlobKind::TextUtf8,
                    hint: format!("evolution_receipt:{}", receipt.receipt_id),
                    data: json.into_bytes(),
                    actor_harness: EVOLUTION_ACTOR_HARNESS.to_string(),
                    actor_agent: EVOLUTION_ACTOR_AGENT.to_string(),
                    session_id: EVOLUTION_SESSION_ID.to_string(),
                    now_ms: None,
                })?;
                let summary = format!(
                    "{BLOB_LITERAL_PREFIX}{} receipt={} target={}",
                    blob.blob_id, receipt.receipt_id, receipt.target_space_id
                );
                let evidence = format!("blob:{}", blob.blob_id);
                (AtomValue::Literal(summary), vec![blob.blob_id], evidence)
            };

        let mut req = AssertRequest::new(
            receipt.evolution_space_id.clone(),
            ScopeKey::default(),
            AtomKind::State {
                subject,
                slot,
                cardinality: Cardinality::Single,
                value,
            },
            WitnessKind::ToolReceipt,
        );
        req.actor_harness = EVOLUTION_ACTOR_HARNESS.to_string();
        req.actor_agent = EVOLUTION_ACTOR_AGENT.to_string();
        req.session_id = EVOLUTION_SESSION_ID.to_string();
        req.deref_blobs = deref_blobs;
        req.evidence_ref = evidence_ref;
        req.supersedes_id = prior_atom_id;

        self.assert_atom(req)
    }

    pub fn export_evolution_ledger(&self, evolution_space_id: &str) -> Result<String, StoreError> {
        let space_id = validate_space_id(evolution_space_id)?;
        require_evolution_space(space_id)?;

        let mut atoms: Vec<Atom> = self.db.with_space_soa(space_id, |soa, ep| {
            let mut list = Vec::new();
            for idx in 0..soa.len() {
                if let Some(a) = soa.atom_id_at(idx as u32).and_then(|aid| ep.get_atom(aid))
                    && matches!(
                        a.status,
                        LifecycleState::Active | LifecycleState::Superseded
                    )
                {
                    list.push(a.clone());
                }
            }
            list
        })?;
        atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });

        let mut receipts = Vec::with_capacity(atoms.len());
        for atom in &atoms {
            if let Some(receipt) = decode_receipt_from_atom(self, atom)? {
                receipts.push(receipt);
            }
        }
        Ok(serialize_evolution_ledger(&receipts)?)
    }
}
