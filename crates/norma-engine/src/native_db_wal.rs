use norma_core::compact_codec::{compress_frame, decompress_frame, deserialize_compact_json};
use norma_core::json::FromJson;

#[path = "native_db_meta.rs"]
mod meta;
#[path = "native_db_wal_gseq.rs"]
mod wal_gseq;
#[path = "native_db_wal_io.rs"]
mod wal_io;
#[path = "native_db_wal_recover.rs"]
mod wal_recover;
#[path = "native_db_wal_req.rs"]
mod wal_req;
#[path = "native_db_wal_shard.rs"]
pub(crate) mod wal_shard;

pub(crate) use meta::{LazyMetaIndex, NativeDbMeta, bloom_may_contain, build_space_bloom};
pub(crate) use wal_io::probe_ring_wal_empty_header;
pub use wal_io::{
    RingWal, RingWalHeader, SPACE_WAL_DEFAULT_BYTES, WAL_RING_DATA_CAP, WAL_RING_FILE_BYTES,
    WAL_RING_FRAME_HEADER_SIZE, WAL_RING_HEADER_SIZE, WAL_RING_MAGIC, WAL_RING_VERSION,
    encoded_batch_bytes, encoded_frame_bytes,
};
pub(crate) use wal_req::{
    can_encode_committed_without_clone, read_assert_req_bin, write_assert_req_bin,
    write_committed_assert_bin,
};
pub use wal_shard::{
    EngineDurabilityMode, GLOBAL_SEQ_FILE_NAME, GLOBAL_SEQ_MAGIC, GLOBAL_SEQ_STUB_BYTES,
    GlobalSeqLog, GlobalSeqStub, SpaceWalShard, StrictWalTicket, WAL_SHARDS_DIR_NAME,
};

use crate::epistemic::{AssertRequest, EpistemicResult, FeedbackRequest, TransitionRequest};
use crate::error::EngineError;
use crate::frame_store::{FrameRecord, read_frame_record, write_frame_record};
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::native_db::aux::{
    AuxIdempotencyReceipt, read_blob_meta, read_core_event, read_feedback_req_bin,
    read_idempotency_receipt, read_synopsis, read_transition_req_bin, write_blob_meta,
    write_core_event, write_feedback_req_bin, write_idempotency_receipt, write_synopsis,
    write_transition_req_bin,
};

pub(crate) const WAL_KIND_ASSERT: u16 = 1;
pub(crate) const WAL_KIND_TRANSITION: u16 = 2;
pub(crate) const WAL_KIND_FEEDBACK: u16 = 3;
pub(crate) const WAL_KIND_FRAME: u16 = 4;
pub(crate) const WAL_KIND_PUT_BLOB: u16 = 5;
pub(crate) const WAL_KIND_SWEEP_BLOBS: u16 = 6;
pub(crate) const WAL_KIND_HYPEREDGE: u16 = 7;
pub(crate) const WAL_KIND_ASSERT_BATCH: u16 = 8;
pub(crate) const WAL_KIND_ASSERT_BIN: u16 = 9;
pub(crate) const WAL_KIND_PUT_BLOB_COMP: u16 = 10;
pub(crate) const WAL_KIND_PUT_BLOBS_BATCH: u16 = 11;
pub(crate) const WAL_KIND_ASSERT_BATCH_RAW: u16 = 12;
pub(crate) const WAL_KIND_AUX_BLOB_META: u16 = 13;
pub(crate) const WAL_KIND_AUX_IDEMPOTENCY: u16 = 14;
pub(crate) const WAL_KIND_AUX_SPACE_PREFIX: u16 = 15;
pub(crate) const WAL_KIND_AUX_SYNOPSIS: u16 = 16;
pub(crate) const WAL_KIND_AUX_GLOBAL_CURSOR: u16 = 17;
pub(crate) const WAL_KIND_TRANSITION_BIN: u16 = 18;
pub(crate) const WAL_KIND_FEEDBACK_BIN: u16 = 19;
pub(crate) const WAL_KIND_AUX_IDEMPOTENCY_BIN: u16 = 20;

const BLOB_COMP_THRESHOLD: usize = 128;

#[derive(Clone, Debug)]
pub(crate) enum WalOp {
    AssertAtom(Box<AssertRequest>),
    AssertBatch(Vec<AssertRequest>),
    TransitionAtom(Box<TransitionRequest>),
    ApplyFeedback(Box<FeedbackRequest>),
    RecordFrame(Box<FrameRecord>),
    PutBlob {
        space_id: String,
        created_at_ms: i64,
        payload: Vec<u8>,
    },
    PutBlobsBatch(Vec<(String, i64, Vec<u8>)>),
    SweepBlobs {
        removed_ids: Vec<String>,
    },
    AddHyperEdge {
        space_id: String,
        src_atom_id: String,
        relation: String,
        dst_atom_id: String,
        weight_q16: u16,
    },
    AuxBlobMeta {
        space_id: String,
        meta: Box<norma_core::BlobMeta>,
        is_utf8: bool,
    },
    AuxIdempotency {
        key: String,
        receipt: AuxIdempotencyReceipt,
    },
    AuxSpacePrefix {
        space_id: String,
        epoch: u32,
        prefix_hash: String,
    },
    AuxSynopsis {
        space_id: String,
        synopsis: Box<norma_core::DocumentSynopsis>,
    },
    AuxGlobalCursor {
        record: Box<norma_core::EventRecord>,
        engine_seq: u64,
        engine_event_count: u64,
    },
}

fn decode_json_payload<T: FromJson>(bytes: &[u8]) -> EpistemicResult<T> {
    let raw = decompress_frame(bytes).map_err(|e| EngineError::Codec(e.to_string()))?;
    let json = std::str::from_utf8(&raw).map_err(|_| EngineError::InvalidUtf8)?;
    deserialize_compact_json(json).map_err(|e| EngineError::Codec(e.to_string()).into())
}

pub(crate) fn finalize_assert_batch_wal(
    count: usize,
    raw_items_bytes: &[u8],
    compress: bool,
) -> EpistemicResult<(u16, Vec<u8>)> {
    let mut w = BinaryWriter::with_capacity(raw_items_bytes.len().saturating_add(16));
    w.write_len(count)?;
    let mut full = w.into_bytes();
    full.extend_from_slice(raw_items_bytes);
    if compress {
        Ok((WAL_KIND_ASSERT_BATCH, compress_frame(&full)))
    } else {
        Ok((WAL_KIND_ASSERT_BATCH_RAW, full))
    }
}

fn decode_assert_batch_raw(raw: &[u8]) -> EpistemicResult<Vec<AssertRequest>> {
    let mut r = BinaryReader::new(raw);
    let count = r.read_len(1)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_assert_req_bin(&mut r)?);
    }
    r.finish()?;
    Ok(out)
}

fn decode_assert_batch(bytes: &[u8]) -> EpistemicResult<Vec<AssertRequest>> {
    let raw = decompress_frame(bytes).map_err(|e| EngineError::Codec(e.to_string()))?;
    decode_assert_batch_raw(&raw)
}

pub(crate) fn encode_put_blob_wal(
    space_id: &str,
    created_at_ms: i64,
    payload: &[u8],
) -> EpistemicResult<(u16, Vec<u8>)> {
    if payload.len() >= BLOB_COMP_THRESHOLD {
        let compressed = compress_frame(payload);
        let mut w = BinaryWriter::with_capacity(compressed.len().saturating_add(48));
        w.write_str(space_id)?;
        w.write_i64(created_at_ms);
        w.write_u8(1);
        w.write_bytes(&compressed)?;
        return Ok((WAL_KIND_PUT_BLOB_COMP, w.into_bytes()));
    }
    let mut w = BinaryWriter::with_capacity(payload.len().saturating_add(48));
    w.write_str(space_id)?;
    w.write_i64(created_at_ms);
    w.write_bytes(payload)?;
    Ok((WAL_KIND_PUT_BLOB, w.into_bytes()))
}

pub(crate) fn encode_put_blobs_batch_wal(
    items: &[(&str, i64, &[u8])],
) -> EpistemicResult<(u16, Vec<u8>)> {
    let raw_est: usize = items
        .iter()
        .map(|(sp, _, p)| sp.len().saturating_add(p.len()).saturating_add(16))
        .sum();
    let mut w = BinaryWriter::with_capacity(raw_est.saturating_add(16));
    w.write_len(items.len())?;
    for &(sp, ts, payload) in items {
        w.write_str(sp)?;
        w.write_i64(ts);
        w.write_bytes(payload)?;
    }
    Ok((WAL_KIND_PUT_BLOBS_BATCH, compress_frame(&w.into_bytes())))
}

pub(crate) fn encode_wal_op(op: &WalOp) -> EpistemicResult<(u16, Vec<u8>)> {
    match op {
        WalOp::AssertAtom(req) => {
            let mut w = BinaryWriter::with_capacity(192);
            write_assert_req_bin(&mut w, req.as_ref())?;
            Ok((WAL_KIND_ASSERT_BIN, w.into_bytes()))
        }
        WalOp::AssertBatch(reqs) => {
            let mut w = BinaryWriter::with_capacity(reqs.len().saturating_mul(96) + 32);
            w.write_len(reqs.len())?;
            for req in reqs {
                write_assert_req_bin(&mut w, req)?;
            }
            Ok((WAL_KIND_ASSERT_BATCH, compress_frame(&w.into_bytes())))
        }
        WalOp::TransitionAtom(req) => {
            let mut w = BinaryWriter::with_capacity(192);
            write_transition_req_bin(&mut w, req.as_ref())?;
            Ok((WAL_KIND_TRANSITION_BIN, w.into_bytes()))
        }
        WalOp::ApplyFeedback(req) => {
            let mut w = BinaryWriter::with_capacity(192);
            write_feedback_req_bin(&mut w, req.as_ref())?;
            Ok((WAL_KIND_FEEDBACK_BIN, w.into_bytes()))
        }
        WalOp::RecordFrame(frame) => {
            let mut w = BinaryWriter::with_capacity(128);
            write_frame_record(&mut w, frame)?;
            Ok((WAL_KIND_FRAME, w.into_bytes()))
        }
        WalOp::PutBlob {
            space_id,
            created_at_ms,
            payload,
        } => encode_put_blob_wal(space_id, *created_at_ms, payload),
        WalOp::PutBlobsBatch(items) => {
            let refs: Vec<(&str, i64, &[u8])> = items
                .iter()
                .map(|(sp, ts, p)| (sp.as_str(), *ts, p.as_slice()))
                .collect();
            encode_put_blobs_batch_wal(&refs)
        }
        WalOp::SweepBlobs { removed_ids } => {
            let mut w = BinaryWriter::with_capacity(removed_ids.len().saturating_mul(66));
            w.write_str_vec(removed_ids)?;
            Ok((WAL_KIND_SWEEP_BLOBS, w.into_bytes()))
        }
        WalOp::AddHyperEdge {
            space_id,
            src_atom_id,
            relation,
            dst_atom_id,
            weight_q16,
        } => {
            let mut w = BinaryWriter::with_capacity(96);
            w.write_str(space_id)?;
            w.write_str(src_atom_id)?;
            w.write_str(relation)?;
            w.write_str(dst_atom_id)?;
            w.write_u16_le(*weight_q16);
            Ok((WAL_KIND_HYPEREDGE, w.into_bytes()))
        }
        WalOp::AuxBlobMeta {
            space_id,
            meta,
            is_utf8,
        } => {
            let mut w = BinaryWriter::with_capacity(128);
            w.write_str(space_id)?;
            write_blob_meta(&mut w, meta)?;
            w.write_bool(*is_utf8);
            Ok((WAL_KIND_AUX_BLOB_META, w.into_bytes()))
        }
        WalOp::AuxIdempotency { key, receipt } => {
            let mut w = BinaryWriter::with_capacity(key.len() + 72);
            w.write_str(key)?;
            write_idempotency_receipt(&mut w, receipt);
            Ok((WAL_KIND_AUX_IDEMPOTENCY_BIN, w.into_bytes()))
        }
        WalOp::AuxSpacePrefix {
            space_id,
            epoch,
            prefix_hash,
        } => {
            let mut w = BinaryWriter::with_capacity(96);
            w.write_str(space_id)?;
            w.write_u32(*epoch);
            w.write_str(prefix_hash)?;
            Ok((WAL_KIND_AUX_SPACE_PREFIX, w.into_bytes()))
        }
        WalOp::AuxSynopsis { space_id, synopsis } => {
            let mut w = BinaryWriter::with_capacity(256);
            w.write_str(space_id)?;
            write_synopsis(&mut w, synopsis)?;
            Ok((WAL_KIND_AUX_SYNOPSIS, w.into_bytes()))
        }
        WalOp::AuxGlobalCursor {
            record,
            engine_seq,
            engine_event_count,
        } => {
            let mut w = BinaryWriter::with_capacity(256);
            write_core_event(&mut w, record)?;
            w.write_u64(*engine_seq);
            w.write_u64(*engine_event_count);
            Ok((WAL_KIND_AUX_GLOBAL_CURSOR, w.into_bytes()))
        }
    }
}

pub(crate) fn decode_wal_op(frame_kind: u16, payload: &[u8]) -> EpistemicResult<WalOp> {
    match frame_kind {
        WAL_KIND_ASSERT => Ok(WalOp::AssertAtom(Box::new(decode_json_payload(payload)?))),
        WAL_KIND_ASSERT_BIN => {
            let mut r = BinaryReader::new(payload);
            let req = read_assert_req_bin(&mut r)?;
            r.finish()?;
            Ok(WalOp::AssertAtom(Box::new(req)))
        }
        WAL_KIND_ASSERT_BATCH => Ok(WalOp::AssertBatch(decode_assert_batch(payload)?)),
        WAL_KIND_ASSERT_BATCH_RAW => Ok(WalOp::AssertBatch(decode_assert_batch_raw(payload)?)),
        WAL_KIND_TRANSITION => Ok(WalOp::TransitionAtom(Box::new(decode_json_payload(
            payload,
        )?))),
        WAL_KIND_TRANSITION_BIN => {
            let mut r = BinaryReader::new(payload);
            let req = read_transition_req_bin(&mut r)?;
            r.finish()?;
            Ok(WalOp::TransitionAtom(Box::new(req)))
        }
        WAL_KIND_FEEDBACK => Ok(WalOp::ApplyFeedback(Box::new(decode_json_payload(
            payload,
        )?))),
        WAL_KIND_FEEDBACK_BIN => {
            let mut r = BinaryReader::new(payload);
            let req = read_feedback_req_bin(&mut r)?;
            r.finish()?;
            Ok(WalOp::ApplyFeedback(Box::new(req)))
        }
        WAL_KIND_FRAME => {
            let mut r = BinaryReader::new(payload);
            let frame = read_frame_record(&mut r)?;
            r.finish()?;
            Ok(WalOp::RecordFrame(Box::new(frame)))
        }
        WAL_KIND_PUT_BLOB => {
            let mut r = BinaryReader::new(payload);
            let space_id = r.read_str()?;
            let created_at_ms = r.read_i64()?;
            let data = r.read_bytes()?;
            r.finish()?;
            Ok(WalOp::PutBlob {
                space_id,
                created_at_ms,
                payload: data,
            })
        }
        WAL_KIND_PUT_BLOB_COMP => {
            let mut r = BinaryReader::new(payload);
            let space_id = r.read_str()?;
            let created_at_ms = r.read_i64()?;
            let comp_flag = r.read_u8()?;
            let raw_field = r.read_bytes()?;
            r.finish()?;
            let data = match comp_flag {
                1 => decompress_frame(&raw_field)
                    .map_err(|e| EngineError::Codec(e.to_string()))?
                    .into_owned(),
                0 => raw_field,
                f => return Err(EngineError::Codec(format!("invalid blob comp flag {f}")).into()),
            };
            Ok(WalOp::PutBlob {
                space_id,
                created_at_ms,
                payload: data,
            })
        }
        WAL_KIND_PUT_BLOBS_BATCH => {
            let raw = decompress_frame(payload).map_err(|e| EngineError::Codec(e.to_string()))?;
            let mut r = BinaryReader::new(&raw);
            let count = r.read_len(1)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                let space_id = r.read_str()?;
                let created_at_ms = r.read_i64()?;
                let data = r.read_bytes()?;
                items.push((space_id, created_at_ms, data));
            }
            r.finish()?;
            Ok(WalOp::PutBlobsBatch(items))
        }
        WAL_KIND_SWEEP_BLOBS => {
            let mut r = BinaryReader::new(payload);
            let removed_ids = r.read_str_vec()?;
            r.finish()?;
            Ok(WalOp::SweepBlobs { removed_ids })
        }
        WAL_KIND_HYPEREDGE => {
            let mut r = BinaryReader::new(payload);
            let space_id = r.read_str()?;
            let src_atom_id = r.read_str()?;
            let relation = r.read_str()?;
            let dst_atom_id = r.read_str()?;
            let weight_q16 = r.read_u16_le()?;
            r.finish()?;
            Ok(WalOp::AddHyperEdge {
                space_id,
                src_atom_id,
                relation,
                dst_atom_id,
                weight_q16,
            })
        }
        WAL_KIND_AUX_BLOB_META => {
            let mut r = BinaryReader::new(payload);
            let space_id = r.read_str()?;
            let meta = read_blob_meta(&mut r)?;
            let is_utf8 = r.read_bool()?;
            r.finish()?;
            Ok(WalOp::AuxBlobMeta {
                space_id,
                meta: Box::new(meta),
                is_utf8,
            })
        }
        WAL_KIND_AUX_IDEMPOTENCY => {
            let mut r = BinaryReader::new(payload);
            let key = r.read_str()?;
            let response_json = r.read_str()?;
            r.finish()?;
            Ok(WalOp::AuxIdempotency {
                key,
                receipt: AuxIdempotencyReceipt {
                    status_code: 200,
                    atom_id: [0u8; 16],
                    rev: 0,
                    body_digest: *blake3::hash(response_json.as_bytes()).as_bytes(),
                },
            })
        }
        WAL_KIND_AUX_IDEMPOTENCY_BIN => {
            let mut r = BinaryReader::new(payload);
            let key = r.read_str()?;
            let receipt = read_idempotency_receipt(&mut r)?;
            r.finish()?;
            Ok(WalOp::AuxIdempotency { key, receipt })
        }
        WAL_KIND_AUX_SPACE_PREFIX => {
            let mut r = BinaryReader::new(payload);
            let space_id = r.read_str()?;
            let epoch = r.read_u32()?;
            let prefix_hash = r.read_str()?;
            r.finish()?;
            Ok(WalOp::AuxSpacePrefix {
                space_id,
                epoch,
                prefix_hash,
            })
        }
        WAL_KIND_AUX_SYNOPSIS => {
            let mut r = BinaryReader::new(payload);
            let space_id = r.read_str()?;
            let synopsis = read_synopsis(&mut r)?;
            r.finish()?;
            Ok(WalOp::AuxSynopsis {
                space_id,
                synopsis: Box::new(synopsis),
            })
        }
        WAL_KIND_AUX_GLOBAL_CURSOR => {
            let mut r = BinaryReader::new(payload);
            let record = read_core_event(&mut r)?;
            let engine_seq = r.read_u64()?;
            let engine_event_count = r.read_u64()?;
            r.finish()?;
            Ok(WalOp::AuxGlobalCursor {
                record: Box::new(record),
                engine_seq,
                engine_event_count,
            })
        }
        other => Err(EngineError::Codec(format!("unknown wal frame_kind {other}")).into()),
    }
}
