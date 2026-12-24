use norma_core::Atom;
use norma_core::RedactMode;
use norma_core::compact_codec::{compress_frame, compress_frame_high, decompress_frame};
use norma_core::fxhash::FxHashMap;

use super::dec::decode_atoms_v5;
use super::v4::{decode_events_v5_filtered, decode_events_v5_into};
use super::{SPACE_SECTION_MAGIC, encode_atoms_v5, encode_events_v5};
use crate::epistemic::{EpistemicError, EpistemicResult, EpistemicState};
use crate::error::EngineError;
use crate::graph_recall::NativeGraphRecall;
use crate::hyperedge::DoubleCsrHypergraph;
use crate::ledger::EventRecord;
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::native_db::aux::{read_synopsis, write_synopsis};
use crate::native_db::soa::SpaceSoaArena;
use crate::native_db::soa_meta::SoaMetaIndex;
use crate::native_db::space::SpaceState;

pub(crate) const SPACE_SECTION_VERSION_V6: u16 = 6;
pub(crate) const SPACE_SECTION_VERSION_V7: u16 = 7;
const V6_HEADER_SIZE: usize = 36;
const V7_HEADER_SIZE: usize = 40;
const V6_FLAG_HAS_RECALL: u16 = 1 << 0;
const V6_FLAG_HAS_DOUBLE_CSR: u16 = 1 << 1;
const V6_FLAG_HAS_SPACE_AUX: u16 = 1 << 2;
const V6_FLAG_HAS_GRAPH_EDGES: u16 = 1 << 3;
const V7_FLAG_HAS_SOA_META: u16 = 1 << 4;

struct V6Header {
    version: u16,
    flags: u16,
    header_size: usize,
    atoms_end: usize,
    events_end: usize,
    soa_end: usize,
    recall_end: usize,
    aux_end: usize,
    meta_end: usize,
    events_count: u64,
}

fn read_u32_le_slice(bytes: &[u8], start: usize, label: &str) -> EpistemicResult<usize> {
    let arr: [u8; 4] = bytes
        .get(start..start + 4)
        .ok_or_else(|| EngineError::Codec(format!("truncated v6 {label}")))?
        .try_into()
        .map_err(|_| EngineError::Codec(format!("invalid v6 {label}")))?;
    Ok(u32::from_le_bytes(arr) as usize)
}

fn parse_v6_header(bytes: &[u8]) -> EpistemicResult<V6Header> {
    if bytes.len() < V6_HEADER_SIZE {
        return Err(EngineError::TruncatedInput {
            expected: V6_HEADER_SIZE,
            actual: bytes.len(),
        }
        .into());
    }
    let version = u16::from_le_bytes(
        bytes
            .get(4..6)
            .ok_or_else(|| EngineError::Codec("truncated v6 version".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v6 version".into()))?,
    );
    let is_v7 = version >= SPACE_SECTION_VERSION_V7;
    let header_size = if is_v7 {
        V7_HEADER_SIZE
    } else {
        V6_HEADER_SIZE
    };
    if bytes.len() < header_size {
        return Err(EngineError::TruncatedInput {
            expected: header_size,
            actual: bytes.len(),
        }
        .into());
    }
    let flags = u16::from_le_bytes(
        bytes
            .get(6..8)
            .ok_or_else(|| EngineError::Codec("truncated v6 flags".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v6 flags".into()))?,
    );
    let atoms_len = read_u32_le_slice(bytes, 8, "atoms_len")?;
    let events_len = read_u32_le_slice(bytes, 12, "events_len")?;
    let soa_len = read_u32_le_slice(bytes, 16, "soa_len")?;
    let recall_len = read_u32_le_slice(bytes, 20, "recall_len")?;
    let aux_len = read_u32_le_slice(bytes, 24, "aux_len")?;
    let (meta_len, events_off) = if is_v7 {
        (read_u32_le_slice(bytes, 28, "meta_len")?, 32usize)
    } else {
        (0usize, 28usize)
    };
    let events_count = u64::from_le_bytes(
        bytes
            .get(events_off..events_off + 8)
            .ok_or_else(|| EngineError::Codec("truncated v6 events_count".into()))?
            .try_into()
            .map_err(|_| EngineError::Codec("invalid v6 events_count".into()))?,
    );
    let atoms_end = header_size
        .checked_add(atoms_len)
        .ok_or(EngineError::CapacityOverflow("v6 atoms_end"))?;
    let events_end = atoms_end
        .checked_add(events_len)
        .ok_or(EngineError::CapacityOverflow("v6 events_end"))?;
    let soa_end = events_end
        .checked_add(soa_len)
        .ok_or(EngineError::CapacityOverflow("v6 soa_end"))?;
    let recall_end = soa_end
        .checked_add(recall_len)
        .ok_or(EngineError::CapacityOverflow("v6 recall_end"))?;
    let aux_end = recall_end
        .checked_add(aux_len)
        .ok_or(EngineError::CapacityOverflow("v6 aux_end"))?;
    let meta_end = aux_end
        .checked_add(meta_len)
        .ok_or(EngineError::CapacityOverflow("v7 meta_end"))?;
    if meta_end != bytes.len() {
        return Err(EngineError::TruncatedInput {
            expected: meta_end,
            actual: bytes.len(),
        }
        .into());
    }
    Ok(V6Header {
        version,
        flags,
        header_size,
        atoms_end,
        events_end,
        soa_end,
        recall_end,
        aux_end,
        meta_end,
        events_count,
    })
}

fn decomp_v6(slice: &[u8]) -> EpistemicResult<Vec<u8>> {
    decompress_frame(slice)
        .map(std::borrow::Cow::into_owned)
        .map_err(|e| EngineError::Codec(e.to_string()).into())
}

pub(crate) fn encode_space_v6_opts(
    space: &SpaceState,
    high_compress: bool,
    include_recall: bool,
) -> EpistemicResult<Vec<u8>> {
    if !space.events_loaded
        && (space.epistemic.ledger().base_seq() > 0 || space.persisted_event_count > 0)
    {
        return Err(EngineError::Codec("cannot encode space with unloaded events".into()).into());
    }
    let meta = space
        .epistemic
        .spaces()
        .get(&space.space_id)
        .ok_or_else(|| EpistemicError::NotFound {
            entity: "space",
            id: space.space_id.clone(),
        })?;
    let comp_events = |raw: &[u8]| {
        if high_compress {
            compress_frame_high(raw)
        } else {
            compress_frame(raw)
        }
    };
    let comp = |raw: &[u8]| {
        if high_compress && raw.len() > 64 * 1024 {
            compress_frame_high(raw)
        } else {
            compress_frame(raw)
        }
    };

    let ev_count = space.epistemic.ledger().len() as u64;
    let (atoms_comp, events_comp) = {
        let mut ordered_atoms: Vec<&Atom> = space.epistemic.atoms().values().collect();
        ordered_atoms.sort_by(|a, b| {
            a.origin_seq
                .cmp(&b.origin_seq)
                .then_with(|| a.atom_id.cmp(&b.atom_id))
        });
        let mut atom_idx_map: FxHashMap<&str, u32> =
            FxHashMap::with_capacity_and_hasher(ordered_atoms.len(), Default::default());
        for (i, atom) in ordered_atoms.iter().enumerate() {
            let idx = u32::try_from(i).map_err(|_| EngineError::CapacityOverflow("atom_idx"))?;
            atom_idx_map.insert(atom.atom_id.as_str(), idx);
        }
        let mut doc_only_ids: Vec<&str> = Vec::new();
        for aid in &space.doc_to_atom {
            if !atom_idx_map.contains_key(aid.as_str()) {
                let idx = u32::try_from(ordered_atoms.len().saturating_add(doc_only_ids.len()))
                    .map_err(|_| EngineError::CapacityOverflow("atom_idx"))?;
                doc_only_ids.push(aid.as_str());
                atom_idx_map.insert(aid.as_str(), idx);
            }
        }
        let atoms_comp = {
            let atoms_raw =
                encode_atoms_v5(space, meta, &ordered_atoms, &atom_idx_map, &doc_only_ids)?;
            comp(&atoms_raw)
        };
        drop(ordered_atoms);
        drop(doc_only_ids);

        let events_comp = if ev_count == 0 {
            Vec::new()
        } else {
            let events_raw = encode_events_v5(space, &atom_idx_map, meta.created_at_ms)?;
            comp_events(&events_raw)
        };
        (atoms_comp, events_comp)
    };

    let soa_comp = space
        .soa
        .encode_compact_cols_opts(high_compress && space.soa.len() > 512)?;

    let mut v6_flags = 0u16;
    let recall_comp = if let Some((old_flags, ref cached_comp)) = space.lazy_v6_recall
        && !space.index_dirty
        && !space.edges_dirty
        && space.epistemic.ledger().len() == space.indexed_ledger_len
        && (old_flags & V6_FLAG_HAS_RECALL) != 0
    {
        v6_flags |=
            old_flags & (V6_FLAG_HAS_RECALL | V6_FLAG_HAS_DOUBLE_CSR | V6_FLAG_HAS_GRAPH_EDGES);
        cached_comp.clone()
    } else if include_recall
        && !space.needs_postings_sync()
        && !space.recall.doc_lengths().is_empty()
    {
        v6_flags |= V6_FLAG_HAS_RECALL;
        if !space.needs_recall_sync() {
            v6_flags |= V6_FLAG_HAS_GRAPH_EDGES;
        }
        let mut rw = BinaryWriter::with_capacity(512);
        rw.write_u64(space.indexed_ledger_len as u64);
        rw.write_bytes(&space.recall.encode()?)?;
        rw.write_bytes(&space.double_csr.encode()?)?;
        rw.write_len(space.entity_to_docs.len())?;
        for (entity, docs) in &space.entity_to_docs {
            rw.write_str(entity)?;
            rw.write_len(docs.len())?;
            for &d in docs {
                rw.write_u32(d);
            }
        }
        comp(&rw.into_bytes())
    } else if space.double_csr.num_edges() > 0 {
        v6_flags |= V6_FLAG_HAS_DOUBLE_CSR;
        comp(&space.double_csr.encode()?)
    } else {
        Vec::new()
    };

    let aux_comp = if space.prefix_state.is_some() || !space.synopses.is_empty() {
        v6_flags |= V6_FLAG_HAS_SPACE_AUX;
        let mut aw = BinaryWriter::with_capacity(128);
        match &space.prefix_state {
            Some((ep, h)) => {
                aw.write_u8(1);
                aw.write_u32(*ep);
                aw.write_str(h)?;
            }
            None => aw.write_u8(0),
        }
        aw.write_len(space.synopses.len())?;
        for syn in &space.synopses {
            write_synopsis(&mut aw, syn)?;
        }
        comp(&aw.into_bytes())
    } else {
        Vec::new()
    };

    let meta_comp = if !space.soa.is_empty() && !space.soa.meta.dirty {
        v6_flags |= V7_FLAG_HAS_SOA_META;
        comp(&space.soa.meta.encode_bin()?)
    } else if !space.soa.is_empty() && space.soa.meta.dirty {
        let mut tmp_meta = crate::native_db::soa_meta::SoaMetaIndex::default();
        tmp_meta.rebuild_from_arena(
            space.soa.len(),
            |i| space.soa.flag(i),
            |d| space.soa.atom_id_at(d),
            &space.epistemic,
            crate::native_db::soa_meta_codec::atom_looks_like_exemplar_core,
        );
        v6_flags |= V7_FLAG_HAS_SOA_META;
        comp(&tmp_meta.encode_bin()?)
    } else {
        Vec::new()
    };

    let total = V7_HEADER_SIZE
        + atoms_comp.len()
        + events_comp.len()
        + soa_comp.len()
        + recall_comp.len()
        + aux_comp.len()
        + meta_comp.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&SPACE_SECTION_MAGIC);
    out.extend_from_slice(&SPACE_SECTION_VERSION_V7.to_le_bytes());
    out.extend_from_slice(&v6_flags.to_le_bytes());
    out.extend_from_slice(&(atoms_comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(events_comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(soa_comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(recall_comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(aux_comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(meta_comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&ev_count.to_le_bytes());
    out.extend_from_slice(&atoms_comp);
    out.extend_from_slice(&events_comp);
    out.extend_from_slice(&soa_comp);
    out.extend_from_slice(&recall_comp);
    out.extend_from_slice(&aux_comp);
    out.extend_from_slice(&meta_comp);
    Ok(out)
}

fn decode_v6_inner(
    bytes: &[u8],
    redact_mode: RedactMode,
    ev_slice: Option<(u64, usize)>,
) -> EpistemicResult<(SpaceState, Vec<EventRecord>)> {
    let hdr = parse_v6_header(bytes)?;
    let atoms_raw = decomp_v6(
        bytes
            .get(hdr.header_size..hdr.atoms_end)
            .unwrap_or_default(),
    )?;
    let d = decode_atoms_v5(&atoms_raw, redact_mode)?;
    let need_ev = ev_slice.is_some() && hdr.events_count > 0 && hdr.events_end > hdr.atoms_end;
    let events = if let Some((after_seq, limit)) = ev_slice.filter(|_| need_ev) {
        let events_raw = decomp_v6(bytes.get(hdr.atoms_end..hdr.events_end).unwrap_or_default())?;
        decode_events_v5_filtered(
            &events_raw,
            &d.all_atom_ids,
            &d.space_id,
            d.base_ts,
            &d.ep,
            after_seq,
            limit,
        )?
    } else {
        Vec::new()
    };

    let mut soa = if hdr.soa_end > hdr.events_end {
        SpaceSoaArena::decode_with_atoms(
            bytes.get(hdr.events_end..hdr.soa_end).unwrap_or_default(),
            &d.doc_order,
            &d.ep,
        )?
    } else {
        let mut s = SpaceSoaArena::new();
        let head = d.ep.spaces().get(&d.space_id).map_or(0, |m| m.head_seq);
        s.rebuild_from_atoms(&d.doc_order, &d.ep, head)?;
        s
    };
    if hdr.version >= SPACE_SECTION_VERSION_V7
        && (hdr.flags & V7_FLAG_HAS_SOA_META) != 0
        && hdr.meta_end > hdr.aux_end
    {
        let raw_meta = decomp_v6(bytes.get(hdr.aux_end..hdr.meta_end).unwrap_or_default())?;
        soa.meta = SoaMetaIndex::decode_bin(&raw_meta)?;
        let _ = soa.seal_slab(&[]);
    } else if !soa.is_empty() {
        soa.ensure_meta_fresh(&d.ep);
        let _ = soa.seal_slab(&[]);
    }

    let mut space = SpaceState::from_decoded_lazy(
        d.space_id,
        d.ep,
        d.doc_order,
        d.custom_edges,
        d.active_count,
        d.origin_sessions,
        hdr.events_count == 0,
        hdr.events_count,
        Some(soa),
    )?;

    if hdr.recall_end > hdr.soa_end
        && let Some(comp_slice) = bytes.get(hdr.soa_end..hdr.recall_end)
        && !comp_slice.is_empty()
    {
        if (hdr.flags & V6_FLAG_HAS_RECALL) != 0 {
            space.indexed_ledger_len = hdr.events_count as usize;
            space.persisted_events_indexed = true;
        }
        space.lazy_v6_recall = Some((hdr.flags, comp_slice.to_vec()));
    }

    if (hdr.flags & V6_FLAG_HAS_SPACE_AUX) != 0 && hdr.aux_end > hdr.recall_end {
        let raw_aux = decomp_v6(bytes.get(hdr.recall_end..hdr.aux_end).unwrap_or_default())?;
        let mut r = BinaryReader::new(&raw_aux);
        space.prefix_state = match r.read_u8()? {
            0 => None,
            1 => {
                let ep = r.read_u32()?;
                let h = r.read_str()?;
                Some((ep, h))
            }
            other => {
                return Err(EngineError::Codec(format!("invalid v6 prefix tag {other}")).into());
            }
        };
        let syn_len = r.read_len(4)?;
        let mut synopses = Vec::with_capacity(syn_len);
        for _ in 0..syn_len {
            synopses.push(read_synopsis(&mut r)?);
        }
        r.finish()?;
        space.synopses = synopses;
    }

    Ok((space, events))
}

pub(crate) fn hydrate_v6_recall(
    space: &mut SpaceState,
    flags: u16,
    comp_bytes: &[u8],
) -> EpistemicResult<()> {
    let raw_recall = decomp_v6(comp_bytes)?;
    if (flags & V6_FLAG_HAS_RECALL) != 0 {
        let mut r = BinaryReader::new(&raw_recall);
        let indexed_len = r.read_u64()? as usize;
        let recall = NativeGraphRecall::decode(&r.read_bytes()?)?;
        let double_csr = DoubleCsrHypergraph::decode(&r.read_bytes()?)?;
        let e2d_len = r.read_len(2)?;
        let mut entity_to_docs = FxHashMap::with_capacity_and_hasher(e2d_len, Default::default());
        for _ in 0..e2d_len {
            let ent = r.read_str()?;
            let cnt = r.read_len(1)?;
            let mut docs = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                docs.push(r.read_u32()?);
            }
            entity_to_docs.insert(ent, docs);
        }
        r.finish()?;
        let has_edges = (flags & V6_FLAG_HAS_GRAPH_EDGES) != 0
            || !double_csr.e2v_verts.is_empty()
            || !entity_to_docs.is_empty();
        space.recall = recall;
        space.double_csr = double_csr;
        space.entity_to_docs = entity_to_docs;
        space.recall_built = true;
        space.persisted_events_indexed = true;
        space.graph_edges_built = has_edges;
        space.relation_state_built = has_edges;
        space.indexed_ledger_len = indexed_len;
        space.index_dirty = false;
    } else if (flags & V6_FLAG_HAS_DOUBLE_CSR) != 0 {
        space.double_csr = DoubleCsrHypergraph::decode(&raw_recall)?;
    }
    Ok(())
}

pub(crate) fn decode_space_v6_atoms(
    bytes: &[u8],
    redact_mode: RedactMode,
) -> EpistemicResult<SpaceState> {
    Ok(decode_v6_inner(bytes, redact_mode, None)?.0)
}

pub(crate) fn decode_space_v6_with_events(
    bytes: &[u8],
    redact_mode: RedactMode,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<(SpaceState, Vec<EventRecord>)> {
    decode_v6_inner(bytes, redact_mode, Some((after_seq, limit)))
}

pub(crate) fn decode_space_v6_events_into(
    bytes: &[u8],
    ep: &mut EpistemicState,
) -> EpistemicResult<()> {
    let hdr = parse_v6_header(bytes)?;
    if hdr.events_count == 0 || hdr.events_end == hdr.atoms_end {
        return Ok(());
    }
    let atoms_raw = decomp_v6(
        bytes
            .get(hdr.header_size..hdr.atoms_end)
            .unwrap_or_default(),
    )?;
    let events_raw = decomp_v6(bytes.get(hdr.atoms_end..hdr.events_end).unwrap_or_default())?;
    let d = decode_atoms_v5(&atoms_raw, RedactMode::Redact)?;
    decode_events_v5_into(
        &events_raw,
        &d.all_atom_ids,
        &d.space_id,
        d.base_ts,
        &d.ep,
        ep,
    )
}

pub(crate) fn decode_space_v6_events_slice(
    bytes: &[u8],
    _ep: &EpistemicState,
    after_seq: u64,
    limit: usize,
) -> EpistemicResult<Vec<EventRecord>> {
    let hdr = parse_v6_header(bytes)?;
    if hdr.events_count == 0 || hdr.events_end == hdr.atoms_end {
        return Ok(Vec::new());
    }
    let atoms_raw = decomp_v6(
        bytes
            .get(hdr.header_size..hdr.atoms_end)
            .unwrap_or_default(),
    )?;
    let events_raw = decomp_v6(bytes.get(hdr.atoms_end..hdr.events_end).unwrap_or_default())?;
    let d = decode_atoms_v5(&atoms_raw, RedactMode::Redact)?;
    decode_events_v5_filtered(
        &events_raw,
        &d.all_atom_ids,
        &d.space_id,
        d.base_ts,
        &d.ep,
        after_seq,
        limit,
    )
}

pub(crate) fn space_section_v6_contains_atom_id(
    bytes: &[u8],
    atom_id: &str,
) -> EpistemicResult<bool> {
    let hdr = parse_v6_header(bytes)?;
    let atoms_raw = decomp_v6(
        bytes
            .get(hdr.header_size..hdr.atoms_end)
            .unwrap_or_default(),
    )?;
    let d = decode_atoms_v5(&atoms_raw, RedactMode::Redact)?;
    Ok(d.all_atom_ids.iter().any(|id| id == atom_id))
}

#[cfg(test)]
mod tests {
    use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};

    use crate::epistemic::{AssertRequest, EpistemicResult};
    use crate::native_db::NativeDb;
    use crate::tempdir::TempDirGuard;

    #[test]
    fn v6_roundtrip_reopen_verify_and_doctor() -> EpistemicResult<()> {
        let dir = TempDirGuard::new("norma-v6-rt")?;
        let db = NativeDb::open_default(dir.path())?;
        let mut req = AssertRequest::new(
            "sp1",
            ScopeKey::default(),
            AtomKind::State {
                subject: "alice".into(),
                slot: "role".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("engineer".into()),
            },
            WitnessKind::ToolReceipt,
        );
        req.session_id = "s1".into();
        let _ = db.assert_atom(req)?;
        let _ = db.checkpoint_compact()?;
        drop(db);

        let reopened = NativeDb::open_default(dir.path())?;
        let active = reopened.list_active_atoms("sp1", 10)?;
        assert_eq!(active.len(), 1);
        let chain = reopened.verify_chain()?;
        assert!(chain.valid, "chain failed: {:?}", chain.reason);
        let doc = reopened.doctor_check()?;
        assert!(doc.healthy, "doctor failed: {:?}", doc.issues);
        Ok(())
    }
}
