use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson, write_json_escaped_str};

use crate::epistemic::parity::ProjectionParityReport;
use crate::epistemic::{
    AssertResponse, FeedbackResponse, SpaceMeta, SupersessionEdge, TransitionResponse,
};
use crate::frame_store::FrameRecord;
use crate::jsonl_io::{ExportReport, ImportReport};
use crate::ledger::ChainVerifyReport;
use crate::native_db::aux::AuxBlobRecord;
use crate::native_db::blobs::{BlobRecordMeta, BlobSlice, BlobSweepReport};
use crate::native_db::space::{RecallMatch, ResolvedChainHop, ResolvedRelationChain, SpaceSummary};
use crate::native_db::{BackupReport, CheckpointReport, DoctorReport, NativeDbStats};
use crate::sheaf::SheafConsistencyReport;

pub(crate) fn as_obj<'a>(
    v: &'a JsonValue,
    ty: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, JsonError> {
    v.as_object()
        .ok_or_else(|| JsonError::new(format!("expected object for {ty}")))
}

pub(crate) fn req_str<'a>(v: &'a JsonValue, ty: &str) -> Result<&'a str, JsonError> {
    v.as_str()
        .ok_or_else(|| JsonError::new(format!("expected string for {ty}")))
}

pub(crate) fn req_field<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<T, JsonError> {
    let val = map
        .get(key)
        .ok_or_else(|| JsonError::new(format!("missing field '{key}' on {ty}")))?;
    T::from_json(val).map_err(|e| JsonError::new(format!("{ty}.{key}: {e}")))
}

pub(crate) fn opt_field<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<Option<T>, JsonError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => T::from_json(val)
            .map(Some)
            .map_err(|e| JsonError::new(format!("{ty}.{key}: {e}"))),
    }
}

pub(crate) fn write_field<T: ToJson>(out: &mut String, first: &mut bool, key: &str, val: &T) {
    if !*first {
        out.push(',');
    }
    *first = false;
    write_json_escaped_str(out, key);
    out.push(':');
    val.write_json(out);
}

pub(crate) fn write_opt_skip_none<T: ToJson>(
    out: &mut String,
    first: &mut bool,
    key: &str,
    val: &Option<T>,
) {
    if let Some(inner) = val {
        write_field(out, first, key, inner);
    }
}

macro_rules! engine_json_struct {
    ($ty:ty, $name:literal { $($field:ident),+ $(,)? }) => {
        impl ToJson for $ty {
            fn to_json(&self) -> JsonValue {
                let mut map = BTreeMap::new();
                $(
                    map.insert(stringify!($field).to_owned(), self.$field.to_json());
                )+
                JsonValue::Object(map)
            }

            fn write_json(&self, out: &mut String) {
                out.push('{');
                let mut first = true;
                $(
                    write_field(out, &mut first, stringify!($field), &self.$field);
                )+
                out.push('}');
            }
        }

        impl FromJson for $ty {
            fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
                let map = as_obj(v, $name)?;
                Ok(Self {
                    $(
                        $field: req_field(map, stringify!($field), $name)?,
                    )+
                })
            }
        }
    };
}

pub(crate) use engine_json_struct;

engine_json_struct!(CheckpointReport, "CheckpointReport" {
    checkpoint_seq, spaces_written, segment_bytes, blobs_bytes, merkle_root, wal_bytes_reclaimed
});
engine_json_struct!(DoctorReport, "DoctorReport" {
    healthy, permissions_ok, segment_ok, wal_ok, persisted_wal_bytes, pending_wal_bytes,
    event_chain, projection_parity_ok, redactor_self_test_ok, issues
});
engine_json_struct!(NativeDbStats, "NativeDbStats" {
    total_spaces, materialized_spaces, wal_bytes, wal_threshold_bytes, last_checkpoint_seq,
    checkpoints_completed, wal_recovery_truncated_bytes, segment_bytes_read, blob_count,
    blob_raw_bytes, blob_packed_bytes
});
engine_json_struct!(SpaceSummary, "SpaceSummary" {
    space_id, head_seq, atom_count, active_atom_count, event_count, frame_count, created_at_ms
});
engine_json_struct!(RecallMatch, "RecallMatch" { atom, score, doc_id });
engine_json_struct!(ResolvedChainHop, "ResolvedChainHop" {
    subject, relation, object, atom_id, atom_idx, tx_seq
});
engine_json_struct!(ResolvedRelationChain, "ResolvedRelationChain" {
    start_subject, final_object, hops
});
engine_json_struct!(BlobSlice, "BlobSlice" {
    blob_id, offset, total_len, data, truncated
});
engine_json_struct!(BlobSweepReport, "BlobSweepReport" {
    total_before, referenced_count, swept_count, bytes_reclaimed
});
engine_json_struct!(ChainVerifyReport, "ChainVerifyReport" {
    valid, event_count, head_seq, head_event_hash, broken_at_seq, reason
});
engine_json_struct!(ExportReport, "ExportReport" {
    event_count, frame_count, byte_len, head_seq, head_event_hash, active_merkle_root, stream_blake3
});
engine_json_struct!(ImportReport, "ImportReport" {
    events_imported, frames_imported, spaces_count, atoms_count, active_merkle_root,
    stream_blake3, integrity_ok
});
engine_json_struct!(FrameRecord, "FrameRecord" {
    frame_id, space_id, session_id, epoch_num, epoch_base_seq, read_seq, prefix_hash,
    pinned_atoms, delta_exposed, used_tokens, budget_tokens, created_at_ms, expires_at_ms
});
engine_json_struct!(SheafConsistencyReport, "SheafConsistencyReport" {
    total_energy_q16, conflict_hyperedges, consistent
});
engine_json_struct!(ProjectionParityReport, "ProjectionParityReport" {
    parity_ok, events_replayed, live_atom_count, replayed_atom_count, live_active_atom_count,
    replayed_active_atom_count, live_active_merkle_root, replayed_active_merkle_root,
    live_ledger_merkle_root, replayed_ledger_merkle_root, first_mismatch
});
engine_json_struct!(SpaceMeta, "SpaceMeta" {
    space_id, head_seq, prefix_epoch, prefix_hash, created_at_ms
});
engine_json_struct!(SupersessionEdge, "SupersessionEdge" {
    old_atom_id, new_atom_id, relation, event_seq, created_at_ms
});
engine_json_struct!(AssertResponse, "AssertResponse" {
    event_seq, atom, cas_etag, merged_existing, superseded_ids, contested_conflict_group,
    redact_hits
});
engine_json_struct!(TransitionResponse, "TransitionResponse" {
    event_seq, atom, tombstoned_atoms
});
engine_json_struct!(FeedbackResponse, "FeedbackResponse" {
    event_seq, frame_id, cited_updated, rent_charged, auto_quarantined
});

impl ToJson for BackupReport {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "dest_dir".into(),
            JsonValue::String(self.dest_dir.to_string_lossy().into_owned()),
        );
        map.insert("segment_bytes".into(), self.segment_bytes.to_json());
        map.insert("blobs_bytes".into(), self.blobs_bytes.to_json());
        map.insert("space_count".into(), self.space_count.to_json());
        map.insert("checkpoint_seq".into(), self.checkpoint_seq.to_json());
        map.insert("merkle_root".into(), self.merkle_root.to_json());
        map.insert("integrity_ok".into(), self.integrity_ok.to_json());
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        let dest = self.dest_dir.to_string_lossy();
        write_field(out, &mut first, "dest_dir", &dest.as_ref());
        write_field(out, &mut first, "segment_bytes", &self.segment_bytes);
        write_field(out, &mut first, "blobs_bytes", &self.blobs_bytes);
        write_field(out, &mut first, "space_count", &self.space_count);
        write_field(out, &mut first, "checkpoint_seq", &self.checkpoint_seq);
        write_field(out, &mut first, "merkle_root", &self.merkle_root);
        write_field(out, &mut first, "integrity_ok", &self.integrity_ok);
        out.push('}');
    }
}

impl FromJson for BackupReport {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "BackupReport")?;
        let dest: String = req_field(map, "dest_dir", "BackupReport")?;
        Ok(Self {
            dest_dir: PathBuf::from(dest),
            segment_bytes: req_field(map, "segment_bytes", "BackupReport")?,
            blobs_bytes: req_field(map, "blobs_bytes", "BackupReport")?,
            space_count: req_field(map, "space_count", "BackupReport")?,
            checkpoint_seq: req_field(map, "checkpoint_seq", "BackupReport")?,
            merkle_root: req_field(map, "merkle_root", "BackupReport")?,
            integrity_ok: req_field(map, "integrity_ok", "BackupReport")?,
        })
    }
}

fn btreeset_to_json(set: &BTreeSet<String>) -> JsonValue {
    JsonValue::Array(set.iter().map(ToJson::to_json).collect())
}

fn write_btreeset(out: &mut String, set: &BTreeSet<String>) {
    out.push('[');
    for (i, s) in set.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        s.write_json(out);
    }
    out.push(']');
}

fn btreeset_from_json(v: &JsonValue, ctx: &str) -> Result<BTreeSet<String>, JsonError> {
    let arr = v
        .as_array()
        .ok_or_else(|| JsonError::new(format!("expected array for {ctx}")))?;
    let mut set = BTreeSet::new();
    for item in arr {
        set.insert(String::from_json(item)?);
    }
    Ok(set)
}

impl ToJson for BlobRecordMeta {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("blob_id".into(), self.blob_id.to_json());
        map.insert("raw_len".into(), self.raw_len.to_json());
        map.insert("created_at_ms".into(), self.created_at_ms.to_json());
        map.insert("last_accessed_ms".into(), self.last_accessed_ms.to_json());
        map.insert("spaces".into(), btreeset_to_json(&self.spaces));
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "blob_id", &self.blob_id);
        write_field(out, &mut first, "raw_len", &self.raw_len);
        write_field(out, &mut first, "created_at_ms", &self.created_at_ms);
        write_field(out, &mut first, "last_accessed_ms", &self.last_accessed_ms);
        out.push_str(",\"spaces\":");
        write_btreeset(out, &self.spaces);
        out.push('}');
    }
}

impl FromJson for BlobRecordMeta {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "BlobRecordMeta")?;
        let spaces_val = map
            .get("spaces")
            .ok_or_else(|| JsonError::new("missing field 'spaces' on BlobRecordMeta"))?;
        Ok(Self {
            blob_id: req_field(map, "blob_id", "BlobRecordMeta")?,
            raw_len: req_field(map, "raw_len", "BlobRecordMeta")?,
            created_at_ms: req_field(map, "created_at_ms", "BlobRecordMeta")?,
            last_accessed_ms: req_field(map, "last_accessed_ms", "BlobRecordMeta")?,
            spaces: btreeset_from_json(spaces_val, "BlobRecordMeta.spaces")?,
        })
    }
}

impl ToJson for AuxBlobRecord {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("meta".into(), self.meta.to_json());
        map.insert("spaces".into(), btreeset_to_json(&self.spaces));
        map.insert("is_utf8".into(), self.is_utf8.to_json());
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "meta", &self.meta);
        out.push_str(",\"spaces\":");
        write_btreeset(out, &self.spaces);
        write_field(out, &mut first, "is_utf8", &self.is_utf8);
        out.push('}');
    }
}

impl FromJson for AuxBlobRecord {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "AuxBlobRecord")?;
        let spaces_val = map
            .get("spaces")
            .ok_or_else(|| JsonError::new("missing field 'spaces' on AuxBlobRecord"))?;
        Ok(Self {
            meta: req_field(map, "meta", "AuxBlobRecord")?,
            spaces: btreeset_from_json(spaces_val, "AuxBlobRecord.spaces")?,
            is_utf8: req_field(map, "is_utf8", "AuxBlobRecord")?,
        })
    }
}
