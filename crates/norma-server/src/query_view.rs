use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Instant;

use norma_core::{EventRecord, JsonValue, Redactor, ToJson, json_obj};
use norma_store::{DoctorReport, NormaStore, StatusRequest, StoreError};

use crate::MCP_PROTOCOL_VERSION;
use crate::auth_policy::SpacePermission;
use crate::mcp_dispatch::{cap_redacted_text, current_unix_ms};
use crate::service::{NormaService, ServiceError, elapsed_us, hex_lower, merge_status_rows};

pub(crate) const DOCTOR_CACHE_TTL_MS: i64 = 30_000;
pub(crate) const MAX_EVENT_PAYLOAD_PREVIEW_BYTES: usize = 2_048;

#[derive(Clone, Debug)]
pub(crate) struct CachedDoctor {
    pub(crate) head_seq: u64,
    pub(crate) checked_at_ms: i64,
    pub(crate) elapsed_us: u64,
    pub(crate) report: DoctorReport,
}

fn jstr<'a>(v: &'a JsonValue, k: &str) -> &'a str {
    v.get(k).and_then(JsonValue::as_str).unwrap_or("")
}

fn summarize_event(ev: &EventRecord) -> String {
    let Ok(val) = norma_core::deserialize_compact_json::<JsonValue>(&ev.payload_json) else {
        return ev.event_type.as_str().into();
    };
    let take = |s: &str, n| s.chars().take(n).collect::<String>();
    let mut parts: Vec<String> = Vec::new();
    if let Some(ops) = val.get("ops").and_then(JsonValue::as_array) {
        for op in ops.iter().take(3) {
            let t = jstr(op, "op");
            if t.is_empty() {
                continue;
            }
            parts.push(match t {
                "upsert_atom" => op.get("atom").filter(|a| a.is_object()).map_or_else(
                    || "upsert_atom".into(),
                    |a| {
                        format!(
                            "upsert {} ({})",
                            take(jstr(a, "atom_id"), 8),
                            a.get("status")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("active")
                        )
                    },
                ),
                "add_supersession_edge" => format!(
                    "supersede {} -> {}",
                    take(jstr(op, "old_atom_id"), 8),
                    take(jstr(op, "new_atom_id"), 8)
                ),
                "put_blob" => match op.get("meta").map_or("", |m| jstr(m, "hint")) {
                    "" => "put_blob".into(),
                    h => format!("blob: {}", take(h, 40)),
                },
                other => other.into(),
            });
        }
        if ops.len() > 3 {
            parts.push(format!("+{} ops", ops.len() - 3));
        }
    }
    let note = jstr(&val, "note").trim();
    if !note.is_empty() {
        parts.push(note.into());
    }
    if parts.is_empty() {
        ev.event_type.as_str().into()
    } else {
        cap_redacted_text(&parts.join("; "), 240)
    }
}

pub(crate) fn event_to_json(ev: EventRecord) -> JsonValue {
    let (valid, summary) = (ev.verify_hash(), summarize_event(&ev));
    let decoded = norma_core::decode_compact_json(&ev.payload_json)
        .unwrap_or(std::borrow::Cow::Borrowed(ev.payload_json.as_str()));
    let preview = cap_redacted_text(&decoded, MAX_EVENT_PAYLOAD_PREVIEW_BYTES);
    json_obj!({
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
        "hash_valid": valid,
        "payload_summary": summary,
        "payload_json": preview,
        "created_at_ms": (ev.created_at_ms)
    })
}

fn doctor_json(cached: &CachedDoctor, stale: bool, full_check_pending: bool) -> JsonValue {
    let (r, d) = (Redactor::global(), &cached.report);
    let issues: Vec<String> = d.issues.iter().map(|i| r.redact_text(i)).collect();
    let source = if stale { "cached_stale" } else { "cached" };
    json_obj!({
        "healthy": (d.healthy),
        "status": (if d.healthy { "healthy" } else { "unhealthy" }),
        "source": source,
        "stale": stale,
        "full_check_pending": full_check_pending,
        "permissions_ok": (d.permissions_ok),
        "wal_ok": (d.wal_ok),
        "persisted_wal_bytes": (d.persisted_wal_bytes),
        "pending_wal_bytes": (d.pending_wal_bytes),
        "projection_parity_ok": (d.projection_parity_ok),
        "segment_integrity_ok": (d.segment_integrity_ok),
        "event_chain_valid": (d.event_chain.valid),
        "event_count": (d.event_chain.event_count),
        "event_head_seq": (d.event_chain.head_seq),
        "event_head_hash": (d.event_chain.head_event_hash_hex.clone()),
        "broken_at_seq": (d.event_chain.broken_at_seq.to_json()),
        "chain_reason": (d.event_chain.reason.as_deref().map(|s| r.redact_text(s)).to_json()),
        "redactor_self_test_ok": (d.redactor_self_test_ok),
        "issues": (issues.to_json()),
        "checked_at_ms": (cached.checked_at_ms),
        "elapsed_us": (cached.elapsed_us)
    })
}

fn lightweight_doctor_json(head_seq: u64, total_events: u64) -> JsonValue {
    json_obj!({
        "healthy": null,
        "status": "pending",
        "source": "lightweight",
        "stale": true,
        "full_check_pending": true,
        "permissions_ok": null,
        "wal_ok": null,
        "persisted_wal_bytes": null,
        "pending_wal_bytes": null,
        "projection_parity_ok": null,
        "segment_integrity_ok": null,
        "event_chain_valid": null,
        "event_count": total_events,
        "event_head_seq": head_seq,
        "event_head_hash": null,
        "broken_at_seq": null,
        "chain_reason": null,
        "redactor_self_test_ok": null,
        "issues": [],
        "checked_at_ms": null,
        "elapsed_us": 0u64
    })
}

fn non_empty_space_ids(store: &NormaStore) -> Result<Vec<String>, StoreError> {
    let mut rows: Vec<_> = store
        .list_spaces_summary()?
        .into_iter()
        .filter(|r| r.total_atoms > 0 || r.head_seq > 0)
        .map(|r| (r.total_atoms, r.space_id))
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(rows.into_iter().map(|(_, s)| s).collect())
}

impl NormaService<'_> {
    pub(crate) fn refresh_doctor_cache(store: &NormaStore, cache: &Mutex<Option<CachedDoctor>>) {
        let t0 = Instant::now();
        if let Ok(report) = store.doctor() {
            let fresh = CachedDoctor {
                head_seq: report.event_chain.head_seq,
                checked_at_ms: current_unix_ms(),
                elapsed_us: elapsed_us(t0),
                report,
            };
            if let Ok(mut guard) = cache.lock() {
                *guard = Some(fresh);
            }
        }
    }

    pub(crate) fn status_uds(
        &self,
        doctor_cache: &Mutex<Option<CachedDoctor>>,
        socket_path: &str,
    ) -> Result<(JsonValue, bool), ServiceError> {
        let t0 = Instant::now();
        self.req_perm(None, SpacePermission::Read)?;
        let st_one = |sp| StatusRequest {
            space_id: sp,
            limit: 1,
            ..StatusRequest::default()
        };
        let (global, snap) = (
            self.store.status(st_one(None))?,
            self.store.snapshot_stats()?,
        );
        let last_ev = self
            .store
            .inspect_events(None, None, 1)?
            .last()
            .map(|e| e.created_at_ms);
        let mut rows = Vec::new();
        for sp in non_empty_space_ids(self.store)?
            .into_iter()
            .filter(|s| self.caller.allows_space(s))
        {
            let st = self.store.status(st_one(Some(sp.clone())))?;
            if st.total_atoms > 0 || st.total_events > 0 || !st.prefix_hash.is_empty() {
                rows.push((sp, st));
            }
        }
        let now = current_unix_ms();
        let cached_opt = doctor_cache.lock().ok().and_then(|g| g.clone());
        let (doctor_val, needs_refresh) = match cached_opt {
            Some(c) => {
                let stale = c.head_seq != global.head_seq
                    || now.saturating_sub(c.checked_at_ms) >= DOCTOR_CACHE_TTL_MS;
                (doctor_json(&c, stale, stale), stale)
            }
            None => (
                lightweight_doctor_json(global.head_seq, global.total_events),
                true,
            ),
        };
        let spaces: Vec<JsonValue> = rows
            .iter()
            .map(|(sp, st)| {
                let c = |k: &str| st.counts_by_status.get(k).copied().unwrap_or(0);
                json_obj!({
                    "space_id": (sp.clone()),
                    "head_seq": (st.head_seq),
                    "prefix_epoch": (st.prefix_epoch),
                    "prefix_hash": (st.prefix_hash.clone()),
                    "total_atoms": (st.total_atoms),
                    "total_events": (st.total_events),
                    "active": (c("active")),
                    "quarantine": (c("quarantine")),
                    "contested": (c("contested")),
                    "drifted": (c("drifted")),
                    "superseded": (c("superseded")),
                    "tombstone": (c("tombstone")),
                    "counts_by_tier": (st.counts_by_tier.to_json())
                })
            })
            .collect();
        let all = self.caller.allow_all_spaces;
        let (h, atoms, blobs, evs, bs, bt, sc, act, delta, bidx) = if all {
            (
                global.head_seq,
                global.total_atoms,
                global.total_blobs,
                global.total_events,
                global.counts_by_status,
                global.counts_by_tier,
                snap.spaces_count,
                snap.total_active_atoms,
                snap.total_delta_entries,
                snap.total_blobs_indexed,
            )
        } else {
            let (h, a, e, bs, bt) = merge_status_rows(rows.iter().map(|(_, st)| st), true);
            let act = usize::try_from(bs.get("active").copied().unwrap_or(0)).unwrap_or(0);
            (h, a, 0, e, bs, bt, rows.len(), act, 0, 0)
        };
        let gh = if all { snap.global_head_seq } else { h };
        let mut root = BTreeMap::new();
        root.insert("service".into(), JsonValue::from("norma"));
        root.insert("version".into(), JsonValue::from(env!("CARGO_PKG_VERSION")));
        root.insert(
            "protocol_version".into(),
            JsonValue::from(MCP_PROTOCOL_VERSION),
        );
        root.insert("socket_path".into(), JsonValue::from(socket_path));
        root.insert("head_seq".into(), h.to_json());
        root.insert("total_atoms".into(), atoms.to_json());
        root.insert("total_blobs".into(), blobs.to_json());
        root.insert("total_events".into(), evs.to_json());
        root.insert(
            "last_event_at_ms".into(),
            all.then_some(last_ev).flatten().to_json(),
        );
        root.insert("counts_by_status".into(), bs.to_json());
        root.insert("counts_by_tier".into(), bt.to_json());
        root.insert("spaces".into(), JsonValue::Array(spaces));
        root.insert(
            "snapshot_stats".into(),
            json_obj!({
                "catalog_epoch": (snap.catalog_epoch),
                "global_head_seq": gh,
                "spaces_count": sc,
                "total_active_atoms": act,
                "total_delta_entries": delta,
                "total_blobs_indexed": bidx
            }),
        );
        root.insert("doctor".into(), doctor_val);
        root.insert("elapsed_us".into(), elapsed_us(t0).to_json());
        Ok((JsonValue::Object(root), needs_refresh))
    }
}
