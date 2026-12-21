use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use norma_core::compact_codec::deserialize_compact_json;
use norma_core::json::{FromJson, JsonError, JsonValue, ToJson, to_json_string};
use norma_core::{
    Atom, EventType, LifecycleState, RedactMode, Redactor, WitnessKind, redact_atom_kind,
};

use crate::epistemic::helpers::{redact_anchors, redact_scope_key};
pub use crate::epistemic::parity::{ProjectionParityReport, verify_projection_parity};
use crate::epistemic::{EpistemicError, EpistemicResult, EpistemicState};
use crate::frame_store::FrameRecord;
use crate::ledger::atom_codec::write_atom;
use crate::ledger::codec::{BinaryWriter, hex_decode_32, hex_encode};
use crate::ledger::{
    EventRecord, LedgerOp, LedgerPayload, StreamingMerkleHasher, compute_record_hash,
};

const JSONL_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportReport {
    pub event_count: u64,
    pub frame_count: u64,
    pub byte_len: u64,
    pub head_seq: u64,
    pub head_event_hash: [u8; 32],
    pub active_merkle_root: [u8; 32],
    pub stream_blake3: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReport {
    pub events_imported: u64,
    pub frames_imported: u64,
    pub spaces_count: usize,
    pub atoms_count: usize,
    pub active_merkle_root: [u8; 32],
    pub stream_blake3: [u8; 32],
    pub integrity_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct JsonlEventBody {
    event_seq: u64,
    event_id: String,
    space_id: String,
    atom_id: String,
    event_kind: EventType,
    actor_harness: String,
    actor_agent: String,
    session_id: String,
    read_cut_seq: u64,
    expected_rev: Option<u64>,
    resulting_rev: u64,
    witness_kind: WitnessKind,
    evidence_ref: String,
    causal_parents: Vec<u64>,
    payload: LedgerPayload,
    prev_hash_hex: String,
    event_hash_hex: String,
    created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct JsonlManifestBody {
    format_version: u32,
    space_filter: Option<String>,
    event_count: u64,
    frame_count: u64,
    head_seq: u64,
    head_event_hash_hex: String,
    active_merkle_root_hex: String,
    stream_blake3_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JsonlRecord {
    Event(Box<JsonlEventBody>),
    Frame(FrameRecord),
    Manifest(JsonlManifestBody),
}

impl JsonlEventBody {
    fn insert_fields(&self, m: &mut BTreeMap<String, JsonValue>) {
        m.insert("event_seq".into(), self.event_seq.to_json());
        m.insert("event_id".into(), self.event_id.to_json());
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("atom_id".into(), self.atom_id.to_json());
        m.insert("event_kind".into(), self.event_kind.to_json());
        m.insert("actor_harness".into(), self.actor_harness.to_json());
        m.insert("actor_agent".into(), self.actor_agent.to_json());
        m.insert("session_id".into(), self.session_id.to_json());
        m.insert("read_cut_seq".into(), self.read_cut_seq.to_json());
        m.insert("expected_rev".into(), self.expected_rev.to_json());
        m.insert("resulting_rev".into(), self.resulting_rev.to_json());
        m.insert("witness_kind".into(), self.witness_kind.to_json());
        m.insert("evidence_ref".into(), self.evidence_ref.to_json());
        m.insert("causal_parents".into(), self.causal_parents.to_json());
        m.insert("payload".into(), self.payload.to_json());
        m.insert("prev_hash_hex".into(), self.prev_hash_hex.to_json());
        m.insert("event_hash_hex".into(), self.event_hash_hex.to_json());
        m.insert("created_at_ms".into(), self.created_at_ms.to_json());
    }
}

impl FromJson for JsonlEventBody {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        use crate::native_db::json::{as_obj, opt_field, req_field};
        let m = as_obj(v, "JsonlEventBody")?;
        Ok(Self {
            event_seq: req_field(m, "event_seq", "JsonlEventBody")?,
            event_id: req_field(m, "event_id", "JsonlEventBody")?,
            space_id: req_field(m, "space_id", "JsonlEventBody")?,
            atom_id: req_field(m, "atom_id", "JsonlEventBody")?,
            event_kind: req_field(m, "event_kind", "JsonlEventBody")?,
            actor_harness: req_field(m, "actor_harness", "JsonlEventBody")?,
            actor_agent: req_field(m, "actor_agent", "JsonlEventBody")?,
            session_id: req_field(m, "session_id", "JsonlEventBody")?,
            read_cut_seq: req_field(m, "read_cut_seq", "JsonlEventBody")?,
            expected_rev: opt_field(m, "expected_rev", "JsonlEventBody")?,
            resulting_rev: req_field(m, "resulting_rev", "JsonlEventBody")?,
            witness_kind: req_field(m, "witness_kind", "JsonlEventBody")?,
            evidence_ref: req_field(m, "evidence_ref", "JsonlEventBody")?,
            causal_parents: req_field(m, "causal_parents", "JsonlEventBody")?,
            payload: req_field(m, "payload", "JsonlEventBody")?,
            prev_hash_hex: req_field(m, "prev_hash_hex", "JsonlEventBody")?,
            event_hash_hex: req_field(m, "event_hash_hex", "JsonlEventBody")?,
            created_at_ms: req_field(m, "created_at_ms", "JsonlEventBody")?,
        })
    }
}

impl JsonlManifestBody {
    fn insert_fields(&self, m: &mut BTreeMap<String, JsonValue>) {
        m.insert("format_version".into(), self.format_version.to_json());
        m.insert("space_filter".into(), self.space_filter.to_json());
        m.insert("event_count".into(), self.event_count.to_json());
        m.insert("frame_count".into(), self.frame_count.to_json());
        m.insert("head_seq".into(), self.head_seq.to_json());
        m.insert(
            "head_event_hash_hex".into(),
            self.head_event_hash_hex.to_json(),
        );
        m.insert(
            "active_merkle_root_hex".into(),
            self.active_merkle_root_hex.to_json(),
        );
        m.insert("stream_blake3_hex".into(), self.stream_blake3_hex.to_json());
    }
}

impl FromJson for JsonlManifestBody {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        use crate::native_db::json::{as_obj, opt_field, req_field};
        let m = as_obj(v, "JsonlManifestBody")?;
        Ok(Self {
            format_version: req_field(m, "format_version", "JsonlManifestBody")?,
            space_filter: opt_field(m, "space_filter", "JsonlManifestBody")?,
            event_count: req_field(m, "event_count", "JsonlManifestBody")?,
            frame_count: req_field(m, "frame_count", "JsonlManifestBody")?,
            head_seq: req_field(m, "head_seq", "JsonlManifestBody")?,
            head_event_hash_hex: req_field(m, "head_event_hash_hex", "JsonlManifestBody")?,
            active_merkle_root_hex: req_field(m, "active_merkle_root_hex", "JsonlManifestBody")?,
            stream_blake3_hex: req_field(m, "stream_blake3_hex", "JsonlManifestBody")?,
        })
    }
}

impl ToJson for JsonlRecord {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        match self {
            Self::Event(body) => {
                m.insert("record_type".into(), JsonValue::String("event".into()));
                body.insert_fields(&mut m);
            }
            Self::Frame(frame) => {
                if let JsonValue::Object(obj) = frame.to_json() {
                    m = obj;
                }
                m.insert("record_type".into(), JsonValue::String("frame".into()));
            }
            Self::Manifest(body) => {
                m.insert("record_type".into(), JsonValue::String("manifest".into()));
                body.insert_fields(&mut m);
            }
        }
        JsonValue::Object(m)
    }
}

impl FromJson for JsonlRecord {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        use crate::native_db::json::{as_obj, req_str};
        let m = as_obj(v, "JsonlRecord")?;
        let tag = m
            .get("record_type")
            .ok_or_else(|| JsonError::new("JsonlRecord: missing 'record_type'"))?;
        match req_str(tag, "JsonlRecord.record_type")? {
            "event" => Ok(Self::Event(Box::new(JsonlEventBody::from_json(v)?))),
            "frame" => Ok(Self::Frame(FrameRecord::from_json(v)?)),
            "manifest" => Ok(Self::Manifest(JsonlManifestBody::from_json(v)?)),
            other => Err(JsonError::new(format!(
                "invalid JsonlRecord record_type '{other}'"
            ))),
        }
    }
}

fn egress_redact_atom(atom: &Atom, r: &Redactor) -> Atom {
    let mut hits = Vec::new();
    let scope = redact_scope_key(&atom.scope, r, RedactMode::Redact, &mut hits)
        .unwrap_or_else(|_| atom.scope.clone());
    let kind = redact_atom_kind(&atom.kind, r, RedactMode::Redact)
        .map_or_else(|_| atom.kind.clone(), |(k, _)| k);
    let anchors = redact_anchors(&atom.anchors, r, RedactMode::Redact, &mut hits)
        .unwrap_or_else(|_| atom.anchors.clone());
    let mut out = atom.clone();
    out.scope = scope;
    out.kind = kind;
    out.anchors = anchors;
    out.subjects = if out.status == LifecycleState::Tombstone {
        Vec::new()
    } else {
        Atom::extract_subjects(&out.kind)
    };
    out
}

fn active_merkle_for_filter(state: &EpistemicState, space_filter: Option<&str>) -> [u8; 32] {
    let mut merkle = StreamingMerkleHasher::new();
    for atom in state.atoms().values() {
        if atom.status == LifecycleState::Active
            && space_filter.is_none_or(|sp| atom.space_id == sp)
        {
            let mut w = BinaryWriter::with_capacity(128);
            if write_atom(&mut w, atom).is_ok() {
                let mut h = blake3::Hasher::new();
                h.update(b"norma:active_atom:v1\0");
                h.update(&w.into_bytes());
                merkle.push(*h.finalize().as_bytes());
            }
        }
    }
    merkle.finalize()
}

pub fn export_jsonl(
    state: &EpistemicState,
    dest: &Path,
    space_filter: Option<&str>,
) -> EpistemicResult<ExportReport> {
    let file = File::create(dest)?;
    let mut writer = BufWriter::new(file);
    let report = export_jsonl_to_writer(state, &mut writer, space_filter)?;
    writer.flush()?;
    Ok(report)
}

pub fn export_jsonl_to_writer<W: Write>(
    state: &EpistemicState,
    mut writer: W,
    space_filter: Option<&str>,
) -> EpistemicResult<ExportReport> {
    let sp = space_filter.map(str::trim).filter(|s| !s.is_empty());
    let redactor = Redactor::global();

    let filtered: Vec<&EventRecord> = state
        .ledger()
        .records()
        .iter()
        .filter(|r| sp.is_none_or(|s| r.space_id == s))
        .collect();

    let mut last_ref_pos: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for (ev_idx, ev) in filtered.iter().enumerate() {
        for (op_idx, op) in ev.payload.ops.iter().enumerate() {
            if let LedgerOp::UpsertAtomRef { atom_id, .. } = op {
                last_ref_pos.insert(atom_id.as_str(), (ev_idx, op_idx));
            }
        }
    }

    let mut hasher = blake3::Hasher::new();
    let mut prev = [0u8; 32];
    let mut event_count = 0u64;
    let mut byte_len = 0u64;

    for (ev_idx, src) in filtered.iter().enumerate() {
        event_count = event_count.saturating_add(1);
        let mut ev = (*src).clone();
        ev.actor_harness = redactor.redact_text(&ev.actor_harness);
        ev.actor_agent = redactor.redact_text(&ev.actor_agent);
        ev.session_id = redactor.redact_text(&ev.session_id);
        ev.evidence_ref = redactor.redact_text(&ev.evidence_ref);
        ev.payload.note = ev.payload.note.as_deref().map(|n| redactor.redact_text(n));

        for (op_idx, op) in ev.payload.ops.iter_mut().enumerate() {
            if let LedgerOp::UpsertAtomRef { atom_id, .. } = op
                && last_ref_pos.get(atom_id.as_str()) == Some(&(ev_idx, op_idx))
                && let Some(live) = state.get_atom(atom_id)
            {
                *op = LedgerOp::UpsertAtom {
                    atom: Box::new(egress_redact_atom(live, redactor)),
                };
            }
        }

        ev.event_seq = event_count;
        ev.prev_hash = prev;
        ev.event_hash = compute_record_hash(&ev)?;
        prev = ev.event_hash;

        let record = JsonlRecord::Event(Box::new(JsonlEventBody {
            event_seq: ev.event_seq,
            event_id: ev.event_id,
            space_id: ev.space_id,
            atom_id: ev.atom_id,
            event_kind: ev.event_kind,
            actor_harness: ev.actor_harness,
            actor_agent: ev.actor_agent,
            session_id: ev.session_id,
            read_cut_seq: ev.read_cut_seq,
            expected_rev: ev.expected_rev,
            resulting_rev: ev.resulting_rev,
            witness_kind: ev.witness_kind,
            evidence_ref: ev.evidence_ref,
            causal_parents: ev.causal_parents,
            payload: ev.payload,
            prev_hash_hex: hex_encode(&ev.prev_hash),
            event_hash_hex: hex_encode(&ev.event_hash),
            created_at_ms: ev.created_at_ms,
        }));
        let line = format!("{}\n", to_json_string(&record.to_json()));
        hasher.update(line.as_bytes());
        writer.write_all(line.as_bytes())?;
        byte_len = byte_len.saturating_add(line.len() as u64);
    }

    let frames: Vec<&FrameRecord> = match sp {
        Some(space) => state.frames().frames_for_space(space),
        None => state.frames().all_frames(),
    };
    let mut frame_count = 0u64;
    for frame in frames {
        frame_count = frame_count.saturating_add(1);
        let line = format!(
            "{}\n",
            to_json_string(&JsonlRecord::Frame(frame.clone()).to_json())
        );
        hasher.update(line.as_bytes());
        writer.write_all(line.as_bytes())?;
        byte_len = byte_len.saturating_add(line.len() as u64);
    }

    let stream_blake3 = *hasher.finalize().as_bytes();
    let active_merkle_root = active_merkle_for_filter(state, sp);
    let manifest = JsonlRecord::Manifest(JsonlManifestBody {
        format_version: JSONL_FORMAT_VERSION,
        space_filter: sp.map(ToOwned::to_owned),
        event_count,
        frame_count,
        head_seq: event_count,
        head_event_hash_hex: hex_encode(&prev),
        active_merkle_root_hex: hex_encode(&active_merkle_root),
        stream_blake3_hex: hex_encode(&stream_blake3),
    });
    let manifest_line = format!("{}\n", to_json_string(&manifest.to_json()));
    writer.write_all(manifest_line.as_bytes())?;
    byte_len = byte_len.saturating_add(manifest_line.len() as u64);

    Ok(ExportReport {
        event_count,
        frame_count,
        byte_len,
        head_seq: event_count,
        head_event_hash: prev,
        active_merkle_root,
        stream_blake3,
    })
}

pub fn import_jsonl(src: &Path) -> EpistemicResult<(EpistemicState, ImportReport)> {
    let file = File::open(src)?;
    import_jsonl_from_reader(BufReader::new(file))
}

pub fn import_jsonl_from_reader<R: BufRead>(
    reader: R,
) -> EpistemicResult<(EpistemicState, ImportReport)> {
    let mut state = EpistemicState::new();
    let mut hasher = blake3::Hasher::new();
    let mut events_imported = 0u64;
    let mut frames_imported = 0u64;
    let mut manifest: Option<JsonlManifestBody> = None;

    for (line_idx, raw_line) in reader.lines().enumerate() {
        let line = raw_line?;
        if line.trim().is_empty() {
            continue;
        }
        let seq_hint = (line_idx as u64).saturating_add(1);
        let parsed: JsonlRecord =
            deserialize_compact_json(&line).map_err(|e| EpistemicError::CorruptLedger {
                seq: seq_hint,
                reason: format!("invalid jsonl record at line {seq_hint}: {e}"),
            })?;
        match parsed {
            JsonlRecord::Event(body) => {
                if manifest.is_some() {
                    return Err(EpistemicError::CorruptLedger {
                        seq: body.event_seq,
                        reason: "unexpected event record after manifest".into(),
                    });
                }
                hasher.update(line.as_bytes());
                hasher.update(b"\n");
                let prev_hash = hex_decode_32(&body.prev_hash_hex).map_err(|e| {
                    EpistemicError::CorruptLedger {
                        seq: body.event_seq,
                        reason: format!("invalid prev_hash_hex: {e}"),
                    }
                })?;
                let event_hash = hex_decode_32(&body.event_hash_hex).map_err(|e| {
                    EpistemicError::CorruptLedger {
                        seq: body.event_seq,
                        reason: format!("invalid event_hash_hex: {e}"),
                    }
                })?;
                let ev = EventRecord {
                    event_seq: body.event_seq,
                    event_id: body.event_id,
                    space_id: body.space_id,
                    atom_id: body.atom_id,
                    event_kind: body.event_kind,
                    actor_harness: body.actor_harness,
                    actor_agent: body.actor_agent,
                    session_id: body.session_id,
                    read_cut_seq: body.read_cut_seq,
                    expected_rev: body.expected_rev,
                    resulting_rev: body.resulting_rev,
                    witness_kind: body.witness_kind,
                    evidence_ref: body.evidence_ref,
                    causal_parents: body.causal_parents,
                    payload: body.payload,
                    prev_hash,
                    event_hash,
                    created_at_ms: body.created_at_ms,
                };
                let ops = ev.payload.ops.clone();
                let sp = ev.space_id.clone();
                let seq = ev.event_seq;
                let ts = ev.created_at_ms;
                state.ledger_mut().push_verified(ev).map_err(|e| {
                    EpistemicError::CorruptLedger {
                        seq,
                        reason: e.to_string(),
                    }
                })?;
                state.advance_space_head(&sp, seq, ts);
                state.apply_replay_ops(&ops, seq, ts);
                events_imported = events_imported.saturating_add(1);
            }
            JsonlRecord::Frame(frame) => {
                if manifest.is_some() {
                    return Err(EpistemicError::CorruptLedger {
                        seq: seq_hint,
                        reason: "unexpected frame record after manifest".into(),
                    });
                }
                hasher.update(line.as_bytes());
                hasher.update(b"\n");
                state.register_frame(frame)?;
                frames_imported = frames_imported.saturating_add(1);
            }
            JsonlRecord::Manifest(m) => {
                if manifest.is_some() {
                    return Err(EpistemicError::CorruptLedger {
                        seq: seq_hint,
                        reason: "duplicate jsonl manifest".into(),
                    });
                }
                manifest = Some(m);
            }
        }
    }

    let Some(m) = manifest else {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: "missing trailing jsonl manifest".into(),
        });
    };
    if m.format_version != JSONL_FORMAT_VERSION {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: format!("unsupported jsonl format_version {}", m.format_version),
        });
    }
    let stream_blake3 = *hasher.finalize().as_bytes();
    let expected_stream =
        hex_decode_32(&m.stream_blake3_hex).map_err(|e| EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: format!("invalid manifest stream_blake3_hex: {e}"),
        })?;
    if stream_blake3 != expected_stream {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: "jsonl stream_blake3 mismatch".into(),
        });
    }
    if m.event_count != events_imported || m.head_seq != state.ledger().head_seq() {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: "jsonl manifest event_count/head_seq mismatch".into(),
        });
    }
    if m.frame_count != frames_imported {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: "jsonl manifest frame_count mismatch".into(),
        });
    }
    let expected_head =
        hex_decode_32(&m.head_event_hash_hex).map_err(|e| EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: format!("invalid manifest head_event_hash_hex: {e}"),
        })?;
    if expected_head != state.ledger().head_hash() {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: "jsonl manifest head_event_hash mismatch".into(),
        });
    }
    let active_merkle_root = state.active_merkle_root();
    let expected_active =
        hex_decode_32(&m.active_merkle_root_hex).map_err(|e| EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: format!("invalid manifest active_merkle_root_hex: {e}"),
        })?;
    if active_merkle_root != expected_active {
        return Err(EpistemicError::CorruptLedger {
            seq: events_imported,
            reason: "jsonl manifest active_merkle_root mismatch".into(),
        });
    }
    let report = ImportReport {
        events_imported,
        frames_imported,
        spaces_count: state.spaces().len(),
        atoms_count: state.atoms().len(),
        active_merkle_root,
        stream_blake3,
        integrity_ok: true,
    };
    Ok((state, report))
}
