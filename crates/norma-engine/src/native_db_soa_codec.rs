use norma_core::compact_codec::{compress_frame, compress_frame_high, decompress_frame};
use norma_core::format_atom_clause;

use crate::epistemic::EpistemicState;
use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{BinaryReader, BinaryWriter};
use crate::native_db::soa::{SOA_FLAG_ACTIVE, SOA_VERSION, SpaceSoaArena};
use crate::native_db::soa_helpers::{collect_subject_hashes_into, primary_subject_text};
use crate::native_db::soa_slab::{
    COL_ATOM_ID_ARENA, COL_ATOM_ID_SPANS, COL_CLAUSE_SPANS, COL_FLAGS, COL_SUBJECT_SPANS,
    COL_TEXT_ARENA, SLAB_COL_COUNT, SealedSoaSlab, SlabBuildInput, SlabSliceMeta,
    THP_SLAB_THRESHOLD_BYTES,
};

impl SpaceSoaArena {
    pub fn encode_compact_cols(&self) -> EngineResult<Vec<u8>> {
        self.encode_compact_cols_opts(true)
    }

    pub fn encode_compact_cols_opts(&self, high_compress: bool) -> EngineResult<Vec<u8>> {
        let n = self.len();
        let mut w = BinaryWriter::with_capacity(n.saturating_mul(24).max(64));
        w.write_u32(SOA_VERSION.into());
        w.write_u64(self.header.head_seq);
        w.write_i64(self.header.updated_at_ms);
        w.write_u32(self.header.avg_doc_len_q8);
        w.write_len(self.sessions.len())?;
        for s in &self.sessions {
            w.write_str(s)?;
        }
        w.write_len(n)?;
        for i in 0..n {
            w.write_u16_le(self.flag(i));
            w.write_u8(self.tier(i));
            w.write_u16_le(self.doc_len(i));
            w.write_u64(self.origin_seq(i));
            w.write_i64(self.updated_at_ms(i));
            w.write_u64(self.scope_hash(i));
            w.write_u32(self.session_id(i));
            match self.anchor_date(i) {
                Some(d) => {
                    w.write_u8(1);
                    w.write_i64(i64::from(d));
                }
                None => w.write_u8(0),
            }
        }
        if high_compress {
            Ok(compress_frame_high(&w.into_bytes()))
        } else {
            Ok(compress_frame(&w.into_bytes()))
        }
    }

    pub fn decode_with_atoms(
        cols_compressed: &[u8],
        doc_to_atom: &[String],
        ep: &EpistemicState,
    ) -> EngineResult<Self> {
        let raw = decompress_frame(cols_compressed)
            .map_err(|e| EngineError::Codec(format!("soa decode: {e}")))?;
        let mut r = BinaryReader::new(&raw);
        let ver = r.read_u32()?;
        if ver != u32::from(SOA_VERSION) {
            return Err(EngineError::UnsupportedVersion(ver as u16));
        }
        let head_seq = r.read_u64()?;
        let header_ts = r.read_i64()?;
        let avg_doc_len_q8 = r.read_u32()?;
        let sess_count = r.read_len(1)?;
        let mut arena = Self::new();
        arena.sessions.reserve(sess_count);
        for i in 0..sess_count {
            let s = r.read_str()?;
            arena.insert_session_raw(s, i as u32);
        }
        let doc_count = r.read_len(10)?;
        if doc_count != doc_to_atom.len() {
            return Err(EngineError::Codec(format!(
                "soa doc_count mismatch: cols={doc_count}, docs={}",
                doc_to_atom.len()
            )));
        }
        arena.reserve_for_decode(doc_count);
        let mut subj_hashes = Vec::with_capacity(8);

        for (i, aid) in doc_to_atom.iter().enumerate() {
            let fl = r.read_u16_le()?;
            let tr = r.read_u8()?;
            let dl = r.read_u16_le()?;
            let oseq = r.read_u64()?;
            let uts = r.read_i64()?;
            let sh = r.read_u64()?;
            let sid = r.read_u32()?;
            let anchor = match r.read_u8()? {
                0 => None,
                1 => {
                    let v = r.read_i64()?;
                    Some(
                        i32::try_from(v)
                            .map_err(|_| EngineError::CapacityOverflow("soa anchor_date"))?,
                    )
                }
                other => return Err(EngineError::Codec(format!("invalid anchor tag {other}"))),
            };
            if let Some(atom) = ep.get_atom(aid) {
                let subj_text = primary_subject_text(atom);
                let clause = format_atom_clause(atom);
                let subj_span = arena.push_arena_slice(subj_text)?;
                let clause_span = arena.push_arena_slice(&clause)?;
                let aid_span = arena.push_atom_id_slice(aid)?;
                collect_subject_hashes_into(atom, &mut subj_hashes);
                let subjs_span = arena.push_subj_slice(&subj_hashes)?;
                let doc_id = i as u32;
                arena.flags.push(fl);
                arena.tiers.push(tr);
                arena.doc_lens.push(dl);
                arena.origin_seqs.push(oseq);
                arena.updated_at_ms.push(uts);
                arena.scope_hashes.push(sh);
                arena.session_ids.push(sid);
                arena.subject_spans.push(subj_span);
                arena.clause_spans.push(clause_span);
                arena.anchor_dates.push(anchor);
                arena.doc_subj_spans.push(subjs_span);
                arena.atom_id_spans.push(aid_span);
                arena.insert_atom_id_map(aid, doc_id);
                arena.set_active_bit(i, (fl & SOA_FLAG_ACTIVE) != 0);
            } else {
                arena.push_placeholder_slot(aid)?;
            }
        }
        r.finish()?;
        arena.finalize_subj_csr();
        arena.meta.dirty = true;
        arena.refresh_header(head_seq, header_ts);
        arena.header.avg_doc_len_q8 = avg_doc_len_q8.max(1);
        arena.shrink_arenas();
        Ok(arena)
    }

    pub fn encode_v7_slab_section(&mut self, postings_bytes: &[u8]) -> EngineResult<Vec<u8>> {
        self.finalize_subj_csr();
        if let Some(slab) = self.sealed_slab()
            && postings_bytes.is_empty()
        {
            return Self::pack_slab_section(slab, &self.sessions, &self.header);
        }
        let n = self.flags.len();
        let anchor_i32: Vec<i32> = self
            .anchor_dates
            .iter()
            .map(|o| o.unwrap_or(i32::MIN))
            .collect();
        let mut scope_ids = vec![0u16; n];
        for &(d, sid) in &self.meta.non_global_scopes {
            if let Some(slot) = scope_ids.get_mut(d as usize) {
                *slot = sid.saturating_add(1);
            }
        }
        let inp = SlabBuildInput {
            doc_count: n,
            flags: &self.flags,
            tiers: &self.tiers,
            doc_lens: &self.doc_lens,
            origin_seqs: &self.origin_seqs,
            updated_at_ms: &self.updated_at_ms,
            scope_hashes: &self.scope_hashes,
            session_ids: &self.session_ids,
            scope_ids: &scope_ids,
            anchor_dates: &anchor_i32,
            subject_spans: &self.subject_spans,
            clause_spans: &self.clause_spans,
            doc_subj_spans: &self.doc_subj_spans,
            doc_subj_buf: &self.doc_subj_buf,
            atom_id_spans: &self.atom_id_spans,
            subj_keys: &self.subj_keys,
            subj_ptr: &self.subj_ptr,
            subj_docs: &self.subj_docs,
            redirect_keys: &self.meta.redirect_keys,
            redirect_ptr: &self.meta.redirect_ptr,
            redirect_docs: &self.meta.redirect_docs,
            trig_keys: &self.meta.trig_tok_keys,
            trig_ptr: &self.meta.trig_tok_ptr,
            trig_vals: &self.meta.trig_tok_vals,
            text_arena: self.text_arena.as_bytes(),
            atom_id_arena: self.atom_id_arena.as_bytes(),
            postings: postings_bytes,
        };
        let slab = SealedSoaSlab::build(&inp)?;
        Self::pack_slab_section(&slab, &self.sessions, &self.header)
    }

    fn pack_slab_section(
        slab: &SealedSoaSlab,
        sessions: &[Box<str>],
        header: &crate::native_db::soa::SoaBlockHeader,
    ) -> EngineResult<Vec<u8>> {
        let mut w = BinaryWriter::with_capacity(256 + slab.byte_len());
        w.write_u32(2);
        w.write_u64(header.head_seq);
        w.write_i64(header.updated_at_ms);
        w.write_u32(header.avg_doc_len_q8);
        w.write_len(slab.doc_count())?;
        w.write_len(sessions.len())?;
        for s in sessions {
            w.write_str(s)?;
        }
        let layout = slab.layout();
        for meta in layout {
            w.write_u32(meta.offset);
            w.write_u32(meta.byte_len);
        }
        w.write_bytes(slab.raw_bytes())?;
        Ok(compress_frame(&w.into_bytes()))
    }

    pub fn decode_v7_slab_section(compressed: &[u8], doc_to_atom: &[String]) -> EngineResult<Self> {
        let raw = decompress_frame(compressed)
            .map_err(|e| EngineError::Codec(format!("v7 slab decode: {e}")))?;
        let mut r = BinaryReader::new(&raw);
        let ver = r.read_u32()?;
        if ver != 2 {
            return Err(EngineError::UnsupportedVersion(ver as u16));
        }
        let head_seq = r.read_u64()?;
        let header_ts = r.read_i64()?;
        let avg_doc_len_q8 = r.read_u32()?;
        let doc_count = r.read_len(0)?;
        let sess_count = r.read_len(1)?;
        let mut arena = Self::new();
        arena.sessions.reserve(sess_count);
        for i in 0..sess_count {
            let s = r.read_str()?;
            arena.insert_session_raw(s, i as u32);
        }
        let mut layout = [SlabSliceMeta::default(); SLAB_COL_COUNT];
        for slot in &mut layout {
            slot.offset = r.read_u32()?;
            slot.byte_len = r.read_u32()?;
        }
        let slab_bytes = r.read_bytes()?;
        r.finish()?;
        let slab = SealedSoaSlab::from_raw_layout(&slab_bytes, doc_count, layout)?;
        arena.set_sealed_slab(slab, doc_to_atom)?;
        arena.refresh_header(head_seq, header_ts);
        arena.header.avg_doc_len_q8 = avg_doc_len_q8.max(1);
        Ok(arena)
    }

    pub fn ensure_mutable(&mut self) -> EngineResult<()> {
        let Some(s) = self.take_sealed_slab() else {
            return Ok(());
        };
        let n = s.doc_count();
        self.flags = s.flags_slice().to_vec();
        self.tiers = s.tiers_slice().to_vec();
        self.doc_lens = s.doc_lens_slice().to_vec();
        self.origin_seqs = s.origin_seqs_slice().to_vec();
        self.updated_at_ms = s.updated_at_ms_slice().to_vec();
        self.scope_hashes = s.scope_hashes_slice().to_vec();
        self.session_ids = s.session_ids_slice().to_vec();
        self.anchor_dates = s
            .anchor_dates_slice()
            .iter()
            .map(|&d| (d != i32::MIN).then_some(d))
            .collect();
        self.subject_spans = (0..n)
            .map(|i| s.get_span(COL_SUBJECT_SPANS, i).unwrap_or((0, 0)))
            .collect();
        self.clause_spans = (0..n)
            .map(|i| s.get_span(COL_CLAUSE_SPANS, i).unwrap_or((0, 0)))
            .collect();
        self.doc_subj_spans = s
            .doc_subj_spans_slice()
            .iter()
            .map(|&[a, b]| (a, b))
            .collect();
        self.doc_subj_buf = s.doc_subj_buf_slice().to_vec();
        self.atom_id_spans = (0..n)
            .map(|i| s.get_span(COL_ATOM_ID_SPANS, i).unwrap_or((0, 0)))
            .collect();
        self.text_arena = std::str::from_utf8(s.col_bytes(COL_TEXT_ARENA))
            .map_err(|_| EngineError::InvalidUtf8)?
            .to_owned();
        self.atom_id_arena = std::str::from_utf8(s.col_bytes(COL_ATOM_ID_ARENA))
            .map_err(|_| EngineError::InvalidUtf8)?
            .to_owned();
        self.subj_keys = s.subj_keys_slice().to_vec();
        self.subj_ptr = s.subj_ptr_slice().to_vec();
        self.subj_docs = s.subj_docs_slice().to_vec();
        Ok(())
    }

    pub fn seal_slab(&mut self, postings_bytes: &[u8]) -> EngineResult<()> {
        if self.sealed_slab().is_some() {
            return Ok(());
        }
        self.finalize_subj_csr();
        let n = self.flags.len();
        let est_bytes = n
            .saturating_mul(56)
            .saturating_add(self.text_arena.len())
            .saturating_add(self.atom_id_arena.len())
            .saturating_add(self.subj_docs.len().saturating_mul(4))
            .saturating_add(postings_bytes.len());
        if est_bytes < THP_SLAB_THRESHOLD_BYTES && postings_bytes.is_empty() {
            return Ok(());
        }
        let anchor_i32: Vec<i32> = self
            .anchor_dates
            .iter()
            .map(|o| o.unwrap_or(i32::MIN))
            .collect();
        let mut scope_ids = vec![0u16; n];
        for &(d, sid) in &self.meta.non_global_scopes {
            if let Some(slot) = scope_ids.get_mut(d as usize) {
                *slot = sid.saturating_add(1);
            }
        }
        let inp = SlabBuildInput {
            doc_count: n,
            flags: &self.flags,
            tiers: &self.tiers,
            doc_lens: &self.doc_lens,
            origin_seqs: &self.origin_seqs,
            updated_at_ms: &self.updated_at_ms,
            scope_hashes: &self.scope_hashes,
            session_ids: &self.session_ids,
            scope_ids: &scope_ids,
            anchor_dates: &anchor_i32,
            subject_spans: &self.subject_spans,
            clause_spans: &self.clause_spans,
            doc_subj_spans: &self.doc_subj_spans,
            doc_subj_buf: &self.doc_subj_buf,
            atom_id_spans: &self.atom_id_spans,
            subj_keys: &self.subj_keys,
            subj_ptr: &self.subj_ptr,
            subj_docs: &self.subj_docs,
            redirect_keys: &self.meta.redirect_keys,
            redirect_ptr: &self.meta.redirect_ptr,
            redirect_docs: &self.meta.redirect_docs,
            trig_keys: &self.meta.trig_tok_keys,
            trig_ptr: &self.meta.trig_tok_ptr,
            trig_vals: &self.meta.trig_tok_vals,
            text_arena: self.text_arena.as_bytes(),
            atom_id_arena: self.atom_id_arena.as_bytes(),
            postings: postings_bytes,
        };
        let slab = SealedSoaSlab::build(&inp)?;
        self.install_sealed_slab(slab);
        Ok(())
    }

    pub fn rebuild_from_atoms(
        &mut self,
        doc_to_atom: &[String],
        ep: &EpistemicState,
        head_seq: u64,
    ) -> EngineResult<()> {
        self.clear();
        let n = doc_to_atom.len();
        self.reserve_for_decode(n);

        let mut max_ts = 0i64;
        for (i, aid) in doc_to_atom.iter().enumerate() {
            let doc_id = u32::try_from(i).map_err(|_| EngineError::CapacityOverflow("doc_id"))?;
            if let Some(atom) = ep.get_atom(aid) {
                max_ts = max_ts.max(atom.updated_at_ms);
                self.sync_atom(doc_id, atom, head_seq)?;
            } else {
                self.push_placeholder_slot(aid)?;
            }
        }
        self.finalize_subj_csr();
        self.meta.dirty = true;
        self.ensure_meta_fresh(ep);
        self.refresh_header(head_seq, max_ts);
        self.shrink_arenas();
        self.seal_slab(&[])?;
        Ok(())
    }

    pub(crate) fn push_placeholder_slot(&mut self, atom_id: &str) -> EngineResult<()> {
        let sess_id = self.intern_session("default")?;
        let doc_id =
            u32::try_from(self.flags.len()).map_err(|_| EngineError::CapacityOverflow("doc_id"))?;
        let aid_span = self.push_atom_id_slice(atom_id)?;
        self.flags.push(0);
        self.tiers.push(0);
        self.doc_lens.push(0);
        self.origin_seqs.push(0);
        self.updated_at_ms.push(0);
        self.scope_hashes.push(0);
        self.session_ids.push(sess_id);
        self.subject_spans.push((0, 0));
        self.clause_spans.push((0, 0));
        self.anchor_dates.push(None);
        self.doc_subj_spans.push((0, 0));
        self.atom_id_spans.push(aid_span);
        self.insert_atom_id_map(atom_id, doc_id);
        self.set_active_bit(self.flags.len() - 1, false);
        Ok(())
    }

    pub fn set_sealed_slab(
        &mut self,
        slab: std::sync::Arc<SealedSoaSlab>,
        atom_ids_order: &[String],
    ) -> EngineResult<()> {
        let n = slab.doc_count();
        self.reset_active_and_id_map(n);
        for (i, aid) in atom_ids_order.iter().enumerate() {
            let doc_id = i as u32;
            let f = slab.get_u16(COL_FLAGS, i).unwrap_or(0);
            self.set_active_bit(i, (f & SOA_FLAG_ACTIVE) != 0);
            self.insert_atom_id_map(aid, doc_id);
        }
        self.install_sealed_slab(slab);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use norma_core::{
        Atom, AtomKind, Cardinality, CreditStats, EpistemicTier, LifecycleState, ScopeKey,
        compute_body_hash, hash_term_u64, normalize_entity_alias,
    };

    use super::*;

    #[test]
    fn soa_arena_sync_and_compact_roundtrip() -> EngineResult<()> {
        let kind = AtomKind::State {
            subject: "Alice".into(),
            slot: "visited".into(),
            value: norma_core::AtomValue::Literal("Tokyo on 2026-05-01".into()),
            cardinality: Cardinality::Set,
        };
        let mut atom = Atom {
            atom_id: "atom-1".into(),
            space_id: "s1".into(),
            revision: 1,
            scope: ScopeKey {
                workspace: None,
                repo: None,
                task: None,
                session: Some("sess-a".into()),
            },
            kind: kind.clone(),
            slot_key: None,
            subjects: vec!["Alice".into()],
            body_hash: compute_body_hash(&kind),
            tier: EpistemicTier::E1Corroborated,
            status: LifecycleState::Active,
            origin_seq: 1,
            verified_seq: None,
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            credit: CreditStats::default(),
            token_len: 12,
            deref_blobs: Vec::new(),
            created_at_ms: 1000,
            updated_at_ms: 2000,
        };
        let mut arena = SpaceSoaArena::new();
        arena.sync_atom(0, &atom, 1)?;
        arena.finalize_subj_csr();
        assert_eq!(arena.doc_id_of("atom-1"), Some(0));
        assert_eq!(arena.doc_id_of("missing"), None);
        assert!(arena.is_active(0));
        assert_eq!(arena.session_str(0), "sess-a");
        assert_eq!(arena.subject_str(0), "Alice");
        assert!(arena.clause_str(0).contains("Tokyo"));
        assert!(arena.anchor_date(0).is_some());
        let alice_h = hash_term_u64(&normalize_entity_alias("Alice"));
        let mut got_docs = Vec::new();
        arena.visit_subject_docs(alice_h, |d| got_docs.push(d));
        assert_eq!(got_docs, vec![0u32]);

        let cols = arena.encode_compact_cols()?;
        let mut ep = EpistemicState::new();
        ep.ensure_space("s1", 1000);
        ep.upsert_atom_state(atom.clone());
        let decoded = SpaceSoaArena::decode_with_atoms(&cols, &["atom-1".into()], &ep)?;
        assert_eq!(decoded.doc_id_of("atom-1"), Some(0));
        assert_eq!(decoded.flag(0), arena.flag(0));
        assert_eq!(decoded.tier(0), arena.tier(0));
        assert_eq!(decoded.doc_len(0), arena.doc_len(0));
        assert_eq!(decoded.anchor_date(0), arena.anchor_date(0));
        assert_eq!(decoded.clause_str(0), arena.clause_str(0));

        let v7 = arena.encode_v7_slab_section(&[])?;
        let dec_v7 = SpaceSoaArena::decode_v7_slab_section(&v7, &["atom-1".into()])?;
        assert_eq!(dec_v7.doc_id_of("atom-1"), Some(0));
        assert_eq!(dec_v7.clause_str(0), arena.clause_str(0));
        assert_eq!(dec_v7.subject_docs_slice(alice_h), &[0u32]);

        let slab = dec_v7.sealed_slab().expect("sealed slab");
        let tmp_path =
            std::env::temp_dir().join(format!("norma_soa_mmap_test_{}.bin", std::process::id()));
        std::fs::write(&tmp_path, slab.raw_bytes()).expect("write slab bin");
        let mmap = std::sync::Arc::new(
            norma_sys::mmap_ro::SealedMmapRo::open(
                &tmp_path,
                norma_sys::mmap_ro::MmapAdvice::Random,
            )
            .expect("open mmap"),
        );
        let _ = std::fs::remove_file(&tmp_path);
        let mmap_slab = SealedSoaSlab::from_mmap_region(
            mmap,
            0,
            slab.byte_len(),
            slab.doc_count(),
            *slab.layout(),
        )
        .expect("mmap slab");
        assert!(mmap_slab.is_mmap());
        assert_eq!(mmap_slab.flags_slice(), slab.flags_slice());
        assert_eq!(mmap_slab.doc_lens_slice(), slab.doc_lens_slice());
        let mut inter = Vec::new();
        mmap_slab.csr_two_hop_intersect(alice_h, alice_h, &mut inter);
        assert_eq!(inter, vec![0u32]);
        let mut bm25_out = [0u32; 1];
        mmap_slab.bm25_score_docs(&[0], &[2], dec_v7.avg_doc_len_q8(), 512, 256, &mut bm25_out);
        assert!(bm25_out[0] > 0);

        atom.status = LifecycleState::Superseded;
        arena.sync_atom(0, &atom, 2)?;
        assert!(!arena.is_active(0));
        Ok(())
    }
}
