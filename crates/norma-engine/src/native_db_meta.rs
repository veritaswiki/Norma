use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use norma_core::compact_codec::decompress_frame;

use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::fs_perm::atomic_write_0600_opts;
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::native_db::space::SpaceSummary;

const META_MAGIC: [u8; 4] = *b"NMM1";
const META_VERSION_V1: u16 = 1;
const META_VERSION_V2: u16 = 2;
const META_VERSION_V3: u16 = 3;
const META_VERSION_V4: u16 = 4;
const META_VERSION_V5: u16 = 5;
const META_V2_FIXED_HEADER: usize = 82;
const BLOOM_PROBES: u64 = 8;
const BLOOM_MIN_BYTES: usize = 16;
const BLOOM_MAX_BYTES: usize = 16_384;

pub(crate) struct FastMetaHeader {
    pub(crate) space_summaries: BTreeMap<String, SpaceSummary>,
    pub(crate) frame_spaces: BTreeMap<String, String>,
    pub(crate) has_lazy_atoms: bool,
    pub(crate) blob_stats: Option<(usize, usize, usize)>,
    pub(crate) meta_checkpoint_seq: u64,
}

pub(crate) enum LazyMetaIndex {
    Blooms(BTreeMap<String, Vec<u8>>),
    AtomSpaces(BTreeMap<String, String>),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NativeDbMeta {
    pub(crate) segment_seq: u64,
    pub(crate) checkpoint_seq: u64,
    pub(crate) merkle_root: [u8; 32],
    pub(crate) space_summaries: BTreeMap<String, SpaceSummary>,
    pub(crate) frame_spaces: BTreeMap<String, String>,
    pub(crate) space_blooms: BTreeMap<String, Vec<u8>>,
    pub(crate) blob_count: usize,
    pub(crate) blob_raw_bytes: usize,
    pub(crate) blob_packed_bytes: usize,
    pub(crate) aux_bytes: Vec<u8>,
}

fn bloom_hashes(atom_id: &str) -> (u64, u64) {
    let h = *blake3::hash(atom_id.as_bytes()).as_bytes();
    let h1 = u64::from_le_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]]);
    let h2 = u64::from_le_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]) | 1;
    (h1, h2)
}

pub(crate) fn build_space_bloom<'a, I>(atom_ids: I) -> Vec<u8>
where
    I: IntoIterator<Item = &'a str>,
    I::IntoIter: ExactSizeIterator,
{
    let iter = atom_ids.into_iter();
    let count = iter.len();
    if count == 0 {
        return Vec::new();
    }
    let byte_len = count
        .saturating_mul(12)
        .div_ceil(8)
        .clamp(BLOOM_MIN_BYTES, BLOOM_MAX_BYTES);
    let bit_len = (byte_len as u64).saturating_mul(8);
    let mut filter = vec![0u8; byte_len];
    for aid in iter {
        let (h1, h2) = bloom_hashes(aid);
        for i in 0..BLOOM_PROBES {
            let bit = h1.wrapping_add(i.wrapping_mul(h2)) % bit_len;
            if let Some(slot) = filter.get_mut((bit / 8) as usize) {
                *slot |= 1u8 << (bit % 8);
            }
        }
    }
    filter
}

pub(crate) fn bloom_may_contain(filter: &[u8], atom_id: &str) -> bool {
    if filter.is_empty() {
        return false;
    }
    let bit_len = (filter.len() as u64).saturating_mul(8);
    let (h1, h2) = bloom_hashes(atom_id);
    for i in 0..BLOOM_PROBES {
        let bit = h1.wrapping_add(i.wrapping_mul(h2)) % bit_len;
        let byte = filter.get((bit / 8) as usize).copied().unwrap_or(0);
        if (byte & (1u8 << (bit % 8))) == 0 {
            return false;
        }
    }
    true
}

impl NativeDbMeta {
    pub(crate) fn encode(&self) -> EpistemicResult<Vec<u8>> {
        let mut hw = BinaryWriter::with_capacity(256);
        hw.write_len(self.space_summaries.len())?;
        for s in self.space_summaries.values() {
            hw.write_str(&s.space_id)?;
            hw.write_u64(s.head_seq);
            hw.write_len(s.atom_count)?;
            hw.write_len(s.active_atom_count)?;
            hw.write_u64(s.event_count);
            hw.write_len(s.frame_count)?;
            hw.write_i64(s.created_at_ms);
        }
        hw.write_len(self.frame_spaces.len())?;
        for (fid, sid) in &self.frame_spaces {
            hw.write_str(fid)?;
            hw.write_str(sid)?;
        }
        hw.write_len(self.blob_count)?;
        hw.write_len(self.blob_raw_bytes)?;
        hw.write_len(self.blob_packed_bytes)?;
        hw.write_u64(self.checkpoint_seq);
        let header_body = hw.into_bytes();
        let header_len = u32::try_from(header_body.len())
            .map_err(|_| EngineError::CapacityOverflow("meta header_len"))?;
        let header_checksum = *blake3::hash(&header_body).as_bytes();

        let bloom_est: usize = self
            .space_blooms
            .iter()
            .map(|(k, v)| k.len().saturating_add(v.len()).saturating_add(8))
            .sum();
        let mut bw = BinaryWriter::with_capacity(bloom_est.saturating_add(16));
        bw.write_len(self.space_blooms.len())?;
        for (sid, filter) in &self.space_blooms {
            bw.write_str(sid)?;
            bw.write_bytes(filter)?;
        }
        let bloom_raw = bw.into_bytes();
        let bloom_checksum = *blake3::hash(&bloom_raw).as_bytes();
        let bloom_len = u32::try_from(bloom_raw.len())
            .map_err(|_| EngineError::CapacityOverflow("meta bloom_len"))?;
        let aux_checksum = *blake3::hash(&self.aux_bytes).as_bytes();

        let total = META_V2_FIXED_HEADER
            + header_body.len()
            + 36
            + bloom_raw.len()
            + 32
            + self.aux_bytes.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&META_MAGIC);
        out.extend_from_slice(&META_VERSION_V5.to_le_bytes());
        out.extend_from_slice(&self.segment_seq.to_le_bytes());
        out.extend_from_slice(&self.merkle_root);
        out.extend_from_slice(&header_len.to_le_bytes());
        out.extend_from_slice(&header_checksum);
        out.extend_from_slice(&header_body);
        out.extend_from_slice(&bloom_checksum);
        out.extend_from_slice(&bloom_len.to_le_bytes());
        out.extend_from_slice(&bloom_raw);
        out.extend_from_slice(&aux_checksum);
        out.extend_from_slice(&self.aux_bytes);
        Ok(out)
    }

    pub(crate) fn save_atomic_opts(&self, path: &Path, sync: bool) -> EpistemicResult<()> {
        let encoded = self.encode()?;
        atomic_write_0600_opts(path, &encoded, sync)?;
        Ok(())
    }

    pub(crate) fn load_checkpoint_seq_fast(
        path: &Path,
        expected_seq: u64,
        expected_merkle: [u8; 32],
    ) -> Option<u64> {
        let mut file = File::open(path).ok()?;
        let mut hdr_buf = [0u8; META_V2_FIXED_HEADER];
        file.read_exact(&mut hdr_buf).ok()?;
        if hdr_buf.get(0..4) != Some(&META_MAGIC) {
            return None;
        }
        let ver = u16::from_le_bytes(hdr_buf.get(4..6)?.try_into().ok()?);
        if !matches!(
            ver,
            META_VERSION_V2 | META_VERSION_V3 | META_VERSION_V4 | META_VERSION_V5
        ) {
            return None;
        }
        let seq = u64::from_le_bytes(hdr_buf.get(6..14)?.try_into().ok()?);
        let merkle: [u8; 32] = hdr_buf.get(14..46)?.try_into().ok()?;
        if seq != expected_seq || merkle != expected_merkle {
            return None;
        }
        if ver < META_VERSION_V3 {
            return Some(seq);
        }
        let hlen = u32::from_le_bytes(hdr_buf.get(46..50)?.try_into().ok()?) as usize;
        if hlen > 256 * 1024 {
            return None;
        }
        let expected_hash: [u8; 32] = hdr_buf.get(50..82)?.try_into().ok()?;
        let mut body = vec![0u8; hlen];
        file.read_exact(&mut body).ok()?;
        if blake3::hash(&body).as_bytes() != &expected_hash {
            return None;
        }
        let (_, _, _, ckpt_opt) = decode_meta_header_body(&body, true).ok()?;
        Some(ckpt_opt.unwrap_or(seq))
    }

    pub(crate) fn load_aux_bytes_only(
        path: &Path,
        expected_seq: u64,
        expected_merkle: [u8; 32],
    ) -> Option<(Vec<u8>, u64)> {
        Self::load_fast_header_and_aux(path, expected_seq, expected_merkle, false).1
    }

    pub(crate) fn load_fast_header_and_aux(
        path: &Path,
        expected_seq: u64,
        expected_merkle: [u8; 32],
        need_header: bool,
    ) -> (Option<FastMetaHeader>, Option<(Vec<u8>, u64)>) {
        let Ok(bytes) = fs::read(path) else {
            return (None, None);
        };
        let Some(magic) = bytes.get(0..4) else {
            return (None, None);
        };
        if magic != META_MAGIC {
            return (None, None);
        }
        let Some(ver_slice) = bytes.get(4..6).and_then(|s| s.try_into().ok()) else {
            return (None, None);
        };
        let ver = u16::from_le_bytes(ver_slice);
        if ver == META_VERSION_V1 {
            if !need_header {
                return (None, None);
            }
            if let Ok((seq, merkle, summaries, frames, _)) = decode_v1_raw(&bytes)
                && seq == expected_seq
                && merkle == expected_merkle
            {
                return (
                    Some(FastMetaHeader {
                        space_summaries: summaries,
                        frame_spaces: frames,
                        has_lazy_atoms: false,
                        blob_stats: None,
                        meta_checkpoint_seq: expected_seq,
                    }),
                    None,
                );
            }
            return (None, None);
        }
        if bytes.len() < META_V2_FIXED_HEADER
            || !matches!(
                ver,
                META_VERSION_V2 | META_VERSION_V3 | META_VERSION_V4 | META_VERSION_V5
            )
        {
            return (None, None);
        }
        let Some(seq_arr) = bytes.get(6..14).and_then(|s| s.try_into().ok()) else {
            return (None, None);
        };
        let seq = u64::from_le_bytes(seq_arr);
        let Some(merkle): Option<[u8; 32]> = bytes.get(14..46).and_then(|s| s.try_into().ok())
        else {
            return (None, None);
        };
        if seq != expected_seq || merkle != expected_merkle {
            return (None, None);
        }
        let Some(hlen_arr) = bytes.get(46..50).and_then(|s| s.try_into().ok()) else {
            return (None, None);
        };
        let hlen = u32::from_le_bytes(hlen_arr) as usize;
        let Some(expected_hash): Option<[u8; 32]> =
            bytes.get(50..82).and_then(|s| s.try_into().ok())
        else {
            return (None, None);
        };
        let Some(hdr_end) = META_V2_FIXED_HEADER.checked_add(hlen) else {
            return (None, None);
        };
        let Some(hdr_body) = bytes.get(META_V2_FIXED_HEADER..hdr_end) else {
            return (None, None);
        };
        if blake3::hash(hdr_body).as_bytes() != &expected_hash {
            return (None, None);
        }
        let Ok((summaries, frames, blob_stats, ckpt_opt)) =
            decode_meta_header_body(hdr_body, ver >= META_VERSION_V3)
        else {
            return (None, None);
        };
        let meta_ckpt_seq = ckpt_opt.unwrap_or(seq);
        let fast_hdr = need_header.then_some(FastMetaHeader {
            space_summaries: summaries,
            frame_spaces: frames,
            has_lazy_atoms: true,
            blob_stats,
            meta_checkpoint_seq: ckpt_opt.unwrap_or(expected_seq),
        });
        if ver != META_VERSION_V5 {
            return (fast_hdr, None);
        }
        let Some(blen_off) = hdr_end.checked_add(32) else {
            return (fast_hdr, None);
        };
        let Some(blen_arr) = bytes
            .get(blen_off..blen_off + 4)
            .and_then(|s| s.try_into().ok())
        else {
            return (fast_hdr, None);
        };
        let blen = u32::from_le_bytes(blen_arr) as usize;
        let Some(aux_hash_off) = blen_off.checked_add(4).and_then(|v| v.checked_add(blen)) else {
            return (fast_hdr, None);
        };
        let Some(aux_data_off) = aux_hash_off.checked_add(32) else {
            return (fast_hdr, None);
        };
        let Some(aux_hash): Option<[u8; 32]> = bytes
            .get(aux_hash_off..aux_data_off)
            .and_then(|s| s.try_into().ok())
        else {
            return (fast_hdr, None);
        };
        let Some(aux_slice) = bytes.get(aux_data_off..) else {
            return (fast_hdr, None);
        };
        if blake3::hash(aux_slice).as_bytes() != &aux_hash {
            return (fast_hdr, None);
        }
        (fast_hdr, Some((aux_slice.to_vec(), meta_ckpt_seq)))
    }

    pub(crate) fn load_lazy_index(
        path: &Path,
        expected_seq: u64,
        expected_merkle: [u8; 32],
    ) -> Option<LazyMetaIndex> {
        let bytes = fs::read(path).ok()?;
        if bytes.len() < 6 || bytes.get(0..4) != Some(&META_MAGIC) {
            return None;
        }
        let ver = u16::from_le_bytes(bytes.get(4..6)?.try_into().ok()?);
        if ver == META_VERSION_V1 {
            let (seq, merkle, _, _, atoms) = decode_v1_raw(&bytes).ok()?;
            return (seq == expected_seq && merkle == expected_merkle)
                .then_some(LazyMetaIndex::AtomSpaces(atoms));
        }
        if !matches!(
            ver,
            META_VERSION_V2 | META_VERSION_V3 | META_VERSION_V4 | META_VERSION_V5
        ) || bytes.len() < META_V2_FIXED_HEADER + 32
        {
            return None;
        }
        let seq = u64::from_le_bytes(bytes.get(6..14)?.try_into().ok()?);
        let merkle: [u8; 32] = bytes.get(14..46)?.try_into().ok()?;
        if seq != expected_seq || merkle != expected_merkle {
            return None;
        }
        let hlen = u32::from_le_bytes(bytes.get(46..50)?.try_into().ok()?) as usize;
        let tail_start = META_V2_FIXED_HEADER.checked_add(hlen)?;
        let hash_end = tail_start.checked_add(32)?;
        let expected_hash: [u8; 32] = bytes.get(tail_start..hash_end)?.try_into().ok()?;
        let payload = bytes.get(hash_end..)?;
        if ver == META_VERSION_V5 {
            let blen = u32::from_le_bytes(payload.get(0..4)?.try_into().ok()?) as usize;
            let bloom_slice = payload.get(4..4usize.checked_add(blen)?)?;
            if blake3::hash(bloom_slice).as_bytes() != &expected_hash {
                return None;
            }
            return decode_blooms_slice(bloom_slice);
        }
        if ver == META_VERSION_V4 {
            if blake3::hash(payload).as_bytes() != &expected_hash {
                return None;
            }
            return decode_blooms_slice(payload);
        }
        let raw = decompress_frame(payload).ok()?;
        if blake3::hash(&raw).as_bytes() != &expected_hash {
            return None;
        }
        let mut r = BinaryReader::new(&raw);
        let count = r.read_len(2).ok()?;
        let mut map = BTreeMap::new();
        for _ in 0..count {
            let aid = r.read_str().ok()?;
            let sid = r.read_str().ok()?;
            map.insert(aid, sid);
        }
        r.finish().ok()?;
        Some(LazyMetaIndex::AtomSpaces(map))
    }
}

fn decode_blooms_slice(payload: &[u8]) -> Option<LazyMetaIndex> {
    let mut r = BinaryReader::new(payload);
    let count = r.read_len(2).ok()?;
    let mut blooms = BTreeMap::new();
    for _ in 0..count {
        let sid = r.read_str().ok()?;
        let filter = r.read_bytes().ok()?;
        blooms.insert(sid, filter);
    }
    r.finish().ok()?;
    Some(LazyMetaIndex::Blooms(blooms))
}

type DecodedV1Raw = (
    u64,
    [u8; 32],
    BTreeMap<String, SpaceSummary>,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
);

fn decode_v1_raw(bytes: &[u8]) -> EpistemicResult<DecodedV1Raw> {
    if bytes.len() < 38 {
        return Err(EngineError::TruncatedInput {
            expected: 38,
            actual: bytes.len(),
        }
        .into());
    }
    let checksum: [u8; 32] = bytes
        .get(6..38)
        .ok_or_else(|| EngineError::Codec("truncated meta checksum".into()))?
        .try_into()
        .map_err(|_| EngineError::Codec("invalid meta checksum".into()))?;
    let raw = decompress_frame(bytes.get(38..).unwrap_or_default())
        .map_err(|e| EngineError::Codec(e.to_string()))?;
    if blake3::hash(&raw).as_bytes() != &checksum {
        return Err(EngineError::CorruptChecksum { page_id: 0 }.into());
    }
    let mut r = BinaryReader::new(&raw);
    let checkpoint_seq = r.read_u64()?;
    let merkle_root = r.read_fixed32()?;
    let (space_summaries, frame_spaces) = decode_meta_header_reader(&mut r)?;
    let atom_count = r.read_len(2)?;
    let mut atom_spaces = BTreeMap::new();
    for _ in 0..atom_count {
        atom_spaces.insert(r.read_str()?, r.read_str()?);
    }
    r.finish()?;
    Ok((
        checkpoint_seq,
        merkle_root,
        space_summaries,
        frame_spaces,
        atom_spaces,
    ))
}

type DecodedHeaderBody = (
    BTreeMap<String, SpaceSummary>,
    BTreeMap<String, String>,
    Option<(usize, usize, usize)>,
    Option<u64>,
);

fn decode_meta_header_body(
    bytes: &[u8],
    has_blob_stats: bool,
) -> EpistemicResult<DecodedHeaderBody> {
    let mut r = BinaryReader::new(bytes);
    let (summaries, frames) = decode_meta_header_reader(&mut r)?;
    let blob_stats = if has_blob_stats {
        let count = r.read_len(0)?;
        let raw = r.read_len(0)?;
        let packed = r.read_len(0)?;
        Some((count, raw, packed))
    } else {
        None
    };
    let meta_ckpt_seq = if r.remaining() > 0 {
        Some(r.read_u64()?)
    } else {
        None
    };
    r.finish()?;
    Ok((summaries, frames, blob_stats, meta_ckpt_seq))
}

fn decode_meta_header_reader(
    r: &mut BinaryReader<'_>,
) -> EpistemicResult<(BTreeMap<String, SpaceSummary>, BTreeMap<String, String>)> {
    let sum_count = r.read_len(4)?;
    let mut space_summaries = BTreeMap::new();
    for _ in 0..sum_count {
        let space_id = r.read_str()?;
        let head_seq = r.read_u64()?;
        let atom_count = r.read_len(0)?;
        let active_atom_count = r.read_len(0)?;
        let event_count = r.read_u64()?;
        let frame_count = r.read_len(0)?;
        let created_at_ms = r.read_i64()?;
        space_summaries.insert(
            space_id.clone(),
            SpaceSummary {
                space_id,
                head_seq,
                atom_count,
                active_atom_count,
                event_count,
                frame_count,
                created_at_ms,
            },
        );
    }
    let frame_count = r.read_len(2)?;
    let mut frame_spaces = BTreeMap::new();
    for _ in 0..frame_count {
        frame_spaces.insert(r.read_str()?, r.read_str()?);
    }
    Ok((space_summaries, frame_spaces))
}
