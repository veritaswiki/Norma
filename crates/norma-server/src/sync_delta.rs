use std::collections::BTreeMap;
use std::time::Instant;

use norma_core::{
    Atom, EventRecord, FromJson, GuardPolarity, JsonValue, LifecycleState, Redactor, ToJson,
    beta_mean_milli, format_atom_clause, json_obj, parse_json, to_json_string, utility_milli,
};
use norma_store::projection::egress_redact_atom;

use crate::auth_policy::SpacePermission;
use crate::service::{NormaService, ServiceError, elapsed_us, hex_lower};

fn opt_filter(v: Option<&str>) -> Option<&str> {
    v.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
}

fn extract_guard_fields(
    kind: &norma_core::AtomKind,
) -> (Option<&'static str>, Option<String>, bool) {
    let norma_core::AtomKind::Guard {
        polarity,
        redirect,
        hard_pin,
        ..
    } = kind
    else {
        return (None, None, false);
    };
    let red = redirect
        .as_deref()
        .map(str::trim)
        .filter(|s| norma_core::has_visible_text(s))
        .map(ToOwned::to_owned)
        .or_else(|| {
            (*polarity == GuardPolarity::Forbid).then(|| "follow_approved_alternative".into())
        });
    (Some(polarity.as_str()), red, *hard_pin)
}

const DEFAULT_SYNC_DELTA_LIMIT: usize = 100;
const MAX_SYNC_DELTA_LIMIT: usize = 1_000;
const SYNC_DELTA_SOFT_MAX_BYTES: usize = 768 * 1024;

#[derive(Default)]
pub(crate) struct SyncDeltaQuery {
    pub(crate) since_seq: Option<u64>,
    pub(crate) limit: Option<usize>,
    pub(crate) space: Option<String>,
}

fn full_atom_metadata(atom: &Atom) -> JsonValue {
    let clause = format_atom_clause(atom);
    let blobs = norma_core::collect_atom_blob_refs(atom);
    let (gp, gr, hp) = extract_guard_fields(&atom.kind);
    json_obj!({
        "atom_id": (atom.atom_id.clone()),
        "short_id": (atom.short_id()),
        "space_id": (atom.space_id.clone()),
        "revision": (atom.revision),
        "cas_etag": (atom.cas_etag()),
        "clause": clause,
        "kind": (atom.kind.kind_tag()),
        "kind_detail": (atom.kind.to_json()),
        "guard_polarity": (gp.to_json()),
        "guard_redirect": (gr.to_json()),
        "hard_pin": hp,
        "epistemic": (atom.tier.short_tag()),
        "tier": (atom.tier.as_str()),
        "status": (atom.status.as_str()),
        "scope": (atom.scope.canonical_str()),
        "scope_detail": (atom.scope.to_json()),
        "slot_key": (atom.slot_key.to_json()),
        "body_hash": (atom.body_hash.clone()),
        "subjects": (atom.subjects.to_json()),
        "superseded_by": (atom.superseded_by.to_json()),
        "conflict_group": (atom.conflict_group.to_json()),
        "anchors": (atom.anchors.to_json()),
        "token_len": (u64::from(atom.token_len)),
        "blob_refs": (blobs.to_json()),
        "origin_seq": (atom.origin_seq),
        "verified_seq": (atom.verified_seq.to_json()),
        "created_at_ms": (atom.created_at_ms),
        "updated_at_ms": (atom.updated_at_ms),
        "credit": {
            "alpha_milli": (atom.credit.alpha_milli),
            "beta_milli": (atom.credit.beta_milli),
            "beta_mean_milli": (beta_mean_milli(&atom.credit)),
            "utility_milli": (utility_milli(&atom.credit, atom.tier)),
            "exposures": (atom.credit.exposures),
            "citations": (atom.credit.citations),
            "ghost_exposures": (atom.credit.ghost_exposures),
            "last_outcome_seq": (atom.credit.last_outcome_seq)
        }
    })
}

fn build_delta_item(
    head_seq: u64,
    ev: EventRecord,
    hydrated_atoms: &BTreeMap<String, Atom>,
) -> JsonValue {
    let redactor = Redactor::global();
    let hash_valid = ev.verify_hash();
    let mut atom_states: BTreeMap<String, bool> = BTreeMap::new();
    let mut atom_meta_by_id: BTreeMap<String, JsonValue> = BTreeMap::new();

    let payload_val = match norma_core::deserialize_compact_json::<JsonValue>(&ev.payload_json) {
        Ok(mut payload) => {
            if let Some(ops) = payload.get_mut("ops").and_then(JsonValue::as_array_mut) {
                for op in ops {
                    let op_name = op.get("op").and_then(JsonValue::as_str).unwrap_or("");
                    if op_name == "upsert_atom_ref"
                        && let Some(atom_id) = op.get("atom_id").and_then(JsonValue::as_str)
                        && let Some(atom) = hydrated_atoms.get(atom_id)
                    {
                        let mut m = BTreeMap::new();
                        m.insert("op".into(), JsonValue::from("upsert_atom"));
                        m.insert("atom".into(), atom.to_json());
                        *op = JsonValue::Object(m);
                    }
                    if op.get("op").and_then(JsonValue::as_str) == Some("upsert_atom")
                        && let Some(atom_val) = op.get_mut("atom")
                        && let Ok(atom) = Atom::from_json(atom_val)
                    {
                        let clean = egress_redact_atom(&atom, redactor);
                        let is_upserted = matches!(
                            clean.status,
                            LifecycleState::Active | LifecycleState::Contested
                        );
                        atom_states.insert(clean.atom_id.clone(), is_upserted);
                        atom_meta_by_id.insert(clean.atom_id.clone(), full_atom_metadata(&clean));
                        *atom_val = clean.to_json();
                    }
                }
            }
            payload
        }
        Err(_) => parse_json(&ev.payload_json)
            .unwrap_or_else(|_| JsonValue::String(ev.payload_json.clone())),
    };

    let mut upserted_atom_ids = Vec::new();
    let mut removed_atom_ids = Vec::new();
    for (aid, is_upserted) in atom_states {
        if is_upserted {
            upserted_atom_ids.push(aid);
        } else {
            removed_atom_ids.push(aid);
        }
    }
    let atoms: Vec<JsonValue> = atom_meta_by_id.into_values().collect();

    json_obj!({
        "head_seq": head_seq,
        "seq": (ev.seq),
        "event_id": (ev.event_id),
        "space_id": (ev.space_id),
        "atom_id": (ev.atom_id),
        "event_type": (ev.event_type.as_str()),
        "actor_harness": (ev.actor_harness),
        "actor_session": (ev.actor_session),
        "read_cut_seq": (ev.read_cut_seq),
        "causal_parents": (ev.causal_parents.to_json()),
        "witness_kind": (ev.witness_kind.as_str()),
        "witness_ref": (ev.witness_ref),
        "expected_rev": (ev.expected_rev.to_json()),
        "resulting_rev": (ev.resulting_rev),
        "prev_hash_hex": (hex_lower(&ev.prev_hash)),
        "event_hash_hex": (hex_lower(&ev.event_hash)),
        "hash_valid": hash_valid,
        "created_at_ms": (ev.created_at_ms),
        "upserted_atom_ids": (upserted_atom_ids.to_json()),
        "removed_atom_ids": (removed_atom_ids.to_json()),
        "atoms": (JsonValue::Array(atoms)),
        "payload": payload_val
    })
}

impl NormaService<'_> {
    pub(crate) fn sync_delta(&self, q: SyncDeltaQuery) -> Result<JsonValue, ServiceError> {
        let t0 = Instant::now();
        let space = opt_filter(q.space.as_deref()).map(ToOwned::to_owned);
        self.req_perm(space.as_deref(), SpacePermission::Read)?;
        let since_seq = q.since_seq.unwrap_or(0);
        let limit = q
            .limit
            .unwrap_or(DEFAULT_SYNC_DELTA_LIMIT)
            .clamp(1, MAX_SYNC_DELTA_LIMIT);
        let (head_seq, raw) = self.store.events_after_with_head(since_seq, limit)?;

        let mut ref_ids: Vec<String> = Vec::new();
        for ev in &raw {
            if !self.caller.allows_space(&ev.space_id)
                || space.as_deref().is_some_and(|s| s != ev.space_id)
            {
                continue;
            }
            if let Ok(pl) = norma_core::deserialize_compact_json::<JsonValue>(&ev.payload_json)
                && let Some(ops) = pl.get("ops").and_then(JsonValue::as_array)
            {
                for op in ops {
                    if op.get("op").and_then(JsonValue::as_str) == Some("upsert_atom_ref")
                        && let Some(aid) = op.get("atom_id").and_then(JsonValue::as_str)
                    {
                        ref_ids.push(aid.to_owned());
                    }
                }
            }
        }
        let hydrated_atoms = if ref_ids.is_empty() {
            BTreeMap::new()
        } else {
            self.store.get_atoms_batch(&ref_ids)?
        };

        let mut items: Vec<JsonValue> = Vec::with_capacity(raw.len());
        let mut last_scanned_seq = since_seq;
        let mut acc_bytes = 256usize;
        let mut stopped_by_bytes = false;

        for ev in raw {
            let seq = ev.seq;
            if !self.caller.allows_space(&ev.space_id)
                || space.as_deref().is_some_and(|s| s != ev.space_id)
            {
                last_scanned_seq = seq;
                continue;
            }
            let item = build_delta_item(head_seq, ev, &hydrated_atoms);
            let item_bytes = to_json_string(&item).len();
            if !items.is_empty() && acc_bytes.saturating_add(item_bytes) > SYNC_DELTA_SOFT_MAX_BYTES
            {
                stopped_by_bytes = true;
                break;
            }
            acc_bytes = acc_bytes.saturating_add(item_bytes);
            last_scanned_seq = seq;
            items.push(item);
        }

        let has_more = stopped_by_bytes || last_scanned_seq < head_seq;
        Ok(json_obj!({
            "head_seq": head_seq,
            "since_seq": since_seq,
            "next_seq": last_scanned_seq,
            "has_more": has_more,
            "total_returned": (items.len()),
            "elapsed_us": (elapsed_us(t0)),
            "items": (JsonValue::Array(items))
        }))
    }
}
